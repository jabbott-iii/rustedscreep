//! Offense (ROADMAP P10, SPEC §4a to §4c): the bot's attacks on other players' rooms.
//!
//! SPEC §4c asks that offense have "its own energy and CPU budget" and never starve the economy or
//! defense. ROADMAP P10 builds that budget first (P10.1, ADR-053), before any offense creep exists,
//! so that every later offense item (target selection, squads, boosts, the sortie's state machine,
//! and P11's siege breaker) spends only through it.
//!
//! # The three limits
//!
//! - **Energy** ([`OffenseBudget::launch`]). A home room (an owned room that pays for a sortie)
//!   may spend on offense at most `offense.income_pct` of its yield per creep life
//!   ([`CREEP_LIFE_TIME`](rustedscreep_consts::CREEP_LIFE_TIME) ticks): the energy that reaches
//!   its controller's stores, as the upgraders' plan counts it
//!   ([`crate::economy::UpgradePlan::delivered`]). The limit is a rolling window: the charges of
//!   the last creep life sum to at most that share. A sortie is charged its whole cost when it
//!   launches, and the launch hands out a [`Grant`] that its creeps' spawns (and, from P10.4, its
//!   boosts) draw from. While a sortie the home funded is staged or out, the upgraders' budget
//!   leaves its charge out ([`OffenseBudget::upkeep`], `economy::Upgrading::set_offense`), so the
//!   upgraders are sized to what offense leaves them and upgrading gives up only what the sorties
//!   out were charged (ADR-053 amendment 1).
//! - **CPU a tick** ([`OffenseBudget::share_mut`]). Offense work may spend at most
//!   `offense.cpu_pct` of `Game.cpu.limit` in one tick, on top of its tiers' caps, through
//!   [`crate::scheduler::Share`]. Each squad is one unit of its job, so the cap stops work between
//!   squads, never inside one: a squad moves whole or holds for the tick. The last squad run can
//!   take the tick's offense CPU past the share by its own cost.
//! - **CPU to launch** ([`OffenseBudget::check`]). A sortie launches only while the base load's
//!   mean ([`crate::scheduler::CpuLoad`]: each loop's CPU less its Optional work's) plus the
//!   sortie's estimated CPU a tick is at most `offense.launch_cpu_pct` of the limit, and the bucket
//!   holds at least `offense.bucket_min`.
//!
//! # Who comes first
//!
//! Offense creeps spawn at [`PRIORITY_OFFENSE`], below every economy and defense role. The spawn
//! queue never spends a room's energy around a request that waits for it
//! ([`crate::spawning::Spawner`]), so an offense creep spawns only once every other request the
//! room has is met. A home with an open threat funds nothing (defense first), and nothing is funded
//! while `offense.enabled` is off, the default (the user's choice, ADR-053).
//!
//! # Targets and allies
//!
//! [`Targets`] (P10.2, ADR-054) ranks the rooms of the atlas that other players hold, from what
//! the scouts last saw, and never ranks a room of a player on the ally list ([`Allies`], kept in
//! its own segment and edited from the console) or a room no attack could touch (an active safe
//! mode, a respawn area, or a novice area the home is outside of: from inside one, its rooms are
//! open, ADR-054 amendment 1). A sortie launches at the best one that goes (P10.6). The ally list
//! applies to offense only: the towers and defenders still fire at every hostile (the user's
//! "Offense only for now").
//!
//! # What a reset does
//!
//! The budgets, the ranking and the sorties are not persisted (the ally list is; a sortie's
//! members rebuild it by name). A global reset (the game
//! discarding the bot's JS heap) loses the charges, so each home counts as having spent its whole share at the reset: it funds no sortie
//! for one creep life after the tick it is first seen ([`Refusal::Opens`]). That fails closed: a
//! push to `main`, which resets the global, cannot hand out a fresh allowance. The base load's
//! mean starts again too, so no sortie launches before it holds `offense.cpu_mean_loops` loops.
//!
//! # Formations
//!
//! [`formation`] (P10.3, ADR-055) moves a squad's creeps as one: a duo (two creeps that walk as a
//! train), a quad (four creeps on a 2×2 block), and groups of them sent at one target. A formation
//! moves only on a tick when every member can (fatigue sync), and its members trade places to put
//! the attackers next to the target and a member about to die out of reach. [`heal`] decides which
//! member each healer heals: the one that carries the most loss first (ADR-055 amendment 1, the
//! user's "Most damaged first"), else in advance of the tick's damage. Both are pure functions that
//! the sorties call (below).
//!
//! # Boosts
//!
//! [`boosts`] (P10.4, ADR-056) sizes the squad a home sends at a target: a duo or a quad of
//! attackers and healers (the user's "Melee and healers"), from the target's tower count and the
//! rampart it must break in its life (amendment 1, the user's "Size the plan's attack"), with the
//! boosts that spend the fewest minerals of those that hold (the user's "Least that holds"); then
//! the check that every terminal together holds them ("Any terminal") and the home lab that boosts
//! each compound. A sortie's boost phase pauses the home's reactions to load the labs ("Pause
//! reactions", `economy::Labs::set_boosts`); `rustedscreep.boosts()` shows the plan for the best
//! target.
//!
//! # The combat simulation
//!
//! [`sim`] (P10.5, ADR-057) plays a squad against a target room tick by tick in the engine's order
//! (damage through TOUGH, then heals, then the strike on the structures under the towers' repair),
//! for every split of the towers between fire and repair, and keeps the worst. [`judge`] aborts a
//! sortie that destroys nothing in its ticks, or whose loss (the energy of the members it loses)
//! exceeds `offense.abort_loss_pct` of the value (the build cost) of what it destroys (the user's
//! "Loss against value"). Before a launch the battle comes from the atlas's counts at their worst;
//! a sortie judges again from a read of the target room. `rustedscreep.boosts()` shows the verdict.
//!
//! # The sorties
//!
//! [`sortie`] and [`sorties`] (P10.6, ADR-058) run a squad through stage, boost, approach, breach,
//! clear and leave ([`sortie::next`]), each phase with its exit and explicit aborts. A sortie
//! launches at the best target that plans, has its stock and is judged go, through the budget's
//! grant; its members (an attacker `a…` and a healer `b…`, remote roles whose names carry the home
//! and the target) spawn at [`PRIORITY_OFFENSE`], the home's labs boost them, they gather at a
//! rally in the room before the target and go in together, then break what is in the way and
//! strike the towers, the spawns, then the rest by build cost a hit (the user's "Towers, spawns,
//! value"). Every abort, and the clear, leaves: the members walk home and a spawn recycles each
//! (the user's "Leave and recycle"). A squad that fights in or next to its target room, or leaves
//! it, is Critical work (the user's "Critical in the fight"). After a reset the members' names
//! rebuild the sortie (the user's "Rebuild from names"). `rustedscreep.sorties()` shows them.
//!
//! # The nuker
//!
//! [`nukes`] (P10.7, ADR-059; optional in SPEC §4a) builds and fills a nuker in each home at RCL8
//! while offense is on (the user's "Once offense is on"), with the overflow energy the upgraders
//! cannot spend and ghodium the labs make after every boost compound ("Labs make it"). It launches
//! only at a ranked target in range that a sortie cannot take without it and can after the
//! landing, judged on an observer's look ("Where it opens a room"), aimed at the tile that destroys
//! the most towers, then spawns, then build cost ("Towers, spawns, value"). A sortie is booked to
//! arrive as it lands: it waits at the rally until the landing, which kills every creep in the
//! room, and fights inside the ticks the landing bars the owner's safe mode.
//!
//! # The siege breaker
//!
//! [`breaker`] (P11.1, ADR-061; SPEC §4b) sizes the siege breaker: one creep of TOUGH, then WORK,
//! then MOVE parts that dismantles an economy structure (`dismantle`, `DISMANTLE_POWER` hits a WORK
//! part) with no healer, since `heal` blocks `dismantle` (V44). [`breaker::plan`] picks the
//! boosts and the TOUGH count that hold against the worst the towers can do, each tick firing at it
//! or repairing its objective, with the fewest base minerals (the user's "Least that holds"), and
//! the MOVE parts that walk the route's road, plain and swamp steps within `breaker.route_slack_pct`
//! ("Route mix with slack"), or more where a slow step under fire costs too much. It reports the
//! expected time to kill (ETK) and the ticks the TOUGH parts last ("Kill, then the rules").
//! `rustedscreep.breaker()` shows the plan for the best target.
//!
//! [`breaker_target`] (P11.2, ADR-062) picks its target: the nearest economy structure by the cost
//! of the way from the breaker in the room grid's step costs (the user's "PathFinder cost model"),
//! each rampart or wall on the way costing its ticks to dismantle as plain steps and the target's
//! own hits left out ("The way only"); it keeps the target it has unless another's way costs
//! `breaker.retarget_pct` less ("Switch when much cheaper"), and lists what must fall on the way.
//!
//! [`breaker_breach`] (P11.3, ADR-063) runs the breaker's tick in its target room: it plans with
//! the targeting on each whole read of the room, strikes what must fall in order (a rampart before
//! what it shields), steps along the way once nothing that must fall stands on the next tile, and
//! strikes an economy structure in reach in passing while it walks (the user's "Economy in
//! reach"). After `breaker.stuck_ticks` failed steps into one tile it plans around that tile ("Wait,
//! then go around"). It names what each partial read must hold, so a fall is seen the tick after.
//!
//! [`breaker_survival`] (P11.4, ADR-064) judges each of those ticks whether the breaker stays or
//! leaves for good, to be recycled at home (the user's "Leave and recycle"). It leaves with no WORK
//! part left, once its TOUGH parts' hits are spent, after `breaker.payoff_ticks` ticks of strikes
//! that took no hits off ("Stalled strikes"), or when the body solver's bound, run from where it
//! stands against the worst the towers can do, says its TOUGH hits or its life run out before the
//! target falls ("Worst defender"). Fire the towers cannot account for joins that bound. After a
//! kill it starts the next target only with a reserve held back: the walk out of the room under
//! every tower's fire, plus `breaker.no_regrets_pct` of it ("Reserve after the kill").
//!
//! [`sorties`] launches and runs the breaker (P11.5, ADR-065, SPEC §4b's launch controller). A
//! breaker is a sortie of one creep `z…` (the user's "Sortie shape, own cap"): it spawns, boosts,
//! walks and leaves through the squads' phases, under its own cap `breaker.max_active` (0 turns
//! breakers off) and outside `offense.max_sorties`. At most one sortie of either kind holds a
//! target room. A launch attempt that launches no squad tries a breaker once
//! `breaker.cooldown_ticks` have passed since the last breaker's launch, or since the global
//! began: down the ranking, the first target whose plan from the atlas fits the home's energy
//! balance and the terminals' stock, that the budget allows (with its energy reserve and
//! `offense.bucket_min`, the healthy bucket), and that has a way. Before it goes in, the body
//! solver's bound for the body it has now must still hold; in the room, an armed hostile creep or
//! a hostile power creep at its entry turns it back, and then the breach and the survival rules
//! run each tick until it leaves the way it came. After a reset its name rebuilds it, and it plans
//! again from its body as it is (the user's "Rebuild, finish, leave").
//!
//! [`telemetry`] (P11.6, ADR-066, SPEC §4b's telemetry) reports each breaker sortie when it ends:
//! what its body cost in energy and compounds, against the damage it dealt (the dismantle of its
//! strikes, and the hits they took off as the next read showed: the user's "Read and gross") and
//! what fell, with the body solver's predicted ETK and survival next to what happened. The last 16
//! reports are kept in their own segment, so they outlast resets, for the user to tune the
//! cooldown and the solver by hand (the user's "By hand"); `rustedscreep.telemetry()` shows them.

pub mod allies;
pub mod boosts;
#[cfg(test)]
mod boosts_tests;
pub mod breaker;
pub mod breaker_breach;
#[cfg(test)]
mod breaker_breach_tests;
pub mod breaker_survival;
#[cfg(test)]
mod breaker_survival_tests;
pub mod breaker_target;
#[cfg(test)]
mod breaker_target_tests;
#[cfg(test)]
mod breaker_tests;
mod budget;
#[cfg(test)]
mod budget_tests;
pub mod formation;
#[cfg(test)]
mod formation_tests;
pub mod heal;
pub mod nukes;
#[cfg(test)]
mod nukes_tests;
pub mod sim;
#[cfg(test)]
mod sim_tests;
pub mod sortie;
#[cfg(test)]
mod sortie_tests;
pub mod sorties;
#[cfg(test)]
mod sorties_breaker_tests;
#[cfg(test)]
mod sorties_squad_tests;
pub mod targets;
#[cfg(test)]
mod targets_tests;
pub mod telemetry;
#[cfg(test)]
mod telemetry_tests;

pub use allies::{Allies, AllyError, AllyState};

use rustedscreep_consts::StructureType;

/// A structure type's name for a log line or a drawing (P12's combat logs and `visuals`): the
/// game's own name in words, such as `power spawn` for `STRUCTURE_POWER_SPAWN`.
pub fn structure_name(kind: StructureType) -> &'static str {
    match kind {
        StructureType::Spawn => "spawn",
        StructureType::Extension => "extension",
        StructureType::Road => "road",
        StructureType::Wall => "wall",
        StructureType::Rampart => "rampart",
        StructureType::KeeperLair => "keeper lair",
        StructureType::Portal => "portal",
        StructureType::Controller => "controller",
        StructureType::Link => "link",
        StructureType::Storage => "storage",
        StructureType::Tower => "tower",
        StructureType::Observer => "observer",
        StructureType::PowerBank => "power bank",
        StructureType::PowerSpawn => "power spawn",
        StructureType::Extractor => "extractor",
        StructureType::Lab => "lab",
        StructureType::Terminal => "terminal",
        StructureType::Container => "container",
        StructureType::Nuker => "nuker",
        StructureType::Factory => "factory",
        StructureType::InvaderCore => "invader core",
        _ => "structure",
    }
}
pub use boosts::{
    Boosts, Breach, Fetch, LabLoad, Load, NoPlan, PlanInput, Shape, SquadPlan, StockCheck,
    assign_labs, breach_for, breach_ticks, check_stock, home_stock, plan, pooled,
};
pub use budget::{Grant, Home, OffenseBudget, Refusal};
pub use formation::{
    Gait, Hold, MAX_MEMBERS, Member, Moves, Step, duo_step, exposure, facing, group_holds, pace,
    quad_anchor, quad_regroup, quad_step, rearrange,
};
pub use heal::{HealOrder, HealPlan, plan_heals};
pub use nukes::{
    Cover, Flight, Hit, LaunchOrder, Look, LookKind, NoNuke, NukeEvent, NukerRoom, Nukes,
};
pub use sim::{
    AT_HAND, Aim, Battle, Defense, Fighter, Objective, Outcome, PlanSquad, SimTower, Verdict, Why,
    aims, intel_objectives, intel_ticks, judge,
};
pub use targets::{Skip, Target, TargetEvent, TargetHome, TargetKind, Targets};

/// The spawn priority of every offense creep: below every economy and defense role, the lowest of
/// which is the power hauler's 62 (`economy::PRIORITY_POWER_HAULER`), and below the signer's 70
/// and the explorer's 72 (SPEC §4b: "below economy and defense").
pub const PRIORITY_OFFENSE: u8 = 60;
