//! Formations (ROADMAP P10.3, ADR-055): how a squad's creeps move together and trade places. Pure
//! Rust: P10.6's sortie state machine reads each member from the snapshot into a [`Member`], calls
//! these functions, and issues what they return. [`super::heal`] plans the members' heals.
//!
//! # The shapes
//!
//! - A **duo** is two creeps on adjacent tiles, usually an attacker and a healer. It moves as a
//!   train (a column whose followers step into the tiles their leaders leave): the member nearer
//!   the goal on the flow field steps first, and the other steps into the tile it left
//!   ([`duo_step`]). Either member can lead, so the same rule backs a duo off.
//! - A **quad** is four creeps on a 2×2 block. It moves by shifting all four members one tile the
//!   same way ([`quad_step`]). The block's top-left tile, its anchor, follows a flow field built on
//!   the grid of 2×2 blocks ([`crate::movement::CostGrid::fill_blocks`]), so the block only enters
//!   ground all four members fit on. A quad that lost a member moves on as three creeps on three
//!   tiles of one block, by the same rules.
//! - A **group** is several duos or quads sent at one target (the user's "Groups of duos/quads",
//!   ADR-055). Each formation still moves on its own; a formation ahead of the group's rearmost by
//!   more than `offense.group_spread` tiles holds until the rear closes up ([`group_holds`]).
//!
//! Crossing into another room is left to P10.6's approach: a block cannot stand on an edge tile
//! (a creep that ends a tick there changes rooms, V151), so the members cross one by one and the
//! quad forms again on the far side ([`quad_regroup`]).
//!
//! # Why every member waits for the slowest (fatigue sync)
//!
//! Fatigue is the cost a creep's weight adds to each move. Moving onto a tile adds the tile's rate
//! (`MOVE_COST_ROAD`, `MOVE_COST_PLAIN` or `MOVE_COST_SWAMP`) times the creep's weight, its parts
//! other than MOVE and CARRY, destroyed parts included (V54, V523); each tick then removes
//! `MOVE_POWER` per live MOVE part, times a MOVE boost's multiplier (V55, V524). A creep with any
//! fatigue at the tick's start cannot move (V50), and the engine refuses its move. Had its partners
//! moved anyway, the shape would split. So a formation moves only on a tick when every member can
//! move (the user's "Wait for all"), and holds whole otherwise; a waiting member still heals or
//! attacks. [`Gait::step_ticks`] gives each member's pace; P10.4 sizes the bodies to share one, and
//! a member that loses MOVE parts slows the whole formation.
//!
//! # What the engine does with moves into tiles other members leave
//!
//! The engine resolves every move in a room at once (V48). A creep standing on a tile blocks a
//! move into it only when the creep is not itself moving there (`checkObstacleAtXY` looks the
//! creep up among the tile winners, V525), so a member may step into a tile another member leaves
//! in the same tick, and any closed cycle of members (two swapping, three or four rotating) moves
//! together. When a mover is refused (it cannot move, or its tile is taken), every move into the
//! tile it would have left is refused too, back along the chain (`removeFromMatrix`, V52, V526):
//! a refused member cancels its whole cycle, and in a quad shifting one way, a refused front
//! member holds the member behind it while the other row goes on. So every step here checks every
//! destination before any member moves.
//!
//! That check sees only creeps standing on the destinations. A creep outside the formation that
//! moves into one of them in the same tick competes with the member for it, and the engine gives a
//! contested tile to one mover by its rates (V51): a member that loses stays where it is, and the
//! shape splits. P10.6's traffic manager must keep the bot's own creeps off a formation's tiles
//! and destinations; a hostile creep next to a destination can still win it, and the formation
//! then forms again ([`quad_regroup`], or a duo's trailing member walking back to its partner).
//!
//! # Trading places (rotation)
//!
//! In a duo or a quad every member stands next to every other, so any rearrangement of the members
//! over their own tiles is one move each, legal in one tick (above). [`rearrange`] picks the best
//! by the user's "Face and shield" (ADR-055): first, the fewest members that would die where they
//! stand if every tower and foe in reach shot them ([`exposure`]); then the most attack and
//! dismantle power on the tiles nearest the target ([`facing`]); then, only when it beats staying
//! put by more than `offense.rotate_margin` hits, the most effective hits left to the weakest
//! member. A member that cannot move keeps its tile.
//!
//! A rotation protects against the next tick's shots, not this tick's: every attack and tower shot
//! of a tick is aimed from the tiles creeps stood on at its start, and the moves happen after
//! (V278). So the caller passes each member's hits as they will be at the next tick's start (this
//! tick's damage and heals applied, as [`super::heal::plan_heals`] expects them) and the exposure
//! of each tile to the next tick's shots (a foe that can move reaches one tile farther). A
//! rotation also adds each moved member's step fatigue, which delays the formation's next step by
//! up to its pace ([`pace`]): P10.6 rearranges while the formation holds (at its target, or
//! waiting), not on a tick it needs to advance.

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    Boost, CREEP_RANGED_ACTION_RANGE, Direction, MOVE_POWER, Part, Position, ResourceType, RoomName,
};

use crate::defense::{Power, effective_hits, part_hits, tower_amount};
use crate::movement::{CostGrid, FlowField, Tile, UNREACHED};
use crate::snapshot::BodyPartRead;

/// The most members a formation holds: a quad's four.
pub const MAX_MEMBERS: usize = 4;

/// The offsets of a quad's four tiles from its anchor (the block's top-left tile).
const QUAD_OFFSETS: [(u8, u8); 4] = [(0, 0), (1, 0), (0, 1), (1, 1)];

/// Each member's move this tick, `None` for a member that stays, in the members' order.
pub type Moves = [Option<Direction>; MAX_MEMBERS];

/// One member of a formation this tick, as the snapshot reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member<'a> {
    pub pos: Position,
    /// Unit: hit points.
    pub hits: u32,
    /// `Creep.fatigue` at the tick's start (V160).
    pub fatigue: u32,
    /// The body, the first part first (V289).
    pub parts: &'a [BodyPartRead],
}

impl Member<'_> {
    /// `parts × BODYPART_HITS` (V282). Unit: hit points.
    ///
    /// Uses: rustedscreep_consts::extra::BODYPART_HITS.
    pub fn hits_max(&self) -> u32 {
        u32::try_from(self.parts.len())
            .unwrap_or(u32::MAX)
            .saturating_mul(BODYPART_HITS)
    }

    /// What its live parts can do ([`Power`]).
    pub fn power(&self) -> Power {
        let mut power = Power::default();
        let len = self.parts.len();
        for (index, &part) in self.parts.iter().enumerate() {
            if part_hits(len, self.hits, index) > 0 {
                power.add_part(part);
            }
        }
        power
    }

    pub fn gait(&self) -> Gait {
        Gait::of(self.parts, self.hits)
    }

    /// Whether the engine lets it move this tick: no fatigue at the tick's start and a live MOVE
    /// part (`canMove`, V50; a member is never pulled here).
    pub fn can_move(&self) -> bool {
        self.fatigue == 0 && self.gait().moves > 0
    }

    /// The least damage in one tick that kills it with no heal ([`effective_hits`]). Unit: hit
    /// points.
    pub fn effective_hits(&self) -> u32 {
        effective_hits(self.parts, self.hits)
    }

    pub(crate) fn tile(&self) -> Tile {
        Tile::of(self.pos)
    }
}

/// How fast one creep walks: what each move costs it in fatigue and what each tick removes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gait {
    /// The parts that make fatigue: every part but MOVE and CARRY, destroyed ones too (V523). No
    /// carried weight is counted: a formation's bodies have no CARRY part (a dismantler with one
    /// would fill it with energy from what it dismantles and grow heavier). Unit: parts.
    pub weight: u32,
    /// The live MOVE parts, each counting its boost's `fatigue` multiplier, or 1 unboosted (V55,
    /// V524). Unit: boosted parts.
    pub moves: u32,
}

impl Gait {
    /// The gait of a body of `parts` with `hits` in all.
    ///
    /// Uses: rustedscreep_consts::extra::BODYPART_HITS (through [`part_hits`]),
    /// ResourceType::boost (`BOOSTS[move][compound].fatigue`, V131).
    pub fn of(parts: &[BodyPartRead], hits: u32) -> Self {
        let len = parts.len();
        let mut gait = Self::default();
        for (index, part) in parts.iter().enumerate() {
            match part.part {
                Part::Move => {
                    if part_hits(len, hits, index) > 0 {
                        let m = match part.boost.and_then(ResourceType::boost) {
                            Some(Boost::Move(m)) => m,
                            _ => 1,
                        };
                        gait.moves = gait.moves.saturating_add(m);
                    }
                }
                Part::Carry => {}
                _ => gait.weight = gait.weight.saturating_add(1),
            }
        }
        gait
    }

    /// The ticks from one step onto a tile of fatigue rate `rate` until the creep can step again:
    /// the step adds `rate × weight` (V54) and each tick, the step's own included, removes
    /// `MOVE_POWER × moves` (V55), so the creep's fatigue is 0 again at the start of tick
    /// `max(1, ceil(rate × weight / (MOVE_POWER × moves)))` after the step (V50). `None` with no
    /// live MOVE part. Unit: ticks.
    ///
    /// Uses: rustedscreep_consts::MOVE_POWER; `rate` is one of MOVE_COST_ROAD, MOVE_COST_PLAIN,
    /// MOVE_COST_SWAMP.
    pub fn step_ticks(self, rate: u32) -> Option<u32> {
        if self.moves == 0 {
            return None;
        }
        let gained = rate.saturating_mul(self.weight);
        Some(
            gained
                .div_ceil(MOVE_POWER.saturating_mul(self.moves))
                .max(1),
        )
    }
}

/// The ticks a formation takes per step when every member steps onto a tile of rate `rate`: its
/// slowest member's ([`Gait::step_ticks`]), since all wait for it. `None` when a member cannot move
/// or there is none. Unit: ticks.
pub fn pace(members: &[Member<'_>], rate: u32) -> Option<u32> {
    let mut slowest: Option<u32> = None;
    for m in members {
        let ticks = m.gait().step_ticks(rate)?;
        slowest = Some(slowest.map_or(ticks, |s| s.max(ticks)));
    }
    slowest
}

/// Why a formation does not move this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// Its lead stands on a goal tile of the field.
    Arrived,
    /// Its members are not in its shape (another room, too far apart, or not on one block): they
    /// regroup first ([`quad_regroup`], or a duo's trailing member walks back next to the other).
    Apart,
    /// A member has fatigue left; every member waits for it (module docs).
    Tired,
    /// A member has no live MOVE part, so the formation cannot move as one.
    Immobile,
    /// Every next step on the field has a member's destination that is not walkable or holds a
    /// creep outside the formation.
    Blocked,
    /// No next step reaches the field's goal.
    NoPath,
}

/// What a formation does this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Move(Moves),
    Hold(Hold),
}

/// The members' common room, when they all stand in one.
fn one_room(members: &[Member<'_>]) -> Option<RoomName> {
    let room = members.first()?.pos.room_name();
    members
        .iter()
        .all(|m| m.pos.room_name() == room)
        .then_some(room)
}

/// Why the members cannot all move now, the missing MOVE part first.
fn not_ready(members: &[Member<'_>]) -> Option<Hold> {
    if members.iter().any(|m| m.gait().moves == 0) {
        Some(Hold::Immobile)
    } else if members.iter().any(|m| m.fatigue > 0) {
        Some(Hold::Tired)
    } else {
        None
    }
}

/// A quad's anchor (the top-left tile of its block) and each member's place in it (an index into
/// the block's offsets: top-left, top-right, bottom-left, bottom-right; entries past the members
/// are 0), when its members, four or the three left after a loss, stand on distinct tiles of one
/// 2×2 block in one room. Three tiles of a 2×2 block always span both its columns and both its
/// rows, so the smallest coordinates give the anchor.
pub fn quad_anchor(members: &[Member<'_>]) -> Option<(Tile, [u8; MAX_MEMBERS])> {
    if !(3..=MAX_MEMBERS).contains(&members.len()) {
        return None;
    }
    one_room(members)?;
    let x = members.iter().map(|m| m.tile().x()).min()?;
    let y = members.iter().map(|m| m.tile().y()).min()?;
    let anchor = Tile::new(x, y)?;
    let mut places = [0u8; MAX_MEMBERS];
    let mut seen = 0u8;
    for (place, m) in places.iter_mut().zip(members) {
        let t = m.tile();
        let offset = (t.x() - x, t.y() - y);
        let index = QUAD_OFFSETS.iter().position(|&o| o == offset)?;
        let bit = 1u8 << index;
        if seen & bit != 0 {
            return None;
        }
        seen |= bit;
        *place = u8::try_from(index).ok()?;
    }
    Some((anchor, places))
}

/// A quad's step this tick: its members (four, or three after a loss) shift one tile the same way,
/// toward the goal of
/// `field`, which was built on `blocks` (`CostGrid::fill_blocks` of `grid`, the room's grid). It
/// takes the first of the field's next anchor tiles where every member's destination is a member's
/// tile (left in the same tick) or a walkable tile of `grid` that `taken` does not report (a tile
/// holding a creep outside the quad; a creep that moves into one in the same tick is not seen, module
/// docs). Holds, in this order: [`Hold::Apart`], [`Hold::Arrived`], [`Hold::NoPath`],
/// [`Hold::Immobile`] or [`Hold::Tired`], [`Hold::Blocked`].
pub fn quad_step(
    members: &[Member<'_>],
    field: &FlowField,
    blocks: &CostGrid,
    grid: &CostGrid,
    taken: impl Fn(Tile) -> bool,
) -> Step {
    let Some((anchor, _)) = quad_anchor(members) else {
        return Step::Hold(Hold::Apart);
    };
    match field.distance(anchor) {
        0 => return Step::Hold(Hold::Arrived),
        UNREACHED => return Step::Hold(Hold::NoPath),
        _ => {}
    }
    if let Some(hold) = not_ready(members) {
        return Step::Hold(hold);
    }
    let steps = field.steps(blocks, anchor);
    if steps.is_empty() {
        return Step::Hold(Hold::NoPath);
    }
    for next in steps.tiles() {
        let Some(d) = anchor.direction_to(next) else {
            continue;
        };
        let clear = members.iter().all(|m| {
            m.tile().step(d).is_some_and(|to| {
                members.iter().any(|o| o.tile() == to) || (grid.walkable(to) && !taken(to))
            })
        });
        if clear {
            let mut moves: Moves = [None; MAX_MEMBERS];
            for slot in moves.iter_mut().take(members.len()) {
                *slot = Some(d);
            }
            return Step::Move(moves);
        }
    }
    Step::Hold(Hold::Blocked)
}

/// A duo's step this tick toward the goal of `field` (built on `grid`, the room's grid): the
/// member nearer the goal (the first on a tie) steps to the first of the field's next tiles that
/// is not its partner's and that `taken` does not report, and its partner steps into the tile it
/// left. Holds, in this order: [`Hold::Apart`] (not two members on adjacent tiles of one room),
/// [`Hold::Arrived`] (either member on a goal tile), [`Hold::NoPath`], [`Hold::Immobile`] or
/// [`Hold::Tired`], [`Hold::Blocked`].
pub fn duo_step(
    members: &[Member<'_>],
    field: &FlowField,
    grid: &CostGrid,
    taken: impl Fn(Tile) -> bool,
) -> Step {
    let ([a, b], Some(_)) = (members, one_room(members)) else {
        return Step::Hold(Hold::Apart);
    };
    let (ta, tb) = (a.tile(), b.tile());
    if ta.range(tb) != 1 {
        return Step::Hold(Hold::Apart);
    }
    let (da, db) = (field.distance(ta), field.distance(tb));
    if da == 0 || db == 0 {
        return Step::Hold(Hold::Arrived);
    }
    if da == UNREACHED && db == UNREACHED {
        return Step::Hold(Hold::NoPath);
    }
    if let Some(hold) = not_ready(members) {
        return Step::Hold(hold);
    }
    let (lead, head, tail) = if db < da { (1, tb, ta) } else { (0, ta, tb) };
    let steps = field.steps(grid, head);
    if steps.is_empty() {
        return Step::Hold(Hold::NoPath);
    }
    let Some(next) = steps.tiles().find(|&t| t != tail && !taken(t)) else {
        return Step::Hold(Hold::Blocked);
    };
    let mut moves: Moves = [None; MAX_MEMBERS];
    if let Some(slot) = moves.get_mut(lead) {
        *slot = head.direction_to(next);
    }
    if let Some(slot) = moves.get_mut(1 - lead) {
        *slot = tail.direction_to(head);
    }
    Step::Move(moves)
}

/// How far from the lead member [`quad_regroup`] looks for a block: anchors within this range of
/// the lead's tile. 2 holds every block that touches a tile next to the lead.
const REGROUP_REACH: u8 = 2;

/// Where a quad's members (four, or three after a loss) form again after it came apart (a room
/// crossing, a refused move): a block of four walkable tiles of `grid` (never an edge tile, which
/// `grid` blocks) that `taken` does not report, a member's own tile counting as untaken, with its
/// anchor within [`REGROUP_REACH`] of member `lead`'s tile, and each member's tile in it, in the
/// members' order (`None` past the members). The block and the assignment minimize the farthest
/// any member in the lead's room must walk, then the sum of the walks, then the anchor's range to
/// the lead (ties in tile order); a member in another room counts as farthest. P10.6 walks each
/// member to its tile with the ordinary movement. `None` with no such block, or not three or four
/// members.
pub fn quad_regroup(
    members: &[Member<'_>],
    lead: usize,
    grid: &CostGrid,
    taken: impl Fn(Tile) -> bool,
) -> Option<[Option<Tile>; MAX_MEMBERS]> {
    if !(3..=MAX_MEMBERS).contains(&members.len()) {
        return None;
    }
    let lead_member = members.get(lead)?;
    let room = lead_member.pos.room_name();
    let center = lead_member.tile();
    let free = |t: Tile| {
        grid.walkable(t)
            && (members
                .iter()
                .any(|m| m.pos.room_name() == room && m.tile() == t)
                || !taken(t))
    };
    let mut best: Option<(RegroupKey, [Option<Tile>; MAX_MEMBERS])> = None;
    let reach = i16::from(REGROUP_REACH);
    for dx in -reach..=reach {
        for dy in -reach..=reach {
            let (Ok(x), Ok(y)) = (
                u8::try_from(i16::from(center.x()) + dx),
                u8::try_from(i16::from(center.y()) + dy),
            ) else {
                continue;
            };
            let Some(anchor) = Tile::new(x, y) else {
                continue;
            };
            let mut tiles = [anchor; MAX_MEMBERS];
            let mut ok = true;
            for (cell, (ox, oy)) in tiles.iter_mut().zip(QUAD_OFFSETS) {
                match Tile::new(x.saturating_add(ox), y.saturating_add(oy)) {
                    Some(t) if free(t) => *cell = t,
                    _ => ok = false,
                }
            }
            if !ok {
                continue;
            }
            // With three members, each assignment shows up twice (the two orders of the last
            // places); the first is kept.
            for perm in &PERMUTATIONS {
                let mut far = 0u32;
                let mut sum = 0u32;
                let mut assigned = [None; MAX_MEMBERS];
                for ((m, &place), cell) in members.iter().zip(perm).zip(assigned.iter_mut()) {
                    let to = tiles.get(usize::from(place)).copied().unwrap_or(anchor);
                    *cell = Some(to);
                    let walk = if m.pos.room_name() == room {
                        u32::from(m.tile().range(to))
                    } else {
                        u32::from(u8::MAX)
                    };
                    far = far.max(walk);
                    sum = sum.saturating_add(walk);
                }
                let key = RegroupKey {
                    far,
                    sum,
                    range: anchor.range(center),
                    anchor,
                };
                if best.as_ref().is_none_or(|(k, _)| key < *k) {
                    best = Some((key, assigned));
                }
            }
        }
    }
    best.map(|(_, tiles)| tiles)
}

/// How [`quad_regroup`] ranks a block and an assignment: the farthest walk, then the sum of the
/// walks, then the anchor's range to the lead, then the anchor (all the smaller the better).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RegroupKey {
    far: u32,
    sum: u32,
    range: u8,
    anchor: Tile,
}

/// Every order of four places, in lexicographic order: `PERMUTATIONS[k][i]` is the place of member
/// `i`, and the first is no change. The orders of fewer members are those that keep the last
/// places fixed. A test checks that these are the 24 orders, each once.
pub(super) const PERMUTATIONS: [[u8; MAX_MEMBERS]; 24] = [
    [0, 1, 2, 3],
    [0, 1, 3, 2],
    [0, 2, 1, 3],
    [0, 2, 3, 1],
    [0, 3, 1, 2],
    [0, 3, 2, 1],
    [1, 0, 2, 3],
    [1, 0, 3, 2],
    [1, 2, 0, 3],
    [1, 2, 3, 0],
    [1, 3, 0, 2],
    [1, 3, 2, 0],
    [2, 0, 1, 3],
    [2, 0, 3, 1],
    [2, 1, 0, 3],
    [2, 1, 3, 0],
    [2, 3, 0, 1],
    [2, 3, 1, 0],
    [3, 0, 1, 2],
    [3, 0, 2, 1],
    [3, 1, 0, 2],
    [3, 1, 2, 0],
    [3, 2, 0, 1],
    [3, 2, 1, 0],
];

/// The damage a member standing on `at` would take in one tick if every tower and foe that can
/// reach it shot it: the towers' attack at their ranges (`towers`: each tower that holds the energy
/// to fire, with `TOWER_POWER_ATTACK`; [`tower_amount`], V239; a power effect on a tower, applied
/// by the engine after the falloff, is not modeled), each foe's melee attack when next to it and its
/// ranged attack within range 3 (a creep can do both in one tick, V44). `steps` is how many tiles
/// each foe may move before it shoots: 0 for this tick's shots (the foes' tiles at the tick's
/// start, V278), 1 for the next tick's from foes that can move. The foes' tiles are in the same
/// room as `at`. Unit: hit points.
///
/// Uses: rustedscreep_consts::{CREEP_RANGED_ACTION_RANGE, ATTACK_POWER, RANGED_ATTACK_POWER}
/// (through [`Power`]), the tower falloff constants (through [`tower_amount`]).
pub fn exposure(at: Tile, towers: &[(Tile, u32)], foes: &[(Tile, Power)], steps: u8) -> u32 {
    let mut damage = 0u32;
    for &(t, power) in towers {
        damage = damage.saturating_add(tower_amount(power, u32::from(at.range(t))));
    }
    for &(t, power) in foes {
        let range = at.range(t);
        if range <= steps.saturating_add(1) {
            damage = damage.saturating_add(power.melee_damage());
        }
        if range <= steps.saturating_add(CREEP_RANGED_ACTION_RANGE) {
            damage = damage.saturating_add(power.ranged_damage());
        }
    }
    damage
}

/// Which of `tiles` face `target`: those at the least range from it. Written to `out`, one flag a
/// tile.
pub fn facing(tiles: &[Tile], target: Tile, out: &mut [bool]) {
    let least = tiles.iter().map(|t| t.range(target)).min().unwrap_or(0);
    for (flag, t) in out.iter_mut().zip(tiles) {
        *flag = t.range(target) == least;
    }
}

/// An arrangement's merits, compared field by field (module docs): members that live, strike
/// power on the facing tiles, and the weakest member's margin.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Fit {
    lives: u32,
    strike: u32,
    weakest: i64,
}

/// A better arrangement of a duo's or a quad's members over their own tiles, by the user's "Face
/// and shield" (module docs), or `None` to stay put. `exposure[k]` and `front[k]` describe member
/// `k`'s present tile ([`exposure`] to the next tick's shots, [`facing`]), and each member's
/// `hits` are those expected at the next tick's start (module docs: the moves land after this
/// tick's shots). The moves send each member to another member's tile. A member dies on a tile
/// when the tile's exposure is at least its effective hits (no heal counted). An arrangement beats
/// staying put when fewer members die, or as many die and the facing tiles hold more attack and
/// dismantle power, or both tie and the weakest member, the dying ones included, keeps more than
/// `margin` more effective hits after the tile's exposure. Among arrangements, the best by the same order wins, then the one
/// that moves the fewest members, then the first in lexicographic order. Only members that can move
/// change tiles. `None` too when the members are not 2 to 4 on pairwise adjacent tiles of one room,
/// or the slices' lengths differ.
///
/// Uses: rustedscreep_consts::{ATTACK_POWER, DISMANTLE_POWER} (through [`Power`]),
/// [`effective_hits`].
pub fn rearrange(
    members: &[Member<'_>],
    exposure: &[u32],
    front: &[bool],
    margin: u32,
) -> Option<Moves> {
    let n = members.len();
    if !(2..=MAX_MEMBERS).contains(&n) || exposure.len() != n || front.len() != n {
        return None;
    }
    one_room(members)?;
    let mut tiles = [Tile::new(0, 0)?; MAX_MEMBERS];
    let mut eff = [0i64; MAX_MEMBERS];
    let mut strike = [0u32; MAX_MEMBERS];
    let mut mobile = [false; MAX_MEMBERS];
    for (i, m) in members.iter().enumerate() {
        let power = m.power();
        *tiles.get_mut(i)? = m.tile();
        *eff.get_mut(i)? = i64::from(m.effective_hits());
        *strike.get_mut(i)? = power
            .melee_damage()
            .saturating_add(power.dismantle_damage());
        *mobile.get_mut(i)? = m.can_move();
    }
    for (i, a) in tiles.iter().take(n).enumerate() {
        if tiles.iter().take(n).skip(i + 1).any(|b| a.range(*b) != 1) {
            return None;
        }
    }
    let fit = |perm: &[u8; MAX_MEMBERS]| -> Option<Fit> {
        let mut f = Fit {
            lives: 0,
            strike: 0,
            weakest: i64::MAX,
        };
        for i in 0..n {
            let place = usize::from(*perm.get(i)?);
            let hit = i64::from(*exposure.get(place)?);
            let e = *eff.get(i)?;
            if hit < e {
                f.lives += 1;
            }
            if *front.get(place)? {
                f.strike = f.strike.saturating_add(*strike.get(i)?);
            }
            f.weakest = f.weakest.min(e - hit);
        }
        Some(f)
    };
    let stay = fit(PERMUTATIONS.first()?)?;
    // (fit, members moved) of the best arrangement and its index; the fewest moves win a tie, then
    // the first found.
    let mut best: Option<(Fit, usize, usize)> = None;
    for (k, perm) in PERMUTATIONS.iter().enumerate() {
        // Orders of fewer than four members keep the last places fixed.
        if perm
            .iter()
            .enumerate()
            .skip(n)
            .any(|(i, &p)| usize::from(p) != i)
        {
            continue;
        }
        let mut moved = 0usize;
        let mut allowed = true;
        for (i, &p) in perm.iter().enumerate().take(n) {
            if usize::from(p) != i {
                moved += 1;
                allowed &= mobile.get(i).copied().unwrap_or(false);
            }
        }
        if !allowed {
            continue;
        }
        let f = fit(perm)?;
        let better = best.is_none_or(|(bf, bm, _)| f > bf || (f == bf && moved < bm));
        if better {
            best = Some((f, moved, k));
        }
    }
    let (f, moved, k) = best?;
    let wins = f.lives > stay.lives
        || (f.lives == stay.lives && f.strike > stay.strike)
        || (f.lives == stay.lives
            && f.strike == stay.strike
            && f.weakest > stay.weakest.saturating_add(i64::from(margin)));
    if !wins || moved == 0 {
        return None;
    }
    let perm = PERMUTATIONS.get(k)?;
    let mut moves: Moves = [None; MAX_MEMBERS];
    for (i, slot) in moves.iter_mut().enumerate().take(n) {
        let from = *tiles.get(i)?;
        let to = *tiles.get(usize::from(*perm.get(i)?))?;
        *slot = from.direction_to(to);
    }
    Some(moves)
}

/// Which formations of a group hold this tick (the user's "Groups of duos/quads", ADR-055):
/// `leads[i]` is formation `i`'s lead member's position and its distance left to the group's goal
/// (any one unit, the same for all), `None` when it has no way there. The rearmost formation with a
/// way (the most distance left, the first on a tie) never holds; a formation holds when it is
/// ahead of the rearmost and more than `spread` tiles from it (Chebyshev, across rooms by world
/// coordinates). A formation with no way neither holds nor holds the others back. Written to
/// `holds`, one flag a formation.
pub fn group_holds(leads: &[(Position, Option<u32>)], spread: u32, holds: &mut [bool]) {
    let mut rear: Option<(Position, u32)> = None;
    for &(pos, left) in leads {
        let Some(left) = left else { continue };
        if rear.is_none_or(|(_, l)| left > l) {
            rear = Some((pos, left));
        }
    }
    for (hold, &(pos, left)) in holds.iter_mut().zip(leads) {
        *hold = match (rear, left) {
            (Some((rp, rl)), Some(left)) => left < rl && pos.get_range_to(rp) > spread,
            _ => false,
        };
    }
}
