//! Power creeps' glue (ROADMAP P9.7, ADR-050, over `rustedscreep_core::economy::Operators`): its
//! three jobs, the account calls, the reads the next snapshot makes, the log lines, and the
//! `rustedscreep.operators()` console summary.
//!
//! - `operators renew` (Critical, the user's choice): only on a tick a spawned operator's renew is
//!   due, its walk to the power spawn or its `renew`, so a critical bucket that stops the Standard
//!   tier does not let it die (a death waits 8 real hours to spawn again, V471).
//! - `operators` (Standard): one unit per operator of the account: an unspawned one's spawn order,
//!   a spawned one's step (renew unless the Critical job took it this tick, enable, a tower or
//!   extension cast, an ops trip, idle) and its PWR_GENERATE_OPS. Its intents go through the
//!   intent buffer with the creeps' (`act::issue`); the towers' plan this tick says which towers
//!   fire on a dangerous hostile they need more than a tick to kill, the only ones a tower cast
//!   goes to.
//! - `operators account` (Optional): on a tick the account was read, one `create` or `upgrade`
//!   while a level is free (`Operators::plan_account`).
//! - In the act step, before the creep intents, `PowerCreep.create`, `upgrade` and `spawn` for each
//!   order ([`OperatorsGlue::issue`]), each through `Reflect` with `catch`: the crate's methods
//!   panic on a code they do not list (V485), and a sandbox without `PowerCreep` reads as a fault.
//! - After the jobs, `Operators::reads` gives the next snapshot what to read
//!   (`JsWorld::set_operator_reads`).

use std::fmt::Write as _;

use js_sys::{Function, Reflect};
use rustedscreep_core::config::{MovementConfig, PowerCreepsConfig, SchedulerConfig};
use rustedscreep_core::defense::{Threats, TowerControl, TowerOrder};
use rustedscreep_core::economy::{AccountOrder, OperatorEvent, Operators};
use rustedscreep_core::intents::{ActLog, IntentBuffer, Outcome, error_name};
use rustedscreep_core::movement::Movement;
use rustedscreep_core::scheduler::{
    Clock, Fault, FaultRecord, Job, JobState, Scheduler, TickCpu, Tier,
};
use rustedscreep_core::snapshot::{OPERATOR_POWERS, Snapshot, StructureHandle};
use screeps::{PowerType, RoomName};
use wasm_bindgen::{JsCast, JsValue};

use crate::consts_check::GLOBAL_THIS;
use crate::snapshot::JsWorld;

/// The operators' renews: Critical (ADR-050).
const RENEW_JOB: Job = Job {
    name: "operators renew",
    tier: Tier::Critical,
};

/// The operators' steps: Standard (hauling's tier).
const OPERATORS_JOB: Job = Job {
    name: "operators",
    tier: Tier::Standard,
};

/// The account's levels: Optional (planning's tier).
const ACCOUNT_JOB: Job = Job {
    name: "operators account",
    tier: Tier::Optional,
};

/// The act step's account calls, for their faults.
const CALLS_JOB: &str = "operator calls";

/// The prefix of the names the bot gives its operators, then the tick in base 36 (at most 7
/// digits for any `u32`, so well under `POWER_CREEP_NAME_MAX_LENGTH`, V468).
const NAME_PREFIX: &str = "rso-";

/// The power creep glue's state for one global.
#[derive(Default)]
pub struct OperatorsGlue {
    core: Operators,
    renew_job: JobState,
    job: JobState,
    account_job: JobState,
    /// Scratch: the towers worth a cast this tick (see [`OperatorsGlue::work`]).
    firing: Vec<StructureHandle>,
    /// Scratch: the operators' rooms where they fire.
    rooms: Vec<RoomName>,
}

impl OperatorsGlue {
    /// Starts the tick: the operators from the snapshot, matched to last tick's.
    pub fn begin(&mut self, snapshot: &Snapshot) {
        self.core.begin(snapshot);
    }

    /// The Critical `operators renew` job, only on a tick a spawned operator's renew is due. Call
    /// with the other subsystems' Critical jobs, before any Standard one.
    pub fn renew<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        cfg: &PowerCreepsConfig,
        mcfg: &MovementConfig,
    ) {
        let units = self.core.renew_units(cfg);
        if units == 0 {
            return;
        }
        let Self {
            core, renew_job, ..
        } = self;
        tick.run_units(&RENEW_JOB, renew_job, units, |unit, commit| {
            core.renew_operator(unit, snapshot, movement, buffer, cfg, mcfg, commit)
        });
    }

    /// The Standard `operators` job (not run with no operator). Call after the towers' plan: a
    /// tower cast goes only to a tower ordered to attack this tick, in an operator's room where a
    /// dangerous hostile stands and the towers' focus takes more than a tick to kill (one dead this
    /// tick gains nothing from it; the combat review, 2026-11-29).
    #[allow(clippy::too_many_arguments)]
    pub fn work<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        towers: &TowerControl,
        threats: &Threats,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        cfg: &PowerCreepsConfig,
        mcfg: &MovementConfig,
    ) {
        let units = self.core.units();
        if units == 0 {
            return;
        }
        let now = snapshot.tick.time;
        self.rooms.clear();
        for op in self.core.operators() {
            if let Some(w) = op.world {
                let room = w.pos.room_name();
                let worth = towers.focus_kill(room, now).is_some_and(|(_, t)| t > 1)
                    && threats.room(room).is_some_and(|t| t.dangerous > 0);
                if worth && !self.rooms.contains(&room) {
                    self.rooms.push(room);
                }
            }
        }
        self.firing.clear();
        if !self.rooms.is_empty() {
            let st = &snapshot.structures;
            for order in towers.orders() {
                let TowerOrder::Attack { tower, .. } = *order else {
                    continue;
                };
                let row = tower as usize;
                if let (Some(&h), Some(at)) = (st.handles().get(row), st.positions().get(row))
                    && self.rooms.contains(&at.room_name())
                {
                    self.firing.push(h);
                }
            }
        }
        let Self {
            core, job, firing, ..
        } = self;
        tick.run_units(&OPERATORS_JOB, job, units, |unit, commit| {
            core.work_operator(unit, snapshot, firing, movement, buffer, cfg, mcfg, commit)
        });
    }

    /// The Optional `operators account` job: only on a tick the account was read with a level free.
    pub fn plan_account<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        cfg: &PowerCreepsConfig,
    ) {
        // Only with a level to spend: a job with nothing to do would still count against the tier.
        if !snapshot.operators.account_read()
            || !cfg.enabled
            || !cfg.upgrade
            || self.core.free_levels().unwrap_or(0) == 0
        {
            return;
        }
        let Self {
            core, account_job, ..
        } = self;
        tick.run_units(&ACCOUNT_JOB, account_job, 1, |_, commit| {
            core.plan_account(snapshot, cfg, commit);
            Ok(())
        });
    }

    /// Gives the next snapshot what to read for the operators.
    pub fn set_reads(&mut self, js: &mut JsWorld, cfg: &PowerCreepsConfig) {
        js.set_operator_reads(self.core.reads(cfg));
    }

    /// Makes this tick's account calls and records each outcome. Call in the act step, before the
    /// creep intents. A call that throws, or an order with no JS object, is a fault under
    /// `operator calls`; every call is logged at info with its outcome.
    pub fn issue(
        &mut self,
        snapshot: &Snapshot,
        js: &JsWorld,
        log: &mut ActLog,
        sched: &mut Scheduler,
        cfg: &SchedulerConfig,
        op_cfg: &PowerCreepsConfig,
    ) {
        let now = snapshot.tick.time;
        for index in 0..self.core.orders().len() {
            let Some(&order) = self.core.orders().get(index) else {
                break;
            };
            let (result, what) = match order {
                AccountOrder::Create { serial } => {
                    let name = format!("{NAME_PREFIX}{}", base36(serial));
                    let r = create(&name);
                    (r, format!("creates the operator {name}"))
                }
                AccountOrder::Upgrade { operator, power } => {
                    let Some(pc) = js.operators.get(operator) else {
                        fault(sched, cfg, snapshot, "no JS object for an operator", index);
                        log.missing();
                        continue;
                    };
                    let r = call1(pc, "upgrade", &JsValue::from(power as u32));
                    (
                        r,
                        format!("{} learns {}", name_of(js, operator), power_name(power)),
                    )
                }
                AccountOrder::Spawn {
                    operator,
                    spawn,
                    room,
                } => {
                    let target = snapshot
                        .structures
                        .row_of(spawn)
                        .and_then(|row| js.structures.get(row));
                    let (Some(pc), Some(target)) = (js.operators.get(operator), target) else {
                        fault(
                            sched,
                            cfg,
                            snapshot,
                            "no JS object for a spawn order",
                            index,
                        );
                        log.missing();
                        continue;
                    };
                    let r = call1(pc, "spawn", target.as_ref());
                    (r, format!("{} spawns in {room}", name_of(js, operator)))
                }
            };
            let outcome = match result {
                Some(value) => Outcome::from_return(value),
                None => {
                    fault(sched, cfg, snapshot, "an account call threw", index);
                    Outcome::Threw
                }
            };
            log.record_structure(outcome);
            self.core.record_order(index, outcome, op_cfg);
            match outcome {
                Outcome::Ok => log::info!("rustedscreep operators: {what} at tick {now}"),
                other => log::info!(
                    "rustedscreep operators: refused at tick {now}: {what}: {}",
                    outcome_name(other)
                ),
            }
        }
    }

    /// This tick's renews and room enables, at info.
    pub fn log_events(&self, js: &JsWorld) {
        for &e in self.core.events() {
            match e {
                OperatorEvent::Renew {
                    operator,
                    ticks_left,
                } => log::info!(
                    "rustedscreep operators: {} renews ({ticks_left} ticks left)",
                    name_of(js, operator)
                ),
                OperatorEvent::Enable { operator, room } => log::info!(
                    "rustedscreep operators: {} enables power in {room}",
                    name_of(js, operator)
                ),
            }
        }
    }

    /// The `rustedscreep.operators()` summary: the settings, the GPL and the free levels, then per
    /// operator (by this tick's name) its level, powers, task, place, life, ops and counters.
    pub fn summary(&self, snapshot: &Snapshot, js: &JsWorld, cfg: &PowerCreepsConfig) -> String {
        let mut text = format!(
            "rustedscreep operators at tick {}: {}, levels {} (renew at {}, ops keep {}, tower reserve {}, extensions at {}%)",
            snapshot.tick.time,
            if cfg.enabled { "on" } else { "off" },
            if cfg.upgrade { "spent" } else { "kept" },
            cfg.renew_ticks,
            cfg.ops_keep,
            cfg.tower_reserve,
            cfg.extension_pct
        );
        match (self.core.gpl(), self.core.free_levels()) {
            (Some(gpl), Some(free)) => {
                let _ = write!(text, " | GPL {gpl}, {free} level(s) free");
            }
            _ => text.push_str(" | GPL not read"),
        }
        let rooms: Vec<String> = self.core.spawn_rooms().map(|r| r.to_string()).collect();
        let _ = write!(
            text,
            " | power spawn rooms: {}",
            if rooms.is_empty() {
                "none".to_owned()
            } else {
                rooms.join(", ")
            }
        );
        let ops = self.core.operators();
        if ops.is_empty() {
            text.push_str(if snapshot.operators.was_read() {
                " | no operator"
            } else {
                " | not read (no power spawn)"
            });
        }
        for op in ops {
            let name = js.operator_names.get(op.row).map_or("?", String::as_str);
            let _ = write!(text, " | {name}: {}", op.task.as_str());
            if let Some(acc) = op.account {
                let _ = write!(text, ", level {}", acc.level);
                for (p, power) in acc.powers.iter().zip(OPERATOR_POWERS) {
                    if p.level > 0 {
                        let _ = write!(text, ", {} {}", power_name(power), p.level);
                    }
                }
            }
            if let Some(w) = op.world {
                let _ = write!(
                    text,
                    "; at {} {},{}; ops {} of {}",
                    w.pos.room_name(),
                    w.pos.x().u8(),
                    w.pos.y().u8(),
                    w.ops,
                    w.capacity
                );
                if let Some(death) = op.death {
                    let _ = write!(
                        text,
                        "; {} ticks left",
                        death.saturating_sub(snapshot.tick.time)
                    );
                }
            } else if let Some(home) = op.home {
                let _ = write!(text, "; spawns in {home}");
            }
            let st = op.stats;
            let _ = write!(
                text,
                "; since boot: ops casts {}, extension casts {}, tower casts {}, renews {}, deposits {}, withdraws {}",
                st.casts[0], st.casts[1], st.casts[2], st.renews, st.deposits, st.withdraws
            );
        }
        text
    }
}

/// `PowerCreep.create(name, "operator")` through `Reflect`, as a number; `None` when it throws or
/// `PowerCreep.create` is missing.
fn create(name: &str) -> Option<f64> {
    let global = GLOBAL_THIS.with(Option::clone)?;
    let class = Reflect::get(&global, &JsValue::from_str("PowerCreep")).ok()?;
    let f: Function = Reflect::get(&class, &JsValue::from_str("create"))
        .ok()?
        .dyn_into()
        .ok()?;
    f.call2(
        &class,
        &JsValue::from_str(name),
        &JsValue::from_str("operator"),
    )
    .ok()?
    .as_f64()
    .or(Some(f64::NAN))
}

/// `object[method](arg)` through `Reflect`, as a number (NaN for a value that is not one, which
/// [`Outcome::from_return`] reads as unknown); `None` when it throws or the method is missing.
fn call1(object: &JsValue, method: &str, arg: &JsValue) -> Option<f64> {
    let f: Function = Reflect::get(object, &JsValue::from_str(method))
        .ok()?
        .dyn_into()
        .ok()?;
    Some(f.call1(object, arg).ok()?.as_f64().unwrap_or(f64::NAN))
}

fn name_of(js: &JsWorld, operator: usize) -> &str {
    js.operator_names.get(operator).map_or("?", String::as_str)
}

/// The engine's name of a power the bot uses.
const fn power_name(power: PowerType) -> &'static str {
    match power {
        PowerType::GenerateOps => "PWR_GENERATE_OPS",
        PowerType::OperateExtension => "PWR_OPERATE_EXTENSION",
        PowerType::OperateTower => "PWR_OPERATE_TOWER",
        _ => "another power",
    }
}

fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Failed(code) => error_name(code),
        Outcome::Unknown => "unknown return",
        Outcome::Threw => "threw",
        Outcome::Ok => "ok",
    }
}

/// `n` in lowercase base 36.
fn base36(mut n: u32) -> String {
    let mut digits = Vec::new();
    loop {
        let d = n % 36;
        digits.push(char::from_digit(d, 36).unwrap_or('0'));
        n /= 36;
        if n == 0 {
            break;
        }
    }
    digits.iter().rev().collect()
}

/// A fault of the act step's account calls (`CALLS_JOB`), rate-limited like a job's.
fn fault(
    sched: &mut Scheduler,
    cfg: &SchedulerConfig,
    snapshot: &Snapshot,
    what: &'static str,
    index: usize,
) {
    let record = FaultRecord {
        time: snapshot.tick.time,
        job: CALLS_JOB,
        fault: Fault::new(what, u32::try_from(index).unwrap_or(u32::MAX)),
    };
    sched.faults_mut().record(record, cfg);
}
