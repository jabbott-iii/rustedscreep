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
//!
//! - The siege breakers' telemetry (P11.6, ADR-066, `offense::telemetry::Telemetry`): each breaker
//!   sortie's report is logged when it ends ([`OffenseGlue::log_reports`]) and kept, the last 16, in
//!   the segment `persist.telemetry_segment`, requested as the ally list is. No JS call of its own;
//!   `rustedscreep.telemetry()` shows them ([`OffenseGlue::telemetry_summary`]).
//!
//! - The nuker (P10.7, ADR-059, `offense::nukes::Nukes`): its tick starts with the sorties', and
//!   its nukes in flight go to the sorties as covers. The Critical `nukes` job (one unit a room
//!   with a nuker, or a terminal at RCL8, or a ghodium hauler) decides whether the room wants a
//!   nuker, its overflow and ghodium goal, and the hauler's request; the Standard `nukes work`
//!   job the hauler's moves, `withdraw` and `transfer`; the Optional `nuke launch` job (inside the
//!   offense CPU share) a look's result, the aim and the order, or the next look. In the act
//!   step, `launchNuke` for each order ([`OffenseGlue::issue_nukes`]). `rustedscreep.nukes()`
//!   shows them.

use std::fmt::Write as _;

use rustedscreep_consts::{Part, RoomName};
use rustedscreep_core::config::{
    BreakerConfig, Config, MovementConfig, NukesConfig, OffenseConfig, SchedulerConfig, ScoutConfig,
};
use rustedscreep_core::economy::{BoostLoad, Hauling, Labs, Upgrading};
use rustedscreep_core::expansion::{RoomIntel, Scouting};
use rustedscreep_core::intents::{ActLog, IntentBuffer, Outcome, error_name};
use rustedscreep_core::movement::Movement;
use rustedscreep_core::offense::boosts::{
    Stock, breach_for, check_stock, home_stock, plan, pooled,
};
use rustedscreep_core::offense::breaker;
use rustedscreep_core::offense::breaker_breach::State as BreachState;
use rustedscreep_core::offense::breaker_survival::Verdict as Rules;
use rustedscreep_core::offense::nukes::{NoNuke, NukeEvent, Nukes, merge_overflows};
use rustedscreep_core::offense::sim::MAX_TOWERS;
use rustedscreep_core::offense::sorties::BreakerRun;
use rustedscreep_core::offense::sorties::{NoLaunch, SortieEvent, Sorties};
use rustedscreep_core::offense::targets::SHOWN;
use rustedscreep_core::offense::telemetry::{self, RecordState, Report, Telemetry};
use rustedscreep_core::offense::{
    AT_HAND, Allies, AllyState, Battle, OffenseBudget, PlanInput, PlanSquad, StockCheck,
    TargetEvent, TargetHome, TargetKind, Targets, allies, intel_objectives, intel_ticks, judge,
    structure_name,
};
use rustedscreep_core::persist::frame::{DecodeError, Frame};
use rustedscreep_core::persist::{LoadError, kind};
use rustedscreep_core::scheduler::{Clock, Job, JobState, Step, TickCpu, TickRecord, Tier};
use rustedscreep_core::scheduler::{Fault, FaultRecord, Scheduler};
use rustedscreep_core::signing::RecordLoad;
use rustedscreep_core::snapshot::StructureHandle;
use rustedscreep_core::snapshot::{RoomStatus, Snapshot};
use rustedscreep_core::spawning::Spawner;
use screeps::{Position, ResourceType, RoomCoordinate, RoomPosition};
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

/// The nukers' rooms, overflows, ghodium goals and requests: Critical, with the other spawn
/// requests (P10.7, ADR-059).
const NUKES_JOB: Job = Job {
    name: "nukes",
    tier: Tier::Critical,
};

/// The ghodium hauler's work: Standard (hauling's tier).
const NUKES_WORK_JOB: Job = Job {
    name: "nukes work",
    tier: Tier::Standard,
};

/// The launch decisions and the looks: Optional (offense planning).
const NUKE_LAUNCH_JOB: Job = Job {
    name: "nuke launch",
    tier: Tier::Optional,
};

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

    /// A nuker, for `launchNuke(pos)` (V556): bound here with `catch`, not through
    /// screeps-game-api's `launch_nuke`, which converts the return with no `catch` and panics on a
    /// code it does not list (V571).
    type NukeActor;

    #[wasm_bindgen(method, catch, js_name = launchNuke)]
    fn launch_nuke(this: &NukeActor, pos: &RoomPosition) -> Result<f64, JsValue>;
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
    /// The nuker (P10.7, ADR-059) and its jobs' states.
    nukes: Nukes,
    nukes_job: JobState,
    nukes_work_job: JobState,
    nuke_launch_job: JobState,
    /// Whether this tick runs the Standard tier (the ghodium hauler acts only then).
    nukes_standard: bool,
    /// Scratch: the merged overflows and the rooms a transfer into the nuker went out to.
    overflows: Vec<(RoomName, StructureHandle, Position, u32)>,
    delivered: Vec<RoomName>,
    /// The siege breakers' sortie reports (P11.6, ADR-066).
    telemetry: Telemetry,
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
        // P10.7: the nukes in flight hold the squads bound for their targets.
        self.nukes.begin(snapshot);
        self.sorties
            .set_covers(self.nukes.covers(), self.nukes.cleared());
    }

    /// The Critical `nukes` job (module docs; only with a room to plan). Call before the labs',
    /// the hauling and the spawn plans.
    pub fn plan_nukes<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        spawner: &mut Spawner,
        cfg: &OffenseConfig,
        ncfg: &NukesConfig,
    ) {
        let standard = tick.allows(Tier::Standard);
        self.nukes_standard = standard;
        let units = self.nukes.units();
        if units == 0 {
            return;
        }
        let Self {
            nukes, nukes_job, ..
        } = self;
        tick.run_units(&NUKES_JOB, nukes_job, units, |unit, _commit| {
            nukes.plan_room(unit, snapshot, spawner, cfg, ncfg, standard)
        });
    }

    /// Each room's ghodium goal for the labs (`Labs::set_ghodium_goals`).
    pub fn ghodium_goals(&self) -> &[(RoomName, u32)] {
        self.nukes.ghodium_goals()
    }

    /// The power spawns' overflows merged with the nukers' (the power spawn first,
    /// `nukes::merge_overflows`), for `Hauling::set_overflows`.
    pub fn overflows(
        &mut self,
        power: &[(RoomName, StructureHandle, Position, u32)],
    ) -> &[(RoomName, StructureHandle, Position, u32)] {
        merge_overflows(power, self.nukes.overflows(), &mut self.overflows);
        &self.overflows
    }

    /// The rooms that want a nuker built, for the placement.
    pub fn wants_nuker(&mut self) -> &[RoomName] {
        self.nukes.wants_nuker()
    }

    /// The rooms the observers look at first (`Scouting::set_priority`).
    pub fn nuke_looks(&self) -> &[RoomName] {
        self.nukes.looks()
    }

    /// The Standard `nukes work` job (not run with nothing to do).
    pub fn work_nukes<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snapshot: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        ncfg: &NukesConfig,
        mcfg: &MovementConfig,
    ) {
        if !self.nukes.has_work() {
            return;
        }
        let units = self.nukes.units();
        let Self {
            nukes,
            nukes_work_job,
            ..
        } = self;
        tick.run_units(&NUKES_WORK_JOB, nukes_work_job, units, |unit, commit| {
            nukes.work_room(unit, snapshot, movement, buffer, ncfg, mcfg, commit)
        });
    }

    /// Gives the next snapshot the rooms it reads for their nuker and their nukes: with this
    /// tick's hauling, the rooms whose nuker a source hauler's transfer went out to.
    pub fn set_nuke_reads(&mut self, js: &mut JsWorld, hauling: &Hauling, ncfg: &NukesConfig) {
        self.delivered.clear();
        for r in self.nukes.rooms() {
            let Some(n) = r.nuker() else {
                continue;
            };
            if hauling
                .view(r.name)
                .filled
                .iter()
                .any(|f| f.0 == n.handle && f.2)
            {
                self.delivered.push(r.name);
            }
        }
        let reads = self.nukes.reads(ncfg, self.nukes_standard, &self.delivered);
        js.set_nuker_reads(reads);
        js.set_nuke_reads(self.nukes.nuke_reads());
    }

    /// Calls `launchNuke` for this tick's orders (module docs) and records each outcome.
    pub fn issue_nukes(
        &mut self,
        snapshot: &Snapshot,
        js: &JsWorld,
        log: &mut ActLog,
        sched: &mut Scheduler,
        cfg: &SchedulerConfig,
        ncfg: &NukesConfig,
    ) {
        let orders = self.nukes.orders().to_vec();
        for (index, o) in orders.iter().enumerate() {
            let Some(nuker) = snapshot
                .structures
                .row_of(o.nuker)
                .and_then(|row| js.structures.get(row))
            else {
                nuke_fault(sched, cfg, snapshot, "no JS object for a nuker", index);
                log.missing();
                if let Some(e) = self.nukes.launched(index, Outcome::Threw, ncfg) {
                    log_nuke_event(e);
                }
                continue;
            };
            let (Ok(x), Ok(y)) = (
                RoomCoordinate::new(o.tile.x()),
                RoomCoordinate::new(o.tile.y()),
            ) else {
                nuke_fault(sched, cfg, snapshot, "a tile out of the room", index);
                continue;
            };
            let pos = RoomPosition::from(Position::new(x, y, o.target));
            let outcome = match nuker.unchecked_ref::<NukeActor>().launch_nuke(&pos) {
                Ok(v) => Outcome::from_return(v),
                Err(_) => {
                    nuke_fault(sched, cfg, snapshot, "launchNuke threw", index);
                    Outcome::Threw
                }
            };
            log.record_structure(outcome);
            // The tick's log lines were written before the act step: this one goes out now.
            if let Some(e) = self.nukes.launched(index, outcome, ncfg) {
                log_nuke_event(e);
            }
        }
    }

    /// The nuke module's log lines.
    pub fn log_nuke_events(&self) {
        for &e in self.nukes.events() {
            // The act step's launch and refusal lines went out when they happened.
            if !matches!(e, NukeEvent::Launched { .. } | NukeEvent::Refused { .. }) {
                log_nuke_event(e);
            }
        }
    }

    /// The `rustedscreep.nukes()` summary: the settings and the last attempt, then each room's
    /// nuker (its stores, cooldown and hauler) and each nuke in flight.
    pub fn nukes_summary(&self, cfg: &OffenseConfig, ncfg: &NukesConfig) -> String {
        let now = self.core.time();
        let mut out = format!(
            "rustedscreep nukes: offense {} | nukes {}",
            if cfg.enabled { "on" } else { "off" },
            if ncfg.enabled { "on" } else { "off" }
        );
        if let Some(why) = self.nukes.last_refusal {
            out.push_str(" | last attempt: ");
            write_no_nuke(&mut out, why);
        }
        if let Some(l) = self.nukes.look() {
            let _ = write!(out, " | looking at {} since tick {}", l.room, l.asked);
        }
        for r in self.nukes.rooms() {
            let _ = write!(out, " | {}", r.name);
            match r.nuker() {
                Some(n) => {
                    let _ = write!(
                        out,
                        ": nuker {}/{} energy, {}/{} ghodium, cooldown {}",
                        n.energy,
                        rustedscreep_consts::NUKER_ENERGY_CAPACITY,
                        n.ghodium,
                        rustedscreep_consts::NUKER_GHODIUM_CAPACITY,
                        r.ready_at().map_or(0, |t| t.saturating_sub(now))
                    );
                    if r.ready(now) {
                        out.push_str(", ready");
                    }
                }
                None if r.standing => out.push_str(": nuker not read yet"),
                None => out.push_str(": no nuker"),
            }
            if r.wants && !r.standing {
                out.push_str(", wants one built");
            }
            let _ = write!(
                out,
                ", {} hauler(s), {} launched, {} refused",
                r.haulers.len(),
                r.stats.launches,
                r.stats.refused
            );
        }
        for f in self.nukes.flights() {
            match f.target {
                Some(t) => {
                    let _ = write!(out, " | in flight from {} to {t}", f.home);
                    if let Some(tile) = f.tile {
                        let _ = write!(out, " ({}, {})", tile.x(), tile.y());
                    }
                }
                None if f.gave_up => {
                    let _ = write!(out, " | in flight from {}, target not found", f.home);
                }
                None => {
                    let _ = write!(out, " | in flight from {}, looking for its target", f.home);
                }
            }
            let _ = write!(
                out,
                ", lands at tick {} (in {}), {} towers left",
                f.lands,
                f.lands.saturating_sub(now),
                f.towers_left
            );
            if f.capped {
                out.push_str(", safe mode barred for the booked sortie");
            }
        }
        out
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
        config: &Config,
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
                    unit, snapshot, movement, buffer, labs, standard, trusted, config, mcfg, commit,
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
        ncfg: &NukesConfig,
        bcfg: &BreakerConfig,
        scfg: &ScoutConfig,
        mcfg: &MovementConfig,
    ) {
        if !tick.allows(Tier::Optional) || !scout.is_loaded() {
            return;
        }
        let mut share = std::mem::take(self.core.share_mut());
        let Self {
            core,
            allies,
            targets,
            sorties,
            launch_job,
            judge_job,
            nukes,
            nuke_launch_job,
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
                    ncfg,
                    bcfg,
                    scfg,
                    mcfg,
                    commit,
                );
                Ok(Step::Done)
            });
        }
        // P10.7: a look's result, a lost nuke's next look, or a launch attempt; it runs with
        // offense off too, so a lost nuke is still looked for.
        if nukes.wants_launch_step(cfg, ncfg) {
            tick.run_steps_in(
                &NUKE_LAUNCH_JOB,
                nuke_launch_job,
                &mut share,
                |_, commit| {
                    nukes.launch(
                        snapshot,
                        sorties,
                        targets,
                        scout.atlas(),
                        labs,
                        core,
                        allies,
                        cfg,
                        ncfg,
                        commit,
                    );
                    Ok(Step::Done)
                },
            );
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
                    bcfg,
                    scfg,
                    mcfg,
                    commit,
                )
            });
        }
        *self.core.share_mut() = share;
    }

    /// The target rooms the next snapshot reads (`Sorties::reads`), and for a read that is not
    /// whole, whether it reads the towers and what it reads by id (`Sorties::read_ids`: a squad's
    /// struck structure, what a siege breaker names, P11.5).
    pub fn set_sortie_reads(&mut self, js: &mut JsWorld, cfg: &OffenseConfig) {
        let mut reads: Vec<(RoomName, bool)> = self.sorties.reads(cfg).to_vec();
        // P10.7: a room the nuke module looks into, read whole.
        for &room in self.nukes.room_reads() {
            match reads.iter_mut().find(|r| r.0 == room) {
                Some(r) => r.1 = true,
                None => reads.push((room, true)),
            }
        }
        let towerless = self.sorties.towerless();
        js.set_sortie_reads(
            reads
                .into_iter()
                .map(|(room, whole)| (room, whole, !towerless.contains(&room))),
            self.sorties.read_ids().iter().copied(),
        );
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
                // P12's combat log: what a fight does between its phase lines.
                SortieEvent::Strikes {
                    home,
                    target,
                    kind,
                    at,
                    breaker,
                } => log::info!(
                    "rustedscreep offense: the sortie of {home} at {target} {} the {} at ({}, {})",
                    if breaker { "targets" } else { "strikes" },
                    structure_name(kind),
                    at.x(),
                    at.y()
                ),
                SortieEvent::Fell {
                    home,
                    target,
                    kind,
                    at,
                } => log::info!(
                    "rustedscreep offense: the sortie of {home} at {target}: the {} at ({}, {}) fell",
                    structure_name(kind),
                    at.x(),
                    at.y()
                ),
                SortieEvent::Lost {
                    home,
                    target,
                    lost,
                    left,
                } => log::info!(
                    "rustedscreep offense: the sortie of {home} at {target} lost {lost} member(s), {left} left"
                ),
            }
        }
    }

    /// The sorties, for the overlays (P12's `visuals`).
    pub fn sorties(&self) -> &Sorties {
        &self.sorties
    }

    /// `rustedscreep.sorties()` (P10.6, ADR-058): the settings, the last launch attempt's
    /// refusals while offense is on (each ranked target's it tried, best first: the first
    /// [`SHOWN`], then how many more and the last; or its one refusal when it tried none), then
    /// each sortie: home, target, shape, phase and since, members, the strike, the
    /// last verdict, and its record.
    pub fn sorties_summary(&self, cfg: &OffenseConfig, bcfg: &BreakerConfig) -> String {
        let mut out = format!(
            "rustedscreep sorties: offense {} | at most {} | {} out",
            if cfg.enabled { "on" } else { "off" },
            cfg.max_sorties,
            self.sorties.list().len()
        );
        // No launch is tried while offense is off (`sortie_optional`), so an earlier attempt's
        // refusals are stale then.
        if let Some(r) = self.sorties.last_refusal.filter(|_| cfg.enabled) {
            out.push_str(" | last launch: ");
            let tried = self.sorties.refusals();
            if tried.is_empty() {
                write_no_launch(&mut out, r);
            }
            for (i, &each) in tried.iter().take(SHOWN).enumerate() {
                if i > 0 {
                    out.push_str("; ");
                }
                write_no_launch(&mut out, each);
            }
            // The last refusal, which ended the attempt, is always shown.
            if tried.len() > SHOWN {
                let _ = write!(
                    out,
                    "; and {} more, the last ",
                    tried.len().saturating_sub(SHOWN)
                );
                write_no_launch(&mut out, r);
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
            if let Some(b) = s.breaker.as_deref() {
                write_breaker(&mut out, b);
            }
            let r = s.record;
            let _ = write!(out, ", charged {}", r.charged);
            // ADR-058 amendment 1: what the grant has not drawn yet (a rebuilt sortie has none).
            if let Some(left) = s.grant_left() {
                let _ = write!(out, " ({left} left)");
            }
            let _ = write!(
                out,
                ", {} lost, {} recycled, {} destroyed",
                r.lost, r.recycled, r.destroyed
            );
        }
        // P11.5 (ADR-065): the siege breakers' cap and cooldown, and their last launch attempt.
        let _ = write!(
            out,
            " | breakers: at most {}, {} ticks apart",
            bcfg.max_active, bcfg.cooldown_ticks
        );
        if let Some(r) = self.sorties.last_breaker_refusal.filter(|_| cfg.enabled) {
            out.push_str(", last launch: ");
            write_no_launch(&mut out, r);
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

    /// Whether the breakers' telemetry record (P11.6, ADR-066) should be requested now: as the
    /// ally list ([`Self::wants_allies`]), once a home reaches `offense.min_level`.
    pub fn wants_telemetry(&self, cfg: &OffenseConfig) -> bool {
        self.telemetry.state() == RecordState::Loading
            && self
                .core
                .homes()
                .iter()
                .any(|h| u32::from(h.level()) >= cfg.min_level)
    }

    /// No segment keeps the telemetry record: its reports live in the heap only.
    pub fn no_telemetry_record(&mut self) {
        self.telemetry.no_record();
    }

    /// The telemetry record's load finished, from `segment`. Returns whether it was used.
    pub fn telemetry_loaded(&mut self, segment: u8, frame: Result<Frame<'_>, LoadError>) -> bool {
        let frame = frame.and_then(|f| {
            f.header
                .expect(kind::TELEMETRY, telemetry::SCHEMA)
                .map_err(LoadError::Decode)
                .map(|()| f)
        });
        let load = match &frame {
            Ok(f) => RecordLoad::Payload(f.payload),
            Err(LoadError::Decode(DecodeError::Empty)) => RecordLoad::Empty,
            Err(LoadError::Unavailable { .. }) => RecordLoad::Unavailable,
            Err(_) => RecordLoad::Refused,
        };
        match (self.telemetry.loaded(load), &frame) {
            (Ok(()), Ok(f)) => {
                log::info!(
                    "rustedscreep offense: breaker telemetry loaded from segment {segment} ({} \
                     reports, written at {})",
                    self.telemetry.reports().len(),
                    f.header.written
                );
                true
            }
            (Ok(()), Err(_)) => true,
            (Err(_), Err(e @ LoadError::Unavailable { .. })) => {
                log::warn!(
                    "rustedscreep offense: the breaker telemetry in segment {segment} was not read \
                     ({e}); this global's reports are kept in the heap only"
                );
                false
            }
            (Err(why), _) => {
                log::warn!(
                    "rustedscreep offense: the breaker telemetry in segment {segment} was not used \
                     ({why:?}); it is written over with this global's reports"
                );
                false
            }
        }
    }

    /// Whether the telemetry record should be written now (a report added since the last write).
    pub fn take_telemetry_save(&mut self) -> bool {
        self.telemetry.take_save()
    }

    /// Appends the telemetry record's payload to `out`.
    pub fn telemetry_payload(&self, out: &mut Vec<u8>) {
        self.telemetry.payload(out);
    }

    /// The reports of the breakers' sorties that ended this tick (P11.6, ADR-066): each logged
    /// and added to the record.
    pub fn log_reports(&mut self) {
        for r in self.sorties.drain_reports() {
            if log::log_enabled!(log::Level::Info) {
                let mut line = String::new();
                write_report(&mut line, &r);
                log::info!("rustedscreep offense: {line}");
            }
            self.telemetry.add(r);
        }
    }

    /// `rustedscreep.telemetry()` (P11.6, ADR-066): the record's state, the reports' totals, then
    /// each report, newest first.
    pub fn telemetry_summary(&self) -> String {
        let t = &self.telemetry;
        let state = match t.state() {
            RecordState::Loading => "loading",
            RecordState::Kept => "kept",
            RecordState::NoRecord => "heap only",
            RecordState::Unavailable => "unread, heap only",
        };
        let n = t.totals();
        let mut out = format!(
            "rustedscreep telemetry: record {state} | {} breaker sorties: spent {} energy and {} \
             compounds, dealt {} hits ({} taken off as read), {} kills worth {}, {} died",
            n.sorties, n.energy, n.compounds, n.dealt, n.taken_off, n.kills, n.value, n.died
        );
        for r in t.reports().iter().rev() {
            out.push_str(" | ");
            write_report(&mut out, r);
        }
        out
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
        if self.statuses_at.is_none() {
            // The Optional `targets` job fills the homes; before its first run this global the
            // list is empty whatever the homes' levels.
            out.push_str(" | homes not read yet");
        } else if self.homes.is_empty() {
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

    /// `rustedscreep.breaker()` (P11.1, ADR-061): the best target and its home, then the siege
    /// breaker's plan for it from the atlas's counts ([`breaker::Intel`]) with no energy cap (the
    /// home's balance is shown beside it): the body, the boosts, a tick's fire, repair and dismantle
    /// at the post, the walk, the approach's loss, the expected time to kill (ETK) with every tower
    /// firing and the latest whatever the towers do, the survival and the ticks at the post, the
    /// minerals and the energy; or why none holds. The stock is the one `rustedscreep.boosts()` pools.
    pub fn breaker_summary(
        &self,
        labs: &Labs,
        cfg: &OffenseConfig,
        breaker_cfg: &BreakerConfig,
    ) -> String {
        let mut out = String::from("rustedscreep breaker: ");
        let Some(t) = self.targets.best() else {
            out.push_str("no target (rustedscreep.targets() says why)");
            return out;
        };
        let now = self.core.time();
        let _ = write!(
            out,
            "{} ({} towers, {} ramparts, seen {} ticks ago) from {}",
            t.room,
            t.towers,
            t.ramparts,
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
        let others: Vec<Stock> = rooms
            .iter()
            .filter(|r| r.name != t.home)
            .filter_map(|r| r.seen.filter(|s| s.terminal.is_some()).map(|s| s.stock))
            .collect();
        let pool = pooled(std::iter::once(&at_home).chain(others.iter()));
        let intel = breaker::Intel::new(t.towers, t.kind, t.ramparts, t.distance, cfg, breaker_cfg);
        let input = intel.input(
            home.capacity,
            u32::try_from(home.labs.len()).unwrap_or(u32::MAX),
            &pool,
            u64::MAX,
        );
        let p = match breaker::plan(&input, cfg, breaker_cfg) {
            Ok(p) => p,
            Err(why) => {
                let _ = write!(out, " | no plan: {}", why.as_str());
                return out;
            }
        };
        let _ = write!(
            out,
            " | T{} W{} M{} | boosts",
            p.body.count(Part::Tough),
            p.body.count(Part::Work),
            p.body.count(Part::Move)
        );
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
            " | a tick: fire {}, repair {}, dismantle {} | walk {}, approach loss {}, ETK {} ({} at the latest), survival ",
            p.fire, p.repair, p.dismantle, p.walk, p.approach_loss, p.etk, p.etk_latest
        );
        if p.survival == u32::MAX {
            out.push_str("no fire");
        } else {
            let _ = write!(out, "{}", p.survival);
        }
        let _ = write!(
            out,
            ", {} ticks at the post | minerals {}, energy {}",
            p.ticks, p.minerals, p.energy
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

/// One nuke event's log line.
fn log_nuke_event(e: NukeEvent) {
    if !log::log_enabled!(log::Level::Info) {
        return;
    }
    match e {
        NukeEvent::NotLaunched { home, target } => log::info!(
            "rustedscreep nukes: the launch from {home} at {target} did not happen (the nuker shows no nuke in flight)"
        ),
        NukeEvent::Refreshed {
            home,
            target,
            towers_left,
        } => log::info!(
            "rustedscreep nukes: {target} looked at again before the sortie booked for the nuke from {home}: {towers_left} towers left after the landing"
        ),
        NukeEvent::Launched {
            home,
            target,
            tile,
            lands,
            hit,
            towers_left,
            capped,
        } => log::info!(
            "rustedscreep nukes: {home} launches a nuke at {target} ({}, {}); it lands at tick {lands}, destroying {} towers, {} spawns and {} energy of structures, {towers_left} towers left{}",
            tile.x(),
            tile.y(),
            hit.towers,
            hit.spawns,
            hit.value,
            if capped {
                "; its owner's safe mode is barred for the sortie booked to arrive"
            } else {
                "; a sortie is booked to arrive"
            }
        ),
        NukeEvent::Refused {
            home,
            target,
            outcome,
        } => log::info!(
            "rustedscreep nukes: {home}'s launchNuke at {target} was refused: {}",
            outcome_text(outcome)
        ),
        NukeEvent::Passed { home, why } => {
            let mut text = String::new();
            write_no_nuke(&mut text, why);
            log::info!("rustedscreep nukes: {home} launches no nuke: {text}");
        }
        NukeEvent::Lost { home, lands } => log::info!(
            "rustedscreep nukes: the nuker of {home} has a nuke in flight landing at tick {lands}; looking for its target, and no squad crosses into a target until it is found"
        ),
        NukeEvent::Found {
            home,
            target,
            lands,
        } => log::info!(
            "rustedscreep nukes: the nuke from {home} landing at tick {lands} is found in {target}"
        ),
        NukeEvent::GaveUp { home, lands } => log::info!(
            "rustedscreep nukes: no nuke from {home} landing at tick {lands} was found in its targets in range (a new nuker's first cooldown looks like one)"
        ),
        NukeEvent::Landed {
            home,
            target,
            lands,
        } => match target {
            Some(t) => {
                log::info!(
                    "rustedscreep nukes: the nuke from {home} landed in {t} at tick {lands}"
                );
            }
            None => log::info!("rustedscreep nukes: the nuke from {home} landed at tick {lands}"),
        },
    }
}

/// A launch refusal as the console and the log print it.
fn write_no_launch(out: &mut String, r: NoLaunch) {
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
        NoLaunch::Unranked(room) => {
            let _ = write!(out, "{room}: a nuke's target, not ranked now");
        }
        NoLaunch::Early(room, lands) => {
            let _ = write!(
                out,
                "{room}: a sortie booked for the nuke landing at tick {lands}"
            );
        }
        NoLaunch::Lost => out.push_str("a nuke's target not found yet"),
        NoLaunch::Late(room, lands) => {
            let _ = write!(
                out,
                "{room}: too late for the safe mode the nuke landing at tick {lands} bars"
            );
        }
        NoLaunch::BreakersOff => out.push_str("breakers off"),
        NoLaunch::BreakersFull => out.push_str("as many breakers out as allowed"),
        NoLaunch::Cooldown(at) => {
            let _ = write!(out, "the breakers' cooldown ends at tick {at}");
        }
        NoLaunch::Boosting(home) => {
            let _ = write!(out, "{home}: another sortie stages or boosts there");
        }
    }
}

/// A siege breaker's state in the console (P11.5, ADR-065): its breach, its judgment before it
/// goes in when that failed, its survival rules' last judgment, and its kills.
fn write_breaker(out: &mut String, b: &BreakerRun) {
    let breach = match b.breach().state() {
        BreachState::Working => "working",
        BreachState::Waiting => "waiting for a whole read",
        BreachState::Done => "done",
        BreachState::NoWay => "no way",
    };
    let _ = write!(out, ", breach {breach}");
    if let Some(Err(why)) = b.ready {
        let _ = write!(out, ", not ready: {}", why.as_str());
    }
    if let Some(j) = b.judgment {
        let _ = write!(
            out,
            ", {} TOUGH hits left for {} ticks",
            j.tough, j.survival
        );
        if let Rules::Leave(why) = j.verdict {
            let _ = write!(out, ", leaves: {}", why.as_str());
        }
    }
    let _ = write!(out, ", {} kills", b.kills());
}

/// A breaker sortie's report (P11.6, ADR-066) as the log line and the console print it: how it
/// ended, its cost, the damage it dealt, what fell, and the plan's ETK and survival next to the
/// fight.
fn write_report(out: &mut String, r: &Report) {
    let _ = write!(
        out,
        "the breaker of {} at {} (ticks {} to {}) ends: {}",
        r.home,
        r.target,
        r.launched,
        r.ended,
        r.end.as_str()
    );
    if r.died {
        out.push_str(", died");
    }
    match r.spend {
        Some(s) => {
            let _ = write!(
                out,
                "; spent {} energy and {} compounds on {} TOUGH, {} WORK, {} MOVE",
                s.energy, s.compounds, s.tough, s.work, s.moves
            );
        }
        None => out.push_str("; its body was never read"),
    }
    match r.fight {
        Some(f) => {
            let _ = write!(
                out,
                "; dealt {} hits, {} taken off as read, in {} strikes over {} ticks in the room; \
                 {} kills worth {}, {} barriers broken",
                f.dealt, f.taken_off, f.strikes, f.ticks, r.kills, r.value, f.barriers
            );
            match f.first_kill {
                Some((ticks, strikes)) => {
                    let _ = write!(
                        out,
                        "; first kill after {strikes} strikes, {ticks} ticks in"
                    );
                }
                None => out.push_str("; no kill"),
            }
            let _ = write!(
                out,
                "; TOUGH hits {} to {}, hits {} to {}",
                f.tough_in, f.tough, f.hits_in, f.hits
            );
        }
        None => out.push_str("; it never fought in the room"),
    }
    match r.plan {
        Some(p) => {
            let _ = write!(
                out,
                "; planned ETK {} (at most {}) at {} dismantle a tick against {} repair, ",
                p.etk, p.etk_latest, p.dismantle, p.repair
            );
            if p.survival == u32::MAX {
                out.push_str("survival unbounded with no fire");
            } else {
                let _ = write!(
                    out,
                    "survival {} ticks under {} fire a tick",
                    p.survival, p.fire
                );
            }
        }
        None => out.push_str("; no plan (rebuilt after a reset)"),
    }
}

/// Why no nuke went out, as the console and the log print it.
fn write_no_nuke(out: &mut String, why: NoNuke) {
    match why {
        NoNuke::Off => out.push_str("offense or nukes off"),
        NoNuke::NotReady => out.push_str("no nuker ready"),
        NoNuke::NoTarget => out.push_str("no target in range needs one"),
        NoNuke::NoLook(room) => {
            let _ = write!(out, "{room}: no observer's look came back");
        }
        NoNuke::InFlight(room) => {
            let _ = write!(out, "{room}: a nuke already flies there");
        }
        NoNuke::NoHit(room) => {
            let _ = write!(out, "{room}: no landing destroys anything");
        }
        NoNuke::Unranked(room) => {
            let _ = write!(out, "{room}: not ranked now");
        }
        NoNuke::Unheld(room) => {
            let _ = write!(out, "{room}: no player holds it now");
        }
        NoNuke::Spared(room) => {
            let _ = write!(out, "{room}: an ally's, or the ally list not trusted");
        }
        NoNuke::Unseen(room) => {
            let _ = write!(out, "{room}: no own observer in range");
        }
        NoNuke::Refused(room) => {
            let _ = write!(out, "{room}: launchNuke refused");
        }
        NoNuke::Busy(room) => {
            let _ = write!(out, "{room}: a sortie is out there");
        }
        NoNuke::Closed(room, r) => {
            let _ = write!(out, "{room}: the sortie would not go after the landing (");
            write_no_launch(out, r);
            out.push(')');
        }
    }
}

/// An act outcome's text.
fn outcome_text(o: Outcome) -> &'static str {
    match o {
        Outcome::Ok => "OK",
        Outcome::Failed(code) => error_name(code),
        Outcome::Threw => "it threw",
        Outcome::Unknown => "an unknown code",
    }
}

/// Records a fault of the act step's nuke calls.
fn nuke_fault(
    sched: &mut Scheduler,
    cfg: &SchedulerConfig,
    snapshot: &Snapshot,
    what: &'static str,
    index: usize,
) {
    let record = FaultRecord {
        time: snapshot.tick.time,
        job: "nuke calls",
        fault: Fault::new(what, u32::try_from(index).unwrap_or(u32::MAX)),
    };
    sched.faults_mut().record(record, cfg);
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
