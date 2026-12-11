//! The WebAssembly (wasm) module of rustedscreep, a bot for Screeps: World: the bot's boundary with
//! the game. It is the only crate that uses `wasm-bindgen`, `js-sys`, or game-object APIs.
//!
//! The game calls the exported `loop` once per tick (one game turn), through the repository's
//! TypeScript loader, and the tick runs snapshot → decide → act:
//!
//! 1. the snapshot (JS → Rust, module `snapshot`) reads each game object once into
//!    `rustedscreep_core`'s tables, since every JS call costs CPU;
//! 2. `rustedscreep_core` decides, in the CPU tiers its scheduler allows by the bucket (the CPU the
//!    game banks from earlier ticks);
//! 3. the act layer (Rust → intents, module `act`) drops intents that would change nothing, checks
//!    the rest against the engine's table of which intents block which, and issues them in one batch.
//!
//! Around that it keeps what must survive a global reset (the game discarding the JS environment and
//! loading the code again) in RawMemory segments (`persist`), applies the runtime config (`config`),
//! runs the constants self-check (`consts_check`), in a `profiler` build measures CPU per subsystem
//! (`profiler`), and in a `visuals` build draws the debug overlays (`visuals`). The other exports, such as `schedulerSummary`, back the console commands
//! that the loader installs as `rustedscreep.*`. The crate's README lists them, with the segments it
//! uses and its features.

// No-panic rule for non-test code (.claude/rules/wasm-bot.md; lint names: VERIFICATION_LOG V83).
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::todo,
        clippy::unimplemented,
        clippy::unreachable
    )
)]

mod act;
#[cfg(feature = "act-test")]
mod act_test;
mod claim;
mod config;
mod consts_check;
mod defense;
mod factory;
mod labs;
mod logging;
mod market;
mod minerals;
mod movement;
mod offense;
mod opening;
mod operators;
mod persist;
mod pixels;
mod planner;
mod power;
mod profiler;
mod remote;
mod route;
mod scheduler;
mod scout;
mod sign;
mod snapshot;
mod spawn;
mod terminals;
mod visuals;

use std::cell::RefCell;

use rustedscreep_core::scheduler::{Scheduler, Tier};
use rustedscreep_core::snapshot::{SkipLog, Snapshot};
use wasm_bindgen::prelude::wasm_bindgen;

/// Everything the bot keeps between ticks. It lives in Rust memory only: a global reset (or a
/// re-instantiation by the loader) starts it empty, and the next tick rebuilds it.
#[derive(Default)]
struct State {
    /// The config in force: the active profile with the runtime overrides (P1.10).
    config: config::Runtime,
    snapshot: Snapshot,
    js: snapshot::JsWorld,
    skip_log: SkipLog,
    scheduler: Scheduler,
    act: act::Act,
    /// Movement (P2.1): grids, fields, detours, traffic, the console's move order.
    movement: movement::MovementGlue,
    /// The spawn queue (P2.3, P5.1): requests, the plan, the orders and the console's request.
    spawn: spawn::SpawnGlue,
    /// The RCL1–3 opening (P2.4): workers, their spawn requests, recovery and the watchdogs.
    opening: opening::OpeningGlue,
    /// The base planner (P4.3): each owned room's plan, built in the Optional tier.
    planner: planner::PlannerGlue,
    /// Remote mining (P6.2, ADR-029): the remote rooms, their creeps and their sites.
    remote: remote::RemoteGlue,
    /// The controller signer (ADR-030): its record, its trips and the next signer's plan.
    sign: sign::SignGlue,
    /// Scouting for expansion (P8.1, ADR-039): the atlas, the explorer and the observers.
    scout: scout::ScoutGlue,
    /// Claim scoring (P8.2, ADR-041): the ranking of the rooms to claim and their plan checks.
    claim: claim::ClaimGlue,
    /// Mineral mining (P9.1, ADR-044): each room's mineral miner and haulers.
    minerals: minerals::MineralsGlue,
    /// Lab reactions (P9.2, ADR-045): each room's lab roles, job, reactions and lab hauler.
    labs: labs::LabsGlue,
    /// The factory (P9.3, ADR-046): each room's job, batches, terminal bank and factory hauler.
    factory: factory::FactoryGlue,
    /// Terminal balancing (P9.4, ADR-047): the base minerals sent between the rooms' terminals.
    terminals: terminals::TerminalsGlue,
    market: market::Market,
    /// Power processing (P9.6, ADR-049): each room's power spawn, its calls, its spare energy from
    /// the haulers, and its power hauler.
    power: power::PowerGlue,
    /// Power creeps (P9.7, ADR-050): the account's operators, their levels, spawns, renews, casts
    /// and ops.
    operators: operators::OperatorsGlue,
    /// Pixels (P9.8, ADR-051): the calls from a full bucket and the Standard waiver after one.
    pixels: pixels::PixelsGlue,
    /// Offense (P10.1, ADR-053): the energy and CPU budgets every offense spend passes.
    offense: offense::OffenseGlue,
    /// Defense (P7): the threat assessment of hostile creeps in owned rooms (P7.1), the towers
    /// (P7.2), the safe-mode triggers (P7.4), the defenders (P7.5) and the remote defenders (P7.6).
    defense: defense::DefenseGlue,
    persist: persist::Persist,
    /// The constants self-check, once per global (P1.11).
    consts: consts_check::ConstsCheck,
    /// Zero-sized without the `profiler` feature.
    profiler: profiler::Profiler,
    /// The debug overlays (P12); zero-sized without the `visuals` feature.
    visuals: visuals::Visuals,
    #[cfg(feature = "act-test")]
    act_test: act_test::Script,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// Runs once per instance, when the loader instantiates it (wasm-bindgen's start function). A panic
/// then reports its message and a stack through `console.error`, which the loader routes; with
/// `panic = "abort"` the panic still ends in a trap that the loader recovers from (ADR-003). The
/// logger starts at the profile's level; a loaded override changes it a tick or two later.
#[wasm_bindgen(start)]
fn start() {
    console_error_panic_hook::set_once();
    logging::init(config::PROFILE.config.log.level);
}

/// Exported to JS as `loop`; the loader calls it once per tick: the snapshot, then the scheduler's
/// tick (its budget from the snapshot's tick context), in which the persistence loads run and jobs
/// queue intents (P2 onward; the console's `say` until then), then the act step, which issues them
/// in one batch, then the persistence writes and the active segments (`persist::Persist::flush`).
/// The tick runs on the config in force at its start (`cfg`, a copy): a record that loads during
/// the decide step takes effect on the next tick, except for the log level and the flush's limits.
/// A `profiler` build reads the CPU clock around each step (`profiler::Probe`); the flush falls in
/// its `end` span with the fault log. Other builds compile the probe out.
///
/// A JS exception inside the pass ends the call without unwinding, which would leave the state
/// borrowed. The loader treats that as a trap and replaces the instance (ADR-003), so the borrow
/// failing here would mean a loader bug. Then this throws instead of idling silently: the loader
/// logs one incident and replaces the instance. Nothing is borrowed when it throws.
#[wasm_bindgen(js_name = "loop")]
pub fn game_loop() {
    let borrowed = STATE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut state) => {
                let State {
                    config: runtime,
                    snapshot,
                    js,
                    skip_log,
                    scheduler: sched,
                    act,
                    movement,
                    spawn,
                    opening,
                    planner,
                    remote,
                    sign,
                    scout,
                    claim,
                    minerals,
                    labs,
                    factory,
                    terminals,
                    market,
                    power,
                    operators,
                    pixels,
                    offense,
                    defense,
                    persist,
                    consts,
                    profiler: prof,
                    visuals,
                    #[cfg(feature = "act-test")]
                    act_test,
                } = &mut *state;
                let mut probe = profiler::Probe::start();
                let cfg = *runtime.get();
                // Scouting's room reads (ADR-039) are Optional work; the snapshot comes before this
                // tick's budget, so they follow last tick's.
                let optional_last = sched
                    .last_tick()
                    .is_some_and(|r| r.budget.allows(Tier::Optional));
                snapshot::take(
                    snapshot,
                    js,
                    &cfg.cache,
                    &cfg.remote,
                    &cfg.upkeep,
                    &cfg.defense,
                    snapshot::IntelPass::new(scout.core(), &cfg.scout, optional_last),
                );
                // Movement's tick starts with the snapshot (no JS call); its room reads are jobs.
                movement.begin(snapshot, &cfg.movement, &cfg.cache, &cfg.sign);
                snapshot::log_skips(skip_log, snapshot, cfg.log.skip_window_ticks);
                probe.snapshot();
                act.begin(snapshot);
                spawn.begin(snapshot, &cfg.spawn, |room| opening.worker_body(room));
                opening.begin(snapshot, &mut movement.core);
                remote.begin(snapshot);
                minerals.begin(snapshot, &cfg.minerals);
                labs.begin(snapshot, &cfg.labs);
                factory.begin(snapshot);
                power.begin(snapshot);
                operators.begin(snapshot);
                terminals.begin(snapshot, &cfg.terminals);
                sign.begin(snapshot, &cfg.sign);
                scout.begin(snapshot, &cfg.scout);
                claim.begin(snapshot, &cfg.claim, sched.last_tick());
                // A claim the game refused (P8.3): the claimed room's atlas entry is read again.
                for &room in claim.expired() {
                    scout.expire(room, &cfg.scout);
                }
                // Critical: the threat assessment of the hostiles in owned rooms (P7.1), every tick
                // one stands there or a threat is open; bounded, so outside the scheduler's jobs.
                defense.begin(snapshot, js, &cfg.defense);
                // The signer's record (ADR-030) once a home sends signers and the overrides have
                // loaded (so one that turns it off holds from the start); with no segment for the
                // record, the tour starts at once.
                if runtime.overrides_loaded() && sign.wants_record(&cfg.sign) {
                    if persist.has_sign_segment() {
                        persist.request_sign_load();
                    } else {
                        sign.no_record();
                    }
                }
                // The atlas (ADR-039) the same way, once a home is scouted.
                if runtime.overrides_loaded() && scout.wants_record(&cfg.scout) {
                    if persist.has_atlas_segment() {
                        persist.request_atlas_load();
                    } else {
                        scout.no_record();
                    }
                }
                // The ally list (ADR-054) the same way, once a home reaches `offense.min_level`; no
                // offense target is ranked before it loads.
                if runtime.overrides_loaded() && offense.wants_allies(&cfg.offense) {
                    if persist.has_allies_segment() {
                        persist.request_allies_load();
                    } else {
                        offense.no_allies_record();
                    }
                }
                // The breakers' telemetry (P11.6, ADR-066) the same way; reports that end before
                // it loads follow the loaded ones.
                if runtime.overrides_loaded() && offense.wants_telemetry(&cfg.offense) {
                    if persist.has_telemetry_segment() {
                        persist.request_telemetry_load();
                    } else {
                        offense.no_telemetry_record();
                    }
                }
                // With no segment for the planner's record (ADR-027), plan from what stands at once.
                if !persist.has_planner_segment() {
                    planner.no_record();
                }
                planner.begin(snapshot, &movement.core, &cfg.planner);
                // P9.8 (ADR-051): after the bot's own pixel, Standard's bucket gate is waived while
                // the bucket refills (no JS call), except while an owned room has an open threat
                // (this tick's assessment, above). A pixel waits for the overrides to be in force
                // at a tick's start, so `pixels.enabled=false` in the record holds after a reset.
                let threat = defense.threats().open() > 0;
                let waive = pixels.begin(snapshot, &cfg.scheduler, &cfg.pixels, threat);
                // P10.1 (ADR-053): the offense budgets' tick (no JS call): the homes, the CPU share,
                // the last tick in the base load's mean, and the homes with an open threat.
                offense.begin(
                    snapshot,
                    sched.last_tick(),
                    defense.threats().open_rooms(),
                    &cfg.offense,
                );
                let overrides_in_force = runtime.overrides_loaded();
                let mut tick =
                    sched.begin_with(&snapshot.tick, &cfg.scheduler, scheduler::GameClock, waive);
                // Critical: the rooms movement needs before anything in them can move, first.
                movement.read_first(&mut tick, snapshot, js, &cfg.movement);
                // Critical: the towers' plan (P7.2), only in a room with a tower and a hostile or a
                // damaged own creep, counting the defenders (P7.5); then the safe-mode triggers
                // (P7.4), only in a room with a dangerous hostile.
                defense.plan_towers(&mut tick, snapshot, &cfg.defense);
                // Critical: the defenders' plan, their spawn requests (before the spawn plan) and
                // their shots and moves (P7.5), only with a hostile in an owned room or a defender.
                defense.plan_defenders(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    spawn.spawner_mut(),
                    &mut act.buffer,
                    &cfg.defense,
                    &cfg.movement,
                );
                // Critical: remote mining's rooms and spawn requests (P6.2; the requests only while the
                // Standard tier runs), before the spawn job, and its energy for the upgraders' budget,
                // before the upgrading job.
                {
                    let (hauling, upgrading) = opening.haul_parts();
                    remote.plan(
                        &mut tick,
                        snapshot,
                        &mut movement.core,
                        spawn.spawner_mut(),
                        hauling,
                        upgrading,
                        &cfg.remote,
                        &cfg.hauling,
                        &cfg.spawn,
                        &cfg.movement,
                    );
                }
                // Critical: the remote defenders' plan and requests (P7.6), after the remote plan
                // (this tick's threats) and before the spawn plan; only with a threatened room.
                defense.plan_remote(
                    &mut tick,
                    snapshot,
                    remote.core_mut(),
                    spawn.spawner_mut(),
                    &cfg.defense,
                );
                // P10.6 (ADR-058): Critical: the sorties' phases and their members' spawn requests,
                // before the spawn plan, and the labs' boost loads, before the labs' job.
                offense.plan_sorties(
                    &mut tick,
                    snapshot,
                    scout.core(),
                    labs.core(),
                    spawn.spawner_mut(),
                    overrides_in_force,
                    &cfg.offense,
                );
                labs.core_mut().set_boosts(offense.sortie_boosts());
                // P10.7 (ADR-059): Critical: the nukers' rooms, overflows, ghodium goals and the
                // ghodium hauler's request (only while the Standard tier runs), before the labs',
                // hauling and spawn plans.
                offense.plan_nukes(
                    &mut tick,
                    snapshot,
                    spawn.spawner_mut(),
                    &cfg.offense,
                    &cfg.nukes,
                );
                labs.core_mut().set_ghodium_goals(offense.ghodium_goals());
                // Critical (the user's "Critical in the fight"): the squads' moves, heals and
                // strikes, inside the offense CPU share; a sortie that does not fight acts only
                // while the Standard tier runs.
                offense.work_sorties(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    labs.core(),
                    &cfg,
                    &cfg.movement,
                );
                // Critical: the remote defenders' heals, shots and moves (P7.6).
                defense.work_remote(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.movement,
                );
                // Critical: mineral mining's plans and requests (P9.1, ADR-044; the requests only
                // while the Standard tier runs), before the spawn plan, and its creeps' bodies for
                // the upgraders' budget, before the upgrading job.
                {
                    let (_, upgrading) = opening.haul_parts();
                    minerals.plan(
                        &mut tick,
                        snapshot,
                        &mut movement.core,
                        spawn.spawner_mut(),
                        upgrading,
                        &cfg.minerals,
                        &cfg.hauling,
                        &cfg.movement,
                    );
                }
                // Critical: lab reactions' jobs and the lab hauler's request (P9.2, ADR-045; the
                // request only while the Standard tier runs), before the spawn plan, and its body
                // for the upgraders' budget, before the upgrading job.
                {
                    let (_, upgrading) = opening.haul_parts();
                    labs.plan(
                        &mut tick,
                        snapshot,
                        spawn.spawner_mut(),
                        upgrading,
                        &cfg.labs,
                    );
                }
                // Critical: the factory's jobs and the factory hauler's request (P9.3, ADR-046;
                // the request and the terminal's bank only while the Standard tier runs), before
                // the spawn plan, its upkeep for the upgraders' budget, before the upgrading job,
                // and the banks for the haulers, before the hauling job.
                {
                    let (hauling, upgrading) = opening.haul_parts();
                    factory.plan(
                        &mut tick,
                        snapshot,
                        spawn.spawner_mut(),
                        hauling,
                        upgrading,
                        &cfg.factory,
                    );
                }
                // The banks for the haulers, before the hauling job: the factory's, and the
                // terminals' whose send waits for its fee (P9.4, ADR-047).
                {
                    let standard = tick.allows(Tier::Standard);
                    let (hauling, _) = opening.haul_parts();
                    // P10.6: and the boosts' energy for a sortie's labs (ADR-058).
                    let sortie_banks = offense.sortie_banks();
                    // ADR-048 amendment 2: and the market's, for a deal's fee.
                    let market_banks = market.banks(snapshot, hauling, standard, &cfg.market);
                    let mut extra = Vec::new();
                    let other: &[_] = if sortie_banks.is_empty() && market_banks.is_empty() {
                        factory.banks()
                    } else {
                        extra.extend_from_slice(factory.banks());
                        extra.extend_from_slice(sortie_banks);
                        extra.extend_from_slice(market_banks);
                        &extra
                    };
                    let banks = terminals.banks(hauling, other, standard, &cfg.terminals);
                    opening.set_banks(banks);
                }
                // Critical: power processing's jobs and the power hauler's request (P9.6, ADR-049;
                // the request and the overflow only while the Standard tier runs), before the spawn
                // plan, its upkeep for the upgraders' budget, before the upgrading job, and the
                // power spawns that take the spare energy, before the hauling job.
                {
                    let (_, upgrading) = opening.haul_parts();
                    power.plan(
                        &mut tick,
                        snapshot,
                        spawn.spawner_mut(),
                        upgrading,
                        &cfg.power,
                    );
                }
                // P10.7: the nukers take what the power spawns leave (ADR-059).
                opening.set_overflows(offense.overflows(power.overflows()));
                // P10.1 (ADR-053): each home's yield for its offense share, and the share the
                // upgraders leave out while a sortie the home funded is out, before the upgrading
                // job.
                {
                    let (_, upgrading) = opening.haul_parts();
                    offense.plan(upgrading, &cfg.offense);
                }
                // Critical: the static miners (P3.1), the haulers (P3.3), the upgraders' plan
                // (P3.4), the opening's workers and their spawn requests (P2.4), then the spawn
                // plan, after the Critical jobs that request creeps (P2.3).
                opening.plan(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    spawn.spawner_mut(),
                    &mut act.buffer,
                    &cfg.opening,
                    &cfg.mining,
                    &cfg.links,
                    &cfg.repair,
                    &cfg.upkeep,
                    &cfg.hauling,
                    &cfg.upgrading,
                    &cfg.movement,
                    &cfg.spawn,
                );
                // Critical: the planned signer's request (ADR-030; only on a tick that runs the
                // Optional tier), before the spawn plan.
                sign.plan(&mut tick, spawn.spawner_mut(), &cfg.sign);
                // Critical: the explorer's request (ADR-039; only on a tick that runs the Optional
                // tier), before the spawn plan.
                scout.plan(&mut tick, spawn.spawner_mut(), &cfg.scout);
                // Critical: the claimer's request (P8.3, ADR-042; only on a tick that runs the
                // Optional tier, with the GCL read when due), before the spawn plan.
                claim.plan(&mut tick, spawn.spawner_mut(), &cfg.claim, &cfg.spawn);
                spawn.plan(&mut tick, snapshot);
                // Critical: an operator's walk to its power spawn and its renew, only on a tick one
                // is due (P9.7, ADR-050: a death waits 8 real hours to spawn again).
                operators.renew(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.power_creeps,
                    &cfg.movement,
                );
                // Standard: the persistence loads, then the opening's repairing, building and
                // upgrading, then the haulers' transfers into the controller container (P3.3), then
                // the upgraders' withdraws and upgrades (P3.4).
                persist.load(
                    &mut tick,
                    snapshot.tick.time,
                    runtime,
                    planner,
                    sign,
                    scout,
                    offense,
                );
                opening.work(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.movement,
                );
                // P7.3: the roads and ramparts next tick's snapshot reads for the repairers the
                // Standard work just ran (none on a tick it did not run).
                let (roads, ramparts) = opening.upkeep_reads();
                js.set_upkeep_reads(roads, ramparts);
                // Standard: the link sends (P3.2), from the `mining` job's rooms.
                opening.send_links(&mut tick, &cfg.links);
                // Standard: the remote creeps' work (P6.2).
                remote.work(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.remote,
                    &cfg.movement,
                );
                // Standard: the mineral miners' and haulers' work (P9.1).
                minerals.work(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.movement,
                );
                // Standard: the reactions and the lab hauler's work (P9.2).
                labs.work(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.labs,
                    &cfg.movement,
                );
                // Standard: the factory's batches and the factory hauler's work (P9.3).
                factory.work(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.factory,
                    &cfg.movement,
                );
                // Standard: the power spawns' calls and the power hauler's work (P9.6).
                power.work(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.power,
                    &cfg.movement,
                );
                // Standard: the ghodium hauler's work (P10.7, ADR-059).
                offense.work_nukes(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.nukes,
                    &cfg.movement,
                );
                // Standard: the operators' spawns, casts and ops trips (P9.7, ADR-050), after the
                // towers' plan, which says where the towers fight.
                operators.work(
                    &mut tick,
                    snapshot,
                    defense.towers(),
                    defense.threats(),
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.power_creeps,
                    &cfg.movement,
                );
                // Standard: terminal balancing's plan and the waiting fees (P9.4).
                terminals.work(&mut tick, &act.buffer, &cfg.terminals);
                // Standard: the claimer's walk and claim (P8.3).
                claim.work_claimer(
                    &mut tick,
                    snapshot,
                    scout.core(),
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.claim,
                    &cfg.scout,
                    &cfg.movement,
                );
                // Standard: the periodic room rescans, then the console's move order.
                movement.rescan(&mut tick, snapshot, js, &cfg.movement);
                movement.run_console(&mut tick, snapshot, &cfg.movement);
                // Optional: the account's power levels, on a tick the account was read (P9.7).
                operators.plan_account(&mut tick, snapshot, &cfg.power_creeps);
                // The constants self-check is an Optional job, after every Standard one. It logs with
                // the config in force after the loads (on a global's second loop the record loads in
                // this same step, and the check usually completes in it).
                consts.run(&mut tick, snapshot.tick.time, &runtime.get().log);
                // Optional: the base planner's steps (P4.3), then the placement from each room's
                // plan, or the interim container, link and extension placement (ADR-023, ADR-025,
                // ADR-024, ADR-020) where a room has none; after the self-check.
                planner.run(&mut tick, &cfg.planner);
                if planner.take_dirty() {
                    persist.planner_changed();
                }
                // P9.2 (ADR-045): the plan's labs only in the rooms that want them.
                opening.set_lab_rooms(labs.wants_labs());
                // P9.3 (ADR-046): the plan's factory only in the rooms that want one.
                opening.set_factory_rooms(factory.wants_factory());
                // P9.6 (ADR-049): the plan's power spawn only in the rooms that want one.
                opening.set_power_rooms(power.wants_power());
                // P10.7 (ADR-059): the plan's nuker also in the rooms that want one.
                opening.set_nuker_rooms(offense.wants_nuker());
                opening.place(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    planner,
                    &cfg.opening,
                    &cfg.mining,
                    &cfg.links,
                    &cfg.hauling,
                    &cfg.planner,
                    &cfg.movement,
                );
                // Optional: the remote rooms' ways and sites (P6.2).
                remote.place(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &cfg.remote,
                    &cfg.movement,
                );
                // Optional: the controller signer's work, or the next signer's plan (ADR-030).
                sign.work(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.sign,
                    &cfg.movement,
                );
                if sign.take_save(&cfg.sign) {
                    persist.sign_changed();
                }
                // Optional: the explorer's trips, then the observers' looks (ADR-039), a nuke's
                // look first (P10.7, asked by the last launch step).
                scout.set_priority(offense.nuke_looks());
                scout.work(
                    &mut tick,
                    snapshot,
                    &mut movement.core,
                    &mut act.buffer,
                    &cfg.scout,
                    &cfg.movement,
                );
                if scout.take_save(&cfg.scout) {
                    persist.atlas_changed();
                }
                // Optional: the claim ranking and its plan checks (ADR-041), with the claimed rooms'
                // plans and first spawn sites first (P8.3).
                claim.work(
                    &mut tick,
                    scout.core(),
                    &movement.core,
                    snapshot.tick.time,
                    &cfg.claim,
                    &cfg.scout,
                    &cfg.remote,
                    &cfg.planner,
                );
                // Optional: the offense targets' ranking (P10.2, ADR-054), when one is due.
                offense.work(&mut tick, scout.core(), snapshot.tick.time, &cfg.offense);
                // Optional: a sortie's launch and the verdicts (P10.6, ADR-058), inside the
                // offense CPU share.
                offense.sortie_optional(
                    &mut tick,
                    snapshot,
                    scout.core(),
                    labs.core(),
                    &mut movement.core,
                    &cfg.offense,
                    &cfg.nukes,
                    &cfg.breaker,
                    &cfg.scout,
                    &cfg.movement,
                );
                // An ally list edited on the console since the last tick is written (ADR-054).
                if offense.take_allies_save() {
                    persist.allies_changed();
                }
                act.queue_console_say(snapshot, tick.commit());
                #[cfg(feature = "act-test")]
                act_test.queue(&mut act.buffer, snapshot, tick.commit());
                // After every job: the traffic manager turns the tick's move requests into moves.
                movement.resolve(&mut tick, snapshot, &mut act.buffer, &cfg.movement);
                // Market work uses Optional CPU left after traffic resolution, once the config
                // record has loaded (ADR-048 amendment 1).
                market.work(
                    &mut tick,
                    snapshot,
                    js,
                    &act.buffer,
                    terminals.has_sends(),
                    overrides_in_force,
                    &cfg,
                );
                // Optional, in a `visuals` build only: the debug overlays (P12) of the sorties'
                // work above, once the config record has loaded, before the pixel job, which must
                // stay last.
                visuals.work(
                    &mut tick,
                    snapshot,
                    offense.sorties(),
                    &movement.core,
                    overrides_in_force,
                    &cfg,
                );
                // Optional: a pixel from a full bucket (P9.8, ADR-051), held while an owned room
                // has an open threat or a naive span runs; last, so it spends only what is left.
                pixels.work(&mut tick, snapshot, overrides_in_force, threat, &cfg);
                tick.finish();
                // P10.6: the sortie target rooms the next snapshot reads.
                offense.set_sortie_reads(js, snapshot, &cfg.offense);
                // P9.1: the rooms the next snapshot reads for their minerals.
                js.set_mineral_reads(minerals.reads(&cfg.minerals));
                // P9.2: the rooms the next snapshot reads for their labs.
                js.set_lab_reads(labs.reads(&cfg.labs));
                // P9.3: the rooms the next snapshot reads for their factory, or for their
                // terminal's energy alone.
                factory.set_reads(js, &cfg.factory);
                // ADR-048 amendment 2: and the market bank's terminal, for its energy alone.
                market.set_reads(js);
                // P9.4: the terminals the next snapshot reads for balancing, or for a fee.
                terminals.set_reads(js, &cfg.terminals);
                // P9.6: the rooms the next snapshot reads for their power.
                power.set_reads(js, opening.hauling(), &cfg.power);
                // P10.7: the rooms the next snapshot reads for their nuker and their nukes.
                offense.set_nuke_reads(js, opening.hauling(), &cfg.nukes);
                // P9.7: what the next snapshot reads for the operators.
                operators.set_reads(js, &cfg.power_creeps);
                opening.log_events();
                minerals.log_events();
                labs.log_events();
                factory.log_events(&cfg.factory);
                power.log_events();
                operators.log_events(js);
                remote.log_events(snapshot, js);
                sign.log_events(&cfg.sign);
                scout.log_events(&cfg.scout);
                claim.log_events(&cfg.claim);
                offense.log_events(scout.core());
                offense.log_sortie_events();
                // P11.6 (ADR-066): each breaker sortie that ended this tick, logged and kept; the
                // record is written on the flush below while the tick runs the Standard tier.
                offense.log_reports();
                if offense.take_telemetry_save() {
                    persist.telemetry_changed();
                }
                offense.log_nuke_events();
                defense.log_events(snapshot, js, &cfg.defense);
                probe.decide();
                // After the decide step: the scheduler reads the CPU clock no more (scheduler docs); the
                // profiler's readings from here on measure the act step outside the budget. The
                // `TickCpu` held `&mut Scheduler` until `finish`, so `act::issue` cannot run earlier.
                // Spawn orders go first, so the processor charges them before any creep intent.
                spawn.issue(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.spawn,
                );
                // Then the safe-mode calls (P7.4, ADR-035) and the towers' attacks and heals
                // (P7.2): defense before the rest.
                defense.issue_safe_mode(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.defense,
                );
                defense.issue_towers(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.defense,
                );
                // Then the observers' looks (ADR-039).
                scout.issue_looks(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.scout,
                );
                // Then the plan's destroys (ADR-026), the sites the placement picked (ADR-020,
                // ADR-023, ADR-024, P4.3), the link sends (P3.2), then the creep intents.
                opening.issue_destroys(snapshot, js, act.log_mut(), sched, &cfg.scheduler);
                opening.issue_sites(snapshot, js, act.log_mut(), sched, &cfg.scheduler);
                remote.issue_sites(snapshot, js, act.log_mut(), sched, &cfg.scheduler);
                claim.issue_sites(snapshot, js, act.log_mut(), sched, &cfg.scheduler);
                opening.issue_links(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.links,
                );
                // The lab reactions (P9.2, ADR-045).
                labs.issue(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.labs,
                );
                // The factory's batches (P9.3, ADR-046).
                factory.issue(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.factory,
                );
                // The sorties' boosts, recycles and fetches (P10.6, ADR-058); a member boosted is
                // read again next tick.
                for row in offense.issue_sorties(snapshot, js, act.log_mut(), sched, &cfg.scheduler)
                {
                    snapshot.creeps.forget_body(row);
                }
                // The terminals' sends (P9.4, ADR-047).
                terminals.issue(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.terminals,
                );
                // The power spawns' calls (P9.6, ADR-049).
                power.issue(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.power,
                );
                // The nukers' launches (P10.7, ADR-059).
                offense.issue_nukes(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.nukes,
                );
                // The operators' account calls (P9.7, ADR-050): create, upgrade and spawn.
                operators.issue(
                    snapshot,
                    js,
                    act.log_mut(),
                    sched,
                    &cfg.scheduler,
                    &cfg.power_creeps,
                );
                market.issue(snapshot.tick.time, act.log_mut(), sched, &cfg.scheduler);
                // The pixel call (P9.8, ADR-051), then its log lines.
                pixels.issue(snapshot.tick.time, act.log_mut(), sched, &cfg.scheduler);
                act::issue(act, snapshot, js, sched, &cfg.scheduler);
                movement.after_act(snapshot, act.refused_moves(), &cfg.movement);
                probe.act();
                // The naive guard (ADR-022), whatever the tier: it may end a naive span, whose record
                // the flush below writes when the tick runs the Standard tier.
                if runtime.naive_tick(snapshot.tick.time, snapshot.tick.bucket, cfg.cache.naive()) {
                    persist.config_changed();
                }
                let standard = sched
                    .last_tick()
                    .is_some_and(|r| r.budget.allows(Tier::Standard));
                persist.flush(
                    snapshot.tick.time,
                    standard,
                    runtime,
                    planner,
                    sign,
                    scout,
                    offense,
                );
                scheduler::log_faults(sched);
                if prof.finish(probe, &snapshot.tick, act.issues(), &cfg.scheduler) {
                    persist.keys_short();
                }
                true
            }
            Err(_) => false,
        })
        .unwrap_or(false);
    if !borrowed {
        wasm_bindgen::throw_str("rustedscreep: the bot state is unavailable or still borrowed");
    }
}

/// Exported to JS as `snapshotSummary`, for the `rustedscreep.snapshot()` console command: one line
/// with this tick's tick context, table sizes, handle churn and skipped objects.
#[wasm_bindgen(js_name = "snapshotSummary")]
pub fn snapshot_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => snapshot::summary(&state.snapshot, &state.js),
            Err(_) => String::from("rustedscreep snapshot: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep snapshot: state unavailable"))
}

/// Exported to JS as `schedulerSummary`, for the `rustedscreep.scheduler()` console command: one line
/// with the last tick's tier caps, what the scheduler did, and the fault counts.
#[wasm_bindgen(js_name = "schedulerSummary")]
pub fn scheduler_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => scheduler::summary(&state.scheduler, &state.snapshot.tick),
            Err(_) => String::from("rustedscreep scheduler: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep scheduler: state unavailable"))
}

/// Exported to JS as `actSummary`, for the `rustedscreep.act()` console command: one line with the
/// last tick's intent counts (queued, refused, blocked, issued and their results) and totals.
#[wasm_bindgen(js_name = "actSummary")]
pub fn act_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => act::summary(&state.act),
            Err(_) => String::from("rustedscreep act: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep act: state unavailable"))
}

/// Exported to JS as `movementSummary`, for the `rustedscreep.movement()` console command: one line
/// with the rooms, grid versions, cached fields, this tick's and the global's movement counters, and
/// the console's move order.
#[wasm_bindgen(js_name = "movementSummary")]
pub fn movement_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .movement
                .summary(&state.snapshot, &state.config.get().movement),
            Err(_) => String::from("rustedscreep movement: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep movement: state unavailable"))
}

/// Exported to JS as `moveTo`, for `rustedscreep.moveTo(room, x, y, range, from)`: from the next tick,
/// every own creep in `from` (`room` when omitted) without a request of its own walks to within
/// `range` (1 when omitted) of (x, y) in `room`, across rooms if need be (P2.2), until all of them
/// are in range on one tick. With no room it cancels the order.
#[wasm_bindgen(js_name = "moveTo")]
pub fn move_to(
    room: Option<String>,
    x: Option<u32>,
    y: Option<u32>,
    range: Option<u32>,
    from: Option<String>,
) -> String {
    STATE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut state) => {
                state
                    .movement
                    .set_order(room.as_deref(), (x, y, range), from.as_deref())
            }
            Err(_) => String::from("rustedscreep moveTo: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep moveTo: state unavailable"))
}

/// Exported to JS as `spawnerSummary`, for the `rustedscreep.spawner()` console command: one line
/// with each spawn room's energy and spawns, the last tick's requests and orders, totals since boot,
/// the last spawn and failure, the console's request and the own creeps by home and role.
#[wasm_bindgen(js_name = "spawnerSummary")]
pub fn spawner_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.spawn.summary(&state.snapshot),
            Err(_) => String::from("rustedscreep spawner: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep spawner: state unavailable"))
}

/// Exported to JS as `spawn`, for `rustedscreep.spawn(room, role)`: from the next tick, a spawn of
/// `room` spawns one creep of `role` (worker when omitted) of the room's planned body, once the
/// room holds its cost (P2.3); for an owned room without a spawn, a spawn room within
/// `spawn.help_range` whose capacity fits the body, on a tick that room starts full while the
/// Standard tier runs (P5.1). With no room it cancels the request.
#[wasm_bindgen(js_name = "spawn")]
pub fn spawn_request(room: Option<String>, role: Option<String>) -> String {
    STATE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut state) => state.spawn.set_console(room.as_deref(), role.as_deref()),
            Err(_) => String::from("rustedscreep spawn: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep spawn: state unavailable"))
}

/// Exported to JS as `openingSummary`, for the `rustedscreep.opening()` console command: one line
/// with each owned room's workers and tasks, its plan, its spawn request and its watchdog (P2.4).
#[wasm_bindgen(js_name = "openingSummary")]
pub fn opening_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.opening.summary(&state.snapshot),
            Err(_) => String::from("rustedscreep opening: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep opening: state unavailable"))
}

/// Exported to JS as `plannerSummary`, for the `rustedscreep.planner()` console command: one line
/// with each owned room's plan and its placement's last look, the totals since boot and the CPU
/// per planner phase (P4.3).
#[wasm_bindgen(js_name = "plannerSummary")]
pub fn planner_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.planner.summary(
                &state.snapshot,
                state.opening.placement(),
                &state.config.get().planner,
            ),
            Err(_) => String::from("rustedscreep planner: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep planner: state unavailable"))
}

/// Exported to JS as `signSummary`, for the `rustedscreep.sign()` console command: one line with
/// the signer's record, its trip, the next signer's plan and its counts (ADR-030).
#[wasm_bindgen(js_name = "signSummary")]
pub fn sign_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .sign
                .summary(&state.snapshot, &state.config.get().sign),
            Err(_) => String::from("rustedscreep sign: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep sign: state unavailable"))
}

/// Exported to JS as `scoutSummary`, for the `rustedscreep.scout()` console command: one line with
/// the atlas, the rooms due, the explorer and its trip, this tick's observer looks and the counts
/// since the global started (P8.1, ADR-039).
#[wasm_bindgen(js_name = "scoutSummary")]
pub fn scout_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .scout
                .summary(&state.snapshot, &state.config.get().scout),
            Err(_) => String::from("rustedscreep scout: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep scout: state unavailable"))
}

/// Exported to JS as `claimsSummary`, for the `rustedscreep.claims()` console command: one line with
/// the candidates' counts, why rooms were left out, the plan running, the best room, and the first
/// candidates with their terms (P8.2, ADR-041).
#[wasm_bindgen(js_name = "claimsSummary")]
pub fn claims_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .claim
                .summary(&state.config.get().claim, state.scout.core()),
            Err(_) => String::from("rustedscreep claims: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep claims: state unavailable"))
}

/// Exported to JS as `mineralsSummary`, for the `rustedscreep.minerals()` console command: one line
/// with each room's mining state, its last read, its plan, its creeps and its counters (P9.1,
/// ADR-044).
#[wasm_bindgen(js_name = "mineralsSummary")]
pub fn minerals_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .minerals
                .summary(&state.snapshot, &state.config.get().minerals),
            Err(_) => String::from("rustedscreep minerals: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep minerals: state unavailable"))
}

/// Exported to JS as `labsSummary`, for the `rustedscreep.labs()` console command: one line with
/// the targets and their goals, then each room's lab state, its last read, its roles, its job, its
/// hauler and its counters (P9.2, ADR-045).
#[wasm_bindgen(js_name = "labsSummary")]
pub fn labs_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .labs
                .summary(&state.snapshot, &state.config.get().labs),
            Err(_) => String::from("rustedscreep labs: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep labs: state unavailable"))
}

/// Exported to JS as `factorySummary`, for the `rustedscreep.factory()` console command: one line
/// with the settings and the pace, then each room's factory state, its last read, its job, its
/// hauler and its counters (P9.3, ADR-046).
#[wasm_bindgen(js_name = "factorySummary")]
pub fn factory_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .factory
                .summary(&state.snapshot, &state.config.get().factory),
            Err(_) => String::from("rustedscreep factory: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep factory: state unavailable"))
}

/// Exported to JS as `terminalsSummary`, for the `rustedscreep.terminals()` console command: one
/// line with the settings and the next plan, then each member's last read, the send it waits to
/// make and its counters (P9.4, ADR-047).
#[wasm_bindgen(js_name = "terminalsSummary")]
pub fn terminals_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .terminals
                .summary(&state.snapshot, &state.config.get().terminals),
            Err(_) => String::from("rustedscreep terminals: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep terminals: state unavailable"))
}

/// Exported to JS as `operatorsSummary`, for the `rustedscreep.operators()` console command (P9.7,
/// ADR-050): one line with the settings, the GPL and the free levels, then each operator's level,
/// powers, task, place, life, ops and counters.
#[wasm_bindgen(js_name = "operatorsSummary")]
pub fn operators_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.operators.summary(
                &state.snapshot,
                &state.js,
                &state.config.get().power_creeps,
            ),
            Err(_) => String::from("rustedscreep operators: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep operators: state unavailable"))
}

/// Exported to JS as `powerSummary`, for the `rustedscreep.power()` console command: one line
/// with the settings and the account's power level, then each room's power spawn state, its last
/// read, its hauler and its counters (P9.6, ADR-049).
#[wasm_bindgen(js_name = "powerSummary")]
pub fn power_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .power
                .summary(&state.snapshot, &state.config.get().power),
            Err(_) => String::from("rustedscreep power: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep power: state unavailable"))
}

/// Exported to JS as `pixelsSummary`, for the `rustedscreep.pixels()` console command (P9.8,
/// ADR-051): one line with the settings, the bucket, the account's pixels, the calls since boot
/// and the Standard waiver.
#[wasm_bindgen(js_name = "pixelsSummary")]
pub fn pixels_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .pixels
                .summary(&state.snapshot, &state.config.get().pixels),
            Err(_) => String::from("rustedscreep pixels: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep pixels: state unavailable"))
}

/// Exported to JS as `offenseSummary`, for the `rustedscreep.offense()` console command (P10.1,
/// ADR-053): one line with the switch, the CPU share and the launch cap, then per home its yield,
/// share, charges, and the first refusal a sortie would get now.
#[wasm_bindgen(js_name = "offenseSummary")]
pub fn offense_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.offense.summary(&state.config.get().offense),
            Err(_) => String::from("rustedscreep offense: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep offense: state unavailable"))
}

/// Exported to JS as `targetsSummary`, for the `rustedscreep.targets()` console command (P10.2,
/// ADR-054): one line with the last ranking, the ally list's state, the homes, the reasons rooms
/// were left out, and the first targets.
#[wasm_bindgen(js_name = "targetsSummary")]
pub fn targets_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .offense
                .targets_summary(state.scout.core(), &state.config.get().offense),
            Err(_) => String::from("rustedscreep targets: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep targets: state unavailable"))
}

/// Exported to JS as `boostsSummary`, for the `rustedscreep.boosts()` console command (P10.4,
/// ADR-056): one line with the best target, its home, the boost plan for it or why none holds, the
/// stock check, and the combat simulation's verdict on the plan (P10.5, ADR-057).
#[wasm_bindgen(js_name = "boostsSummary")]
pub fn boosts_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.offense.boosts_summary(
                state.labs.core(),
                state.scout.core(),
                &state.config.get().offense,
            ),
            Err(_) => String::from("rustedscreep boosts: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep boosts: state unavailable"))
}

/// Exported to JS as `breakerSummary`, for the `rustedscreep.breaker()` console command (P11.1,
/// ADR-061): one line with the best target, its home, and the siege breaker's plan for it from the
/// atlas's counts (body, boosts, ETK, survival, cost) or why none holds.
#[wasm_bindgen(js_name = "breakerSummary")]
pub fn breaker_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => {
                let config = state.config.get();
                state
                    .offense
                    .breaker_summary(state.labs.core(), &config.offense, &config.breaker)
            }
            Err(_) => String::from("rustedscreep breaker: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep breaker: state unavailable"))
}

/// Exported to JS as `sortiesSummary`, for the `rustedscreep.sorties()` console command (P10.6,
/// ADR-058): one line with the settings and the last launch attempt, then each sortie's home,
/// target, shape, phase, members, strike, verdict and record.
#[wasm_bindgen(js_name = "sortiesSummary")]
pub fn sorties_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => {
                let config = state.config.get();
                state
                    .offense
                    .sorties_summary(&config.offense, &config.breaker)
            }
            Err(_) => String::from("rustedscreep sorties: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep sorties: state unavailable"))
}

/// Exported to JS as `telemetrySummary`, for the `rustedscreep.telemetry()` console command (P11.6,
/// ADR-066): the breakers' telemetry record's state and totals, then each sortie's report, newest
/// first.
#[wasm_bindgen(js_name = "telemetrySummary")]
pub fn telemetry_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.offense.telemetry_summary(),
            Err(_) => String::from("rustedscreep telemetry: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep telemetry: state unavailable"))
}

/// Exported to JS as `nukesSummary`, for the `rustedscreep.nukes()` console command (P10.7,
/// ADR-059): the settings and the last launch attempt, each room's nuker, and each nuke in flight.
#[wasm_bindgen(js_name = "nukesSummary")]
pub fn nukes_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => {
                let cfg = state.config.get();
                state.offense.nukes_summary(&cfg.offense, &cfg.nukes)
            }
            Err(_) => String::from("rustedscreep nukes: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep nukes: state unavailable"))
}

/// Exported to JS as `allies`, for the `rustedscreep.allies(op, name)` console command (ADR-054):
/// with no `op` the ally list; `"add"` or `"remove"` a player's name (matched whatever its letter
/// case), or `"clear"`. An edit is written to its segment on the next tick that runs the Standard
/// tier.
#[wasm_bindgen(js_name = "allies")]
pub fn allies(op: Option<String>, name: Option<String>) -> String {
    STATE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut state) => state.offense.allies_command(op.as_deref(), name.as_deref()),
            Err(_) => String::from("rustedscreep allies: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep allies: state unavailable"))
}

/// The Optional market job's counters for the `rustedscreep.market()` console command.
#[wasm_bindgen(js_name = "marketSummary")]
pub fn market_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.market.summary(&state.config.get().market),
            Err(_) => String::from("rustedscreep market: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep market: state unavailable"))
}

/// Exported to JS as `remoteSummary`, for the `rustedscreep.remote()` console command: one line with
/// each owned home's candidate rooms, what the bot knows of them, the rooms it mines with their plan
/// and figures, their creeps, and the sites placed since boot (P6.2).
#[wasm_bindgen(js_name = "remoteSummary")]
pub fn remote_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state
                .remote
                .summary(&state.snapshot, &state.config.get().remote),
            Err(_) => String::from("rustedscreep remote: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep remote: state unavailable"))
}

/// Exported to JS as `profilerSummary`, for the `rustedscreep.profiler()` console command: one line
/// with the open window's CPU statistics, the act cost per call, the last loop, the last closed
/// window, the stats-segment writes and the cold loop. A build without the `profiler` feature says so.
#[wasm_bindgen(js_name = "profilerSummary")]
pub fn profiler_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => profiler::summary(
                &state.profiler,
                state.snapshot.tick.time,
                &state.config.get().scheduler,
            ),
            Err(_) => String::from("rustedscreep profiler: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep profiler: state unavailable"))
}

/// Exported to JS as `persistSummary`, for the `rustedscreep.persist()` console command: one line
/// with the active set, wanted loads, dirty records, the counts since boot and the self-test.
#[wasm_bindgen(js_name = "persistSummary")]
pub fn persist_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.persist.summary(),
            Err(_) => String::from("rustedscreep persist: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep persist: state unavailable"))
}

/// Exported to JS as `persistTest`, for the `rustedscreep.persistTest(bytes)` console command:
/// writes a test frame of `bytes` payload bytes (the largest that fits a segment when omitted) on
/// the next tick and reads it back through the segment manager (the P1 gate's live round trip).
#[wasm_bindgen(js_name = "persistTest")]
pub fn persist_test(bytes: Option<u32>) -> String {
    STATE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut state) => {
                let now = state.snapshot.tick.time;
                state.persist.request_test(bytes, now)
            }
            Err(_) => String::from("rustedscreep persist self-test: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep persist self-test: state unavailable"))
}

/// Exported to JS as `constsSummary`, for the `rustedscreep.consts()` console command: one line with
/// the constants self-check's phase and, once it is done, its counts, findings and known differences.
#[wasm_bindgen(js_name = "constsSummary")]
pub fn consts_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.consts.summary(),
            Err(_) => String::from("rustedscreep consts: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep consts: state unavailable"))
}

/// Exported to JS as `configSummary`, for the `rustedscreep.config()` console command: one line with
/// the profile, the stored record, the overrides and every overridable key with its value in force.
#[wasm_bindgen(js_name = "configSummary")]
pub fn config_summary() -> String {
    STATE
        .try_with(|cell| match cell.try_borrow() {
            Ok(state) => state.config.summary(state.persist.config_dirty()),
            Err(_) => String::from("rustedscreep config: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep config: state unavailable"))
}

/// A console change to the overrides: `change` runs on the config, and a change that took is
/// written to the config segment on the next tick that runs the Standard tier.
fn config_change(change: impl FnOnce(&mut config::Runtime) -> (String, bool)) -> String {
    STATE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut state) => {
                let (reply, changed) = change(&mut state.config);
                if changed {
                    state.persist.config_changed();
                }
                reply
            }
            Err(_) => String::from("rustedscreep config: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep config: state unavailable"))
}

/// Exported to JS as `configSet`, for `rustedscreep.configSet(key, value)`: overrides one field from
/// the next tick. A number outside the safe range is clamped; anything else invalid is refused.
#[wasm_bindgen(js_name = "configSet")]
pub fn config_set(key: &str, value: &str) -> String {
    config_change(|c| c.set(key, value))
}

/// Exported to JS as `configUnset`, for `rustedscreep.configUnset(key)`: the profile's value again.
#[wasm_bindgen(js_name = "configUnset")]
pub fn config_unset(key: &str) -> String {
    config_change(|c| c.unset(key))
}

/// Exported to JS as `configReset`, for `rustedscreep.configReset()`: removes every override.
#[wasm_bindgen(js_name = "configReset")]
pub fn config_reset() -> String {
    config_change(config::Runtime::reset)
}

/// Exported to JS as `queueSay`, for the `rustedscreep.say(text)` console command: every own creep
/// says `text` on the next tick (a free intent, V34), which checks the act path in game.
#[wasm_bindgen(js_name = "queueSay")]
pub fn queue_say(text: &str) -> String {
    STATE
        .try_with(|cell| match cell.try_borrow_mut() {
            Ok(mut state) => state.act.request_say(text),
            Err(_) => String::from("rustedscreep say: state busy"),
        })
        .unwrap_or_else(|_| String::from("rustedscreep say: state unavailable"))
}

/// Debug export for the loader's trap-recovery test (ADR-003; the P1 gate forces 10 traps in a row).
/// With `npm run build -- --features trap-test` it panics; otherwise it does nothing. It exists in every
/// build so the loader can import it statically, and the loader calls it only in a trap-test build.
#[wasm_bindgen(js_name = "trapTest")]
pub fn trap_test() {
    #[cfg(feature = "trap-test")]
    deliberate_panic();
}

#[cfg(feature = "trap-test")]
#[allow(
    clippy::panic,
    reason = "the trap-test export exists to panic on demand"
)]
fn deliberate_panic() {
    panic!("rustedscreep trap-test: deliberate panic");
}
