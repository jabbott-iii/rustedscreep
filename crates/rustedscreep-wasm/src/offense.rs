//! Offense's glue (ROADMAP P10, over `rustedscreep_core::offense`): the budgets' tick (P10.1,
//! ADR-053), the ally list's record and console command, the target ranking's Optional job (P10.2,
//! ADR-054), and the `rustedscreep.offense()`, `rustedscreep.targets()` and `rustedscreep.boosts()`
//! console summaries.
//!
//! - After the threat assessment and before the scheduler's tick, [`OffenseGlue::begin`]: the
//!   owned rooms and their levels, the bucket, the CPU limit and this tick's CPU share, the last
//!   tick folded into the base load's mean, and the homes with an open threat. No JS call.
//! - Before the upgrading job, [`OffenseGlue::plan`]: each home's yield per creep life from its
//!   upgraders' last plan (`UpgradePlan::delivered`), and the upgraders' upkeep from the budget,
//!   which is 0 until a sortie launches (P10.6). No JS call.
//! - The ally list (segment `persist.allies_segment`) is requested once the config overrides have
//!   loaded and a home reaches `offense.min_level` ([`OffenseGlue::wants_allies`]); no target is
//!   ranked before it loads.
//! - In the Optional tier, the `targets` job ([`OffenseGlue::work`]): one step, marked heavy, and
//!   only when a ranking is due (`offense::Targets::due`), spending from the offense CPU share
//!   (`TickCpu::run_steps_in`, ADR-053). It reads each home's status (`Game.map.getRoomStatus`,
//!   V168, one call a home) when the homes change or `offense.score_ticks` passed since the last
//!   read, then ranks the atlas (pure Rust).
//!
//! - `rustedscreep.boosts()` ([`OffenseGlue::boosts_summary`], P10.4, ADR-056): the boost plan
//!   for the best target, made on the call from the ranking, the labs' last reads of every
//!   terminal's stock and the home's labs, and the home's energy capacity; then the combat
//!   simulation's verdict on it from the atlas's counts (P10.5, ADR-057). No JS call.
//!
//! - The sorties (P10.6, ADR-058, `offense::sorties::Sorties`): their tick starts with the
//!   budgets'; the Critical `sorties` job (one step, only with a sortie out) decides each
//!   sortie's phase and its members' spawn requests before the labs' and the spawn plans, and
//!   gives the labs their boost loads and the haulers their bank; the Critical `sortie work` job
//!   (one unit a sortie, inside the offense CPU share) orders the moves, heals and strikes; the
//!   Optional `launch` and `judge` jobs (inside the share) launch a sortie every
//!   `offense.launch_ticks` and play the verdicts. In the act step, each lab's `boostCreep`, each
//!   spawn's `recycleCreep` and each fetch's terminal `send` ([`OffenseGlue::issue_sorties`]).
//!   `rustedscreep.sorties()` shows them.

use std::fmt::Write as _;

use rustedscreep_consts::{Part, RoomName};
use rustedscreep_core::config::{MovementConfig, OffenseConfig, SchedulerConfig, ScoutConfig};
use rustedscreep_core::economy::{BoostLoad, Labs, Upgrading};
use rustedscreep_core::expansion::{RoomIntel, Scouting};
use rustedscreep_core::intents::{ActLog, IntentBuffer, Outcome, error_name};
use rustedscreep_core::movement::Movement;
use rustedscreep_core::offense::boosts::{
    Stock, breach_for, check_stock, home_stock, plan, pooled,
};
use rustedscreep_core::offense::sim::MAX_TOWERS;
use rustedscreep_core::offense::sorties::{NoLaunch, SortieEvent, Sorties};
use rustedscreep_core::offense::targets::SHOWN;
use rustedscreep_core::offense::{
    AT_HAND, Allies, AllyState, Battle, OffenseBudget, PlanInput, PlanSquad, StockCheck,
    TargetEvent, TargetHome, TargetKind, Targets, allies, intel_objectives, intel_ticks, judge,
};
use rustedscreep_core::persist::frame::{DecodeError, Frame};
use rustedscreep_core::persist::{LoadError, kind};
use rustedscreep_core::scheduler::{Clock, Job, JobState, Step, TickCpu, TickRecord, Tier};
use rustedscreep_core::scheduler::{Fault, FaultRecord, Scheduler};
use rustedscreep_core::signing::RecordLoad;
use rustedscreep_core::snapshot::{ObjectKey, StructureHandle};
use rustedscreep_core::snapshot::{RoomStatus, Snapshot};
use rustedscreep_core::spawning::Spawner;
use screeps::{Position, ResourceType};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

use crate::route::{Status, read_status};
use crate::snapshot::JsWorld;

/// The target ranking: Optional (SPEC §3, "offense planning").
const TARGETS_JOB: Job = Job {
    name: "targets",
    tier: Tier::Optional,
};

/// The sorties' phases and spawn requests: Critical, with the other spawn requests (ADR-058).
const SORTIES_JOB: Job = Job {
    name: "sorties",
    tier: Tier::Critical,
};

/// The squads' moves, heals and strikes: Critical (the user's "Critical in the fight"); a sortie
/// that does not fight acts only while the Standard tier runs.
const SORTIE_WORK_JOB: Job = Job {
    name: "sortie work",
    tier: Tier::Critical,
};

/// A launch attempt: Optional (offense planning).
const LAUNCH_JOB: Job = Job {
    name: "launch",
    tier: Tier::Optional,
};

/// The verdicts: Optional (offense planning), time-sliced.
const JUDGE_JOB: Job = Job {
    name: "judge",
    tier: Tier::Optional,
};

/// The act step's sortie calls, for their faults.
const SORTIE_CALLS: &str = "sortie calls";

#[wasm_bindgen]
extern "C" {
    /// A lab, for `boostCreep(creep)` with no count (V290, V530, V532): bound with `catch`.
    type BoostActor;

    #[wasm_bindgen(method, catch, js_name = boostCreep)]
    fn boost_creep(this: &BoostActor, creep: &JsValue) -> Result<f64, JsValue>;

    /// A spawn, for `recycleCreep(creep)` (V538, V539): bound with `catch`.
    type RecycleActor;

    #[wasm_bindgen(method, catch, js_name = recycleCreep)]
    fn recycle_creep(this: &RecycleActor, creep: &JsValue) -> Result<f64, JsValue>;

    /// A terminal, for a fetch's `send(resourceType, amount, destination)` (V435).
    type FetchActor;

    #[wasm_bindgen(method, catch, js_name = send)]
    fn send(
        this: &FetchActor,
        resource: ResourceType,
        amount: u32,
        destination: &js_sys::JsString,
    ) -> Result<f64, JsValue>;
}

/// The offense state of this global.
#[derive(Default)]
pub struct OffenseGlue {
    core: OffenseBudget,
    allies: Allies,
    targets: Targets,
    job: JobState,
    /// The homes at `offense.min_level` with their statuses, and the tick the statuses were read.
    homes: Vec<TargetHome>,
    statuses_at: Option<u32>,
    /// `Game.map.getRoomStatus` calls for the homes since the global started.
    status_reads: u32,
    /// The sorties (P10.6, ADR-058) and their jobs' states.
    sorties: Sorties,
    sorties_job: JobState,
    work_job: JobState,
    launch_job: JobState,
    judge_job: JobState,
}

/// A room's status for the checks; one that could not be read, or is unknown, counts as closed.
const fn status_of(s: Option<Status>) -> RoomStatus {
    match s {
        Some(Status::Normal) => RoomStatus::Normal,
        Some(Status::Novice) => RoomStatus::Novice,
        Some(Status::Respawn) => RoomStatus::Respawn,
        Some(Status::Closed | Status::Other) | None => RoomStatus::Closed,
    }
}

const fn status_name(s: RoomStatus) -> &'static str {
    match s {
        RoomStatus::Normal => "normal",
        RoomStatus::Novice => "novice",
        RoomStatus::Respawn => "respawn",
        RoomStatus::Closed => "closed",
    }
}

impl OffenseGlue {
    /// Starts the tick (module docs). `last` is the scheduler's record of the tick before, and
    /// `threats` the owned rooms with an open threat this tick. Clears the last tick's ranking
    /// events.
    pub fn begin(
        &mut self,
        snapshot: &Snapshot,
        last: Option<&TickRecord>,
        threats: impl IntoIterator<Item = RoomName>,
        cfg: &OffenseConfig,
    ) {
        self.core.begin(snapshot, last, cfg);
        self.core.set_threats(threats);
        self.targets.begin();
        self.sorties.begin(snapshot, cfg);
    }

    /// The Critical `sorties` job (module docs; only with a sortie out): each sortie's phase, its
    /// members' spawn requests while the Standard tier runs, the labs' boost loads and the
    /// haulers' bank. `overrides_in_force`: the config record has loaded, so `offense.enabled`
    /// is the user's (before, a reset's default would send every sortie out home). Call after
    /// the threat assessment and before the labs' and spawn plans.
    #[allow(clippy::too_many_arguments)]
    pub fn plan_sorties<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        scout: &Scouting,
        labs: &Labs,
        spawner: &mut Spawner,
        overrides_in_force: bool,
        cfg: &OffenseConfig,
    ) {
        if !self.sorties.any() {
            return;
        }
        let standard = tick.allows(Tier::Standard);
        let Self {
            core,
            allies,
            sorties,
            sorties_job,
            ..
        } = self;
        tick.run_steps(&SORTIES_JOB, sorties_job, |_, _commit| {
            sorties.plan(
                snapshot,
                core,
                scout.atlas(),
                allies,
                labs,
                spawner,
                standard,
                overrides_in_force,
                cfg,
            );
            Ok(Step::Done)
        });
    }

    /// This tick's boost loads for the labs (`Labs::set_boosts`).
    pub fn sortie_boosts(&self) -> &[(RoomName, BoostLoad)] {
        self.sorties.boosts()
    }

    /// This tick's banks for the haulers: the boosts' energy (`Hauling::set_banks`).
    pub fn sortie_banks(&self) -> &[(RoomName, StructureHandle, Position, u32)] {
        self.sorties.banks()
    }

    /// The Critical `sortie work` job (module docs): one unit a sortie, inside the offense CPU
    /// share (ADR-053: a squad is one unit, so it moves whole).
    #[allow(clippy::too_many_arguments)]
    pub fn work_sorties<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        labs: &Labs,
        cfg: &OffenseConfig,
        mcfg: &MovementConfig,
    ) {
        let units = self.sorties.units();
        if units == 0 {
            return;
        }
        let standard = tick.allows(Tier::Standard);
        let trusted = self.allies.trusted();
        let Self {
            core,
            sorties,
            work_job,
            ..
        } = self;
        tick.run_units_in(
            &SORTIE_WORK_JOB,
            work_job,
            units,
            core.share_mut(),
            |unit, commit| {
                sorties.work(
                    unit, snapshot, movement, buffer, labs, standard, trusted, cfg, mcfg, commit,
                )
            },
        );
    }

    /// The Optional `launch` and `judge` jobs (module docs), inside the offense CPU share. The
    /// share is taken out of the budget for the jobs, since a launch charges the budget.
    #[allow(clippy::too_many_arguments)]
    pub fn sortie_optional<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        scout: &Scouting,
        labs: &Labs,
        movement: &mut Movement,
        cfg: &OffenseConfig,
        scfg: &ScoutConfig,
        mcfg: &MovementConfig,
    ) {
        if !tick.allows(Tier::Optional) || !scout.is_loaded() {
            return;
        }
        let mut share = std::mem::take(self.core.share_mut());
        let Self {
            core,
            targets,
            sorties,
            launch_job,
            judge_job,
            ..
        } = self;
        if cfg.enabled {
            tick.run_steps_in(&LAUNCH_JOB, launch_job, &mut share, |_, commit| {
                sorties.launch(
                    snapshot,
                    core,
                    targets,
                    scout.atlas(),
                    labs,
                    movement,
                    cfg,
                    scfg,
                    mcfg,
                    commit,
                );
                Ok(Step::Done)
            });
        }
        let units = sorties.units();
        if units > 0 {
            tick.run_units_in(&JUDGE_JOB, judge_job, units, &mut share, |unit, commit| {
                sorties.judge(
                    unit,
                    snapshot,
                    scout.atlas(),
                    targets,
                    movement,
                    cfg,
                    scfg,
                    mcfg,
                    commit,
                )
            });
        }
        *self.core.share_mut() = share;
    }

    /// The target rooms the next snapshot reads (`Sorties::reads`), with the struck structure's id
    /// for a read that is not whole.
    pub fn set_sortie_reads(&mut self, js: &mut JsWorld, snapshot: &Snapshot, cfg: &OffenseConfig) {
        let reads: Vec<(RoomName, bool)> = self.sorties.reads(cfg).to_vec();
        let list = self.sorties.list();
        js.set_sortie_reads(reads.into_iter().map(|(room, whole)| {
            let struck: Option<ObjectKey> = list
                .iter()
                .find(|s| s.target == room)
                .and_then(|s| s.strike)
                .and_then(|(h, _)| snapshot.objects.key_of(h));
            (room, whole, struck)
        }));
    }

    /// The act step's sortie calls (module docs): each lab's `boostCreep`, each spawn's
    /// `recycleCreep`, and each fetch's terminal `send`, with their outcomes recorded. A member
    /// boosted is read again next tick (its body changed). Returns the creep rows whose bodies to
    /// forget.
    pub fn issue_sorties(
        &mut self,
        snapshot: &Snapshot,
        js: &JsWorld,
        log: &mut ActLog,
        sched: &mut Scheduler,
        cfg: &SchedulerConfig,
    ) -> Vec<usize> {
        let mut forget = Vec::new();
        let boosts = self.sorties.boost_orders().to_vec();
        for (index, o) in boosts.iter().enumerate() {
            let (Some(lab), Some(creep)) = (
                js.structures.get(o.lab_row as usize),
                js.creeps.get(o.creep_row as usize),
            ) else {
                sortie_fault(sched, cfg, snapshot, "no JS object for a boost", index);
                log.missing();
                continue;
            };
            let outcome = match lab
                .unchecked_ref::<BoostActor>()
                .boost_creep(creep.as_ref())
            {
                Ok(v) => Outcome::from_return(v),
                Err(_) => {
                    sortie_fault(sched, cfg, snapshot, "boostCreep threw", index);
                    Outcome::Threw
                }
            };
            log.record_structure(outcome);
            if let Some(row) = self.sorties.boost_done(index, outcome == Outcome::Ok) {
                forget.push(row);
            } else if let Outcome::Failed(code) = outcome {
                log::info!(
                    "rustedscreep offense: a boostCreep was refused at tick {}: {}",
                    snapshot.tick.time,
                    error_name(code)
                );
            }
        }
        let recycles = self.sorties.recycle_orders().to_vec();
        for (index, o) in recycles.iter().enumerate() {
            let (Some(spawn), Some(creep)) = (
                js.structures.get(o.spawn_row as usize),
                js.creeps.get(o.creep_row as usize),
            ) else {
                sortie_fault(sched, cfg, snapshot, "no JS object for a recycle", index);
                log.missing();
                continue;
            };
            let outcome = match spawn
                .unchecked_ref::<RecycleActor>()
                .recycle_creep(creep.as_ref())
            {
                Ok(v) => Outcome::from_return(v),
                Err(_) => {
                    sortie_fault(sched, cfg, snapshot, "recycleCreep threw", index);
                    Outcome::Threw
                }
            };
            log.record_structure(outcome);
            self.sorties.recycled(index, outcome == Outcome::Ok);
        }
        let fetches = self.sorties.fetch_orders().to_vec();
        for (index, o) in fetches.iter().enumerate() {
            let Some(terminal) = js.structures.get(o.terminal_row as usize) else {
                sortie_fault(sched, cfg, snapshot, "no JS object for a fetch", index);
                log.missing();
                continue;
            };
            let to = js_sys::JsString::from(o.to.to_string());
            let outcome = match terminal
                .unchecked_ref::<FetchActor>()
                .send(o.compound, o.amount, &to)
            {
                Ok(v) => Outcome::from_return(v),
                Err(_) => {
                    sortie_fault(sched, cfg, snapshot, "send threw", index);
                    Outcome::Threw
                }
            };
            log.record_structure(outcome);
            if outcome == Outcome::Ok {
                log::info!(
                    "rustedscreep offense: {} sends {} {} to {} for a sortie's boosts",
                    o.from,
                    o.amount,
                    o.compound,
                    o.to
                );
            }
            self.sorties.fetched(index, outcome == Outcome::Ok);
        }
        forget
    }

    /// The sorties' log lines (the P10 gate's "every phase logged").
    pub fn log_sortie_events(&self) {
        for &e in self.sorties.events() {
            match e {
                SortieEvent::Launched {
                    home,
                    target,
                    shape,
                    energy,
                    boosts,
                    ticks,
                } => log::info!(
                    "rustedscreep offense: {home} launches a {} at {target} ({energy} energy, {boosts} compounds, {ticks} ticks at the post planned)",
                    shape.as_str()
                ),
                SortieEvent::Rebuilt {
                    home,
                    target,
                    members,
                    phase,
                } => log::info!(
                    "rustedscreep offense: a sortie of {home} at {target} rebuilt from {members} members' names, in {}",
                    phase.as_str()
                ),
                SortieEvent::Phase {
                    home,
                    target,
                    from,
                    to,
                } => log::info!(
                    "rustedscreep offense: the sortie of {home} at {target}: {} to {}",
                    from.as_str(),
                    to.as_str()
                ),
                SortieEvent::Aborted {
                    home,
                    target,
                    phase,
                    why,
                } => log::info!(
                    "rustedscreep offense: the sortie of {home} at {target} aborts in {}: {}; it leaves",
                    phase.as_str(),
                    why.as_str()
                ),
                SortieEvent::Judged {
                    home,
                    target,
                    verdict,
                } => {
                    log::info!("rustedscreep offense: the sortie of {home} at {target}: {verdict}")
                }
                SortieEvent::Done {
                    home,
                    target,
                    record,
                } => log::info!(
                    "rustedscreep offense: the sortie of {home} at {target} ends: charged {} energy, {} spawned, {} lost, {} recycled, {} destroyed",
                    record.charged,
                    record.spawned,
                    record.lost,
                    record.recycled,
                    record.destroyed
                ),
            }
        }
    }

    /// `rustedscreep.sorties()` (P10.6, ADR-058): the settings, the last launch attempt's
    /// refusal, then each sortie: home, target, shape, phase and since, members, the strike, the
    /// last verdict, and its record.
    pub fn sorties_summary(&self, cfg: &OffenseConfig) -> String {
        let mut out = format!(
            "rustedscreep sorties: offense {} | at most {} | {} out",
            if cfg.enabled { "on" } else { "off" },
            cfg.max_sorties,
            self.sorties.list().len()
        );
        if let Some(r) = self.sorties.last_refusal {
            out.push_str(" | last launch: ");
            match r {
                NoLaunch::Off => out.push_str("offense off"),
                NoLaunch::Full => out.push_str("as many out as allowed"),
                NoLaunch::NoTarget => out.push_str("no target"),
                NoLaunch::Plan(room, why) => {
                    let _ = write!(out, "{room}: no plan ({})", why.as_str());
                }
                NoLaunch::Stock(room, c, n) => {
                    let _ = write!(out, "{room}: stock short {n} {c}");
                }
                NoLaunch::Verdict(room, v) => {
                    let _ = write!(out, "{room}: {v}");
                }
                NoLaunch::Budget(room, why) => {
                    let _ = write!(out, "{room}: {why}");
                }
                NoLaunch::NoWay(room) => {
                    let _ = write!(out, "{room}: no way found");
                }
            }
        }
        let now = self.core.time();
        for s in self.sorties.list() {
            let _ = write!(
                out,
                " | {} at {}: {} in {} for {} ticks, {} of {} members",
                s.home,
                s.target,
                s.shape.as_str(),
                s.phase.as_str(),
                now.saturating_sub(s.since),
                s.known_count(),
                s.wanted
            );
            if let Some((_, k)) = s.strike {
                let _ = write!(
                    out,
                    ", striking a {}",
                    match k {
                        rustedscreep_core::offense::sortie::Strike::Barrier => "barrier",
                        rustedscreep_core::offense::sortie::Strike::Objective => "structure",
                    }
                );
            }
            if let Some(why) = s.abort {
                let _ = write!(out, ", aborted: {}", why.as_str());
            }
            if let Some(v) = s.verdict {
                let _ = write!(
                    out,
                    ", verdict at {}: {}",
                    s.judged_at.unwrap_or(0),
                    if v.go() { "go" } else { "abort" }
                );
            }
            let r = s.record;
            let _ = write!(
                out,
                ", charged {}, {} lost, {} recycled, {} destroyed",
                r.charged, r.lost, r.recycled, r.destroyed
            );
        }
        out
    }

    /// Each home's yield from its upgraders' last plan, then the upgraders' upkeep for the sorties
    /// each home funds (module docs). Call before the upgrading job.
    pub fn plan(&mut self, upgrading: &mut Upgrading, cfg: &OffenseConfig) {
        for (room, plan, _) in upgrading.room_states() {
            self.core
                .set_income(room, plan.map_or(0, |p| p.delivered), cfg);
        }
        for home in self.core.homes() {
            let room = home.name();
            upgrading.set_offense(room, self.core.upkeep(room));
        }
    }

    /// Whether the ally list should be requested now: it has not loaded and a home has reached
    /// `offense.min_level` (until then its segment is not even requested).
    pub fn wants_allies(&self, cfg: &OffenseConfig) -> bool {
        self.allies.state() == AllyState::Loading
            && self
                .core
                .homes()
                .iter()
                .any(|h| u32::from(h.level()) >= cfg.min_level)
    }

    /// No segment keeps the ally list: it starts empty and trusted, never written.
    pub fn no_allies_record(&mut self) {
        self.allies.no_record();
    }

    /// The ally list's load finished, from `segment`. Returns whether it was used.
    pub fn allies_loaded(&mut self, segment: u8, frame: Result<Frame<'_>, LoadError>) -> bool {
        let frame = frame.and_then(|f| {
            f.header
                .expect(kind::ALLIES, allies::SCHEMA)
                .map_err(LoadError::Decode)
                .map(|()| f)
        });
        let load = match &frame {
            Ok(f) => RecordLoad::Payload(f.payload),
            Err(LoadError::Decode(DecodeError::Empty)) => RecordLoad::Empty,
            Err(LoadError::Unavailable { .. }) => RecordLoad::Unavailable,
            Err(_) => RecordLoad::Refused,
        };
        match (self.allies.loaded(load), &frame) {
            (Ok(()), Ok(f)) => {
                log::info!(
                    "rustedscreep offense: ally list loaded from segment {segment} ({} players, \
                     written at {})",
                    self.allies.names().len(),
                    f.header.written
                );
                true
            }
            (Ok(()), Err(_)) => true,
            (Err(_), Err(e @ LoadError::Unavailable { .. })) => {
                log::warn!(
                    "rustedscreep offense: the ally list in segment {segment} was not read ({e}); \
                     no target is ranked this global"
                );
                false
            }
            (Err(why), _) => {
                log::warn!(
                    "rustedscreep offense: the ally list in segment {segment} was not used \
                     ({why:?}); no target is ranked until the list is edited: \
                     rustedscreep.allies(\"add\", name) or rustedscreep.allies(\"clear\")"
                );
                false
            }
        }
    }

    /// Whether the ally list should be written now (an edit since the last write).
    pub fn take_allies_save(&mut self) -> bool {
        self.allies.take_save()
    }

    /// Appends the ally list's payload to `out`.
    pub fn allies_payload(&self, out: &mut Vec<u8>) {
        self.allies.payload(out);
    }

    /// `rustedscreep.allies(op, name)`: with no `op`, the list; `add` and `remove` a name; `clear`.
    /// An edit is written on the next tick that runs the Standard tier.
    pub fn allies_command(&mut self, op: Option<&str>, name: Option<&str>) -> String {
        let a = &mut self.allies;
        let result = match (op, name) {
            (None, _) => return allies_line(a),
            (Some("add"), Some(n)) => a.add(n).map(|new| {
                if new {
                    format!("added {}", n.to_lowercase())
                } else {
                    format!("{} was already an ally", n.to_lowercase())
                }
            }),
            (Some("remove"), Some(n)) => a.remove(n).map(|had| {
                if had {
                    format!("removed {}", n.to_lowercase())
                } else {
                    format!("{} was not an ally", n.to_lowercase())
                }
            }),
            (Some("clear"), _) => a.clear().map(|n| format!("cleared {n} players")),
            _ => {
                return String::from(
                    "rustedscreep allies: give no argument to list them, or \"add\" or \"remove\" \
                     and a player's name, or \"clear\", for example rustedscreep.allies(\"add\", \
                     \"name\")",
                );
            }
        };
        match result {
            Ok(what) => format!("rustedscreep allies: {what}; {}", allies_line(a)),
            Err(why) => format!("rustedscreep allies: not changed: {why}"),
        }
    }

    /// The Optional `targets` job (module docs): the homes' statuses when due, then a ranking
    /// when one is due. Needs the atlas loaded.
    pub fn work<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        scout: &Scouting,
        now: u32,
        cfg: &OffenseConfig,
    ) {
        if !scout.is_loaded() || !tick.allows(Tier::Optional) {
            return;
        }
        let same_homes = self.same_homes(cfg);
        if same_homes
            && !self
                .targets
                .due(scout.revision(), &self.homes, &self.allies, now, cfg)
        {
            return;
        }
        // The homes are rebuilt before the job, so its step does not hold the budget, whose CPU
        // share it spends from (ADR-053: every offense spend passes the budget).
        let fresh = self
            .statuses_at
            .is_some_and(|t| now < t.saturating_add(cfg.score_ticks));
        let read = !(same_homes && fresh);
        if read {
            self.homes.clear();
            self.homes.extend(
                self.core
                    .homes()
                    .iter()
                    .filter(|h| u32::from(h.level()) >= cfg.min_level)
                    .map(|h| TargetHome {
                        room: h.name(),
                        level: h.level(),
                        status: RoomStatus::Closed,
                    }),
            );
        }
        let Self {
            core,
            allies,
            targets,
            job,
            homes,
            statuses_at,
            status_reads,
            ..
        } = self;
        tick.run_steps_in(&TARGETS_JOB, job, core.share_mut(), |_, commit| {
            commit.heavy();
            if read {
                for h in homes.iter_mut() {
                    *status_reads = status_reads.saturating_add(1);
                    h.status = status_of(read_status(h.room));
                }
                *statuses_at = Some(now);
            }
            targets.rank(scout.atlas(), scout.revision(), homes, allies, now, cfg);
            Ok(Step::Done)
        });
    }

    /// Whether the homes at `offense.min_level` are the ones whose statuses were read.
    fn same_homes(&self, cfg: &OffenseConfig) -> bool {
        let mut wanted = self
            .core
            .homes()
            .iter()
            .filter(|h| u32::from(h.level()) >= cfg.min_level);
        let same = self.homes.iter().all(|t| {
            wanted
                .next()
                .is_some_and(|h| h.name() == t.room && h.level() == t.level)
        });
        same && wanted.next().is_none()
    }

    /// This tick's log lines: a new best target, and the last best's reason for leaving.
    pub fn log_events(&self, scout: &Scouting) {
        for &e in self.targets.events() {
            match e {
                TargetEvent::Dropped { room, why } => {
                    log::info!(
                        "rustedscreep offense: {room} is no longer a target ({})",
                        why.as_str()
                    );
                }
                TargetEvent::Best { room: Some(room) } => {
                    if let Some(t) = self.targets.best().filter(|t| t.room == room) {
                        log::info!(
                            "rustedscreep offense: best target {}",
                            describe(t, scout, self.core.time())
                        );
                    }
                }
                TargetEvent::Best { room: None } => {
                    log::info!("rustedscreep offense: no target");
                }
            }
        }
    }

    /// `rustedscreep.targets()`: the last ranking's tick and count, the ally list's state, the homes
    /// and their statuses, the reasons rooms were left out, and the first [`SHOWN`] targets.
    pub fn targets_summary(&self, scout: &Scouting, cfg: &OffenseConfig) -> String {
        let t = &self.targets;
        let now = self.core.time();
        let mut out = String::from("rustedscreep targets: ");
        match t.ranked_at() {
            Some(at) => {
                let _ = write!(
                    out,
                    "{} ranked at {at} ({} rankings this global, every {} ticks at most)",
                    t.list().len(),
                    t.ranks(),
                    cfg.score_ticks
                );
            }
            None if !scout.is_loaded() => out.push_str("not ranked yet (the atlas has not loaded)"),
            None => out.push_str("not ranked yet"),
        }
        let _ = write!(
            out,
            " | offense {} | allies {} ",
            if cfg.enabled { "on" } else { "off" },
            self.allies.names().len()
        );
        out.push_str(match self.allies.state() {
            AllyState::Loading => "(loading: no target is ranked until it loads)",
            AllyState::Trusted => "(loaded)",
            AllyState::Lost => "(lost: no target is ranked until it is edited)",
            AllyState::Unavailable => "(unreadable: no target is ranked this global)",
        });
        if self.homes.is_empty() {
            let _ = write!(out, " | no home at RCL {}", cfg.min_level);
        } else {
            out.push_str(" | homes");
            for h in &self.homes {
                let _ = write!(
                    out,
                    " {} (RCL {}, {})",
                    h.room,
                    h.level,
                    status_name(h.status)
                );
            }
        }
        let mut first = true;
        for (why, n) in t.skips().filter(|&(_, n)| n > 0) {
            out.push_str(if first { " | left out: " } else { ", " });
            first = false;
            let _ = write!(out, "{} {n}", why.as_str());
        }
        for (i, target) in t.list().iter().take(SHOWN).enumerate() {
            let _ = write!(out, " | {}. {}", i + 1, describe(target, scout, now));
        }
        out
    }

    /// `rustedscreep.boosts()` (P10.4, ADR-056): the best target and its home, then the boost plan
    /// for it with no energy cap (the home's balance is shown beside it; the launch, P10.6, plans
    /// within it, and sized to break the target's rampart in its ticks at the post, ADR-056
    /// amendment 1), or why none holds, then the stock check: ready, the fetches from other
    /// terminals, or the compound that is short. The stocks are the labs' last reads of each
    /// terminal (`labs.read_ticks` old at most) with the home's labs added. Last, the combat
    /// simulation's verdict on the plan from the atlas's counts (P10.5, ADR-057): the squad's ticks
    /// at its post, go or abort, and the worst defense's outcome (`offense::judge`, 1.5 to 3 ms
    /// natively for a quad against 3 towers).
    pub fn boosts_summary(&self, labs: &Labs, scout: &Scouting, cfg: &OffenseConfig) -> String {
        let mut out = String::from("rustedscreep boosts: ");
        let Some(t) = self.targets.best() else {
            out.push_str("no target (rustedscreep.targets() says why)");
            return out;
        };
        let now = self.core.time();
        let _ = write!(
            out,
            "{} ({} towers, seen {} ticks ago) from {}",
            t.room,
            t.towers,
            now.saturating_sub(t.seen),
            t.home
        );
        let rooms = labs.rooms();
        let Some(home) = rooms.iter().find(|r| r.name == t.home) else {
            out.push_str(": no terminal or lab there");
            return out;
        };
        let Some(read) = home.seen.filter(|s| s.terminal.is_some()) else {
            out.push_str(": its terminal not read yet");
            return out;
        };
        let balance = self.core.home(t.home).map_or(0, |h| h.balance(now));
        let _ = write!(
            out,
            " (capacity {}, {} labs, balance {balance})",
            home.capacity,
            home.labs.len()
        );
        let at_home = home_stock(&read.stock, &home.labs);
        let others: Vec<(RoomName, Stock)> = rooms
            .iter()
            .filter(|r| r.name != t.home)
            .filter_map(|r| {
                r.seen
                    .filter(|s| s.terminal.is_some())
                    .map(|s| (r.name, s.stock))
            })
            .collect();
        let pool = pooled(std::iter::once(&at_home).chain(others.iter().map(|(_, s)| s)));
        let input = PlanInput {
            towers: t.towers,
            capacity: home.capacity,
            labs: u32::try_from(home.labs.len()).unwrap_or(u32::MAX),
            stock: &pool,
            max_energy: u64::MAX,
            breach: breach_for(t.kind, t.ramparts, cfg),
            distance: t.distance,
        };
        let p = match plan(&input, cfg) {
            Ok(p) => p,
            Err(why) => {
                let _ = write!(out, " | no plan: {}", why.as_str());
                return out;
            }
        };
        let body = |b: &rustedscreep_core::spawning::Body, work: Part, letter: char| {
            format!(
                "T{} {letter}{} M{}",
                b.count(Part::Tough),
                b.count(work),
                b.count(Part::Move)
            )
        };
        let _ = write!(
            out,
            " | {}: {} attackers {}, {} healers {}",
            p.shape.as_str(),
            p.shape.attackers(),
            body(&p.attacker, Part::Attack, 'A'),
            p.shape.healers(),
            body(&p.healer, Part::Heal, 'H'),
        );
        out.push_str(" | boosts");
        let mut any = false;
        for l in p.loads() {
            let _ = write!(
                out,
                "{} {} {} parts ({} units, {} energy)",
                if any { "," } else { "" },
                l.compound,
                l.parts,
                l.units,
                l.energy
            );
            any = true;
        }
        if !any {
            out.push_str(" none");
        }
        let _ = write!(
            out,
            " | a tick: fire {}, loss {} then {}, heal {}, repair {}, attack {} (net {}) | minerals {}, energy {}",
            p.fire,
            p.first_loss,
            p.loss,
            p.heal,
            p.repair,
            p.attack,
            p.attack.saturating_sub(p.repair),
            p.minerals,
            p.energy
        );
        if let Some(at) = p.breach {
            let _ = write!(
                out,
                " | its rampart broken at tick {at} of {} at the post",
                p.ticks
            );
        }
        let mut fetches = Vec::new();
        match check_stock(&p, t.home, &at_home, &others, &mut fetches) {
            StockCheck::Ready => out.push_str(" | stock ready"),
            StockCheck::Fetch => {
                out.push_str(" | stock: fetch");
                for (i, f) in fetches.iter().enumerate() {
                    let _ = write!(
                        out,
                        "{} {} {} from {}",
                        if i > 0 { "," } else { "" },
                        f.amount,
                        f.compound,
                        f.from
                    );
                }
            }
            StockCheck::Short { compound, missing } => {
                let _ = write!(out, " | stock short: {missing} more {compound}");
            }
        }
        // The combat simulation's verdict on the plan, from the atlas's counts (P10.5, ADR-057).
        let squad = PlanSquad::new(&p);
        let mut fighters = Vec::new();
        squad.fighters(t.room, &mut fighters);
        let sources = scout.atlas().get(t.room).map_or(0, RoomIntel::source_count);
        let mut objectives = Vec::new();
        intel_objectives(t.kind, t.ramparts, sources, cfg, &mut objectives);
        let towers = [AT_HAND; MAX_TOWERS];
        let ticks = intel_ticks(&p, t.distance);
        let battle = Battle {
            squad: &fighters,
            towers: towers.get(..usize::from(t.towers)).unwrap_or(&towers),
            foe_fire: 0,
            foe_repair: 0,
            objectives: &objectives,
            ticks,
        };
        let _ = write!(
            out,
            " | sim, {ticks} ticks at the post: {}",
            judge(&battle, cfg)
        );
        out
    }

    /// `rustedscreep.offense()`: the switch, the CPU share and what offense took of it on the last
    /// tick, the launch cap with the base load's mean and the bucket, then per home its level, yield,
    /// share, charges, balance, sorties out, and the first refusal a sortie of no cost would get
    /// now (or "launch ok").
    pub fn summary(&self, cfg: &OffenseConfig) -> String {
        let b = &self.core;
        let share = b.share();
        let mut out = format!(
            "rustedscreep offense: {} | CPU share {:.2} a tick ({}% of the limit), {:.2} spent and {} stops last tick | launch cap {:.2} ({}%), base load ",
            if cfg.enabled { "on" } else { "off" },
            share.cpu(),
            cfg.cpu_pct,
            share.spent(),
            share.stops(),
            b.launch_cap(cfg),
            cfg.launch_cpu_pct,
        );
        match b.load_mean(cfg) {
            Some(mean) => {
                let _ = write!(out, "mean {mean:.2}");
            }
            None => {
                let _ = write!(
                    out,
                    "mean warming ({} of {} loops)",
                    b.load_loops(),
                    cfg.cpu_mean_loops.max(1)
                );
            }
        }
        let _ = write!(out, ", bucket {} (min {})", b.bucket(), cfg.bucket_min);
        if b.homes().is_empty() {
            out.push_str(" | no owned room");
        }
        let now = b.time();
        for h in b.homes() {
            let _ = write!(
                out,
                " | {}: RCL {}, yield {} a life, share {} ({}%), spent {}, balance {}, {} out",
                h.name(),
                h.level(),
                h.income(),
                h.allowance(),
                cfg.income_pct,
                h.spent(now),
                h.balance(now),
                h.out(),
            );
            if h.threat() {
                out.push_str(", threat");
            }
            match b.check(h.name(), 0, 0.0, cfg) {
                Ok(_) => out.push_str("; launch ok"),
                Err(why) => {
                    let _ = write!(out, "; no launch: {why}");
                }
            }
        }
        out
    }
}

/// The ally list's line: its count, state, and names.
fn allies_line(a: &Allies) -> String {
    let state = match a.state() {
        AllyState::Loading => "loading",
        AllyState::Trusted => "loaded",
        AllyState::Lost => "lost, until an edit",
        AllyState::Unavailable => "unreadable this global",
    };
    let mut out = format!("{} allies ({state})", a.names().len());
    for (i, n) in a.names().iter().enumerate() {
        out.push_str(if i == 0 { ": " } else { ", " });
        out.push_str(n);
    }
    out
}

/// A target as the log and the console show it.
fn describe(t: &rustedscreep_core::offense::Target, scout: &Scouting, now: u32) -> String {
    let user = scout.atlas().user_name(t.user).unwrap_or("?");
    let held = match t.kind {
        TargetKind::Owned { level } => format!("RCL {level}"),
        TargetKind::Reserved { until } => {
            format!("reserved for {} more ticks", until.saturating_sub(now))
        }
    };
    format!(
        "{} ({user}, {held}, score {}%: value {}, cost {}; distance {} from {}; towers {}, ramparts {}, \
         creeps {}; safe mode {}; seen {} ticks ago)",
        t.room,
        t.score,
        t.value,
        t.cost,
        t.distance,
        t.home,
        t.towers,
        t.ramparts,
        t.hostiles,
        if t.safe_ready { "ready" } else { "not ready" },
        now.saturating_sub(t.seen)
    )
}

/// Records a fault of the act step's sortie calls.
fn sortie_fault(
    sched: &mut Scheduler,
    cfg: &SchedulerConfig,
    snapshot: &Snapshot,
    what: &'static str,
    index: usize,
) {
    let record = FaultRecord {
        time: snapshot.tick.time,
        job: SORTIE_CALLS,
        fault: Fault::new(what, u32::try_from(index).unwrap_or(u32::MAX)),
    };
    sched.faults_mut().record(record, cfg);
}
