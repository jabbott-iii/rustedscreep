//! Power processing's glue (ROADMAP P9.6, ADR-049, over `rustedscreep_core::economy::Powers`): its
//! two jobs, the `processPower` calls, the power spawns the haulers fill with spare energy, the
//! rooms the next snapshot reads, the rooms that want a power spawn built, its log lines, and the
//! `rustedscreep.power()` console summary.
//!
//! - `power` (Critical, before the hauling job and the spawn plan): one unit a room with an own
//!   power spawn, an own terminal at RCL8, or a power hauler: on a read tick whether power is on
//!   hand and whether the room wants a power spawn, the overflow and the hauler's request on
//!   ticks the Standard tier runs. Then each room's upkeep goes to the upgraders' budget
//!   (`Upgrading::set_power`) and the overflows to the haulers (`Hauling::set_overflows`). No JS
//!   call.
//! - `power work` (Standard): one unit a room: the call (an order for the act step) while the
//!   power spawn holds a call's power and energy, and in a room read this tick the hauler's move,
//!   `withdraw` and `transfer` (the act step issues them with the other creep intents).
//! - In the act step, `processPower()` for each order ([`PowerGlue::issue`]).
//! - After the jobs: the rooms where a source hauler's transfer into the power spawn went out this
//!   tick (`HaulView::filled`), then `Powers::reads` gives the next snapshot its rooms
//!   (`JsWorld::set_power_reads`); `Powers::wants_power` gives the placement the rooms whose power
//!   spawn it places (`Placement::set_power_rooms`).

use std::fmt::Write as _;

use js_sys::Reflect;
use rustedscreep_core::config::{MovementConfig, PowerConfig, SchedulerConfig};
use rustedscreep_core::economy::{Hauling, PowerEvent, Powers, Upgrading};
use rustedscreep_core::intents::{ActLog, IntentBuffer, Outcome, error_name};
use rustedscreep_core::movement::Movement;
use rustedscreep_core::scheduler::{
    Clock, Fault, FaultRecord, Job, JobState, Scheduler, TickCpu, Tier,
};
use rustedscreep_core::snapshot::{Snapshot, StructureHandle};
use rustedscreep_core::spawning::Spawner;
use screeps::{Position, RoomName};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

use crate::consts_check::GLOBAL_THIS;
use crate::snapshot::JsWorld;

#[wasm_bindgen]
extern "C" {
    /// A power spawn, for `processPower` (engine game/structures.js L613-631 at a90d26f, V456).
    /// Bound here with `catch`, not through screeps-game-api's `process_power`, which converts
    /// the return with no `catch` and panics on a code it does not know (V463).
    type ProcessActor;

    /// `processPower()`: OK, or one of V456's error codes; an OK call is billed.
    #[wasm_bindgen(method, catch, js_name = processPower)]
    fn process_power(this: &ProcessActor) -> Result<f64, JsValue>;
}

/// The rooms' jobs, overflows and requests: Critical, with the other spawn requests.
const POWER_JOB: Job = Job {
    name: "power",
    tier: Tier::Critical,
};

/// The calls and the hauler's work: Standard (hauling's tier).
const POWER_WORK_JOB: Job = Job {
    name: "power work",
    tier: Tier::Standard,
};

/// The act step's calls, for its faults.
const PROCESS_JOB: &str = "power calls";

/// The power glue's state for one global.
#[derive(Default)]
pub struct PowerGlue {
    core: Powers,
    job: JobState,
    work_job: JobState,
    /// Whether this tick runs the Standard tier: the hauler acts only then, so only then is its
    /// room read every tick.
    standard: bool,
    /// The rooms whose power spawn a source hauler's transfer went out to this tick, scratch.
    delivered: Vec<RoomName>,
}

impl PowerGlue {
    /// Starts the tick: the rooms, their reads and their haulers from the snapshot.
    pub fn begin(&mut self, snapshot: &Snapshot) {
        self.core.begin(snapshot);
    }

    /// The Critical `power` job (not run with no room), then the upgraders' upkeep.
    pub fn plan<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        spawner: &mut Spawner,
        upgrading: &mut Upgrading,
        cfg: &PowerConfig,
    ) {
        let standard = tick.allows(Tier::Standard);
        self.standard = standard;
        let units = self.core.units();
        if units > 0 {
            let Self { core, job, .. } = self;
            tick.run_units(&POWER_JOB, job, units, |unit, _commit| {
                core.plan_room(unit, snapshot, spawner, cfg, standard)
            });
        }
        for &(room, energy) in self.core.upkeeps() {
            upgrading.set_power(room, energy);
        }
    }

    /// The power spawns the haulers deliver spare energy to this tick, for
    /// `Hauling::set_overflows`.
    pub fn overflows(&self) -> &[(RoomName, StructureHandle, Position, u32)] {
        self.core.overflows()
    }

    /// The Standard `power work` job (not run with nothing to do).
    pub fn work<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        cfg: &PowerConfig,
        mcfg: &MovementConfig,
    ) {
        if !self.core.has_work(snapshot, cfg) {
            return;
        }
        let units = self.core.units();
        let Self { core, work_job, .. } = self;
        tick.run_units(&POWER_WORK_JOB, work_job, units, |unit, commit| {
            core.work_room(unit, snapshot, movement, buffer, cfg, mcfg, commit)
        });
    }

    /// The rooms that want a power spawn built, for the placement.
    pub fn wants_power(&mut self) -> &[RoomName] {
        self.core.wants_power()
    }

    /// Gives the next snapshot the rooms it reads for their power: with this tick's hauling, the
    /// rooms whose power spawn a source hauler's transfer went out to.
    pub fn set_reads(&mut self, js: &mut JsWorld, hauling: &Hauling, cfg: &PowerConfig) {
        self.delivered.clear();
        for r in self.core.rooms() {
            let Some(sp) = r.seen.and_then(|s| s.spawn) else {
                continue;
            };
            if hauling
                .view(r.name)
                .filled
                .iter()
                .any(|f| f.0 == sp.handle && f.2)
            {
                self.delivered.push(r.name);
            }
        }
        let reads = self.core.reads(cfg, self.standard, &self.delivered);
        js.set_power_reads(reads);
    }

    /// Calls `processPower` for this tick's orders and records each outcome. Call in the act
    /// step, after the terminals' sends and before the creep intents. A call that throws, or an
    /// order with no JS object for its power spawn, is a fault under `power calls`; a refusal
    /// holds the room's calls for `power.read_ticks` and is logged at info when it starts the
    /// hold.
    pub fn issue(
        &mut self,
        snapshot: &Snapshot,
        js: &JsWorld,
        log: &mut ActLog,
        sched: &mut Scheduler,
        cfg: &SchedulerConfig,
        power_cfg: &PowerConfig,
    ) {
        for index in 0..self.core.orders().len() {
            let Some(&order) = self.core.orders().get(index) else {
                break;
            };
            let Some(spawn) = js.structures.get(order.row as usize) else {
                fault(
                    sched,
                    cfg,
                    snapshot,
                    "no JS object for a power spawn row",
                    index,
                );
                log.missing();
                continue;
            };
            let outcome = match spawn.unchecked_ref::<ProcessActor>().process_power() {
                Ok(value) => Outcome::from_return(value),
                Err(_) => {
                    fault(sched, cfg, snapshot, "processPower threw", index);
                    Outcome::Threw
                }
            };
            log.record_structure(outcome);
            if self.core.record_process(index, outcome, power_cfg) {
                let what = match outcome {
                    Outcome::Failed(code) => error_name(code),
                    Outcome::Unknown => "unknown return",
                    Outcome::Threw => "threw",
                    Outcome::Ok => "ok",
                };
                log::info!(
                    "rustedscreep power: {}'s processPower was refused at tick {}: {what}; the \
                     power spawn waits {} ticks",
                    order.room,
                    snapshot.tick.time,
                    power_cfg.read_ticks
                );
            }
        }
    }

    /// This tick's starts and stops, at info.
    pub fn log_events(&self) {
        for &e in self.core.events() {
            match e {
                PowerEvent::Started { room, held } => {
                    log::info!("rustedscreep power: {room} processes its power ({held} held)");
                }
                PowerEvent::Stopped {
                    room,
                    processed,
                    stop,
                } => log::info!(
                    "rustedscreep power: {room} stopped processing power ({processed} processed): {}",
                    stop.as_str()
                ),
            }
        }
    }

    /// The `rustedscreep.power()` summary: the settings and the account's power level, then per
    /// room what its power spawn does, what its last read saw (counted down since by the calls),
    /// its hauler and its counters since the global started.
    pub fn summary(&self, snapshot: &Snapshot, cfg: &PowerConfig) -> String {
        let rooms = self.core.rooms();
        let mut text = format!(
            "rustedscreep power at tick {}: {} (build at {}, hauler carry {})",
            snapshot.tick.time,
            if cfg.enabled { "on" } else { "off" },
            cfg.build_min,
            cfg.hauler_carry
        );
        match read_gpl() {
            Some((level, progress, total)) => {
                let _ = write!(text, " | GPL {level} ({progress} of {total})");
            }
            None => text.push_str(" | GPL not read"),
        }
        let _ = write!(text, " | rooms {}", rooms.len());
        for r in rooms {
            let _ = write!(
                text,
                " | {}: {}{}",
                r.name,
                r.why.as_str(),
                if r.wants { ", wants a power spawn" } else { "" }
            );
            if let Some(s) = r.seen {
                let _ = write!(text, "; read at {}", r.seen_time);
                if let Some(t) = s.terminal {
                    let _ = write!(text, ", terminal power {}, free {}", t.power, t.free);
                }
                if let Some(sp) = s.spawn {
                    let _ = write!(
                        text,
                        ", power spawn power {}, energy {}",
                        sp.power, sp.energy
                    );
                }
            }
            if r.active {
                let _ = write!(text, "; {} processed", r.processed);
            }
            if r.overflow {
                text.push_str("; power spawn takes spare energy");
            }
            let st = r.stats;
            let _ = write!(
                text,
                "; haulers {}; since boot: reads {}, deliveries {}, requests {}, processed {}, refused {}, withdraws {}, transfers {}",
                r.haulers.len(),
                st.reads,
                st.deliveries,
                st.requests,
                st.processed,
                st.refused,
                st.withdraws,
                st.transfers
            );
        }
        text
    }
}

/// `Game.gpl`'s level, progress and span to the next level (V458), read through `Reflect`, so a
/// world without `Game.gpl` (a sandbox) reads `None` instead of throwing (the crate's getters
/// have no `catch`, V464): 4 JS reads, on the console's call only.
fn read_gpl() -> Option<(u32, u64, u64)> {
    let global = GLOBAL_THIS.with(Option::clone)?;
    let game = Reflect::get(&global, &JsValue::from_str("Game")).ok()?;
    let gpl = Reflect::get(&game, &JsValue::from_str("gpl")).ok()?;
    let number = |key: &str| {
        Reflect::get(&gpl, &JsValue::from_str(key))
            .ok()
            .and_then(|v| v.as_f64())
    };
    let level = number("level")?;
    let progress = number("progress")?;
    let total = number("progressTotal")?;
    // Whole numbers of at least 0; `as` saturates and maps NaN to 0.
    (level >= 0.0).then_some((level as u32, progress as u64, total as u64))
}

/// A fault of the act step's calls (`PROCESS_JOB`), rate-limited like a job's.
fn fault(
    sched: &mut Scheduler,
    cfg: &SchedulerConfig,
    snapshot: &Snapshot,
    what: &'static str,
    index: usize,
) {
    let record = FaultRecord {
        time: snapshot.tick.time,
        job: PROCESS_JOB,
        fault: Fault::new(what, u32::try_from(index).unwrap_or(u32::MAX)),
    };
    sched.faults_mut().record(record, cfg);
}
