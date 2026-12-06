//! The siege breaker's body solver (ROADMAP P11.1, SPEC §4b, ADR-061): the body and boosts of one
//! heavily armored creep that dismantles an enemy economy structure, sized from the towers it meets
//! and the route it walks, with its expected time to kill (ETK) the objective and its expected
//! survival. Pure Rust: `rustedscreep.breaker()` shows the plan for the best target, P11.5's
//! launch controller plans each breaker with it, and [`holds_now`] checks a breaker's body as it is
//! before it goes in (ADR-065, [`super::sorties`]).
//!
//! # What a breaker is
//!
//! One creep of TOUGH parts, then WORK parts, then MOVE parts (SPEC §4b). It stands next to its
//! objective and calls `dismantle`, which takes `DISMANTLE_POWER` hits a live WORK part, times the
//! WORK boost's `dismantle` multiplier (V316, V537); a rampart on the objective's tile takes the hit
//! first (V520). It has no HEAL part, and it could not heal while it dismantles anyway: `heal`
//! blocks `dismantle` on the same creep (V44, V56). So nothing undoes the towers' damage.
//!
//! Damage takes the front parts' hits first (V283), so with the TOUGH parts in front the WORK and
//! MOVE parts keep all their hits until the TOUGH parts' are gone. A boosted TOUGH part takes only
//! its compound's damage ratio of what reaches it (V287). The breaker's **survival** is how many
//! ticks its TOUGH parts take the fire before a WORK part loses hits.
//!
//! # What the towers do
//!
//! Each tower acts once a tick (V536): it fires at the breaker, or it repairs a structure, such as
//! the one the breaker dismantles (V534, capped at the structure's maximum). Fire and repair fall
//! off with range the same way (V239, V533). Fire wears the breaker down, and repair slows the
//! kill. The solver takes each tower's fire on the post and repair on the objective
//! ([`TowerFire`]), times `offense.fire_margin_pct` as the squads' plans do (ADR-056). The server
//! runs one player's intents at a time, in an order the bot does not set (V179), so a tick's
//! repair can land before or after the breaker's `dismantle`.
//!
//! A defender chooses each tower's action every tick, so the solver bounds the worst it can do
//! rather than trying strategies. Most of what follows starts from the objective's **hits to
//! strike** (`standing_hits`): its hits, plus what the towers could restore while the breaker
//! walks in (up to each structure's maximum), plus one tick's `dismantle` for each structure before
//! the last (the most a kill can waste of the tick it lands on). If the objective still stands
//! after `n` ticks at the post, the towers must have restored more than `n × dismantle − hits to
//! strike` over those ticks, whatever the order of the intents and whichever structures they
//! repaired. A plan **holds** when:
//! 1. the objective falls within the breaker's ticks at its post (`CREEP_LIFE_TIME` less its walk)
//!    whatever the towers do. The latest it can fall is the earlier of two bounds
//!    (`latest_standing`, ADR-061 amendment 1):
//!    - **By the hits to strike.** The towers restore at most every tower's repair a tick, so the
//!      objective stands at most `(hits to strike − 1) / (dismantle − every tower's repair)` ticks.
//!    - **By the order** ([`latest_fall`]). The server runs one player's intents at a time (V179),
//!      so in a tick every tower's repair lands on the same side of the breaker's `dismantle`:
//!      before it or after it. Each structure in turn takes every tower's repair, in the slower of
//!      the two orders each tick, as the squads' combat simulation plays it ([`breach_ticks`],
//!      ADR-057 amendment 1). It starts from the most hits it can have when first struck: its hits,
//!      plus every tower's repair over the approach and over the ticks the structures before it
//!      stand, up to its maximum. Less repair, fewer hits, or the other order on any tick never has
//!      a structure fall later, since each tick's remainder and the test for a kill are monotone in
//!      both (the combat simulation's module docs, step 4), so no defender keeps it standing
//!      longer. This bound is the earlier when a repair before the strike would be capped at a
//!      structure's maximum and partly wasted, and when a kill wastes less than the whole tick's
//!      `dismantle` the hits to strike count for it.
//!
//!    With `dismantle` no more than every tower's repair nothing bounds it, unless each structure
//!    falls on the first tick it is struck; and
//! 2. the TOUGH parts, after the approach, take the most fire any defender can land before the
//!    tick the objective falls, with the WORK parts whole. That tick's `dismantle` runs before its
//!    fire lands on the creep (V278: every intent runs before a creep's damage is applied), so only
//!    the ticks before it count.
//!
//! For condition 2: each tower-tick of repair gives up that tower's fire, so if the objective
//! stands after `n` ticks the most fire the towers can have landed is every tower firing every
//! tick, less the least fire that restoring `n × dismantle − hits to strike` costs: repair from the
//! towers with the most repair for their fire first, fractions of a tower-tick allowed, which no
//! real defender beats (`worst_loss`). Before rounding, that bound is piecewise linear and
//! concave in `n`, so its largest value on the whole ticks lies next to the end of a piece. The
//! solver checks it there, from `n` = 0 to condition 1's latest, rounded up.
//!
//! The approach is under every tower's fire. A defender could instead repair the objective while
//! the breaker walks in, which counts for a structure below its maximum (a rampart, most often), so
//! the hits to strike add what every tower would restore over the approach's ticks, while the
//! approach keeps its full fire. No defender can do both, so together they are a safe bound. The
//! objective's hits are the input's as the approach starts ([`BreakerInput::objective`]): repair
//! while the breaker is still out of the towers' reach costs them no fire, so a plan from an
//! earlier read holds only if the caller counts it. A played test checks the bound
//! against defenders that switch at random from tick to tick between fire and repair, the
//! structure repaired, and the order of the intents (one order a tick for all of the towers, V179).
//!
//! # Damage through TOUGH
//!
//! A tick's fire `D` costs the TOUGH parts `ceil(D × ratio)` hits ([`tough_loss`]), the ratio 1
//! unboosted. The engine saves `D × (1 − ratio)` and rounds the saving once (V287), so the true
//! loss is within one hit of `D × ratio`, and the ceiling bounds it from above. While the TOUGH
//! hits left before a tick cover `ceil(D × ratio)`, the TOUGH parts absorb the whole tick and the
//! creep loses no more than that. So under a steady fire the WORK parts stay whole for
//! `floor(left / ceil(D × ratio))` ticks ([`survival_ticks`], the plan's survival under every
//! tower's fire); under any fire, while the sum of each tick's `ceil(D × ratio)`, at most `ratio ×`
//! the total fire plus one hit a tick, stays within the TOUGH hits.
//!
//! # The body
//!
//! A boost set is one compound or none for each of TOUGH (its damage ratio), WORK (its `dismantle`
//! multiplier) and MOVE (its `fatigue` multiplier): 64 sets. For each set the TOUGH count is the
//! least that holds (the SPEC's "the TOUGH count that lets the creep survive long enough to destroy
//! its objective"), and the WORK count is the most that fits beside it with its MOVE parts, within
//! `MAX_CREEP_SIZE` and the home's energy capacity.
//!
//! The MOVE count comes from the route (the user's "Route mix with slack"): the fewest MOVE parts
//! whose walk of the route's road, plain and swamp steps takes at most its steps × (100 +
//! `breaker.route_slack_pct`) / 100 ticks ([`moves_for_route`]). A step on ground of cost `c` takes
//! `max(1, ceil(weight × c / (MOVE_POWER × moves × boost)))` ticks ([`step_ticks`]; V54, V55), the
//! weight being every TOUGH and WORK part (a dead part still weighs, V284). A route mostly of
//! roads may then walk its plains at half speed, and a slow step under fire costs TOUGH hits: so
//! when that body does not hold and a step under fire takes more than one tick, the solver tries
//! one MOVE part more at a time, each with the most WORK parts that still fit, until every such
//! step takes one tick.
//!
//! The approach is the steps under fire up to and including the step onto the post. The ticks the
//! last step's fatigue holds the breaker on the post count as approach, with no dismantle, though
//! the breaker could already strike: a small error toward heavier plans.
//!
//! # Which plan
//!
//! Of the sets that hold, the plan keeps the one with the fewest base minerals
//! ([`super::boosts::base_minerals`]), then the earliest fall in the worst case (the walk plus the
//! latest the objective can fall whatever the towers do), then the least energy (the user's "Least
//! that holds"). A boosted part takes `LAB_BOOST_MINERAL` of its compound and `LAB_BOOST_ENERGY`;
//! each compound is one lab's load. When no set holds, [`NoPlan`] names the limit, in the squads' order.
//!
//! The search compares, for each set, only its least TOUGH count that holds, with the most WORK
//! parts that fit (and the MOVE parts above). A body with fewer WORK parts at the same TOUGH count
//! is tried only through a MOVE part more, so a set that would hold with fewer WORK parts and
//! fewer minerals, or with less of a WORK compound the stock is short of, can be missed: the
//! squads' plans have the same limit ([`super::boosts`]).
//!
//! Survival covers the approach and the kill (the user's "Kill, then the rules"): P11.4's retreat
//! rules decide what follows.
//!
//! # Before a launch
//!
//! The atlas counts a target's towers and ramparts, not where they stand. [`Intel`] builds the
//! input a plan from it uses, a guess from the counts: every tower within `TOWER_OPTIMAL_RANGE` of
//! the post and of the objective (their worst), `breaker.intel_approach_steps` plain steps under
//! every tower's fire, `distance × ROOM_SIZE` plain steps of route (the squads' walk,
//! [`super::sim::intel_ticks`]), and the counted rampart ([`breach_for`]) then a spawn
//! (`SPAWN_HITS`), or a container (`CONTAINER_HITS`) in a reserved room. A swamp approach, a
//! storage as the objective, or walls (not counted) would each be worse.
//!
//! At the default settings this guess plans only against a target of one tower and no counted
//! rampart, and only with compounds. Two towers' fire on the approach takes more TOUGH hits than a
//! body that walks plains at full speed can carry, and a counted rampart (`offense.rampart_hits`)
//! takes hundreds of ticks to dismantle, far more than the TOUGH parts last. P11.2's targeting,
//! from a read of the room, gives the real approach and objective.
//!
//! # What the model leaves out
//!
//! Only towers fight back. A power creep's `PWR_FORTIFY` makes a rampart take no damage while it
//! lasts (V519), and its `PWR_OPERATE_TOWER` raises a tower's power up to 1.5 times (V467), more
//! than the margin's 1.25. Defender creeps can repair or rebuild the objective, or attack, with no
//! tower count to bound them. P11.5's launch controller must check these from a read of the room.

use std::cmp::Reverse;

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    Boost, CONTAINER_HITS, CREEP_LIFE_TIME, DISMANTLE_POWER, LAB_BOOST_ENERGY, LAB_BOOST_MINERAL,
    LAB_ENERGY_CAPACITY, LAB_MINERAL_CAPACITY, MAX_CREEP_SIZE, MOVE_COST_PLAIN, MOVE_COST_ROAD,
    MOVE_COST_SWAMP, MOVE_POWER, Part, ROOM_SIZE, ResourceType, SPAWN_HITS, TOWER_POWER_ATTACK,
    TOWER_POWER_REPAIR,
};

use super::boosts::{
    Breach, Limits, Load, NoPlan, Stock, base_minerals, breach_for, breach_ticks, build,
    compounds_for, multiplier, tough_ratio,
};
use super::breaker_survival::{Breaker, Why};
use super::sim::MAX_TOWERS;
use super::targets::TargetKind;
use crate::config::{BreakerConfig, OffenseConfig};
use crate::defense::tower_amount;
use crate::snapshot::{LAB_RESOURCES, lab_resource};
use crate::spawning::Body;

/// Most parts a body holds (`MAX_CREEP_SIZE`, V170).
const MAX_PARTS: usize = MAX_CREEP_SIZE as usize;

/// The most approach steps an input from the atlas holds: one room's width.
pub const MAX_APPROACH: usize = ROOM_SIZE as usize;

/// The damage ratio of an unboosted TOUGH part, in hundredths: it reduces nothing (V279).
const UNBOOSTED_RATIO: u32 = 100;

/// One tower as the breaker meets it, before the margin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TowerFire {
    /// Its damage on the breaker at its post, a tick. Unit: hit points.
    pub fire: u32,
    /// Its repair on the objective, a tick: on an objective of more than one tile (a wall in the
    /// way, then the structure), the most it repairs on any of them. Unit: hit points.
    pub repair: u32,
}

impl TowerFire {
    /// A tower within `TOWER_OPTIMAL_RANGE` of the post and the objective: the worst a count
    /// allows (V239, V533).
    pub const AT_HAND: Self = Self {
        fire: TOWER_POWER_ATTACK,
        repair: TOWER_POWER_REPAIR,
    };

    /// A tower at Chebyshev range `to_post` from the post and `to_objective` from the objective.
    ///
    /// Uses: rustedscreep_consts::{TOWER_POWER_ATTACK, TOWER_POWER_REPAIR} through
    /// [`tower_amount`] (V239, V533).
    pub fn at(to_post: u32, to_objective: u32) -> Self {
        Self {
            fire: tower_amount(TOWER_POWER_ATTACK, to_post),
            repair: tower_amount(TOWER_POWER_REPAIR, to_objective),
        }
    }
}

/// The ground of one step, for its fatigue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    Road,
    Plain,
    Swamp,
}

impl Ground {
    /// The fatigue a part of weight adds on a step onto this ground (V54).
    ///
    /// Uses: rustedscreep_consts::{MOVE_COST_ROAD, MOVE_COST_PLAIN, MOVE_COST_SWAMP}.
    pub const fn cost(self) -> u32 {
        match self {
            Self::Road => MOVE_COST_ROAD,
            Self::Plain => MOVE_COST_PLAIN,
            Self::Swamp => MOVE_COST_SWAMP,
        }
    }
}

/// The route from the home's spawn to the breaker's post, the approach included, as its steps on
/// each ground. Unit: steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Route {
    pub road: u32,
    pub plain: u32,
    pub swamp: u32,
}

impl Route {
    /// Unit: steps.
    pub fn steps(&self) -> u32 {
        self.road
            .saturating_add(self.plain)
            .saturating_add(self.swamp)
    }

    /// The ticks the walk takes for a body of `weight` parts that weigh, `moves` MOVE parts and
    /// the MOVE boost `mult` ([`step_ticks`] on each step). Unit: ticks.
    ///
    /// Uses: rustedscreep_consts::{MOVE_COST_ROAD, MOVE_COST_PLAIN, MOVE_COST_SWAMP} (through
    /// [`Ground::cost`]), MOVE_POWER (through [`step_ticks`]).
    pub fn ticks(&self, weight: u32, moves: u32, mult: u32) -> u32 {
        [
            (self.road, Ground::Road),
            (self.plain, Ground::Plain),
            (self.swamp, Ground::Swamp),
        ]
        .into_iter()
        .fold(0u32, |sum, (n, g)| {
            sum.saturating_add(n.saturating_mul(step_ticks(weight, g.cost(), moves, mult)))
        })
    }
}

/// One step of the approach under the towers' fire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exposed {
    pub ground: Ground,
    /// Every tower's fire on the step's tile a tick, before the margin. Unit: hit points.
    pub fire: u32,
}

/// What a breaker plan is made for (module docs).
#[derive(Clone, Copy, Debug)]
pub struct BreakerInput<'a> {
    /// The target's towers; past [`MAX_TOWERS`] they are left out.
    pub towers: &'a [TowerFire],
    /// The steps under fire up to and including the step onto the post, in order (module docs).
    /// They are part of [`Self::route`] too. A tower fires at the tile a creep stands on before
    /// its move (movement runs after the intents, V278), so the tile before the first step must
    /// be out of every tower's fire.
    pub approach: &'a [Exposed],
    pub route: Route,
    /// What must fall, in order: the rampart or wall in the way, then the structure, with their
    /// hits as the breaker starts its approach. The solver adds only the towers' repair over the
    /// approach (module docs): a caller that plans from an earlier read must add what the towers
    /// can restore in between, up to each structure's maximum, or plan again from a read then.
    pub objective: &'a [Breach],
    /// The home's energy capacity: the most the body may cost. Unit: energy.
    pub capacity: u32,
    /// The home's own labs: the most compounds a plan may use. Unit: labs.
    pub labs: u32,
    /// The compounds on hand ([`super::boosts::pooled`]).
    pub stock: &'a Stock,
    /// The most the plan may cost, spawn and boosts, or `u64::MAX` for no cap. Unit: energy.
    pub max_energy: u64,
}

/// The compound that boosts each part type of a breaker, or `None` for an unboosted type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BreakerBoosts {
    pub tough: Option<ResourceType>,
    pub work: Option<ResourceType>,
    pub moves: Option<ResourceType>,
}

impl BreakerBoosts {
    /// The compound for `part`; `None` for an unboosted type or a type a breaker does not have.
    pub const fn of(&self, part: Part) -> Option<ResourceType> {
        match part {
            Part::Tough => self.tough,
            Part::Work => self.work,
            Part::Move => self.moves,
            _ => None,
        }
    }
}

/// A breaker's part types, in body order.
pub const BOOSTED: [Part; 3] = [Part::Tough, Part::Work, Part::Move];

/// A breaker that holds against its target (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BreakerPlan {
    /// TOUGH, then WORK, then MOVE.
    pub body: Body,
    pub boosts: BreakerBoosts,
    /// Every tower's fire on the post a tick, with the margin. Unit: hit points.
    pub fire: u32,
    /// Every tower's repair on the objective a tick, with the margin. Unit: hit points.
    pub repair: u32,
    /// The dismantle a tick. Unit: hit points.
    pub dismantle: u32,
    /// The ticks from the spawn to the post. Unit: ticks.
    pub walk: u32,
    /// The TOUGH hits the approach takes under every tower's fire. Unit: hit points.
    pub approach_loss: u32,
    /// The ticks at the post to destroy the objective with every tower firing, so none repairing.
    /// Unit: ticks.
    pub etk: u32,
    /// The most ticks at the post the objective can take to fall, whatever the towers do
    /// (module docs: the ticks it can stand, plus the tick it falls on). Unit: ticks.
    pub etk_latest: u32,
    /// The ticks at the post the TOUGH parts take every tower's fire with the WORK parts whole,
    /// after the approach; `u32::MAX` with no fire. Unit: ticks.
    pub survival: u32,
    /// The ticks at the post the creep's life allows: `CREEP_LIFE_TIME` less the walk. Unit:
    /// ticks.
    pub ticks: u32,
    /// The base minerals of the boosts ([`base_minerals`]). Unit: units.
    pub minerals: u64,
    /// The spawn's energy and the boosts'. Unit: energy.
    pub energy: u64,
}

impl BreakerPlan {
    /// One [`Load`] for each compound the plan uses, in [`BOOSTED`]'s order.
    ///
    /// Uses: rustedscreep_consts::{LAB_BOOST_MINERAL, LAB_BOOST_ENERGY}.
    pub fn loads(&self) -> impl Iterator<Item = Load> + '_ {
        loads(&self.body, &self.boosts)
    }

    /// The compounds the plan uses. Unit: compounds.
    pub fn compounds(&self) -> u32 {
        compound_count(&self.boosts)
    }

    /// The order plans are preferred in (module docs): fewer minerals, the earlier worst-case
    /// fall, less energy, then more dismantle.
    fn key(&self) -> (u64, u32, u64, Reverse<u32>) {
        (
            self.minerals,
            self.walk.saturating_add(self.etk_latest),
            self.energy,
            Reverse(self.dismantle),
        )
    }
}

fn loads<'a>(body: &'a Body, boosts: &'a BreakerBoosts) -> impl Iterator<Item = Load> + 'a {
    BOOSTED.into_iter().filter_map(move |part| {
        let compound = boosts.of(part)?;
        let parts = u32::try_from(body.count(part)).unwrap_or(u32::MAX);
        Some(Load {
            compound,
            part,
            parts,
            units: parts.saturating_mul(LAB_BOOST_MINERAL),
            energy: parts.saturating_mul(LAB_BOOST_ENERGY),
        })
    })
}

fn compound_count(boosts: &BreakerBoosts) -> u32 {
    BOOSTED.iter().filter(|&&p| boosts.of(p).is_some()).count() as u32
}

/// What `compound` multiplies a WORK part's dismantle by (`BOOSTS.work[compound].dismantle`, V131,
/// V537); `None` for a compound with no `dismantle` entry, which a WORK part's dismantle ignores
/// (V286).
///
/// Uses: rustedscreep_consts::ResourceType::boost.
pub fn dismantle_multiplier(compound: ResourceType) -> Option<u32> {
    match compound.boost() {
        Some(Boost::Dismantle(m)) => Some(m),
        _ => None,
    }
}

/// The compounds that boost a WORK part's dismantle, in [`LAB_RESOURCES`]' order (a tier-1, a
/// tier-2 and a tier-3 compound).
///
/// Uses: rustedscreep_consts::ResourceType::boost.
pub fn dismantle_compounds() -> impl Iterator<Item = ResourceType> {
    LAB_RESOURCES
        .iter()
        .copied()
        .filter(|&c| dismantle_multiplier(c).is_some())
}

/// The ticks one step onto ground of fatigue cost `cost` takes a body of `weight` parts that weigh
/// and `moves` MOVE parts boosted by `mult` (`fatigue`, 1 unboosted): the step adds `weight ×
/// cost` fatigue, the MOVE parts remove `MOVE_POWER × moves × mult` a tick, and the creep moves
/// again once it is gone, so `max(1, ceil(weight × cost / (MOVE_POWER × moves × mult)))` (V54,
/// V55). `u32::MAX` with no MOVE part. Unit: ticks.
///
/// Uses: rustedscreep_consts::MOVE_POWER.
pub fn step_ticks(weight: u32, cost: u32, moves: u32, mult: u32) -> u32 {
    let removes = MOVE_POWER.saturating_mul(moves).saturating_mul(mult.max(1));
    if removes == 0 {
        return u32::MAX;
    }
    weight.saturating_mul(cost).div_ceil(removes).max(1)
}

/// The fewest MOVE parts, from 1 to `max`, with which a body of `weight` parts that weigh walks
/// `route` in at most its steps × (100 + `slack_pct`) / 100 ticks (module docs); `None` when even
/// `max` cannot. Unit: parts.
///
/// Uses: rustedscreep_consts::{MOVE_COST_ROAD, MOVE_COST_PLAIN, MOVE_COST_SWAMP, MOVE_POWER}
/// (through [`Route::ticks`]).
pub fn moves_for_route(
    route: &Route,
    weight: u32,
    mult: u32,
    slack_pct: u32,
    max: u32,
) -> Option<u32> {
    let limit =
        u64::from(route.steps()).saturating_mul(u64::from(slack_pct).saturating_add(100)) / 100;
    (1..=max).find(|&m| u64::from(route.ticks(weight, m, mult)) <= limit)
}

/// What a tick's fire `damage` costs TOUGH parts of damage ratio `ratio` (in hundredths, 100
/// unboosted), with the WORK parts whole: `ceil(damage × ratio / 100)`, within one hit above the
/// engine's loss (module docs, V287). Unit: hit points.
pub fn tough_loss(damage: u32, ratio: u32) -> u32 {
    let v = u64::from(damage)
        .saturating_mul(u64::from(ratio))
        .div_ceil(100);
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// The ticks TOUGH parts with `left` hits take a fire that costs them `loss` a tick
/// ([`tough_loss`]) with the WORK parts whole: `floor(left / loss)`, `u32::MAX` for no loss.
/// Unit: ticks.
pub fn survival_ticks(left: u32, loss: u32) -> u32 {
    left.checked_div(loss).unwrap_or(u32::MAX)
}

/// The ticks the objective takes to fall to `dismantle` a tick while towers restore `repair` a
/// tick to the structure struck, each structure in turn ([`breach_ticks`]); `None` when one never
/// falls. Unit: ticks.
pub fn kill_ticks(dismantle: u32, repair: u32, objective: &[Breach]) -> Option<u32> {
    objective.iter().try_fold(0u32, |sum, b| {
        sum.checked_add(breach_ticks(dismantle, repair, b)?)
    })
}

/// The latest tick at the post the objective can fall to `dismantle` a tick while towers restore
/// at most `repair` a tick, after `approach` ticks of that repair before the first strike (module
/// docs, condition 1's bound by the order; ADR-061 amendment 1). Each structure in turn falls by
/// [`breach_ticks`] (every tower's repair on it, in the slower order each tick) from the most hits
/// it can have when first struck: its hits plus `repair` over the approach and over the ticks the
/// structures before it stand, up to its maximum. `None` when a structure never falls. Unit:
/// ticks.
pub fn latest_fall(
    dismantle: u32,
    repair: u32,
    objective: &[Breach],
    approach: u32,
) -> Option<u32> {
    let mut before = approach;
    let mut fall = 0u32;
    for b in objective {
        let hits_max = b.hits_max.max(b.hits);
        let start = Breach {
            hits: b
                .hits
                .saturating_add(repair.saturating_mul(before))
                .min(hits_max),
            hits_max,
        };
        let ticks = breach_ticks(dismantle, repair, &start)?;
        fall = fall.checked_add(ticks)?;
        before = before.saturating_add(ticks);
    }
    Some(fall)
}

/// `value × pct / 100`, rounded up. Unit: that of `value`.
pub(crate) fn scaled(value: u32, pct: u32) -> u32 {
    let v = u64::from(value)
        .saturating_mul(u64::from(pct))
        .div_ceil(100);
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// The towers' fire and repair, each with the margin, in the order a defender repairs with them
/// first: the most repair for the fire it gives up (module docs); and the fire no tower count
/// bounds ([`Towers::with_extra`]), last.
pub(crate) struct Towers {
    /// `(fire, repair)` of each tower, in that order, then the extra fire's `(extra, 0)`.
    each: [(u32, u32); MAX_TOWERS + 1],
    count: usize,
    all_fire: u32,
    all_repair: u32,
    /// The extra fire a tick ([`Towers::with_extra`]). Unit: hit points.
    extra: u32,
}

impl Towers {
    /// The first [`MAX_TOWERS`] of `towers`, each times `margin` percent.
    pub(crate) fn new(towers: &[TowerFire], margin: u32) -> Self {
        let mut out = Self {
            each: [(0, 0); MAX_TOWERS + 1],
            count: 0,
            all_fire: 0,
            all_repair: 0,
            extra: 0,
        };
        // A tower that neither fires nor repairs changes nothing, and would leave the sort below
        // without a total order.
        let acting = towers
            .iter()
            .take(MAX_TOWERS)
            .map(|t| (scaled(t.fire, margin), scaled(t.repair, margin)))
            .filter(|&(fire, repair)| fire > 0 || repair > 0);
        for (slot, (fire, repair)) in out.each.iter_mut().zip(acting) {
            *slot = (fire, repair);
            out.count += 1;
            out.all_fire = out.all_fire.saturating_add(fire);
            out.all_repair = out.all_repair.saturating_add(repair);
        }
        if let Some(towers) = out.each.get_mut(..out.count) {
            // `a` first when `repair_a / fire_a > repair_b / fire_b`.
            towers.sort_unstable_by(|a, b| {
                (u64::from(b.1) * u64::from(a.0)).cmp(&(u64::from(a.1) * u64::from(b.0)))
            });
        }
        out
    }

    /// Adds `extra` hits of fire on every tick, after the margin, that no tower's choice trades for
    /// repair: the survival rules' fire seen beyond the towers' (ADR-064). It fires on every tick of
    /// the approach and of the kill, and it repairs nothing, so a defender never gives it up for
    /// repair ([`Towers::most_fire`] skips it). The solver adds none.
    pub(crate) fn with_extra(mut self, extra: u32) -> Self {
        if extra > 0
            && let Some(slot) = self.each.get_mut(self.count)
        {
            *slot = (extra, 0);
            self.count += 1;
            self.all_fire = self.all_fire.saturating_add(extra);
            self.extra = extra;
        }
        self
    }

    fn each(&self) -> &[(u32, u32)] {
        self.each.get(..self.count).unwrap_or(&[])
    }

    /// The most fire the towers land over `n` ticks while they restore at least `need` hits over
    /// them, each tower-tick spent on one or the other: the repair comes from the towers that give
    /// up the least fire for it, fractions of a tower-tick allowed, so no defender lands more.
    /// `None` when every tower repairing every tick restores less. Unit: hit points.
    fn most_fire(&self, n: u64, need: u64) -> Option<u64> {
        let mut need = need;
        let mut lost = 0u64;
        for &(fire, repair) in self.each() {
            if need == 0 {
                break;
            }
            if repair == 0 {
                continue;
            }
            let cap = n.saturating_mul(u64::from(repair));
            if cap >= need {
                lost =
                    lost.saturating_add(need.saturating_mul(u64::from(fire)) / u64::from(repair));
                need = 0;
            } else {
                lost = lost.saturating_add(n.saturating_mul(u64::from(fire)));
                need -= cap;
            }
        }
        (need == 0).then(|| {
            n.saturating_mul(u64::from(self.all_fire))
                .saturating_sub(lost)
        })
    }
}

/// The hits the breaker must strike off the objective at most (module docs): its hits after
/// `restored` hits of repair before the first strike, up to the structures' maximums, plus what the
/// kill of each structure before the last can waste of a tick's `dismantle`. Unit: hit points.
fn standing_hits(objective: &[Breach], restored: u32, dismantle: u32) -> u64 {
    let hits = objective
        .iter()
        .fold(0u64, |sum, b| sum.saturating_add(u64::from(b.hits)));
    let room = objective.iter().fold(0u64, |sum, b| {
        sum.saturating_add(u64::from(b.hits_max.saturating_sub(b.hits)))
    });
    let structures = u64::try_from(objective.len()).unwrap_or(u64::MAX);
    hits.saturating_add(room.min(u64::from(restored)))
        .saturating_add(
            structures
                .saturating_sub(1)
                .saturating_mul(u64::from(dismantle)),
        )
}

/// The most ticks the objective can stand at the post against `dismantle` a tick (module docs,
/// condition 1), whatever the towers repair, which structure, and in which order the server runs
/// the breaker's and the towers' intents: the lesser of two bounds.
/// - By the hits to strike: it stands after `n` ticks only if the towers restored more than
///   `n × dismantle − hits` ([`standing_hits`]), and they restore at most `n × all_repair`, so
///   `n ≤ (hits − 1) / (dismantle − all_repair)`.
/// - By the order: one tick before [`latest_fall`] after `approach` ticks of repair. It covers a
///   structure whose maximum (and hits) a tick's `dismantle` reaches, which falls on its first
///   tick struck whatever the repair.
///
/// `None` when neither bounds it. Unit: ticks.
fn latest_standing(
    dismantle: u32,
    all_repair: u32,
    objective: &[Breach],
    hits: u64,
    approach: u32,
) -> Option<u64> {
    let by_order = latest_fall(dismantle, all_repair, objective, approach)
        .map(|fall| u64::from(fall.saturating_sub(1)));
    let by_repair = dismantle
        .checked_sub(all_repair)
        .filter(|&net| net > 0)
        .map(|net| hits.saturating_sub(1) / u64::from(net));
    match (by_repair, by_order) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The most TOUGH hits the towers' fire can cost before the tick the objective falls, whatever
/// each tower does each tick (module docs): over `n` ticks before the kill the towers must have
/// restored at least `n × dismantle − hits` ([`standing_hits`]), and the fire they land is at most
/// [`Towers::most_fire`]'s. Before rounding that bound is piecewise linear and concave in `n`, so
/// its largest value is at the end of a piece: `n` from 0 to `latest` ([`latest_standing`]); the
/// figure checked there, rounded up, is at least it, and each tick of fire's ceiling
/// ([`tough_loss`]) adds less than one hit. Unit: hit points.
///
/// Uses: [`tough_loss`]'s bound.
fn worst_loss(dismantle: u32, towers: &Towers, hits: u64, latest: u64, ratio: u32) -> u64 {
    let d = u64::from(dismantle);
    let mut worst = 0u64;
    let mut at = |n: u64| {
        if n > latest {
            return;
        }
        let need = n.saturating_mul(d).saturating_sub(hits);
        if let Some(fire) = towers.most_fire(n, need) {
            // Each tick that any tower fires rounds its loss up by less than one hit.
            let rounding = if fire > 0 { n } else { 0 };
            let loss = fire
                .saturating_mul(u64::from(ratio))
                .div_ceil(100)
                .saturating_add(rounding);
            worst = worst.max(loss);
        }
    };
    at(0);
    at(latest);
    // The pieces end where one tower more repairs every tick: `n = hits / (dismantle − the
    // repair of the towers before it)`, from none.
    let mut repair = 0u64;
    for k in 0..=towers.each().len() {
        if let Some(n) = hits.checked_div(d.saturating_sub(repair)) {
            at(n);
            at(n.saturating_add(1));
        }
        if let Some(&(_, r)) = towers.each().get(k) {
            repair = repair.saturating_add(u64::from(r));
        }
    }
    worst
}

/// A body's shape and its set's multipliers, as [`holds`] judges it.
#[derive(Clone, Copy)]
struct Shape {
    tough: u32,
    work: u32,
    moves: u32,
    /// The TOUGH damage ratio in hundredths.
    ratio: u32,
    /// The WORK `dismantle` multiplier.
    dismantle: u32,
    /// The MOVE `fatigue` multiplier.
    fatigue: u32,
}

/// What a shape that holds gives (module docs).
struct Held {
    dismantle: u32,
    walk: u32,
    approach_loss: u32,
    etk: u32,
    etk_latest: u32,
    survival: u32,
    ticks: u32,
}

/// A breaker as [`fight`] judges it: the plan's shape in the solver, its state now in the survival
/// rules (ADR-064).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fighter {
    /// The TOUGH hits it may spend before the WORK parts lose hits. Unit: hit points.
    pub tough_hits: u32,
    /// The TOUGH damage ratio in hundredths (100 unboosted).
    pub ratio: u32,
    /// The dismantle a tick. Unit: hit points.
    pub dismantle: u32,
    /// The parts that weigh: TOUGH and WORK, dead ones too (V284). Unit: parts.
    pub weight: u32,
    /// The MOVE parts. Unit: parts.
    pub moves: u32,
    /// The MOVE boost's `fatigue` multiplier, 1 unboosted.
    pub fatigue: u32,
    /// Ticks before the approach's first step on the tile it stands on, under `lead_fire` (the
    /// survival rules' wait for its fatigue, and the tick it leaves; 0 in the solver, whose walk
    /// starts out of every tower's fire). They count as approach. Unit: ticks.
    pub lead: u32,
    /// Every tower's fire on that tile, before the margin. Unit: hit points.
    pub lead_fire: u32,
}

/// What [`fight`] finds when the approach leaves TOUGH hits and the objective can fall.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fought {
    /// The ticks of the lead and the approach. Unit: ticks.
    pub approach_ticks: u32,
    /// The TOUGH hits the lead and the approach take under every tower's fire. Unit: hit points.
    pub approach_loss: u32,
    /// The TOUGH hits left after them. Unit: hit points.
    pub left: u32,
    /// The most ticks at the post the objective can take to fall, its fall included (module docs,
    /// condition 1). Unit: ticks.
    pub etk_latest: u32,
    /// The most TOUGH hits the fire can cost before the tick it falls (module docs, condition 2).
    /// Unit: hit points.
    pub worst: u64,
    /// The ticks the TOUGH hits left take every tower's fire with the WORK parts whole. Unit: ticks.
    pub survival: u32,
}

/// Why [`fight`] finds no fall to weigh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unheld {
    /// The lead and the approach alone take more than the TOUGH hits.
    Approach,
    /// Nothing bounds the objective's fall: every tower's repair at least matches the dismantle.
    Never,
}

/// The fight of `f` against `towers` over `approach` then `objective` (module docs): the lead and
/// the approach under every tower's full fire, then the objective's latest fall and the worst fire
/// before it. Whether it holds is the caller's: [`Fought::etk_latest`] within its ticks and
/// [`Fought::worst`] within [`Fought::left`]. Past `limit` ticks at the post (the caller's ticks,
/// when it checks them first), the worst fire is not summed: [`Fought::worst`] is `u64::MAX`.
///
/// Uses: [`step_ticks`], [`tough_loss`], [`survival_ticks`], [`standing_hits`],
/// [`latest_standing`] (with [`latest_fall`]), [`worst_loss`].
pub(crate) fn fight(
    f: &Fighter,
    towers: &Towers,
    approach: &[Exposed],
    objective: &[Breach],
    margin: u32,
    limit: u32,
) -> Result<Fought, Unheld> {
    let per_tick =
        |fire: u32| tough_loss(scaled(fire, margin).saturating_add(towers.extra), f.ratio);
    let mut approach_ticks = f.lead;
    let mut approach_loss = f.lead.saturating_mul(per_tick(f.lead_fire));
    if approach_loss > f.tough_hits {
        return Err(Unheld::Approach);
    }
    for step in approach {
        let t = step_ticks(f.weight, step.ground.cost(), f.moves, f.fatigue);
        approach_ticks = approach_ticks.saturating_add(t);
        approach_loss = approach_loss.saturating_add(t.saturating_mul(per_tick(step.fire)));
        if approach_loss > f.tough_hits {
            return Err(Unheld::Approach);
        }
    }
    let left = f.tough_hits.saturating_sub(approach_loss);
    // What every tower could have restored to the objective while the breaker walked in.
    let restored = towers.all_repair.saturating_mul(approach_ticks);
    let hits = standing_hits(objective, restored, f.dismantle);
    let latest = latest_standing(
        f.dismantle,
        towers.all_repair,
        objective,
        hits,
        approach_ticks,
    )
    .ok_or(Unheld::Never)?;
    let etk_latest = u32::try_from(latest.saturating_add(1)).map_err(|_| Unheld::Never)?;
    Ok(Fought {
        approach_ticks,
        approach_loss,
        left,
        etk_latest,
        // The kill tick's dismantle runs before its fire lands (V278), so the ticks before it
        // count.
        worst: if etk_latest > limit {
            u64::MAX
        } else {
            worst_loss(f.dismantle, towers, hits, latest, f.ratio)
        },
        survival: survival_ticks(left, tough_loss(towers.all_fire, f.ratio)),
    })
}

/// Whether a breaker as it is now holds against `input` (P11.5, ADR-065): the solver's check
/// (`fight`, as `holds` runs it on a planned body) on the body as read, its TOUGH hits left,
/// and its life left, from where it stands (`input`'s route). It judges a breaker before it goes
/// in: after its boosts, whose ticks come off its life (ADR-064's contract), and after a global
/// reset, from its body as it is (the user's "Rebuild, finish, leave"). Why not, as the survival
/// rules name it: no WORK part with hits, its TOUGH hits spent, a walk and a fall past its life,
/// the towers' repair matching its dismantle, or the worst fire past its TOUGH hits.
///
/// Uses: [`Route::ticks`], `fight`; [`Breaker::tough_left`].
pub fn holds_now(
    input: &BreakerInput<'_>,
    me: &Breaker,
    dismantle: u32,
    offense: &OffenseConfig,
) -> Result<(), Why> {
    if dismantle == 0 {
        return Err(Why::NoWork);
    }
    let tough_hits = me.tough_left();
    if me.tough > 0 && tough_hits == 0 {
        return Err(Why::ToughGone);
    }
    let walk = input.route.ticks(me.weight, me.moves, me.fatigue_mult);
    let ticks = me
        .ticks_to_live
        .checked_sub(walk)
        .filter(|&t| t > 0)
        .ok_or(Why::Life)?;
    let margin = offense.fire_margin_pct;
    let towers = Towers::new(input.towers, margin);
    let f = Fighter {
        tough_hits,
        ratio: me.ratio,
        dismantle,
        weight: me.weight,
        moves: me.moves,
        fatigue: me.fatigue_mult,
        lead: 0,
        lead_fire: 0,
    };
    let out =
        fight(&f, &towers, input.approach, input.objective, margin, ticks).map_err(
            |e| match e {
                Unheld::Approach => Why::Survival,
                Unheld::Never => Why::Outrepaired,
            },
        )?;
    if out.etk_latest > ticks {
        Err(Why::Life)
    } else if out.worst > u64::from(out.left) {
        Err(Why::Survival)
    } else {
        Ok(())
    }
}

/// Whether `s` holds against `towers` on `input`'s approach and objective (module docs), and its
/// figures if so.
///
/// Uses: rustedscreep_consts::{CREEP_LIFE_TIME, DISMANTLE_POWER}, BODYPART_HITS; [`fight`],
/// [`kill_ticks`].
fn holds(s: &Shape, towers: &Towers, input: &BreakerInput<'_>, margin: u32) -> Option<Held> {
    let weight = s.tough.saturating_add(s.work);
    let walk = input.route.ticks(weight, s.moves, s.fatigue);
    let ticks = CREEP_LIFE_TIME.checked_sub(walk).filter(|&t| t > 0)?;
    let dismantle = s
        .work
        .saturating_mul(DISMANTLE_POWER)
        .saturating_mul(s.dismantle);
    let f = Fighter {
        tough_hits: s.tough.saturating_mul(BODYPART_HITS),
        ratio: s.ratio,
        dismantle,
        weight,
        moves: s.moves,
        fatigue: s.fatigue,
        lead: 0,
        lead_fire: 0,
    };
    let out = fight(&f, towers, input.approach, input.objective, margin, ticks).ok()?;
    if out.etk_latest > ticks || out.worst > u64::from(out.left) {
        return None;
    }
    Some(Held {
        dismantle,
        walk,
        approach_loss: out.approach_loss,
        etk: kill_ticks(dismantle, 0, input.objective)?,
        etk_latest: out.etk_latest,
        survival: out.survival,
        ticks,
    })
}

/// The breaker to send (module docs): the plan that holds and is preferred, or why none holds.
///
/// Uses: rustedscreep_consts::{CREEP_LIFE_TIME, DISMANTLE_POWER, MOVE_POWER, MOVE_COST_ROAD,
/// MOVE_COST_PLAIN, MOVE_COST_SWAMP, LAB_BOOST_MINERAL, LAB_BOOST_ENERGY, LAB_MINERAL_CAPACITY,
/// LAB_ENERGY_CAPACITY, MAX_CREEP_SIZE}, BODYPART_HITS, `BODYPART_COST`; [`step_ticks`],
/// [`moves_for_route`], [`tough_loss`], [`survival_ticks`], [`kill_ticks`],
/// [`base_minerals`].
pub fn plan(
    input: &BreakerInput<'_>,
    offense: &OffenseConfig,
    cfg: &BreakerConfig,
) -> Result<BreakerPlan, NoPlan> {
    if let Some(p) = search(input, offense, cfg, Limits::ALL) {
        return Ok(p);
    }
    if search(input, offense, cfg, Limits::NONE).is_none() {
        return Err(NoPlan::Beyond);
    }
    let with_stock = Limits {
        stock: true,
        ..Limits::NONE
    };
    if search(input, offense, cfg, with_stock).is_none() {
        return Err(NoPlan::Stock);
    }
    let with_energy = Limits {
        energy: true,
        ..with_stock
    };
    if search(input, offense, cfg, with_energy).is_none() {
        return Err(NoPlan::Energy);
    }
    Err(NoPlan::Labs)
}

/// The units of `compound` on hand.
fn held(stock: &Stock, compound: ResourceType) -> u32 {
    lab_resource(compound)
        .and_then(|i| stock.get(i).copied())
        .unwrap_or(0)
}

/// Every plan that holds under `limits`, one a boost set (its least TOUGH count that holds and
/// passes the limits), in the order [`search`] tries them: each part type's compound, none first.
pub(crate) fn holding(
    input: &BreakerInput<'_>,
    offense: &OffenseConfig,
    cfg: &BreakerConfig,
    limits: Limits,
    mut each: impl FnMut(BreakerPlan),
) {
    let margin = offense.fire_margin_pct;
    let towers = Towers::new(input.towers, margin);
    // One move table for each MOVE option, built once rather than for each of the 16 sets that
    // share it.
    let mut tables = [(0u32, [None; MAX_PARTS]); MOVE_OPTIONS];
    let mut table_count = 0;
    for moves in std::iter::once(None).chain(compounds_for(Part::Move).map(Some)) {
        let Some(fatigue) = moves.map_or(Some(1), |c| multiplier(Part::Move, c)) else {
            continue;
        };
        if let Some(slot) = tables.get_mut(table_count) {
            *slot = (
                fatigue,
                move_table(&input.route, fatigue, cfg.route_slack_pct),
            );
            table_count += 1;
        }
    }
    let toughs = std::iter::once(None).chain(compounds_for(Part::Tough).map(Some));
    for tough in toughs {
        let Some(ratio) = tough.map_or(Some(UNBOOSTED_RATIO), tough_ratio) else {
            continue;
        };
        let works = std::iter::once(None).chain(dismantle_compounds().map(Some));
        for work in works {
            let Some(dismantle) = work.map_or(Some(1), dismantle_multiplier) else {
                continue;
            };
            let moves_options = std::iter::once(None).chain(compounds_for(Part::Move).map(Some));
            for moves in moves_options {
                let Some(fatigue) = moves.map_or(Some(1), |c| multiplier(Part::Move, c)) else {
                    continue;
                };
                let boosts = BreakerBoosts { tough, work, moves };
                // Prune a set the stock or the labs refuse whatever its parts.
                let stocked = BOOSTED
                    .iter()
                    .filter_map(|&p| boosts.of(p))
                    .all(|c| held(input.stock, c) > 0);
                if (limits.stock && !stocked)
                    || (limits.labs && compound_count(&boosts) > input.labs)
                {
                    continue;
                }
                let fallback;
                let table = match tables
                    .get(..table_count)
                    .and_then(|t| t.iter().find(|(f, _)| *f == fatigue))
                {
                    Some((_, t)) => t,
                    None => {
                        fallback = move_table(&input.route, fatigue, cfg.route_slack_pct);
                        &fallback
                    }
                };
                let set = SetRates {
                    ratio,
                    dismantle,
                    fatigue,
                };
                if let Some(p) = least_tough(boosts, set, table, &towers, input, margin, limits) {
                    each(p);
                }
            }
        }
    }
}

/// The MOVE options: none and one compound of each tier.
const MOVE_OPTIONS: usize = 4;

/// A boost set's multipliers.
#[derive(Clone, Copy)]
struct SetRates {
    ratio: u32,
    dismantle: u32,
    fatigue: u32,
}

/// For each weight (TOUGH and WORK parts) from 0, the fewest MOVE parts that walk the route within
/// the slack and fit in `MAX_CREEP_SIZE` beside it ([`moves_for_route`]).
fn move_table(route: &Route, fatigue: u32, slack_pct: u32) -> [Option<u32>; MAX_PARTS] {
    let mut table = [None; MAX_PARTS];
    for (weight, slot) in table.iter_mut().enumerate().skip(1) {
        let w = u32::try_from(weight).unwrap_or(u32::MAX);
        *slot = moves_for_route(
            route,
            w,
            fatigue,
            slack_pct,
            MAX_CREEP_SIZE.saturating_sub(w),
        );
    }
    table
}

/// The most WORK parts that fit beside `tough` TOUGH parts with at least `min_moves` MOVE parts and
/// the route's ([`move_table`]), within `MAX_CREEP_SIZE` and `capacity`; `None` when not one fits.
///
/// Uses: rustedscreep_consts::MAX_CREEP_SIZE, `BODYPART_COST` (through `Part::cost`).
fn widest(
    tough: u32,
    min_moves: u32,
    table: &[Option<u32>; MAX_PARTS],
    capacity: u32,
) -> Option<(u32, u32)> {
    (1..MAX_CREEP_SIZE.saturating_sub(tough))
        .rev()
        .find_map(|work| {
            let weight = tough.checked_add(work)?;
            let moves = table
                .get(usize::try_from(weight).ok()?)
                .copied()
                .flatten()?
                .max(min_moves);
            let cost = Part::Tough
                .cost()
                .saturating_mul(tough)
                .saturating_add(Part::Work.cost().saturating_mul(work))
                .saturating_add(Part::Move.cost().saturating_mul(moves));
            (weight.saturating_add(moves) <= MAX_CREEP_SIZE && cost <= capacity)
                .then_some((work, moves))
        })
}

/// Whether a step under fire takes `s` more than one tick, so that a MOVE part more could shorten
/// the approach.
///
/// Uses: [`step_ticks`].
fn slowed(s: &Shape, input: &BreakerInput<'_>) -> bool {
    let weight = s.tough.saturating_add(s.work);
    input
        .approach
        .iter()
        .any(|step| step.fire > 0 && step_ticks(weight, step.ground.cost(), s.moves, s.fatigue) > 1)
}

/// The plan with the least TOUGH count that holds and passes `limits` for one boost set (module
/// docs). Each TOUGH count is tried with the most WORK parts that fit beside the route's MOVE
/// parts ([`widest`]), then, while a step under fire takes more than one tick ([`slowed`]), with
/// one MOVE part more at a time, each with the most WORK parts that still fit.
fn least_tough(
    boosts: BreakerBoosts,
    set: SetRates,
    table: &[Option<u32>; MAX_PARTS],
    towers: &Towers,
    input: &BreakerInput<'_>,
    margin: u32,
    limits: Limits,
) -> Option<BreakerPlan> {
    for tough in 0..MAX_CREEP_SIZE {
        // More TOUGH parts leave no more room or energy for a WORK part.
        let (work, moves) = widest(tough, 0, table, input.capacity)?;
        let mut shape = Shape {
            tough,
            work,
            moves,
            ratio: set.ratio,
            dismantle: set.dismantle,
            fatigue: set.fatigue,
        };
        loop {
            if let Some(h) = holds(&shape, towers, input, margin)
                && let Some(p) = finish(boosts, &shape, &h, towers, input, limits)
            {
                return Some(p);
            }
            if !slowed(&shape, input) {
                break;
            }
            let more = shape.moves.saturating_add(1);
            let Some((work, moves)) = widest(tough, more, table, input.capacity) else {
                break;
            };
            shape.work = work;
            shape.moves = moves;
        }
    }
    None
}

/// The plan of a shape that holds, with its loads, minerals and energy; `None` when a load is
/// beyond one lab's or a limit refuses it. (At `MAX_CREEP_SIZE` parts a load never exceeds one lab:
/// 50 × `LAB_BOOST_MINERAL` is within `LAB_MINERAL_CAPACITY`, and 50 × `LAB_BOOST_ENERGY` within
/// `LAB_ENERGY_CAPACITY`; the check stays as a guard.)
///
/// Uses: rustedscreep_consts::{LAB_BOOST_MINERAL, LAB_BOOST_ENERGY, LAB_MINERAL_CAPACITY,
/// LAB_ENERGY_CAPACITY}, `BODYPART_COST` (through `Body::cost`); [`base_minerals`].
fn finish(
    boosts: BreakerBoosts,
    s: &Shape,
    h: &Held,
    towers: &Towers,
    input: &BreakerInput<'_>,
    limits: Limits,
) -> Option<BreakerPlan> {
    let body = build(s.tough, Part::Work, s.work, s.moves)?;
    let mut minerals = 0u64;
    let mut boost_energy = 0u64;
    for load in loads(&body, &boosts) {
        if load.parts == 0 || load.units > LAB_MINERAL_CAPACITY || load.energy > LAB_ENERGY_CAPACITY
        {
            return None;
        }
        if limits.stock && load.units > held(input.stock, load.compound) {
            return None;
        }
        minerals = minerals.saturating_add(
            u64::from(load.units).saturating_mul(u64::from(base_minerals(load.compound))),
        );
        boost_energy = boost_energy.saturating_add(u64::from(load.energy));
    }
    if limits.labs && compound_count(&boosts) > input.labs {
        return None;
    }
    let energy = u64::from(body.cost()).saturating_add(boost_energy);
    if limits.energy && energy > input.max_energy {
        return None;
    }
    let (fire, repair) = (towers.all_fire, towers.all_repair);
    Some(BreakerPlan {
        body,
        boosts,
        fire,
        repair,
        dismantle: h.dismantle,
        walk: h.walk,
        approach_loss: h.approach_loss,
        etk: h.etk,
        etk_latest: h.etk_latest,
        survival: h.survival,
        ticks: h.ticks,
        minerals,
        energy,
    })
}

/// The preferred plan that holds under `limits` ([`BreakerPlan::key`], the first on a tie).
fn search(
    input: &BreakerInput<'_>,
    offense: &OffenseConfig,
    cfg: &BreakerConfig,
    limits: Limits,
) -> Option<BreakerPlan> {
    let mut best: Option<BreakerPlan> = None;
    holding(input, offense, cfg, limits, |p| {
        if best.is_none_or(|b| p.key() < b.key()) {
            best = Some(p);
        }
    });
    best
}

/// A breaker plan's input from the atlas's counts (module docs), with storage for its slices.
#[derive(Clone, Copy, Debug)]
pub struct Intel {
    towers: [TowerFire; MAX_TOWERS],
    tower_count: usize,
    approach: [Exposed; MAX_APPROACH],
    approach_len: usize,
    objective: [Breach; 2],
    objective_len: usize,
    route: Route,
}

impl Intel {
    /// The input for a target of `kind` with `towers` towers and `ramparts` ramparts counted,
    /// `distance` rooms from its home (module docs).
    ///
    /// Uses: rustedscreep_consts::{ROOM_SIZE, SPAWN_HITS, CONTAINER_HITS}; [`TowerFire::AT_HAND`];
    /// [`breach_for`].
    pub fn new(
        towers: u8,
        kind: TargetKind,
        ramparts: u8,
        distance: u32,
        offense: &OffenseConfig,
        cfg: &BreakerConfig,
    ) -> Self {
        let tower_count = usize::from(towers).min(MAX_TOWERS);
        let fire = TowerFire::AT_HAND
            .fire
            .saturating_mul(u32::try_from(tower_count).unwrap_or(u32::MAX));
        let approach_len = usize::try_from(cfg.intel_approach_steps)
            .unwrap_or(MAX_APPROACH)
            .min(MAX_APPROACH);
        let mut objective = [Breach {
            hits: 0,
            hits_max: 0,
        }; 2];
        let mut objective_len = 0;
        let mut push = |b: Breach| {
            if let Some(slot) = objective.get_mut(objective_len) {
                *slot = b;
                objective_len += 1;
            }
        };
        if let Some(b) = breach_for(kind, ramparts, offense) {
            push(b);
        }
        let hits = match kind {
            TargetKind::Owned { .. } => SPAWN_HITS,
            TargetKind::Reserved { .. } => CONTAINER_HITS,
        };
        push(Breach {
            hits,
            hits_max: hits,
        });
        let walk = distance.saturating_mul(u32::from(ROOM_SIZE));
        let steps = u32::try_from(approach_len).unwrap_or(u32::MAX);
        Self {
            towers: [TowerFire::AT_HAND; MAX_TOWERS],
            tower_count,
            approach: [Exposed {
                ground: Ground::Plain,
                fire,
            }; MAX_APPROACH],
            approach_len,
            objective,
            objective_len,
            route: Route {
                plain: walk.max(steps),
                ..Route::default()
            },
        }
    }

    /// The input, for a home of `capacity` energy and `labs` labs with `stock` on hand and at most
    /// `max_energy` to spend.
    pub fn input<'a>(
        &'a self,
        capacity: u32,
        labs: u32,
        stock: &'a Stock,
        max_energy: u64,
    ) -> BreakerInput<'a> {
        BreakerInput {
            towers: self.towers.get(..self.tower_count).unwrap_or(&[]),
            approach: self.approach.get(..self.approach_len).unwrap_or(&[]),
            route: self.route,
            objective: self.objective.get(..self.objective_len).unwrap_or(&[]),
            capacity,
            labs,
            stock,
            max_energy,
        }
    }
}
