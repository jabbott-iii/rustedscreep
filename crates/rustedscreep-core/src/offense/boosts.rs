//! Boost planning (ROADMAP P10.4, SPEC §4a, ADR-056): the bodies and boosts of the squad a home
//! sends at a target, sized from the target's towers, the check that the boosts are on hand, and
//! the home lab that boosts each compound. Pure Rust: P10.6's sortie state machine calls it before
//! a launch, and `rustedscreep.boosts()` shows the plan for the best target.
//!
//! A boost is a lab compound bound to one body part: a lab next to a creep spends
//! `LAB_BOOST_MINERAL` of the compound and `LAB_BOOST_ENERGY` per part it boosts (V528), and the
//! part then works by the compound's multiplier in the `BOOSTS` table for the rest of the creep's
//! life (V286), or, for TOUGH, takes only the compound's `damage` ratio of what reaches it (V287).
//!
//! # What a squad is
//!
//! A squad is a duo or a quad ([`super::formation`], ADR-055) of two roles (the user's "Melee and
//! healers"):
//! - an **attacker**: TOUGH parts, then ATTACK parts, then MOVE parts. `attack` hits a creep or a
//!   structure next to it for `ATTACK_POWER` a part (V288, V316).
//! - a **healer**: TOUGH, then HEAL, then MOVE. `heal` reaches range 1, the healer itself
//!   included (V354, V355), and in a duo or a quad every member stands next to every other, so
//!   every healer can heal any member.
//!
//! A duo is one of each ([`Shape::Duo`]), a quad two of each ([`Shape::Quad`]). The order follows
//! the engine's damage: a body loses hits from its first part (V283), so the TOUGH parts take the
//! damage first and the MOVE parts last, and a member hit hard keeps moving (a member with no live
//! MOVE part stops its whole formation, ADR-055).
//!
//! # What a plan holds against
//!
//! The atlas counts a target's towers but not where they stand, so the plan assumes the worst a
//! count allows: every tower within `TOWER_OPTIMAL_RANGE` of the squad, at full power (V239,
//! V533). A tower acts once a tick (V536), so `n` towers give the squad at most:
//! - **fire**: `n × TOWER_POWER_ATTACK`, all of it on one member;
//! - **repair**: `n × TOWER_POWER_REPAIR` on the structure the attackers hit. A tower that repairs
//!   does not shoot that tick, and repair restores more than heal (`TOWER_POWER_REPAIR` >
//!   `TOWER_POWER_HEAL`), so out-damaging every tower's repair also out-damages its heal on a
//!   creep.
//!
//! Both are taken times `offense.fire_margin_pct`, for what the count cannot show: a power
//! creep's `PWR_OPERATE_TOWER`, or the hostile creeps, whose bodies the atlas does not read (the
//! combat simulation, [`super::sim`], weighs them once P10.6 reads the target room).
//!
//! A plan **holds** when:
//! 1. A member's TOUGH parts hold the loss of two ticks of the whole fire with no heal, so its
//!    other parts keep all their hits and keep working, and still absorb a third tick's whole
//!    fire. Healers and towers choose their targets on the same tick from the same start-of-tick
//!    state (V278: every intent of a tick is decided before any is applied), so the member shot
//!    can be one no healer covered, and fire split between members leaves several carrying a loss
//!    while the healers restore one a tick: healing the most damaged member each tick, a member's
//!    loss can approach two ticks' worth (the combat-math audit's H1, ADR-056). The TOUGH count is
//!    the least that does this ([`tough_for`]): a boosted TOUGH part takes only its ratio of the
//!    damage, an unboosted one is hit points alone. The tests run focused, split and random fire
//!    through the engine's order to check it (`a_split_or_focused_fire_never_reaches_a_working_part`).
//! 2. The healers together heal at least what a member loses to a tick's fire once that first tick
//!    is behind it. A tick's heal lands after its damage (V287), so a member shot every tick from
//!    then on never falls further.
//! 3. The attackers' ATTACK power exceeds the repair, so the structure they hit loses hits
//!    whatever the towers do.
//! 4. Every member steps every tick on plain ground: enough MOVE parts for `MOVE_COST_PLAIN`
//!    ([`moves_for`], V54, V55), so the formation shares one pace (ADR-055's fatigue sync). On
//!    swamp (`MOVE_COST_SWAMP`) a step then takes up to 5 ticks, the slowest member's.
//! 5. When the target has a rampart to break ([`Breach`]), the attackers break it under the full
//!    repair within the squad's ticks at its post ([`breach_ticks`], [`super::sim::intel_ticks`]),
//!    in the order the combat simulation plays the repair and the strike (ADR-056 amendment 1, the
//!    user's "Size the plan's attack"; the order is ADR-057 amendment 1's). Without it a plan
//!    could beat the repair by a few hits a tick and break nothing in its life, and the
//!    simulation's verdict would abort every owned target with a rampart (ADR-057).
//!
//! The attackers are as large as the home's energy capacity and `MAX_CREEP_SIZE` allow, since
//! their damage is what clears a target. The healers carry only the HEAL parts condition 2 needs.
//! So condition 5 is met, when it can be, by an ATTACK boost or a quad, whichever spends the fewest
//! minerals (below).
//!
//! # Which boosts: the least that holds
//!
//! Each part type gets one compound or none, since one lab boosts each compound (a lab holds one
//! mineral, V411, and boosts one creep a tick, V531). The plan tries every set (none or one of the
//! three compounds the `BOOSTS` table lists for TOUGH, ATTACK, HEAL and MOVE: 256 sets) for a duo
//! and for a quad, builds each set's bodies by the rules above (the largest attackers, the least
//! TOUGH and HEAL), and keeps the one that holds and spends the fewest minerals (the user's "Least
//! that holds"). A smaller attacker or another split between TOUGH and HEAL could spend fewer;
//! the search does not try them. A boosted part takes `LAB_BOOST_MINERAL` of its compound, and a unit of a compound
//! counts the base minerals its reactions consume ([`base_minerals`]: XGHO2 counts 8). Ties go to
//! the least energy (the spawns' and `LAB_BOOST_ENERGY` per boosted part), then the fewest members,
//! then the most attack.
//!
//! Only the sets the stock covers and the home's labs can hold are kept: one compound a lab, each
//! lab holding its compound's whole load (`LAB_MINERAL_CAPACITY`, `LAB_ENERGY_CAPACITY`), and no
//! compound that would boost no part. When no set holds, [`NoPlan`] says which limit stops it.
//!
//! # The stock check
//!
//! A plan is made from the stock of every terminal ([`pooled`], the user's "Any terminal").
//! Before a launch, [`check_stock`] says whether the home holds the plan's compounds (in its
//! terminal or its labs), which other terminals must send it the rest (the nearest first, the
//! lowest fee), or which compound is short.
//!
//! # Lab preparation
//!
//! [`assign_labs`] picks the home lab that boosts each compound, preferring a lab that already
//! holds it. A lab boosts every part of its compound's type a member has (no `bodyPartsCount`,
//! V528), TOUGH from the front of the body and other types from the back (V527), so a plan's bodies
//! are boosted whole with one call per member and compound.
//!
//! Nothing here runs in play yet but the console line. P10.6's boost phase pauses the home's
//! reactions while it boosts (the user's "Pause reactions"), has the lab hauler load each lab with
//! its [`Load`], has the terminals send the [`Fetch`]es, and calls `boostCreep`.

use std::cmp::Reverse;

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    ATTACK_POWER, Boost, HEAL_POWER, LAB_BOOST_ENERGY, LAB_BOOST_MINERAL, LAB_ENERGY_CAPACITY,
    LAB_MINERAL_CAPACITY, MAX_CREEP_SIZE, MOVE_COST_PLAIN, MOVE_POWER, Part, ResourceType,
    RoomName, TOWER_POWER_ATTACK, TOWER_POWER_REPAIR, rampart_hits_max,
};

use super::targets::TargetKind;
use crate::config::OffenseConfig;
use crate::defense::damage_taken;
use crate::economy::terminal_range;
use crate::snapshot::{BodyPartRead, LAB_RESOURCES, LabState, lab_resource};
use crate::spawning::Body;

/// A stock of every lab resource, by index in [`LAB_RESOURCES`]. Unit: units.
pub type Stock = [u32; LAB_RESOURCES.len()];

/// Most parts a body holds (`MAX_CREEP_SIZE`, V170).
const MAX_PARTS: usize = MAX_CREEP_SIZE as usize;

/// The most reaction steps [`base_minerals`] follows down a chain: a tier-3 compound is 5
/// reactions above its deepest base mineral, so 8 only bounds the recursion.
const MAX_DEPTH: u32 = 8;

/// A squad's formation (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// One attacker and one healer.
    Duo,
    /// Two attackers and two healers.
    Quad,
    /// One siege breaker (P11.5, ADR-065): a sortie of one creep, planned by the breaker's body
    /// solver (`offense::breaker`), never by [`plan`].
    Breaker,
}

impl Shape {
    /// The shapes a squad's plan tries, the smaller first.
    pub const ALL: [Self; 2] = [Self::Duo, Self::Quad];

    /// Unit: creeps.
    pub const fn attackers(self) -> u32 {
        match self {
            Self::Duo => 1,
            Self::Quad => 2,
            Self::Breaker => 0,
        }
    }

    /// Unit: creeps.
    pub const fn healers(self) -> u32 {
        self.attackers()
    }

    /// Unit: creeps.
    pub const fn members(self) -> u32 {
        match self {
            Self::Breaker => 1,
            _ => self.attackers() + self.healers(),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Duo => "duo",
            Self::Quad => "quad",
            Self::Breaker => "breaker",
        }
    }
}

/// The compound that boosts each part type of a plan, or `None` for an unboosted type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Boosts {
    pub tough: Option<ResourceType>,
    pub attack: Option<ResourceType>,
    pub heal: Option<ResourceType>,
    pub moves: Option<ResourceType>,
}

impl Boosts {
    /// The compound for `part`; `None` for an unboosted type or a type a plan never boosts.
    pub const fn of(&self, part: Part) -> Option<ResourceType> {
        match part {
            Part::Tough => self.tough,
            Part::Attack => self.attack,
            Part::Heal => self.heal,
            Part::Move => self.moves,
            _ => None,
        }
    }
}

/// The part types a plan may boost, in [`Boosts`]' order.
pub const BOOSTED: [Part; 4] = [Part::Tough, Part::Attack, Part::Heal, Part::Move];

/// What `compound` multiplies `part`'s action by (`BOOSTS[part][compound]`: `attack` for ATTACK,
/// `heal` for HEAL, `fatigue` for MOVE); `None` when it does not boost that part, and for TOUGH,
/// which a compound boosts by a damage ratio instead.
///
/// Uses: rustedscreep_consts::ResourceType::boost (the `BOOSTS` table, V131).
pub fn multiplier(part: Part, compound: ResourceType) -> Option<u32> {
    match (part, compound.boost()) {
        (Part::Attack, Some(Boost::Attack(m)))
        | (Part::Heal, Some(Boost::Heal(m)))
        | (Part::Move, Some(Boost::Move(m))) => Some(m),
        _ => None,
    }
}

/// Whether `compound` boosts `part` (`BOOSTS[part][compound]` exists, V131, V527).
///
/// Uses: rustedscreep_consts::ResourceType::boost.
pub fn boosts_part(part: Part, compound: ResourceType) -> bool {
    multiplier(part, compound).is_some()
        || (part == Part::Tough && matches!(compound.boost(), Some(Boost::Tough(_))))
}

/// The compounds that boost `part`, in [`LAB_RESOURCES`]' order (for TOUGH, ATTACK, HEAL and MOVE,
/// a tier-1, a tier-2 and a tier-3 compound each).
///
/// Uses: rustedscreep_consts::ResourceType::boost.
pub fn compounds_for(part: Part) -> impl Iterator<Item = ResourceType> {
    LAB_RESOURCES
        .iter()
        .copied()
        .filter(move |&c| boosts_part(part, c))
}

/// The base minerals one unit of `kind` consumes: 1 for a resource no reaction makes, and for a
/// compound the sum of its two reagents' counts, since a reaction takes as much of each reagent as
/// it makes (`LAB_REACTION_AMOUNT` of each for as much product, V405). XGHO2, for one, counts 8: X,
/// then GHO2's GO and OH, GO's G and O, G's ZK and UL, each of those two base minerals.
///
/// Uses: `REACTIONS` (`ResourceType::reaction_components`, V409).
pub fn base_minerals(kind: ResourceType) -> u32 {
    fn count(kind: ResourceType, depth: u32) -> u32 {
        match kind.reaction_components() {
            Some([a, b]) if depth < MAX_DEPTH => {
                let d = depth.saturating_add(1);
                count(a, d).saturating_add(count(b, d))
            }
            _ => 1,
        }
    }
    count(kind, 0)
}

/// The MOVE parts that carry `weight` other parts one step a tick on plain ground, each MOVE part
/// boosted by `mult` (`fatigue`, 1 unboosted): the least `m` with `m × mult × MOVE_POWER ≥ weight
/// × MOVE_COST_PLAIN`, so a step's fatigue is gone by the next tick (V54, V55; the same rule as
/// [`super::Gait::step_ticks`] giving 1). At least 1, since a creep with no MOVE part cannot move.
/// Unit: parts.
///
/// Uses: rustedscreep_consts::{MOVE_POWER, MOVE_COST_PLAIN}.
pub fn moves_for(weight: u32, mult: u32) -> u32 {
    let removes = MOVE_POWER.saturating_mul(mult.max(1));
    weight
        .saturating_mul(MOVE_COST_PLAIN)
        .div_ceil(removes)
        .max(1)
}

/// A body of `tough` TOUGH parts, `work` parts of type `kind`, and `moves` MOVE parts, in that
/// order; `None` when it would be empty or longer than `MAX_CREEP_SIZE`.
pub(crate) fn build(tough: u32, kind: Part, work: u32, moves: u32) -> Option<Body> {
    let len = tough.checked_add(work)?.checked_add(moves)?;
    if len == 0 || len > MAX_CREEP_SIZE {
        return None;
    }
    let mut parts = [Part::Move; MAX_PARTS];
    let (t, w) = (tough as usize, work as usize);
    for (i, slot) in parts.iter_mut().enumerate().take(len as usize) {
        *slot = if i < t {
            Part::Tough
        } else if i < t + w {
            kind
        } else {
            Part::Move
        };
    }
    Body::new(parts.get(..len as usize)?)
}

/// What the spawn charges for `count` parts of `part`. Unit: energy.
///
/// Uses: `BODYPART_COST` (`Part::cost`).
fn parts_cost(part: Part, count: u32) -> u32 {
    part.cost().saturating_mul(count)
}

/// The body as a snapshot read of a creep spawned with it and boosted by `boosts`: each part with
/// its type's compound.
pub(crate) fn reads(body: &Body, boosts: &Boosts) -> ([BodyPartRead; MAX_PARTS], usize) {
    let mut out = [BodyPartRead {
        part: Part::Move,
        boost: None,
    }; MAX_PARTS];
    for (slot, &part) in out.iter_mut().zip(body.parts()) {
        *slot = BodyPartRead {
            part,
            boost: boosts.of(part),
        };
    }
    (out, body.len())
}

/// A body's hits when whole: `BODYPART_HITS` a part (V282). Unit: hit points.
///
/// Uses: rustedscreep_consts::extra::BODYPART_HITS.
fn hits_max(len: usize) -> u32 {
    u32::try_from(len)
        .unwrap_or(u32::MAX)
        .saturating_mul(BODYPART_HITS)
}

/// What a member of `parts` loses to `fire` on its first tick, whole and with no heal, and on its
/// second, with the first's loss not yet healed (module docs, condition 1): the engine's damage on
/// a boosted body ([`damage_taken`], V287). Unit: hit points.
fn losses(parts: &[BodyPartRead], fire: u32) -> (u32, u32) {
    let max = hits_max(parts.len());
    let first = damage_taken(parts, max, fire);
    let second = damage_taken(parts, max.saturating_sub(first), fire);
    (first, second)
}

/// The `damage` ratio of a TOUGH boost in hundredths (`BOOSTS.tough[compound].damage`: 70, 50
/// or 30), the engine's decimal; `None` for a compound that is not a TOUGH boost.
///
/// Uses: rustedscreep_consts::ResourceType::boost (V131, V287).
pub fn tough_ratio(compound: ResourceType) -> Option<u32> {
    match compound.boost() {
        Some(Boost::Tough(ratio)) => {
            let h = (f64::from(ratio) * 100.0).round();
            // A ratio within (0, 1): the cast is of a whole number in range.
            (h > 0.0 && h < 100.0).then_some(h as u32)
        }
        _ => None,
    }
}

/// The TOUGH parts a member needs against `fire` (module docs, condition 1), boosted with
/// `compound` or unboosted (`None`): the least count whose hits hold the loss of two ticks of the
/// whole fire with no heal, so the parts behind them keep all theirs, and whose hits left after
/// them still absorb a third tick's whole fire: a boosted part absorbs its hits over its ratio
/// (V287), an unboosted one its hits. A body loses hits from its first part and the parts behind
/// keep theirs until the TOUGH is spent (V283), so one MOVE part stands for them here.
///
/// An unboosted TOUGH part reduces nothing (V279), so it needs `3 × fire / BODYPART_HITS` parts,
/// rounded up, and its member loses the whole fire each tick. A boosted part saves `1 − ratio` of
/// what it absorbs, so it needs about `3 × ratio × fire / BODYPART_HITS` parts, fewer for each
/// better tier, for a member that loses only the ratio of the fire. Two ticks' room is what keeps
/// a member's working parts whole when split fire leaves several members carrying a loss (the
/// combat-math audit's H1, ADR-056): one tick's room let a duo whose heal just covered its loss
/// spiral under random splits. 0 for no fire; `None` for a boost with no fire (no part to boost,
/// the unboosted set's twin), a compound that is not a TOUGH boost, or a count above
/// `MAX_CREEP_SIZE` − 2 (a member also needs a work part and a MOVE part). Unit: parts.
///
/// Uses: rustedscreep_consts::MAX_CREEP_SIZE; rustedscreep_consts::extra::BODYPART_HITS (and
/// through [`damage_taken`]); [`tough_ratio`].
pub fn tough_for(compound: Option<ResourceType>, fire: u32) -> Option<u32> {
    let ratio = match compound {
        Some(c) => Some(tough_ratio(c)?),
        None => None,
    };
    if fire == 0 {
        return compound.is_none().then_some(0);
    }
    let filler = BodyPartRead {
        part: Part::Move,
        boost: None,
    };
    let mut parts = [filler; MAX_PARTS];
    for n in 1..MAX_PARTS.saturating_sub(1) {
        if let Some(slot) = parts.get_mut(n - 1) {
            *slot = BodyPartRead {
                part: Part::Tough,
                boost: compound,
            };
        }
        let body = parts.get(..=n)?;
        let max = hits_max(body.len());
        let first = damage_taken(body, max, fire);
        let second = damage_taken(body, max.saturating_sub(first), fire);
        let tough = hits_max(n);
        let spent = first.saturating_add(second);
        if spent > tough {
            continue;
        }
        // What is left absorbs `left × 100 / ratio` of the next fire, the ratio in hundredths
        // (100 unboosted: hit points alone).
        let h = ratio.unwrap_or(100);
        let holds = u64::from(tough - spent).saturating_mul(100)
            >= u64::from(fire).saturating_mul(u64::from(h));
        if holds {
            return u32::try_from(n).ok();
        }
    }
    None
}

/// What a plan needs of one compound: the parts it boosts across the squad, the compound and the
/// energy the boosting takes (V528). Each is one lab's load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Load {
    pub compound: ResourceType,
    pub part: Part,
    /// Unit: parts.
    pub parts: u32,
    /// `parts × LAB_BOOST_MINERAL`. Unit: units.
    pub units: u32,
    /// `parts × LAB_BOOST_ENERGY`. Unit: energy.
    pub energy: u32,
}

/// A squad that holds against a target (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SquadPlan {
    pub shape: Shape,
    /// Every attacker's body: TOUGH, ATTACK, MOVE.
    pub attacker: Body,
    /// Every healer's body: TOUGH, HEAL, MOVE.
    pub healer: Body,
    pub boosts: Boosts,
    /// The most damage one member is planned to take a tick: the towers' full fire with the margin.
    /// Unit: hit points.
    pub fire: u32,
    /// The most the towers are planned to restore a tick: their full repair with the margin. Unit:
    /// hit points.
    pub repair: u32,
    /// The most a member loses to a tick's fire with no heal, on its first tick, and on the next
    /// (module docs, conditions 1 and 2), over both roles. Unit: hit points.
    pub first_loss: u32,
    pub loss: u32,
    /// The healers' heal on one member a tick, at least [`Self::loss`]. Unit: hit points.
    pub heal: u32,
    /// The attackers' damage on one target a tick, above [`Self::repair`]. Unit: hit points.
    pub attack: u32,
    /// The base minerals of the plan's compounds ([`base_minerals`]). Unit: units.
    pub minerals: u64,
    /// The spawns' energy and the boosts'. Unit: energy.
    pub energy: u64,
    /// The squad's ticks at its post ([`super::sim::intel_ticks`]). Unit: ticks.
    pub ticks: u32,
    /// The tick (from 1) the attackers break the target's rampart under the full repair
    /// ([`breach_ticks`]); `None` when it has none to break. Unit: ticks.
    pub breach: Option<u32>,
}

impl SquadPlan {
    /// Parts of type `part` across the squad.
    pub fn parts(&self, part: Part) -> u32 {
        let per = |b: &Body| u32::try_from(b.count(part)).unwrap_or(u32::MAX);
        per(&self.attacker)
            .saturating_mul(self.shape.attackers())
            .saturating_add(per(&self.healer).saturating_mul(self.shape.healers()))
    }

    /// One [`Load`] for each compound the plan uses, in [`BOOSTED`]'s order.
    ///
    /// Uses: rustedscreep_consts::{LAB_BOOST_MINERAL, LAB_BOOST_ENERGY}.
    pub fn loads(&self) -> impl Iterator<Item = Load> + '_ {
        BOOSTED.into_iter().filter_map(|part| {
            let compound = self.boosts.of(part)?;
            let parts = self.parts(part);
            Some(Load {
                compound,
                part,
                parts,
                units: parts.saturating_mul(LAB_BOOST_MINERAL),
                energy: parts.saturating_mul(LAB_BOOST_ENERGY),
            })
        })
    }

    /// The compounds the plan uses. Unit: compounds.
    pub fn compounds(&self) -> u32 {
        BOOSTED
            .iter()
            .filter(|&&p| self.boosts.of(p).is_some())
            .count() as u32
    }

    /// The order a plan is preferred in (module docs): fewer minerals, less energy, fewer members,
    /// more attack.
    pub(crate) fn key(&self) -> (u64, u64, u32, Reverse<u32>) {
        (
            self.minerals,
            self.energy,
            self.shape.members(),
            Reverse(self.attack),
        )
    }
}

/// What a plan is made for.
#[derive(Clone, Copy, Debug)]
pub struct PlanInput<'a> {
    /// The target's towers, as the atlas last counted them.
    pub towers: u8,
    /// The home's energy capacity (`energyCapacityAvailable`): the most one body may cost. Unit:
    /// energy.
    pub capacity: u32,
    /// The home's own labs: the most compounds a plan may use. Unit: labs.
    pub labs: u32,
    /// The compounds on hand ([`pooled`]).
    pub stock: &'a Stock,
    /// The most the whole plan may cost: the home's offense balance at launch, or `u64::MAX` for
    /// no cap. Unit: energy.
    pub max_energy: u64,
    /// The rampart the attackers must break first ([`breach_for`]); `None` for none.
    pub breach: Option<Breach>,
    /// Rooms from the home to the target (`spawning::room_distance`), for the squad's ticks at its
    /// post. Unit: rooms.
    pub distance: u32,
}

/// The rampart a squad must break before anything else (module docs, condition 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Breach {
    /// Its hits when the squad starts on it. Unit: hit points.
    pub hits: u32,
    /// Its most hits, which a repair never passes (V534). Unit: hit points.
    pub hits_max: u32,
}

/// The rampart the atlas implies for a target: for an owned room at `level` that the atlas counts
/// any rampart in, one of `offense.rampart_hits` (the atlas counts ramparts, not their hits), at
/// most `RAMPART_HITS_MAX` at that level, which is its maximum; `None` for a reserved room, a room
/// with no rampart, or a level that allows none. The combat simulation's battle from the atlas
/// strikes the same rampart first ([`super::sim::intel_objectives`]).
///
/// Uses: rustedscreep_consts::RAMPART_HITS_MAX (`rampart_hits_max`).
pub fn breach_for(kind: TargetKind, ramparts: u8, cfg: &OffenseConfig) -> Option<Breach> {
    let TargetKind::Owned { level } = kind else {
        return None;
    };
    let hits_max = rampart_hits_max(u32::from(level));
    let hits = cfg.rampart_hits.min(hits_max);
    (ramparts > 0 && hits > 0).then_some(Breach { hits, hits_max })
}

/// The tick (from 1) an `attack` a tick breaks `b` while towers restore `repair` a tick to it, up
/// to its maximum, in the combat simulation's order (module docs, condition 5; ADR-057 amendment
/// 1: each tick, the slower of the repair's two places around the strike); `None` when it never
/// falls. [`breach_for`] gives `hits` at most `hits_max`; above it, `hits` is taken as the
/// maximum, which can only make the fall later.
///
/// - A strike of at least `min(max, hits + repair)` breaks it on tick 1, in either order.
///   Otherwise the attack is below `max`, and while it does not beat the repair it never breaks.
/// - While it does, by `net = attack − repair`, and the strike alone leaves the rampart standing
///   (its hits above `attack`), the strike first is the slower order: the repair after it is never
///   capped, since `hits − net < max`, so it loses `net` a tick. That lasts
///   `k = ceil((hits − attack) / net)` ticks and leaves `h = hits − k × net`, at most `attack`.
/// - On tick `k + 1` the strike alone would break it and only the repair first saves it, leaving
///   `min(h + repair, max) − attack` when that is positive. That is at most `h − net` and at most
///   `max − attack`, so on every later tick the strike alone would break it too and the repair
///   first is not capped: it loses `net` a tick and breaks on the first tick it starts with at
///   most `net`.
///
/// So it breaks on tick `k + 1 + ceil(max(0, min(h + repair, max) − attack) / net)`. Unit: ticks.
pub fn breach_ticks(attack: u32, repair: u32, b: &Breach) -> Option<u32> {
    let max = b.hits_max.max(b.hits);
    if attack >= b.hits.saturating_add(repair).min(max) {
        return Some(1);
    }
    let net = attack.checked_sub(repair).filter(|&n| n > 0)?;
    let k = b.hits.saturating_sub(attack).div_ceil(net);
    let h = b.hits.saturating_sub(k.saturating_mul(net));
    let rest = h
        .saturating_add(repair)
        .min(max)
        .saturating_sub(attack)
        .div_ceil(net);
    k.checked_add(1)?.checked_add(rest)
}

/// Why no plan holds (in the order [`plan`] finds it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPlan {
    /// None holds within the home's energy capacity, `MAX_CREEP_SIZE`, and one lab's load a
    /// compound (`LAB_MINERAL_CAPACITY`, `LAB_ENERGY_CAPACITY`), even with every compound in
    /// stock, every lab it needs, and no energy cap.
    Beyond,
    /// None breaks the target's rampart within its ticks at the post (condition 5), even with every
    /// compound in stock, every lab it needs, and no energy cap.
    Breach,
    /// Only plans with compounds the stock lacks hold, even with no energy cap. Named before
    /// [`Self::Energy`], since a larger balance never brings a compound (ADR-056 amendment 2).
    Stock,
    /// Plans from the stock hold, but only above [`PlanInput::max_energy`].
    Energy,
    /// Only plans with more compounds than the home has labs hold.
    Labs,
}

impl NoPlan {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Beyond => "beyond what the home can build and boost",
            Self::Breach => "too weak to break the rampart in its life",
            Self::Energy => "over the energy cap",
            Self::Stock => "short of compounds",
            Self::Labs => "too few labs",
        }
    }
}

/// The limits a search keeps: the stock, the home's labs, [`PlanInput::max_energy`], and the
/// breach (condition 5).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub stock: bool,
    pub labs: bool,
    pub energy: bool,
    /// Condition 5 (module docs).
    pub breach: bool,
}

impl Limits {
    /// Every limit kept.
    pub const ALL: Self = Self {
        stock: true,
        labs: true,
        energy: true,
        breach: true,
    };
    /// None kept.
    pub const NONE: Self = Self {
        stock: false,
        labs: false,
        energy: false,
        breach: false,
    };
}

/// The towers' fire and repair with the margin (module docs): `towers × TOWER_POWER_ATTACK` and
/// `towers × TOWER_POWER_REPAIR`, each times `offense.fire_margin_pct` / 100, rounded up. Unit:
/// hit points a tick.
///
/// Uses: rustedscreep_consts::{TOWER_POWER_ATTACK, TOWER_POWER_REPAIR} (V239, V533).
pub fn fire_and_repair(towers: u8, cfg: &OffenseConfig) -> (u32, u32) {
    let scale = |power: u32| {
        let v = u64::from(towers)
            .saturating_mul(u64::from(power))
            .saturating_mul(u64::from(cfg.fire_margin_pct))
            .div_ceil(100);
        u32::try_from(v).unwrap_or(u32::MAX)
    };
    (scale(TOWER_POWER_ATTACK), scale(TOWER_POWER_REPAIR))
}

/// The squad to send against a target with `input.towers` towers (module docs): the plan that
/// holds and spends the fewest minerals, or why none holds.
///
/// Uses: see [`fire_and_repair`], [`tough_for`], [`moves_for`], [`base_minerals`],
/// [`breach_ticks`], [`super::sim::intel_ticks`]; rustedscreep_consts::{ATTACK_POWER, HEAL_POWER,
/// LAB_BOOST_MINERAL, LAB_BOOST_ENERGY, LAB_MINERAL_CAPACITY, LAB_ENERGY_CAPACITY,
/// MAX_CREEP_SIZE}, `BODYPART_COST`.
pub fn plan(input: &PlanInput<'_>, cfg: &OffenseConfig) -> Result<SquadPlan, NoPlan> {
    if let Some(p) = search(input, cfg, Limits::ALL) {
        return Ok(p);
    }
    if search(input, cfg, Limits::NONE).is_none() {
        return Err(NoPlan::Beyond);
    }
    let breach_only = Limits {
        breach: true,
        ..Limits::NONE
    };
    if search(input, cfg, breach_only).is_none() {
        return Err(NoPlan::Breach);
    }
    let with_stock = Limits {
        stock: true,
        ..breach_only
    };
    if search(input, cfg, with_stock).is_none() {
        return Err(NoPlan::Stock);
    }
    let with_energy = Limits {
        energy: true,
        ..with_stock
    };
    if search(input, cfg, with_energy).is_none() {
        return Err(NoPlan::Energy);
    }
    Err(NoPlan::Labs)
}

/// Every plan that holds under `limits`, in the order [`search`] tries them: the shapes, then
/// each part type's compound (none first, then [`compounds_for`]' order).
pub(crate) fn holding(
    input: &PlanInput<'_>,
    cfg: &OffenseConfig,
    limits: Limits,
    mut each: impl FnMut(SquadPlan),
) {
    let (fire, repair) = fire_and_repair(input.towers, cfg);
    let options = |part: Part| std::iter::once(None).chain(compounds_for(part).map(Some));
    for shape in Shape::ALL {
        for tough in options(Part::Tough) {
            // The TOUGH count depends only on its compound and the fire.
            let Some(tough_n) = tough_for(tough, fire) else {
                continue;
            };
            for attack in options(Part::Attack) {
                for heal in options(Part::Heal) {
                    for moves in options(Part::Move) {
                        let boosts = Boosts {
                            tough,
                            attack,
                            heal,
                            moves,
                        };
                        if let Some(p) =
                            evaluate(shape, boosts, tough_n, fire, repair, input, limits)
                        {
                            each(p);
                        }
                    }
                }
            }
        }
    }
}

/// The preferred plan that holds under `limits` ([`SquadPlan::key`], the first on a tie).
fn search(input: &PlanInput<'_>, cfg: &OffenseConfig, limits: Limits) -> Option<SquadPlan> {
    let mut best: Option<SquadPlan> = None;
    holding(input, cfg, limits, |p| {
        if best.is_none_or(|b| p.key() < b.key()) {
            best = Some(p);
        }
    });
    best
}

/// One shape with one set of boosts (module docs), or `None` when it does not hold or breaks a
/// limit.
fn evaluate(
    shape: Shape,
    boosts: Boosts,
    tough_n: u32,
    fire: u32,
    repair: u32,
    input: &PlanInput<'_>,
    limits: Limits,
) -> Option<SquadPlan> {
    let mult = |part: Part| boosts.of(part).map_or(Some(1), |c| multiplier(part, c));
    let move_m = mult(Part::Move)?;
    let attack_m = mult(Part::Attack)?;
    let heal_m = mult(Part::Heal)?;

    // The attacker: the most ATTACK parts that fit with the TOUGH and their MOVE (condition 4).
    let attacker = (1..=MAX_CREEP_SIZE).rev().find_map(|a| {
        let weight = tough_n.checked_add(a)?;
        let m = moves_for(weight, move_m);
        let cost = parts_cost(Part::Tough, tough_n)
            .saturating_add(parts_cost(Part::Attack, a))
            .saturating_add(parts_cost(Part::Move, m));
        if weight.saturating_add(m) > MAX_CREEP_SIZE || cost > input.capacity {
            return None;
        }
        build(tough_n, Part::Attack, a, m)
    })?;
    let attack_parts = u32::try_from(attacker.count(Part::Attack)).ok()?;
    // Condition 3.
    let attack = shape
        .attackers()
        .saturating_mul(attack_parts)
        .saturating_mul(ATTACK_POWER)
        .saturating_mul(attack_m);
    if attack <= repair {
        return None;
    }
    // Condition 1 on the attacker.
    let (a_reads, a_len) = reads(&attacker, &boosts);
    let (a_first, a_second) = losses(a_reads.get(..a_len)?, fire);
    if a_first >= hits_max(a_len) {
        return None;
    }

    // The healer: the fewest HEAL parts that cover condition 2 for both roles.
    let per_part = shape
        .healers()
        .saturating_mul(HEAL_POWER)
        .saturating_mul(heal_m);
    let mut h = a_second.max(a_first).div_ceil(per_part.max(1)).max(1);
    let (healer, first, second) = loop {
        let m = moves_for(tough_n.saturating_add(h), move_m);
        let cost = parts_cost(Part::Tough, tough_n)
            .saturating_add(parts_cost(Part::Heal, h))
            .saturating_add(parts_cost(Part::Move, m));
        if cost > input.capacity {
            return None;
        }
        let healer = build(tough_n, Part::Heal, h, m)?;
        let (h_reads, h_len) = reads(&healer, &boosts);
        let (h_first, h_second) = losses(h_reads.get(..h_len)?, fire);
        if h_first >= hits_max(h_len) {
            return None;
        }
        // The first tick's loss too: the engine rounds the saving once, so a tie can make either
        // tick's loss the larger by one hit (V287).
        let need = a_second.max(h_second).max(a_first).max(h_first);
        if h.saturating_mul(per_part) >= need {
            break (healer, a_first.max(h_first), need);
        }
        h = need.div_ceil(per_part.max(1)).max(h.saturating_add(1));
    };

    let plan = SquadPlan {
        shape,
        attacker,
        healer,
        boosts,
        fire,
        repair,
        first_loss: first,
        loss: second,
        heal: h.saturating_mul(per_part),
        attack,
        minerals: 0,
        energy: 0,
        ticks: 0,
        breach: None,
    };
    // Condition 5: the rampart falls within the squad's ticks at its post.
    let ticks = super::sim::intel_ticks(&plan, input.distance);
    let breach = match input.breach {
        Some(b) => {
            let at = breach_ticks(attack, repair, &b);
            if limits.breach && at.is_none_or(|t| t > ticks) {
                return None;
            }
            at
        }
        None => None,
    };
    let plan = SquadPlan {
        ticks,
        breach,
        ..plan
    };

    // The loads, the labs and the stock.
    let mut minerals = 0u64;
    let mut boost_energy = 0u64;
    for load in plan.loads() {
        if load.parts == 0 || load.units > LAB_MINERAL_CAPACITY || load.energy > LAB_ENERGY_CAPACITY
        {
            return None;
        }
        if limits.stock {
            let held = lab_resource(load.compound)
                .and_then(|i| input.stock.get(i).copied())
                .unwrap_or(0);
            if load.units > held {
                return None;
            }
        }
        minerals = minerals.saturating_add(
            u64::from(load.units).saturating_mul(u64::from(base_minerals(load.compound))),
        );
        boost_energy = boost_energy.saturating_add(u64::from(load.energy));
    }
    if limits.labs && plan.compounds() > input.labs {
        return None;
    }
    let spawn = u64::from(attacker.cost())
        .saturating_mul(u64::from(shape.attackers()))
        .saturating_add(u64::from(healer.cost()).saturating_mul(u64::from(shape.healers())));
    let energy = spawn.saturating_add(boost_energy);
    if limits.energy && energy > input.max_energy {
        return None;
    }
    Some(SquadPlan {
        minerals,
        energy,
        ..plan
    })
}

/// The sum of `stocks`, as one pool ([`PlanInput::stock`], the user's "Any terminal").
pub fn pooled<'a>(stocks: impl IntoIterator<Item = &'a Stock>) -> Stock {
    let mut out = [0u32; LAB_RESOURCES.len()];
    for stock in stocks {
        for (o, s) in out.iter_mut().zip(stock) {
            *o = o.saturating_add(*s);
        }
    }
    out
}

/// A home's stock for the check: its terminal's, with what its labs hold added (a paused job's
/// labs go back to the terminal, and a lab that holds a plan's compound can boost from it).
pub fn home_stock(terminal: &Stock, labs: &[LabState]) -> Stock {
    let mut out = *terminal;
    for lab in labs {
        if let Some(slot) = lab.kind.and_then(lab_resource).and_then(|i| out.get_mut(i)) {
            *slot = slot.saturating_add(lab.amount);
        }
    }
    out
}

/// One send another terminal makes to the home before a launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fetch {
    pub from: RoomName,
    pub compound: ResourceType,
    /// Unit: units.
    pub amount: u32,
}

/// What [`check_stock`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StockCheck {
    /// The home holds every compound the plan needs.
    Ready,
    /// Other terminals hold the rest: the fetches list who sends what.
    Fetch,
    /// No terminal holds enough of `compound`: `missing` more is needed across them all.
    Short {
        compound: ResourceType,
        missing: u32,
    },
}

/// The stock check before a launch (module docs): whether `home`'s stock (its terminal and labs,
/// [`home_stock`]) covers every [`Load`] of `plan`, and otherwise the sends from `others` (each
/// other terminal's room and stock) that cover the rest, into `fetches` (cleared first). A
/// compound comes from the nearest terminals first (the lowest fee, [`terminal_range`], V432),
/// then the one holding more, then the room's name. On a shortage `fetches` is left empty and the
/// first short compound in the loads' order is named.
pub fn check_stock(
    plan: &SquadPlan,
    home: RoomName,
    home_stock: &Stock,
    others: &[(RoomName, Stock)],
    fetches: &mut Vec<Fetch>,
) -> StockCheck {
    check_loads(plan.loads(), home, home_stock, others, fetches)
}

/// [`check_stock`] for any plan's loads: a squad's or a siege breaker's (P11.5, ADR-065).
pub fn check_loads(
    loads: impl Iterator<Item = Load>,
    home: RoomName,
    home_stock: &Stock,
    others: &[(RoomName, Stock)],
    fetches: &mut Vec<Fetch>,
) -> StockCheck {
    fetches.clear();
    let held = |stock: &Stock, c: ResourceType| {
        lab_resource(c)
            .and_then(|i| stock.get(i).copied())
            .unwrap_or(0)
    };
    let mut order: Vec<usize> = Vec::with_capacity(others.len());
    for load in loads {
        let c = load.compound;
        let mut need = load.units.saturating_sub(held(home_stock, c));
        if need == 0 {
            continue;
        }
        order.clear();
        order.extend(
            others
                .iter()
                .enumerate()
                .filter(|(_, (room, stock))| *room != home && held(stock, c) > 0)
                .map(|(i, _)| i),
        );
        order.sort_by_key(|&i| {
            others.get(i).map(|(room, stock)| {
                (
                    terminal_range(home, *room),
                    Reverse(held(stock, c)),
                    room.packed_repr(),
                )
            })
        });
        for &i in &order {
            if need == 0 {
                break;
            }
            let Some((room, stock)) = others.get(i) else {
                continue;
            };
            let amount = need.min(held(stock, c));
            fetches.push(Fetch {
                from: *room,
                compound: c,
                amount,
            });
            need -= amount;
        }
        if need > 0 {
            fetches.clear();
            return StockCheck::Short {
                compound: c,
                missing: need,
            };
        }
    }
    if fetches.is_empty() {
        StockCheck::Ready
    } else {
        StockCheck::Fetch
    }
}

/// One lab's part of a boost: the index of a home lab (into the labs passed to [`assign_labs`])
/// and the load it is filled with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabLoad {
    pub lab: usize,
    pub load: Load,
}

/// The home lab that boosts each of `loads` (module docs), into `out` (cleared first, in the
/// loads' order): first each load's compound in a lab already holding it, then empty labs, then
/// labs holding no compound of the plan (emptied first), then any other, each pass in the labs'
/// order and each lab once, so no load takes a lab another load's compound already stands in (the
/// combat-math audit's M2). Returns false, with `out` empty, when the labs are too few.
pub fn assign_labs(
    loads: impl IntoIterator<Item = Load>,
    labs: &[LabState],
    out: &mut Vec<LabLoad>,
) -> bool {
    out.clear();
    let loads: Vec<Load> = loads.into_iter().collect();
    let mut chosen: Vec<Option<usize>> = vec![None; loads.len()];
    let holds = |l: &LabState, c: ResourceType| l.amount > 0 && l.kind == Some(c);
    let empty = |l: &LabState| l.amount == 0 || l.kind.is_none();
    let wanted = |l: &LabState| loads.iter().any(|ld| holds(l, ld.compound));
    for pass in 0..4 {
        for (k, load) in loads.iter().enumerate() {
            if chosen.get(k).copied().flatten().is_some() {
                continue;
            }
            let taken = |i: usize| chosen.contains(&Some(i));
            let fits = |l: &LabState| match pass {
                0 => holds(l, load.compound),
                1 => empty(l),
                2 => !wanted(l),
                _ => true,
            };
            let pick = labs
                .iter()
                .enumerate()
                .find(|&(i, l)| !taken(i) && fits(l))
                .map(|(i, _)| i);
            if let (Some(i), Some(slot)) = (pick, chosen.get_mut(k)) {
                *slot = Some(i);
            }
        }
    }
    for (load, lab) in loads.iter().zip(&chosen) {
        match lab {
            Some(lab) => out.push(LabLoad {
                lab: *lab,
                load: *load,
            }),
            None => {
                out.clear();
                return false;
            }
        }
    }
    true
}
