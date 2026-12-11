//! The sortie's state machine (ROADMAP P10.6, SPEC §4a, ADR-058): the pure half. [`Sorties`]
//! (`super::sorties`) reads each sortie's members and target room from the snapshot into the
//! facts and pictures here, and issues what these functions return.
//!
//! A **sortie** is one squad (ADR-056's duo or quad of attackers and healers) that a home sends at
//! one target room. It moves through six phases, each with an exit and explicit aborts ([`next`]):
//!
//! | Phase | What happens | Exit | Aborts |
//! |---|---|---|---|
//! | Stage | the members spawn at the home, each charged to the sortie's grant | every member out of its spawn | `offense.stage_ticks` since the launch; a death; an open threat at home; the target barred |
//! | Boost | the home's labs boost each member as planned, each boosted part's energy drawn from the grant | every member boosted | `offense.boost_ticks` in the phase; a shortage; Stage's |
//! | Approach | the members gather at the rally, go in together and form | the formation whole in the target room | the verdict; the shortest life too short; no way; a death; the target barred |
//! | Breach | the squad strikes a rampart or wall in its way | (to Clear when none is in the way) | the verdict; a member's TOUGH gone; the target barred |
//! | Clear | the squad strikes the room's structures in the user's order | nothing left to strike (to Leave) | as Breach |
//! | Leave | the members walk home and a spawn recycles each | no member left | none |
//!
//! Every abort goes to Leave (the user's "Leave and recycle", ADR-058). A barred target is one an
//! attack cannot touch any more ([`Bar`]): its owner is on the ally list, in safe mode, or its
//! room closed, or no other player holds it.
//!
//! A siege breaker's sortie (P11.5, ADR-065) is one creep and takes the same phases. In Approach
//! it is formed on its first tick in the target room with a whole read, and it also aborts when its body as it is no
//! longer holds ([`Facts::leave`]) or when that room holds an armed defender or a power creep
//! ([`Facts::defended`]). It stays in Breach until its breach is done or finds no way; its
//! survival rules end it from the work, not from [`next`].
//!
//! # What is struck first
//!
//! The user's "Towers, spawns, value" ([`objectives`]): the towers (each ends its fire and repair
//! when it falls), nearest first; then the spawns (no new defenders), nearest first; then every
//! other structure of the room's owner, and the room's containers, by build cost a hit
//! (`CONSTRUCTION_COST` over `hitsMax`), the most first. Ramparts, walls, roads and the controller
//! are never objectives.
//!
//! # Breach before clear
//!
//! A rampart shields what stands on its tile (V520), so a rampart on the objective's tile is struck
//! first. Otherwise the squad's cheapest way to the objective is a flow field on the room's grid
//! in which each rampart and wall costs the ticks the squad takes to break it ([`barrier_cost`]);
//! the first barrier on that way is struck first ([`choose_strike`]). A barrier stands in the way
//! only while the squad cannot walk around it more cheaply.
//!
//! # One tick of a squad in its target room
//!
//! [`squad_orders`]: each attacker next to the strike target strikes it (`attack`, V546); every
//! healer heals as [`plan_heals`] orders (the member carrying the most loss first, ADR-055
//! amendment 1), against each member's [`exposure`] to the towers with energy and the hostile
//! creeps; the formation steps toward the strike target ([`duo_step`], [`quad_step`]), and while it
//! holds there, trades places ([`rearrange`], the user's "Face and shield", ADR-055). A formation
//! that came apart regroups ([`quad_regroup`], or the duo's healer beside its attacker).
//!
//! # The verdict in the room
//!
//! [`RoomBattle`] turns a read of the target room into ADR-057's battle: the towers that hold the
//! energy to fire (`TOWER_ENERGY_COST`) at their ranges to each member and to the strike target;
//! the hostile creeps' damage on one member and their repair on the struck structure (ADR-057's
//! audit, M5); the strike target and then the objectives in order, with their hits; and the ticks
//! the squad's shortest life has left.

use std::cmp::Reverse;

use rustedscreep_consts::{
    Boost, CONTAINER_HITS, MAX_CREEP_SIZE, Part, Position, REPAIR_POWER, ResourceType,
    StructureType, TOWER_ENERGY_COST, TOWER_POWER_ATTACK,
};

use super::breaker_survival::Why as BreakerWhy;
use super::formation::{
    Hold, MAX_MEMBERS, Member, Moves, Step, duo_step, exposure, facing, quad_anchor, quad_step,
    rearrange,
};
use super::heal::{HealOrder, plan_heals};
use super::sim::{Battle, Fighter, MAX_TOWERS, Objective, SimTower, Why};
use crate::config::OffenseConfig;
use crate::defense::{Power, damage_taken};
use crate::movement::{Aim, BLOCKED, CostGrid, Dial, FlowField, Goal, Tile, UNREACHED};
use crate::snapshot::{BodyPartRead, ObjectHandle};

/// A sortie's phase (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Stage,
    Boost,
    Approach,
    Breach,
    Clear,
    Leave,
}

impl Phase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stage => "stage",
            Self::Boost => "boost",
            Self::Approach => "approach",
            Self::Breach => "breach",
            Self::Clear => "clear",
            Self::Leave => "leave",
        }
    }

    /// Whether the squad fights in this phase: in or next to its target room, it is Critical work
    /// (the user's "Critical in the fight", ADR-058).
    pub const fn fights(self) -> bool {
        matches!(self, Self::Breach | Self::Clear)
    }
}

/// Why the target can no longer be attacked (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    /// Its owner or reserver is on the ally list (ADR-054).
    Ally,
    /// Its owner's safe mode is active: no attack lands (V516).
    SafeMode,
    /// Its room is closed or respawn (ADR-054; a novice room no longer, its amendment 1).
    Closed,
    /// No other player owns or reserves it any more.
    Lost,
}

impl Bar {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ally => "an ally holds it",
            Self::SafeMode => "its owner is in safe mode",
            Self::Closed => "its room is closed to attacks",
            Self::Lost => "no other player holds it",
        }
    }
}

/// Why a sortie aborts (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Abort {
    /// The members did not all leave their spawns within `offense.stage_ticks` of the launch.
    StageTime,
    /// The boosts took more than `offense.boost_ticks`.
    BoostTime,
    /// No terminal holds `missing` more of `compound`.
    Short {
        compound: ResourceType,
        missing: u32,
    },
    /// The home has an open threat.
    Threat,
    /// The target is barred.
    Target(Bar),
    /// A member died before the fight.
    Death,
    /// The squad's shortest life cannot reach the target and fight.
    Life,
    /// The combat simulation's verdict turned to abort (ADR-057).
    Verdict(Why),
    /// A member's TOUGH parts are gone: the plan's margin is spent.
    Tough,
    /// No way to the target room was found, or in the fight none to the objectives left.
    NoWay,
    /// `offense.enabled` was turned off.
    Off,
    /// A siege breaker's survival rules (P11.4, ADR-064) on a tick in its target room, or before it
    /// goes in, the same bound from the atlas with its body as it is (P11.5, ADR-065), found it
    /// should leave.
    Breaker(BreakerWhy),
    /// A siege breaker entering its target room found a hostile creep with an ATTACK or
    /// RANGED_ATTACK part there, or a hostile power creep, which its plan does not count (P11.5,
    /// ADR-065; ADR-061's contract).
    Defended,
}

impl Abort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StageTime => "the members took too long to spawn",
            Self::BoostTime => "the boosts took too long",
            Self::Short { .. } => "the boosts' stock is short",
            Self::Threat => "its home is under threat",
            Self::Target(b) => b.as_str(),
            Self::Death => "a member died before the fight",
            Self::Life => "too little life left to fight",
            Self::Verdict(w) => w.as_str(),
            Self::Tough => "a member's TOUGH parts are gone",
            Self::NoWay => "no way to the target",
            Self::Off => "offense was turned off",
            Self::Breaker(w) => w.as_str(),
            Self::Defended => "armed defenders or a power creep in the room",
        }
    }
}

/// What the squad strikes: a rampart or wall in its way, or an objective.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strike {
    Barrier,
    Objective,
}

/// What a sortie knows this tick, for [`next`] (module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// `offense.enabled` is off: every sortie out leaves (the switch is the user's way to stop
    /// offense).
    pub off: bool,
    /// Members alive, spawning ones included. Unit: creeps.
    pub alive: u32,
    /// Members out of their spawns. Unit: creeps.
    pub out: u32,
    /// Members the sortie sends: the plan's, or after a reset those alive then. Unit: creeps.
    pub wanted: u32,
    /// A member died since the last tick.
    pub died: bool,
    /// The home has an open threat.
    pub threat: bool,
    pub bar: Option<Bar>,
    /// The plan boosts some part.
    pub boosts: bool,
    /// Every member is boosted as planned.
    pub boosted: bool,
    /// The boosts' stock is short: the first short compound and how much more is needed.
    pub short: Option<(ResourceType, u32)>,
    /// No way to the target room was found, or in the fight none to the objectives left.
    pub no_way: bool,
    /// The formation stands whole in the target room.
    pub formed: bool,
    /// The squad's shortest life cannot reach the target and fight.
    pub life_short: bool,
    /// The latest verdict aborts, and why.
    pub verdict: Option<Why>,
    /// A member's TOUGH parts are gone.
    pub tough: bool,
    /// What the squad would strike now; `None` with nothing left.
    pub strike: Option<Strike>,
    /// A siege breaker's judgment before it goes in leaves, and why (P11.5, ADR-065).
    pub leave: Option<BreakerWhy>,
    /// A siege breaker's target room, read as it enters, holds an armed hostile creep or a hostile
    /// power creep (P11.5, ADR-065).
    pub defended: bool,
}

/// What [`next`] decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Stay,
    Go(Phase),
    Abort(Abort),
    /// No member is left: the sortie ends.
    Done,
}

/// The state machine (module docs): from `phase`, begun at `since`, of a sortie launched at
/// `launched`, at tick `now`. A phase other than Stage with no member alive ends the sortie.
pub fn next(
    phase: Phase,
    since: u32,
    launched: u32,
    now: u32,
    f: &Facts,
    cfg: &OffenseConfig,
) -> Next {
    if f.alive == 0 && (phase != Phase::Stage || f.wanted == 0) {
        return Next::Done;
    }
    if f.off && phase != Phase::Leave {
        return Next::Abort(Abort::Off);
    }
    match phase {
        Phase::Leave => Next::Stay,
        Phase::Stage | Phase::Boost | Phase::Approach => {
            if let Some(b) = f.bar {
                return Next::Abort(Abort::Target(b));
            }
            if f.died {
                return Next::Abort(Abort::Death);
            }
            if f.threat && phase != Phase::Approach {
                return Next::Abort(Abort::Threat);
            }
            match phase {
                Phase::Stage => {
                    if now.saturating_sub(launched) >= cfg.stage_ticks {
                        Next::Abort(Abort::StageTime)
                    } else if f.wanted > 0 && f.out >= f.wanted {
                        Next::Go(if f.boosts {
                            Phase::Boost
                        } else {
                            Phase::Approach
                        })
                    } else {
                        Next::Stay
                    }
                }
                Phase::Boost => {
                    if let Some((compound, missing)) = f.short {
                        Next::Abort(Abort::Short { compound, missing })
                    } else if f.boosted {
                        Next::Go(Phase::Approach)
                    } else if now.saturating_sub(since) >= cfg.boost_ticks {
                        Next::Abort(Abort::BoostTime)
                    } else {
                        Next::Stay
                    }
                }
                _ => {
                    if f.no_way {
                        Next::Abort(Abort::NoWay)
                    } else if f.tough {
                        // Under fire in the room before it formed (the audit's M3).
                        Next::Abort(Abort::Tough)
                    } else if let Some(w) = f.verdict {
                        Next::Abort(Abort::Verdict(w))
                    } else if let Some(w) = f.leave {
                        Next::Abort(Abort::Breaker(w))
                    } else if f.defended {
                        Next::Abort(Abort::Defended)
                    } else if f.formed {
                        Next::Go(match f.strike {
                            Some(Strike::Barrier) => Phase::Breach,
                            Some(Strike::Objective) => Phase::Clear,
                            None => Phase::Leave,
                        })
                    } else if f.life_short {
                        Next::Abort(Abort::Life)
                    } else {
                        Next::Stay
                    }
                }
            }
        }
        Phase::Breach | Phase::Clear => {
            if let Some(b) = f.bar {
                Next::Abort(Abort::Target(b))
            } else if f.strike.is_none() {
                // Nothing left to strike: the room is cleared, whatever a verdict on an empty
                // battle says (it destroys nothing more).
                Next::Go(Phase::Leave)
            } else if f.no_way {
                // Objectives stand, but no way reaches them: waiting under fire gains nothing.
                Next::Abort(Abort::NoWay)
            } else if f.tough {
                Next::Abort(Abort::Tough)
            } else if let Some(w) = f.verdict {
                Next::Abort(Abort::Verdict(w))
            } else {
                let to = match f.strike {
                    Some(Strike::Barrier) => Phase::Breach,
                    _ => Phase::Clear,
                };
                if to == phase {
                    Next::Stay
                } else {
                    Next::Go(to)
                }
            }
        }
    }
}

/// One structure of the target room as a read gives it: another player's structure, a wall, or a
/// container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Building {
    pub handle: ObjectHandle,
    /// [`StructureType::Wall`] for a wall.
    pub kind: StructureType,
    pub tile: Tile,
    /// Unit: hit points.
    pub hits: u32,
    /// Unit: hit points.
    pub hits_max: u32,
    /// A tower's energy; 0 for every other type. Unit: energy.
    pub energy: u32,
}

impl Building {
    /// A rampart or a wall: it only stands in the way.
    pub const fn barrier(&self) -> bool {
        matches!(self.kind, StructureType::Rampart | StructureType::Wall)
    }

    /// Whether the squad ever strikes it as an objective (module docs).
    pub fn objective(&self) -> bool {
        !self.barrier()
            && self.hits > 0
            && !matches!(
                self.kind,
                StructureType::Road | StructureType::Controller | StructureType::Portal
            )
            && self.kind.construction_cost().is_some()
    }

    /// What its owner loses when it falls: its build cost (`CONSTRUCTION_COST`); 0 for a barrier.
    /// Unit: energy.
    pub fn value(&self) -> u64 {
        if self.barrier() {
            0
        } else {
            u64::from(self.kind.construction_cost().unwrap_or(0))
        }
    }

    /// A container's `hitsMax` is `CONTAINER_HITS` (V223); every other type's comes with the read.
    pub fn of_container(handle: ObjectHandle, tile: Tile, hits: u32) -> Self {
        Self {
            handle,
            kind: StructureType::Container,
            tile,
            hits,
            hits_max: CONTAINER_HITS,
            energy: 0,
        }
    }

    /// A tower that can fire: it holds `TOWER_ENERGY_COST` (V239).
    pub const fn armed_tower(&self) -> bool {
        matches!(self.kind, StructureType::Tower) && self.energy >= TOWER_ENERGY_COST
    }
}

/// The objectives of `buildings` in strike order (module docs, the user's "Towers, spawns,
/// value"), as indexes into `out` (cleared first): towers, then spawns, each nearest `from` first;
/// then the rest by build cost a hit, the most first, then nearest; the lower index on a tie.
///
/// Uses: `StructureType::construction_cost` (`CONSTRUCTION_COST`).
pub fn objectives(buildings: &[Building], from: Tile, out: &mut Vec<usize>) {
    out.clear();
    out.extend(
        buildings
            .iter()
            .enumerate()
            .filter(|(_, b)| b.objective())
            .map(|(i, _)| i),
    );
    let key = |i: usize| {
        let b = buildings.get(i);
        let class = b.map_or(3u8, |b| match b.kind {
            StructureType::Tower => 0,
            StructureType::Spawn => 1,
            _ => 2,
        });
        // Build cost per thousand hits, so the ratio keeps its order in integers.
        let per_hit = b.map_or(0, |b| {
            if class < 2 {
                0
            } else {
                b.value().saturating_mul(1_000) / u64::from(b.hits_max.max(1))
            }
        });
        let range = b.map_or(u8::MAX, |b| b.tile.range(from));
        (class, Reverse(per_hit), range, i)
    };
    out.sort_by_key(|&i| key(i));
}

/// What breaking a structure of `hits` costs on the breach grid (module docs): one step plus the
/// ticks the squad's `attack` a tick takes to break it, each tick priced as a step on plain
/// (`plain`, the movement profile's plain cost: a tick spent breaking is a tick not spent walking),
/// at most 254 (the most a grid step may cost). With no attack it costs the most. Every barrier of
/// more than about `254 / plain` ticks costs the same; among those the walk picks any (ADR-058's
/// risks).
pub fn barrier_cost(hits: u32, attack: u32, plain: u8) -> u8 {
    let most = BLOCKED - 1;
    if attack == 0 {
        return most;
    }
    let ticks = hits.div_ceil(attack);
    let cost = ticks
        .saturating_mul(u32::from(plain.max(1)))
        .saturating_add(u32::from(plain.max(1)));
    u8::try_from(cost.min(u32::from(most))).unwrap_or(most)
}

/// How many objectives [`choose_strike`] tries, a field each, before it gives up for the call.
pub const STRIKE_TRIES: usize = 4;

/// Scratch for [`choose_strike`] and the squad's fields, kept between ticks.
#[derive(Default)]
pub struct StrikeScratch {
    breach: CostGrid,
    blocks: CostGrid,
    field: FlowField,
    dial: Dial,
}

/// Whether the squad can break `b` on its way (module docs): a structure with hits, which is a
/// rampart, a wall, or another obstacle. A wall without hits (a novice area's border, V552) never
/// is.
fn breakable(b: &Building) -> bool {
    b.hits > 0 && b.hits_max > 0 && (b.barrier() || b.kind.is_obstacle())
}

/// The goal a squad's field aims at for `target`: within range 1 for a duo (or one member); for
/// a quad, the anchors whose 2×2 block touches it ([`Aim::Block`]).
fn goal_for(target: Tile, quad: bool) -> Aim {
    if quad {
        Aim::Block(target)
    } else {
        Aim::Near(Goal {
            tile: target,
            range: 1,
        })
    }
}

/// What the squad strikes now (module docs): the first objective of `order` (indexes into
/// `buildings`, at most [`STRIKE_TRIES`] tried) the way reaches, or what stands in the way. The
/// way is the cheapest from `from` (a quad's anchor, or a duo's attacker) on `room` (the room's
/// grid, which blocks every structure that is an obstacle) where each structure the squad can
/// break (a rampart, a wall, another obstacle of another player) costs [`barrier_cost`] for
/// `attack` a tick and `plain`; the first one on it (under the walker, or for a quad under its
/// block) is struck first, a rampart or wall as [`Strike::Barrier`], another structure as an
/// [`Strike::Objective`] (it is worth something too). A rampart on the tile of what is returned
/// is struck before it (V520). `None` with no objective, or none reachable.
#[allow(clippy::too_many_arguments)]
pub fn choose_strike(
    buildings: &[Building],
    order: &[usize],
    room: &CostGrid,
    quad: bool,
    from: Tile,
    attack: u32,
    plain: u8,
    s: &mut StrikeScratch,
) -> Option<(usize, Strike)> {
    // A rampart on the tile of `i` is struck first; then `i` itself.
    let shielded = |i: usize, kind: Strike| {
        let tile = buildings.get(i)?.tile;
        match buildings
            .iter()
            .position(|b| b.kind == StructureType::Rampart && b.tile == tile && b.hits > 0)
        {
            Some(r) if r != i => Some((r, Strike::Barrier)),
            _ => Some((i, kind)),
        }
    };
    s.breach.copy_from(room);
    for b in buildings.iter().filter(|b| breakable(b)) {
        if !b.tile.is_edge() {
            // Several structures on one tile (a rampart on a spawn): the dearest to break counts.
            let cost = barrier_cost(b.hits, attack, plain);
            let now = s.breach.cost(b.tile);
            if now == BLOCKED || now < cost {
                s.breach.set_cost(b.tile, cost);
            }
        }
    }
    let StrikeScratch {
        breach,
        blocks,
        field,
        dial,
    } = s;
    let grid: &CostGrid = if quad {
        blocks.fill_blocks(breach);
        blocks
    } else {
        breach
    };
    // At most a few fields a call: an objective no way reaches is passed over, and the rest wait
    // for the next whole read (the hot-path review).
    for &index in order.iter().take(STRIKE_TRIES) {
        let Some(o) = buildings.get(index) else {
            continue;
        };
        // The objective's own tile is its to break, not a step on the way.
        let goal = goal_for(o.tile, quad);
        if field.compute(grid, goal, dial) == 0 || field.distance(from) == UNREACHED {
            continue;
        }
        // Walk the cheapest way; the first structure under the walker (or its block) is in the
        // way.
        let mut at = from;
        for _ in 0..rustedscreep_consts::ROOM_AREA {
            if field.distance(at) == 0 {
                break;
            }
            let Some(next) = field.steps(grid, at).first() else {
                break;
            };
            at = next;
            let under = |b: &Building| {
                if quad {
                    b.tile.x().wrapping_sub(at.x()) <= 1 && b.tile.y().wrapping_sub(at.y()) <= 1
                } else {
                    b.tile == at
                }
            };
            // A rampart first where one stands with another structure.
            let hit = buildings
                .iter()
                .position(|b| breakable(b) && b.kind == StructureType::Rampart && under(b))
                .or_else(|| buildings.iter().position(|b| breakable(b) && under(b)));
            if let Some(h) = hit {
                let kind = if buildings.get(h).is_some_and(Building::barrier) {
                    Strike::Barrier
                } else {
                    Strike::Objective
                };
                return shielded(h, kind);
            }
        }
        return shielded(index, Strike::Objective);
    }
    None
}

/// The field toward `target` the formation walks on (module docs): on `room` (every structure
/// that is an obstacle blocked) for a duo, within range 1 of it; on the room's blocks for a quad,
/// the anchors whose block touches it ([`Aim::Block`]). Returns whether any tile reaches it. The
/// field and the blocks are left in `s`.
pub fn approach_field(room: &CostGrid, quad: bool, target: Tile, s: &mut StrikeScratch) -> bool {
    let StrikeScratch {
        blocks,
        field,
        dial,
        ..
    } = s;
    let goal = goal_for(target, quad);
    if quad {
        blocks.fill_blocks(room);
        field.compute(blocks, goal, dial) > 0
    } else {
        field.compute(room, goal, dial) > 0
    }
}

/// A hostile creep in the target room, for the exposure, the battle's fire and its repair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Foe {
    pub tile: Tile,
    pub power: Power,
    /// Its repair a tick on one structure: each live WORK part's `REPAIR_POWER`, boosted. Unit:
    /// hit points.
    pub repair: u32,
}

impl Foe {
    /// A foe from its body at `hits` (the live parts act, V286).
    ///
    /// Uses: rustedscreep_consts::REPAIR_POWER, the `BOOSTS` table's `repair` multipliers
    /// (through `ResourceType::boost`, rounded up).
    pub fn of(tile: Tile, parts: &[BodyPartRead], hits: u32) -> Self {
        let mut power = Power::default();
        let mut repair = 0u32;
        let len = parts.len();
        for (index, &part) in parts.iter().enumerate() {
            if crate::defense::part_hits(len, hits, index) == 0 {
                continue;
            }
            power.add_part(part);
            if part.part == Part::Work {
                let m = match part.boost.and_then(ResourceType::boost) {
                    Some(Boost::BuildAndRepair(m)) => (REPAIR_POWER as f32 * m).ceil() as u32,
                    _ => REPAIR_POWER,
                };
                repair = repair.saturating_add(m);
            }
        }
        Self {
            tile,
            power,
            repair,
        }
    }
}

/// One member of the squad this tick, with its role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SquadMember<'a> {
    pub member: Member<'a>,
    /// An attacker (else a healer).
    pub attacker: bool,
}

/// What a squad does this tick in its target room (module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Orders {
    /// Each member's move, in the members' order.
    pub moves: Moves,
    /// Why the formation holds, when it does not move.
    pub hold: Option<Hold>,
    /// Each member's heal.
    pub heals: [Option<HealOrder>; MAX_MEMBERS],
    /// Which members strike the target.
    pub strikes: [bool; MAX_MEMBERS],
    /// The rotation this tick came from [`rearrange`].
    pub rotated: bool,
}

/// The squad's orders this tick (module docs): `members` (at most [`MAX_MEMBERS`]), `target` the
/// strike target's tile, `towers` the armed towers' tiles, `foes` the hostile creeps, `field` the
/// [`approach_field`] in `s` on `room`, and `taken` the tiles a creep outside the squad holds.
#[allow(clippy::too_many_arguments)]
pub fn squad_orders(
    members: &[SquadMember<'_>],
    target: Tile,
    towers: &[(Tile, u32)],
    foes: &[(Tile, Power)],
    room: &CostGrid,
    s: &StrikeScratch,
    taken: impl Fn(Tile) -> bool,
    cfg: &OffenseConfig,
) -> Orders {
    let members = members.get(..members.len().min(MAX_MEMBERS)).unwrap_or(&[]);
    let n = members.len();
    let mut out = Orders::default();
    let mut plain = [Member {
        pos: Position::from_packed(0),
        hits: 0,
        fatigue: 0,
        parts: &[],
    }; MAX_MEMBERS];
    for (p, m) in plain.iter_mut().zip(members) {
        *p = m.member;
    }
    let plain = plain.get(..n).unwrap_or(&[]);
    // Strikes: an attacker with a live ATTACK part next to the target.
    let mut healers = [false; MAX_MEMBERS];
    for (i, m) in members.iter().enumerate() {
        let power = m.member.power();
        let next_to = m.member.tile().range(target) <= 1;
        if let Some(s) = out.strikes.get_mut(i) {
            *s = m.attacker && next_to && power.attack > 0;
        }
        if let Some(h) = healers.get_mut(i) {
            *h = !m.attacker && power.heal > 0;
        }
    }
    // Heals against every tower and foe in reach (ADR-057's M1).
    let mut incoming = [0u32; MAX_MEMBERS];
    for (inc, m) in incoming.iter_mut().zip(members) {
        *inc = exposure(m.member.tile(), towers, foes, 0);
    }
    let plan = plan_heals(plain, &healers, &incoming);
    out.heals = plan.orders;
    // Moves.
    let quad = n >= 3;
    let step = if quad {
        quad_step(plain, &s.field, &s.blocks, room, &taken)
    } else {
        duo_step(plain, &s.field, room, &taken)
    };
    match step {
        Step::Move(moves) => out.moves = moves,
        Step::Hold(hold) => {
            out.hold = Some(hold);
            if hold == Hold::Arrived && n >= 2 {
                // Hits at the next tick's start (this tick's damage, then the heals), and each
                // tile's exposure to the next tick's shots (V278).
                let mut healed = [0u32; MAX_MEMBERS];
                for order in plan.orders.iter().flatten() {
                    if let Some(h) = healed.get_mut(usize::from(order.target)) {
                        *h = h.saturating_add(order.amount);
                    }
                }
                let mut next = [Member {
                    pos: Position::from_packed(0),
                    hits: 0,
                    fatigue: 0,
                    parts: &[],
                }; MAX_MEMBERS];
                let mut tiles = [Tile::of(Position::from_packed(0)); MAX_MEMBERS];
                let mut exposed = [0u32; MAX_MEMBERS];
                for (i, m) in plain.iter().enumerate() {
                    let lost = damage_taken(m.parts, m.hits, incoming.get(i).copied().unwrap_or(0));
                    let hits = m
                        .hits
                        .saturating_sub(lost)
                        .saturating_add(healed.get(i).copied().unwrap_or(0))
                        .min(m.hits_max());
                    if let (Some(x), Some(t), Some(e)) =
                        (next.get_mut(i), tiles.get_mut(i), exposed.get_mut(i))
                    {
                        *x = Member { hits, ..*m };
                        *t = m.tile();
                        *e = exposure(m.tile(), towers, foes, 1);
                    }
                }
                let mut front = [false; MAX_MEMBERS];
                facing(
                    tiles.get(..n).unwrap_or(&[]),
                    target,
                    front.get_mut(..n).unwrap_or(&mut []),
                );
                if let Some(moves) = rearrange(
                    next.get(..n).unwrap_or(&[]),
                    exposed.get(..n).unwrap_or(&[]),
                    front.get(..n).unwrap_or(&[]),
                    cfg.rotate_margin,
                ) {
                    out.moves = moves;
                    out.rotated = true;
                }
            }
        }
    }
    out
}

/// Whether the squad stands as its formation (module docs): a quad's (or three's) members on one
/// 2×2 block, a duo's on adjacent tiles, one member alone; all in one room.
pub fn formed(members: &[Member<'_>]) -> bool {
    match members {
        [] => false,
        [_] => true,
        [a, b] => a.pos.room_name() == b.pos.room_name() && a.tile().range(b.tile()) == 1,
        _ => quad_anchor(members).is_some(),
    }
}

/// Whether `m`'s TOUGH parts are gone (module docs): its hits are at most what its other parts
/// hold, while it has TOUGH parts. Damage takes the first parts first (V283), and a plan's TOUGH
/// leads its body (ADR-056).
///
/// Uses: rustedscreep_consts::extra::BODYPART_HITS (through `Member::hits_max`).
pub fn tough_gone(m: &Member<'_>) -> bool {
    let tough = m.parts.iter().filter(|p| p.part == Part::Tough).count() as u32;
    if tough == 0 {
        return false;
    }
    let others = m
        .hits_max()
        .saturating_sub(tough.saturating_mul(rustedscreep_consts::extra::BODYPART_HITS));
    m.hits <= others
}

/// The battle a read of the target room gives (module docs), kept between the ticks of a time-sliced
/// verdict (`offense::sim::Judging`).
#[derive(Clone, Debug, Default)]
pub struct RoomBattle {
    bodies: Vec<BodyPartRead>,
    /// Each member's slice of `bodies`, tile, hits, whether it strikes, and cost.
    members: Vec<(usize, usize, Position, u32, bool, u64)>,
    towers: Vec<SimTower>,
    foe_fire: u32,
    foe_repair: u32,
    objectives: Vec<Objective>,
    ticks: u32,
}

impl RoomBattle {
    /// Fills the battle from a read (module docs): `members` with each one's cost (its spawn's
    /// energy and `LAB_BOOST_ENERGY` a boosted part), the strike target `strike` (an index into
    /// `buildings`) then `order`'s objectives, the armed towers, the `foes`, and `ticks` left;
    /// `reserved` for a reserved room, whose containers carry their source's yield.
    ///
    /// Uses: TOWER_ENERGY_COST (through [`Building::armed_tower`]).
    #[allow(clippy::too_many_arguments)]
    pub fn fill(
        &mut self,
        members: &[(SquadMember<'_>, u64)],
        buildings: &[Building],
        strike: Option<usize>,
        order: &[usize],
        foes: &[Foe],
        ticks: u32,
        reserved: bool,
    ) {
        self.bodies.clear();
        self.members.clear();
        self.towers.clear();
        self.objectives.clear();
        let target = strike.and_then(|i| buildings.get(i)).map(|b| b.tile);
        for (m, cost) in members.iter().take(MAX_MEMBERS) {
            let start = self.bodies.len();
            self.bodies
                .extend(m.member.parts.iter().take(MAX_CREEP_SIZE as usize));
            // Every attacker with a live ATTACK part strikes: the verdict is on the fight at the
            // target, wherever the squad stands now.
            let strikes = m.attacker && m.member.power().attack > 0;
            self.members.push((
                start,
                self.bodies.len(),
                m.member.pos,
                m.member.hits,
                strikes,
                *cost,
            ));
        }
        for b in buildings
            .iter()
            .filter(|b| b.armed_tower())
            .take(MAX_TOWERS)
        {
            let mut to_members = [0u32; MAX_MEMBERS];
            for (r, m) in to_members.iter_mut().zip(members) {
                *r = u32::from(b.tile.range(m.0.member.tile()));
            }
            self.towers.push(SimTower {
                to_members,
                to_target: target.map_or(0, |t| u32::from(b.tile.range(t))),
            });
        }
        self.foe_fire = foes.iter().fold(0u32, |sum, f| {
            sum.saturating_add(f.power.melee_damage())
                .saturating_add(f.power.ranged_damage())
        });
        self.foe_repair = foes
            .iter()
            .fold(0u32, |sum, f| sum.saturating_add(f.repair));
        // A reserved room's container is worth its source's yield too, as in the atlas's battle
        // (ADR-054's value; the combat-math audit's M2).
        let push = |objectives: &mut Vec<Objective>, b: &Building| {
            let value = if reserved && b.kind == StructureType::Container {
                super::targets::reserved_value(1)
            } else {
                b.value()
            };
            objectives.push(Objective {
                kind: b.kind,
                hits: b.hits.max(1),
                hits_max: b.hits_max.max(b.hits).max(1),
                count: 1,
                value,
            });
        };
        if let Some(b) = strike.and_then(|i| buildings.get(i)) {
            push(&mut self.objectives, b);
        }
        for &i in order {
            if Some(i) == strike {
                continue;
            }
            if let Some(b) = buildings.get(i) {
                push(&mut self.objectives, b);
            }
        }
        self.ticks = ticks;
    }

    /// Calls `f` with the battle (no allocation: the fighters stand in a fixed array).
    pub fn with<R>(&self, f: impl FnOnce(&Battle<'_>) -> R) -> R {
        let mut fighters = [Fighter {
            member: Member {
                pos: Position::from_packed(0),
                hits: 0,
                fatigue: 0,
                parts: &[],
            },
            strikes: false,
            cost: 0,
        }; MAX_MEMBERS];
        let mut n = 0usize;
        for (slot, &(start, end, pos, hits, strikes, cost)) in
            fighters.iter_mut().zip(&self.members)
        {
            *slot = Fighter {
                member: Member {
                    pos,
                    hits,
                    fatigue: 0,
                    parts: self.bodies.get(start..end).unwrap_or(&[]),
                },
                strikes,
                cost,
            };
            n += 1;
        }
        let battle = Battle {
            squad: fighters.get(..n).unwrap_or(&[]),
            towers: &self.towers,
            foe_fire: self.foe_fire,
            foe_repair: self.foe_repair,
            objectives: &self.objectives,
            ticks: self.ticks,
        };
        f(&battle)
    }

    /// The armed towers counted. Unit: towers.
    pub fn towers(&self) -> usize {
        self.towers.len()
    }
}

/// The energy of the creep a member's body cost: each part's `BODYPART_COST`, and
/// `LAB_BOOST_ENERGY` a boosted part (what its death loses, ADR-057). Unit: energy.
///
/// Uses: rustedscreep_consts::{LAB_BOOST_ENERGY, Part::cost}.
pub fn member_cost(parts: &[BodyPartRead]) -> u64 {
    parts.iter().fold(0u64, |sum, p| {
        let boost = if p.boost.is_some() {
            rustedscreep_consts::LAB_BOOST_ENERGY
        } else {
            0
        };
        sum.saturating_add(u64::from(p.part.cost()))
            .saturating_add(u64::from(boost))
    })
}

/// The energy a recycle at `ticks_to_live` returns of a body (V541, V542): each part's
/// `min(CREEP_PART_MAX_ENERGY, BODYPART_COST × lifeRate)` and a boosted part's
/// `LAB_BOOST_ENERGY × lifeRate` (`lifeRate = ticksToLive / CREEP_LIFE_TIME`, a recycle's rate of
/// 1.0), summed and floored once, as `_die.js` floors each resource's total (the combat-math
/// audit's L1). For the sortie's record. Unit: energy.
///
/// Uses: rustedscreep_consts::{CREEP_PART_MAX_ENERGY, CREEP_LIFE_TIME, LAB_BOOST_ENERGY}.
pub fn recycle_energy(parts: &[BodyPartRead], ticks_to_live: u32) -> u64 {
    let life = u64::from(rustedscreep_consts::CREEP_LIFE_TIME.max(1));
    let ttl = u64::from(ticks_to_live).min(life);
    // In units of 1 / life: each part's share capped at the cap times life, then one division.
    let cap = u64::from(rustedscreep_consts::CREEP_PART_MAX_ENERGY).saturating_mul(life);
    let mut sum = 0u64;
    for p in parts {
        sum = sum.saturating_add(u64::from(p.part.cost()).saturating_mul(ttl).min(cap));
        if p.boost.is_some() {
            sum = sum.saturating_add(u64::from(rustedscreep_consts::LAB_BOOST_ENERGY) * ttl);
        }
    }
    sum / life
}

/// The towers' fire a member at `tile` takes: `(tile, TOWER_POWER_ATTACK)` for each armed tower
/// of `buildings`, into `out` (cleared first), for [`exposure`].
///
/// Uses: TOWER_POWER_ATTACK, TOWER_ENERGY_COST.
pub fn armed_towers(buildings: &[Building], out: &mut Vec<(Tile, u32)>) {
    out.clear();
    out.extend(
        buildings
            .iter()
            .filter(|b| b.armed_tower())
            .map(|b| (b.tile, TOWER_POWER_ATTACK)),
    );
}
