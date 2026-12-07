//! Persistence glue (ROADMAP P1 module 9): the RawMemory calls around
//! `rustedscreep_core::persist`'s segment manager, the self-test behind
//! `rustedscreep.persistTest(bytes)`, and the `rustedscreep.persist()` summary.
//!
//! Owners: the runtime config overrides (`PersistConfig::config_segment`, P1.10; requested when the
//! global starts, so the first loop looks it up and the next tick reads it after the activation),
//! the planner's record (`PersistConfig::planner_segment`, ADR-027; requested the same way, and no
//! room is planned until its load has finished), the controller signer's record
//! (`PersistConfig::sign_segment`, ADR-030; requested once a home reaches `sign.min_level`, and no
//! signer is planned until its load has finished), the atlas (`PersistConfig::atlas_segment`,
//! ADR-039; requested once a home reaches `scout.min_level`, and nothing is read or toured until
//! its load has finished), the ally list (`PersistConfig::allies_segment`, ADR-054; requested once
//! a home reaches `offense.min_level`, and no offense target is ranked until its load has finished),
//! the siege breakers' sortie reports (`PersistConfig::telemetry_segment`, ADR-066; requested as
//! the ally list, and reports that end before its load follow the loaded ones) and the self-test
//! (`PersistConfig::self_test_segment`). The manager's limits come from the config in
//! force (`config::Runtime`), so the overridable ones apply from the tick after a change.
//!
//! Each tick, in this order:
//! - In the decide step, the loads: a Standard-tier step job, one wanted segment per step, so the
//!   scheduler's cap time-slices a burst. JS calls: none unless a load is due; then the
//!   `RawMemory.segments` getter once, and per segment one `Reflect.get` and, for a string, its
//!   crossing into wasm (ASCII, so the glue's fast path, V123).
//! - After the act step, while the tick runs the Standard tier: the writes and the active set.
//!   Writes: none unless a record is dirty; then the getter, `Object.keys` and one `Array` read plus
//!   a string crossing per key present (at most 10), and per write one text crossing to JS (the
//!   TextDecoder polyfill on the MMO) and one `Reflect.set`. The active set: one `setActiveSegments`
//!   call when the manager asks for one (a global's first loop, a change, a retry).
//!
//! An idle tick (nothing due, nothing dirty, the set unchanged) makes no JS call. Every binding
//! catches a JS exception, so a missing or broken `RawMemory` costs a log line, never a trap; each
//! kind of failure is logged once per global and counted after that.
//!
//! In a `profiler` build one save key stays free for the profiler's stats segment unless that key
//! is already present; the manager never activates or writes that segment in any build.

use std::fmt::Write as _;

use js_sys::{Array, Reflect};
use rustedscreep_core::config::overrides;
use rustedscreep_core::persist::selftest::{self, Failure, Phase, Requested, SelfTest, Verdict};
use rustedscreep_core::persist::{
    Keys, LoadError, SegmentId, SegmentSet, Segments, WriteResult, frame, kind,
};
use rustedscreep_core::profiler;
use rustedscreep_core::scheduler::{Clock, Job, JobState, Step, TickCpu, Tier};
use screeps::game;
use wasm_bindgen::{JsValue, prelude::wasm_bindgen};

use crate::config::{PROFILE, Runtime};
use crate::offense::OffenseGlue;
use crate::planner::PlannerGlue;
use crate::scout::ScoutGlue;
use crate::sign::SignGlue;

#[wasm_bindgen]
extern "C" {
    type RawMemory;

    /// `RawMemory.segments`, this tick's object of loaded and written segment strings (V120).
    #[wasm_bindgen(static_method_of = RawMemory, getter = segments, catch)]
    fn segments() -> Result<JsValue, JsValue>;

    /// `RawMemory.setActiveSegments(ids)`: takes effect on the next tick (V116, V118). Local and
    /// `catch`: the crate's binding has no `catch`, so a throw there would trap (V124).
    #[wasm_bindgen(static_method_of = RawMemory, js_name = setActiveSegments, catch)]
    fn set_active_segments(ids: &Array) -> Result<(), JsValue>;

    /// `Object.keys(obj)`, what the driver's end-of-tick save counts (V119).
    #[wasm_bindgen(js_namespace = Object, js_name = keys, catch)]
    fn object_keys(obj: &JsValue) -> Result<Array, JsValue>;
}

/// The load job: Standard tier (persisted records are never needed for Critical work: an owner
/// rebuilds without them).
const LOAD: Job = Job {
    name: "persist load",
    tier: Tier::Standard,
};

/// JS operations whose failures are logged once per global.
#[derive(Clone, Copy)]
enum Op {
    Segments,
    Keys,
    Get,
    Set,
    Activate,
}

impl Op {
    const fn bit(self) -> u8 {
        1 << self as u8
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Segments => "reading RawMemory.segments",
            Self::Keys => "counting RawMemory.segments keys",
            Self::Get => "reading a segment",
            Self::Set => "writing a segment",
            Self::Activate => "RawMemory.setActiveSegments",
        }
    }
}

/// The persistence state for one global, with its reused buffers.
pub struct Persist {
    mgr: Segments,
    job: JobState,
    test: SelfTest,
    test_id: Option<SegmentId>,
    config_id: Option<SegmentId>,
    planner_id: Option<SegmentId>,
    sign_id: Option<SegmentId>,
    /// The signer's record was requested this global.
    sign_requested: bool,
    atlas_id: Option<SegmentId>,
    /// The atlas was requested this global.
    atlas_requested: bool,
    /// Rooms the last atlas write left out (a warning only when it changes).
    atlas_left_out: usize,
    allies_id: Option<SegmentId>,
    /// The ally list was requested this global.
    allies_requested: bool,
    telemetry_id: Option<SegmentId>,
    /// The breakers' telemetry was requested this global.
    telemetry_requested: bool,
    /// Frame text for writes.
    text: String,
    /// Decoded frame bytes for loads.
    bytes: Vec<u8>,
    /// Payload bytes for writes, and the self-test's expected pattern on loads.
    scratch: Vec<u8>,
    /// Bit per [`Op`] already logged in this global.
    logged: u8,
    js_failures: u32,
}

impl Default for Persist {
    /// A new global: the config record is wanted at once, so the first loop looks it up.
    fn default() -> Self {
        let ids = PROFILE.config;
        let reserved =
            SegmentId::new(ids.profiler.stats_segment).map_or(SegmentSet::EMPTY, SegmentSet::of);
        let config_id = SegmentId::new(ids.persist.config_segment);
        let planner_id = SegmentId::new(ids.persist.planner_segment);
        let sign_id = SegmentId::new(ids.persist.sign_segment);
        let atlas_id = SegmentId::new(ids.persist.atlas_segment);
        let allies_id = SegmentId::new(ids.persist.allies_segment);
        let telemetry_id = SegmentId::new(ids.persist.telemetry_segment);
        let mut mgr = Segments::new(reserved);
        // The signer's record is requested only once a home sends signers (`request_sign_load`).
        for id in [config_id, planner_id].into_iter().flatten() {
            mgr.request_load(id);
        }
        Self {
            mgr,
            job: JobState::default(),
            test: SelfTest::default(),
            test_id: SegmentId::new(ids.persist.self_test_segment),
            config_id,
            planner_id,
            sign_id,
            sign_requested: false,
            atlas_id,
            atlas_requested: false,
            atlas_left_out: 0,
            allies_id,
            allies_requested: false,
            telemetry_id,
            telemetry_requested: false,
            text: String::new(),
            bytes: Vec::new(),
            scratch: Vec::new(),
            logged: 0,
            js_failures: 0,
        }
    }
}

/// `RawMemory.segments` as an object, or why not.
fn read_segments() -> Result<JsValue, &'static str> {
    let object = RawMemory::segments().map_err(|_| "the getter threw")?;
    if object.is_object() {
        Ok(object)
    } else {
        Err("it is not an object")
    }
}

fn key(id: SegmentId) -> JsValue {
    JsValue::from_f64(f64::from(id.get()))
}

/// `RawMemory.segments[id] = text`.
fn set_segment(segs: &JsValue, id: SegmentId, text: &str) -> Result<(), &'static str> {
    match Reflect::set(segs, &key(id), &JsValue::from_str(text)) {
        Ok(true) => Ok(()),
        Ok(false) => Err("the object refused the property"),
        Err(_) => Err("the assignment threw"),
    }
}

/// The ids among the keys of `segs` and the key count, as the driver's save sees them (V119).
fn present_keys(segs: &JsValue) -> Result<(u32, SegmentSet), &'static str> {
    let keys = object_keys(segs).map_err(|_| "Object.keys threw")?;
    let count = keys.length();
    let mut present = SegmentSet::EMPTY;
    for i in 0..count {
        if let Some(id) = keys
            .get(i)
            .as_string()
            .as_deref()
            .and_then(SegmentId::from_key)
        {
            present.insert(id);
        }
    }
    Ok((count, present))
}

impl Persist {
    /// Logs the first failure of `op` in this global; counts every one.
    #[cold]
    fn fail(&mut self, op: Op, now: u32, why: &str) {
        self.js_failures = self.js_failures.saturating_add(1);
        if self.logged & op.bit() == 0 {
            self.logged |= op.bit();
            log::warn!(
                "rustedscreep persist: {} failed at tick {now}: {why} (later failures of this kind are counted, not logged)",
                op.name()
            );
        }
    }

    /// The decide step's part: reads the segments due this tick, one per step of the load job, and
    /// hands each to its owner (`cfg` for the config record).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn load<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        now: u32,
        cfg: &mut Runtime,
        planner: &mut PlannerGlue,
        sign: &mut SignGlue,
        scout: &mut ScoutGlue,
        offense: &mut OffenseGlue,
    ) {
        let due = self.mgr.due(now);
        if !due.is_empty() && tick.allows(LOAD.tier) {
            self.load_due(tick, due, now, cfg, planner, sign, scout, offense);
        }
    }

    /// Kept out of the per-tick `loop` function: loads are rare (once per global, or on request).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn load_due<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        due: SegmentSet,
        now: u32,
        cfg: &mut Runtime,
        planner: &mut PlannerGlue,
        sign: &mut SignGlue,
        scout: &mut ScoutGlue,
        offense: &mut OffenseGlue,
    ) {
        let segs = match read_segments() {
            Ok(s) => s,
            Err(why) => {
                self.fail(Op::Segments, now, why);
                // Each due segment counts as missing, so the loads give up after `load_retries`.
                for id in due.iter() {
                    let limits = cfg.get().persist;
                    if let Some(err) = self.mgr.absent(id, &limits) {
                        self.deliver(id, now, err, None, cfg, planner, sign, scout, offense);
                    }
                }
                return;
            }
        };
        let mut ids = due.iter().peekable();
        let mut job = self.job;
        tick.run_steps(&LOAD, &mut job, |_, _| {
            if let Some(id) = ids.next() {
                self.load_one(&segs, id, now, cfg, planner, sign, scout, offense);
            }
            Ok(if ids.peek().is_some() {
                Step::More
            } else {
                Step::Done
            })
        });
        self.job = job;
    }

    #[allow(clippy::too_many_arguments)]
    fn load_one(
        &mut self,
        segs: &JsValue,
        id: SegmentId,
        now: u32,
        cfg: &mut Runtime,
        planner: &mut PlannerGlue,
        sign: &mut SignGlue,
        scout: &mut ScoutGlue,
        offense: &mut OffenseGlue,
    ) {
        let testing = Some(id) == self.test_id && matches!(self.test.phase(), Phase::Read { .. });
        let t0 = if testing { game::cpu::get_used() } else { 0.0 };
        let value = match Reflect::get(segs, &key(id)) {
            Ok(v) => v,
            Err(_) => {
                self.fail(Op::Get, now, "Reflect.get threw");
                JsValue::UNDEFINED
            }
        };
        if value.is_undefined() {
            let limits = cfg.get().persist;
            if let Some(err) = self.mgr.absent(id, &limits) {
                self.deliver(id, now, err, None, cfg, planner, sign, scout, offense);
            }
            return;
        }
        let text = value.as_string();
        let get = if testing {
            profiler::span(t0, game::cpu::get_used())
        } else {
            None
        };
        let ok = match text {
            None => self.deliver(
                id,
                now,
                LoadError::NotText,
                get,
                cfg,
                planner,
                sign,
                scout,
                offense,
            ),
            Some(text) => {
                self.deliver_text(id, now, &text, get, cfg, planner, sign, scout, offense)
            }
        };
        self.mgr.loaded(id, ok);
    }

    /// Decodes `text` and hands it to `id`'s owner. Returns whether the owner accepted it.
    #[allow(clippy::too_many_arguments)]
    fn deliver_text(
        &mut self,
        id: SegmentId,
        now: u32,
        text: &str,
        get: Option<u32>,
        cfg: &mut Runtime,
        planner: &mut PlannerGlue,
        sign: &mut SignGlue,
        scout: &mut ScoutGlue,
        offense: &mut OffenseGlue,
    ) -> bool {
        if Some(id) == self.config_id {
            let mut bytes = std::mem::take(&mut self.bytes);
            let frame = frame::decode(text, &mut bytes).map_err(LoadError::Decode);
            let ok = cfg.loaded(id.get(), frame);
            self.bytes = bytes;
            return ok;
        }
        if Some(id) == self.planner_id {
            let mut bytes = std::mem::take(&mut self.bytes);
            let frame = frame::decode(text, &mut bytes).map_err(LoadError::Decode);
            let ok = planner.loaded(id.get(), frame);
            self.bytes = bytes;
            return ok;
        }
        if Some(id) == self.sign_id {
            let mut bytes = std::mem::take(&mut self.bytes);
            let frame = frame::decode(text, &mut bytes).map_err(LoadError::Decode);
            let ok = sign.loaded(id.get(), frame);
            self.bytes = bytes;
            return ok;
        }
        if Some(id) == self.atlas_id {
            let mut bytes = std::mem::take(&mut self.bytes);
            let frame = frame::decode(text, &mut bytes).map_err(LoadError::Decode);
            let ok = scout.loaded(id.get(), frame);
            self.bytes = bytes;
            return ok;
        }
        if Some(id) == self.allies_id {
            let mut bytes = std::mem::take(&mut self.bytes);
            let frame = frame::decode(text, &mut bytes).map_err(LoadError::Decode);
            let ok = offense.allies_loaded(id.get(), frame);
            self.bytes = bytes;
            return ok;
        }
        if Some(id) == self.telemetry_id {
            let mut bytes = std::mem::take(&mut self.bytes);
            let frame = frame::decode(text, &mut bytes).map_err(LoadError::Decode);
            let ok = offense.telemetry_loaded(id.get(), frame);
            self.bytes = bytes;
            return ok;
        }
        if Some(id) != self.test_id {
            // No other owner exists before P2.
            return false;
        }
        let t1 = game::cpu::get_used();
        let mut bytes = std::mem::take(&mut self.bytes);
        let frame = frame::decode(text, &mut bytes).map_err(LoadError::Decode);
        let done = self
            .test
            .loaded(now, frame, get, &mut self.scratch)
            .is_some();
        self.bytes = bytes;
        if !done {
            return false;
        }
        self.test
            .note_decode(profiler::span(t1, game::cpu::get_used()));
        self.test.last().is_some_and(|v| {
            log_verdict(v);
            v.result.is_ok()
        })
    }

    /// Hands a failed load to `id`'s owner. Returns whether the owner accepted it (the config
    /// store never does for a failed load).
    #[allow(clippy::too_many_arguments)]
    fn deliver(
        &mut self,
        id: SegmentId,
        now: u32,
        err: LoadError,
        get: Option<u32>,
        cfg: &mut Runtime,
        planner: &mut PlannerGlue,
        sign: &mut SignGlue,
        scout: &mut ScoutGlue,
        offense: &mut OffenseGlue,
    ) -> bool {
        if Some(id) == self.config_id {
            return cfg.loaded(id.get(), Err(err));
        }
        if Some(id) == self.planner_id {
            return planner.loaded(id.get(), Err(err));
        }
        if Some(id) == self.sign_id {
            return sign.loaded(id.get(), Err(err));
        }
        if Some(id) == self.atlas_id {
            return scout.loaded(id.get(), Err(err));
        }
        if Some(id) == self.allies_id {
            return offense.allies_loaded(id.get(), Err(err));
        }
        if Some(id) == self.telemetry_id {
            return offense.telemetry_loaded(id.get(), Err(err));
        }
        if Some(id) == self.test_id
            && let Some(v) = self.test.loaded(now, Err(err), get, &mut self.scratch)
        {
            log_verdict(&v);
        }
        false
    }

    /// The output step's part, after the act step: writes the dirty records the save cap allows,
    /// then sets the active set if the manager asks. Runs only while the tick runs the Standard tier.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn flush(
        &mut self,
        now: u32,
        standard: bool,
        cfg: &mut Runtime,
        planner: &PlannerGlue,
        sign: &SignGlue,
        scout: &ScoutGlue,
        offense: &OffenseGlue,
    ) {
        let limits = &cfg.get().persist;
        if standard && (!self.mgr.dirty().is_empty() || self.mgr.plan_active(limits).is_some()) {
            self.flush_work(now, cfg, planner, sign, scout, offense);
        }
    }

    /// Kept out of the per-tick `loop` function: writes and activations are rare.
    #[inline(never)]
    fn flush_work(
        &mut self,
        now: u32,
        cfg: &mut Runtime,
        planner: &PlannerGlue,
        sign: &SignGlue,
        scout: &ScoutGlue,
        offense: &OffenseGlue,
    ) {
        let limits = cfg.get().persist;
        if !self.mgr.dirty().is_empty() {
            match read_segments() {
                Ok(segs) => self.write(&segs, now, cfg, planner, sign, scout, offense),
                Err(why) => {
                    self.fail(Op::Segments, now, why);
                    self.abort_test_write(now);
                }
            }
        }
        if let Some(set) = self.mgr.plan_active(&limits) {
            let ids = Array::new();
            for id in set.iter() {
                ids.push(&key(id));
            }
            match RawMemory::set_active_segments(&ids) {
                Ok(()) => self.mgr.activated(set, now),
                Err(e) => {
                    self.mgr.activation_failed();
                    let why = e.as_string().unwrap_or_else(|| String::from("it threw"));
                    self.fail(Op::Activate, now, &why);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        segs: &JsValue,
        now: u32,
        cfg: &mut Runtime,
        planner: &PlannerGlue,
        sign: &SignGlue,
        scout: &ScoutGlue,
        offense: &OffenseGlue,
    ) {
        let (count, present) = match present_keys(segs) {
            Ok(k) => k,
            Err(why) => {
                self.fail(Op::Keys, now, why);
                return self.abort_test_write(now);
            }
        };
        // The profiler writes its segment at the end of a window-closing tick; it checks for a free
        // key itself (profiler.rs), and this keeps one free for it.
        let profiler_key = cfg!(feature = "profiler")
            && SegmentId::new(PROFILE.config.profiler.stats_segment)
                .is_some_and(|p| !present.contains(p));
        let keys = Keys {
            count,
            present,
            extra: u32::from(profiler_key),
        };
        let plan = self.mgr.plan_writes(&keys, &cfg.get().persist);
        self.mgr.planned(&plan);
        for id in plan.write.iter() {
            let result = if Some(id) == self.config_id {
                self.write_config(segs, id, now, cfg)
            } else if Some(id) == self.planner_id {
                self.write_planner(segs, id, now, planner)
            } else if Some(id) == self.sign_id {
                self.write_sign(segs, id, now, sign)
            } else if Some(id) == self.atlas_id {
                self.write_atlas(segs, id, now, scout)
            } else if Some(id) == self.allies_id {
                self.write_allies(segs, id, now, offense)
            } else if Some(id) == self.telemetry_id {
                self.write_telemetry(segs, id, now, offense)
            } else if Some(id) == self.test_id {
                self.write_test(segs, id, now)
            } else {
                // No other owner exists before P2: nothing to write.
                WriteResult::Rejected
            };
            self.mgr.written(id, result);
        }
    }

    /// Writes the config record. A failed JS write stays dirty and is tried again next tick (logged
    /// once per global).
    fn write_config(
        &mut self,
        segs: &JsValue,
        id: SegmentId,
        now: u32,
        cfg: &mut Runtime,
    ) -> WriteResult {
        self.scratch.clear();
        cfg.payload(&mut self.scratch);
        let encoded = frame::encode(
            kind::CONFIG,
            overrides::SCHEMA,
            now,
            &self.scratch,
            &mut self.text,
        );
        if encoded.is_err() {
            // A record is a few hundred bytes at most, far below a segment.
            log::warn!("rustedscreep config: the record does not fit a segment; not written");
            return WriteResult::Rejected;
        }
        match set_segment(segs, id, &self.text) {
            Ok(()) => {
                cfg.written(now);
                WriteResult::Written
            }
            Err(why) => {
                self.fail(Op::Set, now, why);
                WriteResult::Failed
            }
        }
    }

    /// Writes the planner's record (ADR-027). A failed JS write stays dirty and is tried again
    /// next tick (logged once per global).
    fn write_planner(
        &mut self,
        segs: &JsValue,
        id: SegmentId,
        now: u32,
        planner: &PlannerGlue,
    ) -> WriteResult {
        self.scratch.clear();
        planner.payload(&mut self.scratch);
        let encoded = frame::encode(
            kind::PLANNER,
            rustedscreep_core::planner::record::SCHEMA,
            now,
            &self.scratch,
            &mut self.text,
        );
        if encoded.is_err() {
            // A room's entry is a few dozen bytes: only thousands of rooms would not fit.
            log::warn!("rustedscreep planner: the record does not fit a segment; not written");
            return WriteResult::Rejected;
        }
        match set_segment(segs, id, &self.text) {
            Ok(()) => WriteResult::Written,
            Err(why) => {
                self.fail(Op::Set, now, why);
                WriteResult::Failed
            }
        }
    }

    /// Writes the controller signer's record (ADR-030). A failed JS write stays dirty and is tried
    /// again next tick (logged once per global).
    fn write_sign(
        &mut self,
        segs: &JsValue,
        id: SegmentId,
        now: u32,
        sign: &SignGlue,
    ) -> WriteResult {
        self.scratch.clear();
        sign.payload(&mut self.scratch);
        let encoded = frame::encode(
            kind::SIGN,
            rustedscreep_core::signing::SCHEMA,
            now,
            &self.scratch,
            &mut self.text,
        );
        if encoded.is_err() {
            // 12 bytes a room: more than about 6000 rooms would not fit.
            log::warn!("rustedscreep sign: the record does not fit a segment; not written");
            return WriteResult::Rejected;
        }
        match set_segment(segs, id, &self.text) {
            Ok(()) => WriteResult::Written,
            Err(why) => {
                self.fail(Op::Set, now, why);
                WriteResult::Failed
            }
        }
    }

    /// Writes the atlas (ADR-039): as many rooms as fit one segment's payload, the newest first
    /// (`expansion::Atlas::encode`). A failed JS write stays dirty and is tried again next tick
    /// (logged once per global).
    fn write_atlas(
        &mut self,
        segs: &JsValue,
        id: SegmentId,
        now: u32,
        scout: &ScoutGlue,
    ) -> WriteResult {
        self.scratch.clear();
        let left_out = scout.payload(&mut self.scratch, rustedscreep_core::persist::MAX_PAYLOAD);
        if left_out != self.atlas_left_out {
            self.atlas_left_out = left_out;
            if left_out > 0 {
                log::warn!(
                    "rustedscreep scout: the atlas does not fit a segment; {left_out} rooms seen \
                     longest ago are left out of the write"
                );
            }
        }
        let encoded = frame::encode(
            kind::ATLAS,
            rustedscreep_core::expansion::SCHEMA,
            now,
            &self.scratch,
            &mut self.text,
        );
        if encoded.is_err() {
            log::warn!("rustedscreep scout: the atlas does not fit a segment; not written");
            return WriteResult::Rejected;
        }
        match set_segment(segs, id, &self.text) {
            Ok(()) => WriteResult::Written,
            Err(why) => {
                self.fail(Op::Set, now, why);
                WriteResult::Failed
            }
        }
    }

    /// Writes the ally list (ADR-054). A failed JS write stays dirty and is tried again next tick
    /// (logged once per global).
    fn write_allies(
        &mut self,
        segs: &JsValue,
        id: SegmentId,
        now: u32,
        offense: &OffenseGlue,
    ) -> WriteResult {
        self.scratch.clear();
        offense.allies_payload(&mut self.scratch);
        let encoded = frame::encode(
            kind::ALLIES,
            rustedscreep_core::offense::allies::SCHEMA,
            now,
            &self.scratch,
            &mut self.text,
        );
        if encoded.is_err() {
            // At most 100 names of at most 256 bytes each: always fits.
            log::warn!("rustedscreep offense: the ally list does not fit a segment; not written");
            return WriteResult::Rejected;
        }
        match set_segment(segs, id, &self.text) {
            Ok(()) => WriteResult::Written,
            Err(why) => {
                self.fail(Op::Set, now, why);
                WriteResult::Failed
            }
        }
    }

    /// Writes the breakers' telemetry (ADR-066). A failed JS write stays dirty and is tried again
    /// next tick (logged once per global).
    fn write_telemetry(
        &mut self,
        segs: &JsValue,
        id: SegmentId,
        now: u32,
        offense: &OffenseGlue,
    ) -> WriteResult {
        self.scratch.clear();
        offense.telemetry_payload(&mut self.scratch);
        let encoded = frame::encode(
            kind::TELEMETRY,
            rustedscreep_core::offense::telemetry::SCHEMA,
            now,
            &self.scratch,
            &mut self.text,
        );
        if encoded.is_err() {
            // At most 16 reports of 101 bytes: always fits.
            log::warn!(
                "rustedscreep offense: the breaker telemetry does not fit a segment; not written"
            );
            return WriteResult::Rejected;
        }
        match set_segment(segs, id, &self.text) {
            Ok(()) => WriteResult::Written,
            Err(why) => {
                self.fail(Op::Set, now, why);
                WriteResult::Failed
            }
        }
    }

    /// The breakers' telemetry changed: it is written on the next output step that runs the
    /// Standard tier.
    pub fn telemetry_changed(&mut self) {
        if let Some(id) = self.telemetry_id {
            self.mgr.mark_dirty(id);
        }
    }

    /// Requests the breakers' telemetry, once a global, as the ally list
    /// ([`Self::request_allies_load`]).
    pub fn request_telemetry_load(&mut self) {
        if !self.telemetry_requested
            && let Some(id) = self.telemetry_id
        {
            self.telemetry_requested = true;
            self.mgr.request_load(id);
        }
    }

    /// Whether a segment keeps the breakers' telemetry (a valid `PersistConfig::telemetry_segment`).
    pub fn has_telemetry_segment(&self) -> bool {
        self.telemetry_id.is_some()
    }

    /// The ally list changed: it is written on the next output step that runs the Standard tier.
    pub fn allies_changed(&mut self) {
        if let Some(id) = self.allies_id {
            self.mgr.mark_dirty(id);
        }
    }

    /// Requests the ally list, once a global, as the signer's record ([`Self::request_sign_load`]).
    pub fn request_allies_load(&mut self) {
        if !self.allies_requested
            && let Some(id) = self.allies_id
        {
            self.allies_requested = true;
            self.mgr.request_load(id);
        }
    }

    /// Whether a segment keeps the ally list (a valid `PersistConfig::allies_segment`).
    pub fn has_allies_segment(&self) -> bool {
        self.allies_id.is_some()
    }

    /// The atlas changed: it is written on the next output step that runs the Standard tier.
    pub fn atlas_changed(&mut self) {
        if let Some(id) = self.atlas_id {
            self.mgr.mark_dirty(id);
        }
    }

    /// Requests the atlas, once a global, as the signer's record ([`Self::request_sign_load`]).
    pub fn request_atlas_load(&mut self) {
        if !self.atlas_requested
            && let Some(id) = self.atlas_id
        {
            self.atlas_requested = true;
            self.mgr.request_load(id);
        }
    }

    /// Whether a segment keeps the atlas (a valid `PersistConfig::atlas_segment`).
    pub fn has_atlas_segment(&self) -> bool {
        self.atlas_id.is_some()
    }

    /// The signer's record changed: it is written on the next output step that runs the Standard
    /// tier.
    pub fn sign_changed(&mut self) {
        if let Some(id) = self.sign_id {
            self.mgr.mark_dirty(id);
        }
    }

    /// Requests the signer's record, once a global: the manager activates its segment on the next
    /// output step that runs the Standard tier, and the load follows a tick later (V116).
    pub fn request_sign_load(&mut self) {
        if !self.sign_requested
            && let Some(id) = self.sign_id
        {
            self.sign_requested = true;
            self.mgr.request_load(id);
        }
    }

    /// Whether a segment keeps the signer's record (a valid `PersistConfig::sign_segment`).
    pub fn has_sign_segment(&self) -> bool {
        self.sign_id.is_some()
    }

    /// The planner's record changed: it is written on the next output step that runs the
    /// Standard tier.
    pub fn planner_changed(&mut self) {
        if let Some(id) = self.planner_id {
            self.mgr.mark_dirty(id);
        }
    }

    /// Whether a segment keeps the planner's record (a valid `PersistConfig::planner_segment`).
    pub fn has_planner_segment(&self) -> bool {
        self.planner_id.is_some()
    }

    /// A console command changed the overrides: the record is written on the next output step that
    /// runs the Standard tier.
    pub fn config_changed(&mut self) {
        if let Some(id) = self.config_id {
            self.mgr.mark_dirty(id);
        }
    }

    /// Whether a config write is pending, for `rustedscreep.config()`.
    pub fn config_dirty(&self) -> bool {
        self.config_id
            .is_some_and(|id| self.mgr.dirty().contains(id))
    }

    /// Writes the self-test frame; on success requests it back.
    fn write_test(&mut self, segs: &JsValue, id: SegmentId, now: u32) -> WriteResult {
        if !self.test.payload(now, &mut self.scratch) {
            return WriteResult::Rejected;
        }
        let t0 = game::cpu::get_used();
        let encoded = frame::encode(
            kind::SELF_TEST,
            selftest::SCHEMA,
            now,
            &self.scratch,
            &mut self.text,
        );
        let t1 = game::cpu::get_used();
        let Ok(units) = encoded else {
            // The request is clamped to the maximum, so this does not happen; end the run if it does.
            if let Some(v) = self.test.write_failed(now) {
                log_verdict(&v);
            }
            return WriteResult::Rejected;
        };
        match set_segment(segs, id, &self.text) {
            Ok(()) => {
                let t2 = game::cpu::get_used();
                self.test
                    .wrote(now, units, profiler::span(t0, t1), profiler::span(t1, t2));
                self.mgr.request_load(id);
                WriteResult::Written
            }
            Err(why) => {
                self.fail(Op::Set, now, why);
                // The run ends with a verdict rather than retrying every tick (real owners keep
                // `Failed`, which retries).
                if let Some(v) = self.test.write_failed(now) {
                    log_verdict(&v);
                }
                WriteResult::Rejected
            }
        }
    }

    /// A self-test write that cannot go out this tick (the segments object or its keys could not be
    /// read) ends the run with a verdict, and the record stops being dirty.
    fn abort_test_write(&mut self, now: u32) {
        let Some(id) = self.test_id else { return };
        if self.mgr.dirty().contains(id) && matches!(self.test.phase(), Phase::Write { .. }) {
            if let Some(v) = self.test.write_failed(now) {
                log_verdict(&v);
            }
            self.mgr.written(id, WriteResult::Rejected);
        }
    }

    /// The profiler found no free save key for its stats segment: the next output step re-issues the
    /// active set, which drops keys this global did not request (a console `setActiveSegments`).
    pub fn keys_short(&mut self) {
        self.mgr.mark_stale();
    }

    /// `rustedscreep.persistTest(bytes)`: starts a self-test run on the next tick.
    pub fn request_test(&mut self, size: Option<u32>, now: u32) -> String {
        let Some(id) = self.test_id else {
            return String::from(
                "rustedscreep persist self-test: the configured segment id is not valid",
            );
        };
        match self.test.request(size, now) {
            Requested::Busy => String::from(
                "rustedscreep persist self-test: a run is in progress; see rustedscreep.persist()",
            ),
            Requested::Started { size, clamped } => {
                self.mgr.mark_dirty(id);
                let note = if clamped {
                    " (clamped to the maximum)"
                } else {
                    ""
                };
                format!(
                    "rustedscreep persist self-test: {size} B{note} into segment {} on the next tick; the verdict follows a tick later",
                    id.get()
                )
            }
        }
    }

    /// One line for `rustedscreep.persist()`.
    pub fn summary(&self) -> String {
        let m = &self.mgr;
        let c = m.counters();
        let mut s = String::from("rustedscreep persist: ");
        match m.active() {
            Some((set, at)) => {
                let _ = write!(s, "active {set} (set at {at})");
            }
            None => s.push_str("active set unknown (not set in this global)"),
        }
        let _ = write!(
            s,
            " | wanted {} | dirty {} | reserved {} | loads {} ({} failed, {} retries) | writes {} ({} failed, {} rejected, {} ticks short of a key) | activations {} ({} failed) | JS failures {}",
            m.wanted(),
            m.dirty(),
            m.reserved(),
            c.loads,
            c.load_failures,
            c.retries,
            c.writes,
            c.write_failures,
            c.write_rejections,
            c.no_key_ticks,
            c.activations,
            c.activation_failures,
            self.js_failures,
        );
        s.push_str(" | self-test: ");
        match self.test.phase() {
            Phase::Write { size, asked } => {
                let _ = write!(s, "{size} B asked at {asked}, writing");
            }
            Phase::Read {
                size,
                written,
                units,
                ..
            } => {
                let _ = write!(s, "{size} B in {units} units written at {written}, reading");
            }
            Phase::Idle => match self.test.last() {
                None => s.push_str("none run in this global"),
                Some(v) => verdict_text(&mut s, v),
            },
        }
        s
    }
}

fn cost(c: Option<u32>) -> String {
    c.map_or_else(|| String::from("?"), |v| v.to_string())
}

fn verdict_text(s: &mut String, v: &Verdict) {
    match v.result {
        Ok(()) => {
            let _ = write!(
                s,
                "round trip ok: {} B in {} units, written at {}, read at {}; µCPU encode {}, set {}, get {}, decode {}",
                v.size,
                v.units,
                v.written,
                v.at,
                cost(v.costs.encode),
                cost(v.costs.set),
                cost(v.costs.get),
                cost(v.costs.decode),
            );
        }
        Err(why) => {
            let _ = write!(s, "FAILED at {}: {why}", v.at);
            if matches!(why, Failure::Load(_)) {
                s.push_str(" (an owner would rebuild from game state)");
            }
        }
    }
}

#[cold]
fn log_verdict(v: &Verdict) {
    if v.result.is_ok() && !log::log_enabled!(log::Level::Info) {
        return;
    }
    let mut s = String::from("rustedscreep persist self-test: ");
    verdict_text(&mut s, v);
    if v.result.is_ok() {
        log::info!("{s}");
    } else {
        log::warn!("{s}");
    }
}
