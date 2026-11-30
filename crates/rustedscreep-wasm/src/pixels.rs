//! Pixels' glue (ROADMAP P9.8, ADR-051, over `rustedscreep_core::scheduler::Pixels`): the Standard
//! waiver's answer for the scheduler, the Optional job `pixels`, the `Game.cpu.generatePixel` call,
//! the log lines, and the `rustedscreep.pixels()` console summary.
//!
//! - Before the scheduler's tick, [`PixelsGlue::begin`] settles the last call by the bucket the
//!   snapshot read and says whether Standard's bucket gate is waived this tick
//!   (`Scheduler::begin_with`), not while an owned room has an open threat. No JS call.
//! - `pixels` (Optional, after every other Optional job): only on a tick with `pixels.enabled` on,
//!   a bucket of at least `pixels.bucket_min`, the Optional tier running, and the runtime
//!   overrides in force since the tick's start (so `pixels.enabled=false` in the record holds on a
//!   reset's first Optional loop, which runs before the record loads). Then `Pixels::plan`, pure
//!   Rust, so a held tick costs nothing. On a yes: the lookup of `Game.cpu.generatePixel` (a few
//!   property reads; a private server has none, V36, and then no more calls in this global), one
//!   clock reading for the Optional cap and `Pixels::affordable`, and one intent's CPU committed.
//!   It runs outside a sliced job, as the console's `say` does: one call at most, about once a
//!   full bucket.
//! - In the act step, after the market's deal and before the creep intents, the call itself
//!   ([`PixelsGlue::issue`]) through `Reflect` with `catch`: screeps-game-api's `generate_pixel`
//!   needs the `mmo` feature, which this build does not enable, and panics on a code it does not
//!   list. Then the tick's log lines.

use std::fmt::Write as _;

use js_sys::{Function, Object, Reflect};
use rustedscreep_core::config::{Config, PixelsConfig, SchedulerConfig};
use rustedscreep_core::intents::{ActLog, Outcome, error_name};
use rustedscreep_core::scheduler::{
    Clock, Fault, FaultRecord, Job, PixelEvent, Pixels, Scheduler, TickCpu, Tier,
};
use rustedscreep_core::snapshot::Snapshot;
use wasm_bindgen::{JsCast, JsValue};

use crate::consts_check::GLOBAL_THIS;

/// The call's plan: Optional (the SPEC lists pixels there); its name for a fault.
const PIXELS_JOB: Job = Job {
    name: "pixels",
    tier: Tier::Optional,
};

/// The pixel state, and the call the act step makes this tick.
#[derive(Default)]
pub struct PixelsGlue {
    core: Pixels,
    /// The bucket read at the tick's start, for the record of a call.
    bucket: u32,
    /// `Game.cpu` and its `generatePixel`, resolved by the job for the act step this tick.
    call: Option<(Object, Function)>,
}

impl PixelsGlue {
    /// Starts the tick (no JS call) and returns whether Standard's bucket gate is waived; `threat`
    /// is whether an owned room has an open threat, which suspends the waiver.
    pub fn begin(
        &mut self,
        snapshot: &Snapshot,
        sched: &SchedulerConfig,
        cfg: &PixelsConfig,
        threat: bool,
    ) -> bool {
        self.bucket = snapshot.tick.bucket;
        self.call = None;
        self.core.begin(&snapshot.tick, sched, cfg, threat)
    }

    /// The Optional job (module docs). `overrides` is whether the runtime overrides were in force at
    /// the tick's start, and `threat` whether an owned room has an open threat; `cfg` gives the
    /// pixel settings, the scheduler's reserve, and whether a naive span runs.
    pub fn work<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        overrides: bool,
        threat: bool,
        cfg: &Config,
    ) {
        let ctx = &snapshot.tick;
        let (now, bucket) = (ctx.time, ctx.bucket);
        let pixels = &cfg.pixels;
        if !pixels.enabled
            || !overrides
            || self.core.unavailable()
            || bucket < pixels.bucket_min
            || !tick.allows(Tier::Optional)
            || !self
                .core
                .plan(now, bucket, threat, cfg.cache.naive(), pixels)
        {
            return;
        }
        let found = match generate_pixel() {
            Ok(Some(found)) => found,
            Ok(None) => {
                self.core.mark_unavailable(now);
                return;
            }
            Err(()) => {
                self.core.record(now, bucket, Outcome::Threw);
                tick.isolate(&PIXELS_JOB, Err(Fault::new("Game.cpu read threw", 0)));
                return;
            }
        };
        if tick.remaining(Tier::Optional) <= 0.0 {
            self.core.take_queued();
            return;
        }
        if self.core.affordable(tick.spent(), ctx, &cfg.scheduler) {
            tick.commit().intents(1);
            self.call = Some(found);
        }
    }

    /// The act step: the call the job resolved, if any, then this tick's log lines.
    pub fn issue(
        &mut self,
        now: u32,
        log: &mut ActLog,
        sched: &mut Scheduler,
        cfg: &SchedulerConfig,
    ) {
        if let Some((cpu, f)) = self.call.take()
            && self.core.take_queued()
        {
            let outcome = match f.call0(&cpu) {
                Ok(value) => Outcome::from_return(value.as_f64().unwrap_or(f64::NAN)),
                Err(_) => {
                    sched.faults_mut().record(
                        FaultRecord {
                            time: now,
                            job: PIXELS_JOB.name,
                            fault: Fault::new("generatePixel threw", 0),
                        },
                        cfg,
                    );
                    Outcome::Threw
                }
            };
            log.record_structure(outcome);
            self.core.record(now, self.bucket, outcome);
        }
        self.log_events(cfg);
    }

    fn log_events(&self, sched: &SchedulerConfig) {
        for event in self.core.events() {
            match *event {
                PixelEvent::Accepted { time, bucket } => log::info!(
                    "rustedscreep pixels: pixel accepted at tick {time} (bucket {bucket})"
                ),
                PixelEvent::Refused { time, outcome } => log::info!(
                    "rustedscreep pixels: refused at tick {time}: {}",
                    outcome_name(outcome)
                ),
                // A private server has no generatePixel (V36): debug, not info, once a global.
                PixelEvent::Unavailable { time } => log::debug!(
                    "rustedscreep pixels: Game.cpu.generatePixel is missing at tick {time}; no pixels in this global"
                ),
                PixelEvent::FullOnly { time, bucket } => log::info!(
                    "rustedscreep pixels: no pixel at bucket {bucket} at tick {time} (no Pixelization upgrade?); pixels wait for a full bucket in this global"
                ),
                PixelEvent::NoDrop { time, since } => log::info!(
                    "rustedscreep pixels: the bucket did not drop by tick {time} after the pixel at tick {since}"
                ),
                PixelEvent::WaiverStart { time, bucket } => log::info!(
                    "rustedscreep pixels: Standard runs below its bucket gate from tick {time} (bucket {bucket}, gate {})",
                    sched.standard_bucket_min
                ),
                PixelEvent::WaiverEnd {
                    time,
                    since,
                    bucket,
                    refilled,
                } => log::info!(
                    "rustedscreep pixels: the Standard waiver from tick {since} ends at tick {time}: bucket {bucket}, {}",
                    if refilled {
                        "refilled to the gate"
                    } else {
                        "below its floor"
                    }
                ),
            }
        }
    }

    /// One line for `rustedscreep.pixels()`: the settings, the bucket and the account's pixels
    /// (`Game.resources.pixel`, read here only), the counts since boot, and the waiver.
    pub fn summary(&self, snapshot: &Snapshot, cfg: &PixelsConfig) -> String {
        let st = self.core.stats();
        let mut text = format!(
            "rustedscreep pixels: {}, bucket at least {}, settle {} ticks | bucket {} at tick {}, account pixels {}",
            if cfg.enabled { "on" } else { "off" },
            cfg.bucket_min,
            cfg.settle_ticks,
            snapshot.tick.bucket,
            snapshot.tick.time,
            account_pixels().map_or_else(|| String::from("?"), |n| n.to_string()),
        );
        if self.core.unavailable() {
            text.push_str(" | generatePixel missing");
        }
        if self.core.full_only() {
            text.push_str(" | full bucket only (the upgraded cost was refused)");
        }
        let _ = write!(
            text,
            " | accepted {}, refused {}, no drop {} since boot",
            st.accepted, st.refused, st.no_drop
        );
        if let Some((time, bucket)) = st.last {
            let _ = write!(text, "; last at tick {time} (bucket {bucket})");
        }
        if let Some(since) = self.core.pending() {
            let _ = write!(text, "; waiting for the drop since tick {since}");
        }
        match self.core.waiver() {
            Some(w) => {
                let _ = write!(text, " | waiver since tick {}, floor {}", w.since, w.floor);
            }
            None => text.push_str(" | no waiver"),
        }
        let _ = write!(
            text,
            " ({} since boot, {} ticks waived, {} suspended for a threat) | held: threat {} ticks, naive span {} ticks, CPU {} ticks",
            st.waivers,
            st.waived_ticks,
            st.suspended_ticks,
            st.threat_holds,
            st.naive_holds,
            st.cpu_holds
        );
        text
    }
}

/// `Game.cpu` and its `generatePixel`: `Ok(None)` when it is missing or not a function, `Err` when
/// a read throws. The checks are `typeof` ones, not `instanceof`, which fails on an object from
/// another realm (the sandbox builds `Game` outside the bot's context).
fn generate_pixel() -> Result<Option<(Object, Function)>, ()> {
    let Some(global) = GLOBAL_THIS.with(Option::clone) else {
        return Ok(None);
    };
    let game = Reflect::get(&global, &JsValue::from_str("Game")).map_err(|_| ())?;
    let cpu = Reflect::get(&game, &JsValue::from_str("cpu")).map_err(|_| ())?;
    if !cpu.is_object() {
        return Ok(None);
    }
    let f = Reflect::get(&cpu, &JsValue::from_str("generatePixel")).map_err(|_| ())?;
    if !f.is_function() {
        return Ok(None);
    }
    Ok(Some((cpu.unchecked_into(), f.unchecked_into())))
}

/// `Game.resources.pixel`, for the console only; `None` when it is missing or not a number.
fn account_pixels() -> Option<u64> {
    let global = GLOBAL_THIS.with(Option::clone)?;
    let game = Reflect::get(&global, &JsValue::from_str("Game")).ok()?;
    let resources = Reflect::get(&game, &JsValue::from_str("resources")).ok()?;
    let n = Reflect::get(&resources, &JsValue::from_str("pixel"))
        .ok()?
        .as_f64()?;
    (n.is_finite() && n >= 0.0).then_some(n as u64)
}

fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Ok => "ok",
        Outcome::Failed(code) => error_name(code),
        Outcome::Unknown => "unknown return",
        Outcome::Threw => "threw",
    }
}
