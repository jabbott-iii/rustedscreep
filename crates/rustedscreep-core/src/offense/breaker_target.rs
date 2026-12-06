//! The siege breaker's target (ROADMAP P11.2, SPEC §4b, ADR-062): the nearest economy structure of
//! the target room by the cost of the way there from the breaker, with the ramparts and walls on
//! that way counted as obstacles to dismantle, and a margin before it leaves the target it has.
//! Pure Rust: P11.3's breach logic ([`super::breaker_breach`]) calls it on a whole read of the
//! room, on the ticks the sorties run a breaker there (P11.5, ADR-065).
//!
//! # Which structures are targets
//!
//! The SPEC's **economy structures**: spawn, extension, link, storage, terminal, container, lab,
//! factory, and power spawn ([`economy`]). The controller, towers, ramparts, walls, roads, and the
//! rest are never targets; a rampart or a wall is broken only where it stands in the way. A
//! structure with no hits is left out: the engine's damage does nothing to it (`_damage.js`
//! returns early on `!target.hits`; V595), so the body solver's bounds, which have it fall on its
//! first tick struck, would be wrong (ADR-061 amendment 1's risks).
//!
//! # What a way costs
//!
//! The user's "The way only" and "PathFinder cost model" (ADR-062). The cost of a way is the sum of
//! what entering each of its tiles costs, the start's own tile not counted, as a flow field counts
//! it ([`crate::movement::FlowField`]):
//! - **A tile the room's grid lets the breaker walk on** costs the grid's step cost: the movement
//!   profile's road, plain, or swamp cost (`MOVE_COST_ROAD` 1, `MOVE_COST_PLAIN` 2,
//!   `MOVE_COST_SWAMP` 10 at the default profile, the PathFinder cost model's fatigue rates).
//! - **A tile the grid blocks** with structures the breaker can dismantle on it (a rampart or a
//!   wall, or another obstacle of another player's) costs breaking each of them in turn, each tick
//!   of `dismantle` priced as one plain step ([`break_cost`]), then a plain step onto it. A rampart
//!   on a tile takes every strike at what stands under it until it falls (V520), and a strike does
//!   at most the struck structure's hits (`Math.min(power, hits)`, V595): what is left of the tick
//!   that breaks the rampart is lost. So each structure's ticks are rounded up on their own, and a
//!   rampart of `r` hits over a wall of `w` takes `ceil(r / d) + ceil(w / d)` ticks at `d` a tick.
//!   The ground under a structure is not in the grid, so the step is priced as plain.
//! - **Any other tile the grid blocks** has no way through: natural wall, a source, a controller,
//!   an edge tile (which a creep leaves the room from, V151), a wall without hits (a novice area's
//!   border), and a tile where anything that blocks the way cannot be dismantled, such as an
//!   invader core under a rampart.
//!
//! A tick spent breaking is a tick not spent walking, and at its planned MOVE parts the breaker walks
//! a plain step in about one tick (`breaker.route_slack_pct`), so one tick of `dismantle` costs
//! about one plain step. The squads price their breach grid the same way
//! ([`super::sortie::barrier_cost`]), but the grid's steps stop at 254, so every barrier of more than
//! about 127 ticks costs the same there. Here a way's cost is a `u64` with no cap, so a 300 000-hit
//! rampart and a 10 000 000-hit one are told apart.
//!
//! The way to a structure ends on its **post**: a tile next to it (Chebyshev range 1, `isNearTo`,
//! V593), off the room's edge, or its own tile when the grid lets the breaker stand there (a
//! container). Its cost is the cheapest post's, plus breaking the rampart on the structure's own
//! tile, which takes the hits first (V520), with no step. The structure's own hits do not count:
//! the SPEC's "nearest ... by real path cost".
//!
//! Tower fire along the way, the towers' repair of what the breaker breaks, and creeps in the way
//! are left out: the body solver ([`super::breaker`]) and P11.4's survival rules weigh the fire and
//! the repair.
//!
//! # One search for every structure
//!
//! [`search`] is Dijkstra's search outward from the breaker over the room's 2500 tiles with a binary
//! heap, since a step's cost can be far above the 256 buckets of the flow fields' queue. Every
//! structure's cost then reads off it ([`way_to`]), so one search serves them all, where a field
//! toward each would cost a search each. It visits each tile once and checks its 8 neighbors, about
//! 20 000 checks for an open room. The scratch keeps the search's `dismantle` and plain cost for the
//! calls that read it, and its arrays and heap are reused, so a search allocates nothing once warm.
//!
//! # Keeping the target
//!
//! The user's "Switch when much cheaper" ([`choose`]): the breaker keeps the target it has while it
//! stands and a way reaches it, and switches only to another whose way costs at most (100 -
//! `breaker.retarget_pct`) percent of the current one's, and less ([`switches`]). So a way that
//! changes by a few steps from one read to the next does not flip the target. At its post the
//! current target's way costs only the rampart on it, if any: an unshielded target is never left
//! there, while a shielded one can be for another in reach with no rampart. When the target falls,
//! or no way reaches it, the nearest one is taken.
//!
//! # What must fall
//!
//! [`in_the_way`] lists, in order, what the breaker must dismantle to reach its target and the
//! target itself: on each tile of the way ([`way`]) that the grid blocks, its structures, a rampart
//! first; then the rampart on the target's tile; then the target. P11.3's breach logic strikes
//! the first, and P11.5's launch controller plans the body against them (the solver's objective,
//! [`super::breaker::BreakerInput::objective`]).

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rustedscreep_consts::{ROOM_AREA, StructureType};

use super::sortie::Building;
use crate::movement::{CostGrid, Tile};
use crate::snapshot::ObjectHandle;

/// The cost of a tile no way reaches, and of entering a tile no way passes.
pub const NO_WAY: u64 = u64::MAX;

/// No tile before this one on the way (the start, or a tile not reached).
const NO_TILE: u16 = u16::MAX;

/// Whether `kind` is one of the SPEC's economy structures (module docs).
pub const fn economy(kind: StructureType) -> bool {
    matches!(
        kind,
        StructureType::Spawn
            | StructureType::Extension
            | StructureType::Link
            | StructureType::Storage
            | StructureType::Terminal
            | StructureType::Container
            | StructureType::Lab
            | StructureType::Factory
            | StructureType::PowerSpawn
    )
}

/// Whether `b` is a target (module docs): an economy structure with hits, off the room's edge.
pub fn is_target(b: &Building) -> bool {
    economy(b.kind) && b.hits > 0 && !b.tile.is_edge()
}

/// Whether the breaker can dismantle `b` where it stands in the way: a structure with hits whose
/// type has a build cost (`dismantle` refuses any other, V593, V594), which is a rampart, a wall,
/// or another obstacle. A wall without hits (a novice area's border, V552) never is.
fn breakable(b: &Building) -> bool {
    b.hits > 0
        && b.hits_max > 0
        && b.kind.construction_cost().is_some()
        && (b.barrier() || b.kind.is_obstacle())
}

/// Whether `b` keeps the breaker off its tile while it stands and cannot be dismantled (module
/// docs): an obstacle or a portal (the room's grid blocks both) that is not [`breakable`].
fn unbreakable_blocker(b: &Building) -> bool {
    (b.kind.is_obstacle() || b.kind == StructureType::Portal) && !breakable(b)
}

/// The ticks a breaker that dismantles `dismantle` hits a tick takes to break one structure of
/// `hits`: `ceil(hits / dismantle)`, since a strike does at most the struck structure's hits
/// (V595). `None` with no dismantle. Unit: ticks.
///
/// Uses: none directly; `dismantle` is `DISMANTLE_POWER` a live WORK part times its boost
/// (V316, V537).
pub fn break_ticks(hits: u64, dismantle: u32) -> Option<u64> {
    (dismantle > 0).then(|| hits.div_ceil(u64::from(dismantle)))
}

/// What breaking one structure of `hits` costs (module docs): its [`break_ticks`], each priced as
/// a step on plain (`plain`, the movement profile's plain cost, at least 1). `None` with no
/// dismantle. Unit: the grid's step cost.
///
/// Uses: none directly; `plain` is the movement profile's plain cost (`MOVE_COST_PLAIN` by
/// default, V54).
pub fn break_cost(hits: u64, dismantle: u32, plain: u8) -> Option<u64> {
    break_ticks(hits, dismantle).map(|t| t.saturating_mul(u64::from(plain.max(1))))
}

/// Whether the breaker leaves a target whose way costs `current` for one whose way costs `other`
/// (module docs): when `other` is less and at most (100 - `pct`) percent of `current`; `pct` above
/// 100 counts as 100.
pub fn switches(current: u64, other: u64, pct: u32) -> bool {
    let keep = 100u128.saturating_sub(u128::from(pct.min(100)));
    other < current && u128::from(other) * 100 <= u128::from(current) * keep
}

/// The search's tables, kept between searches.
pub struct TargetScratch {
    /// The cost of the cheapest way from the start to each tile, or [`NO_WAY`].
    dist: Box<[u64; ROOM_AREA]>,
    /// What entering each tile costs, or [`NO_WAY`]; built by each search.
    enter: Box<[u64; ROOM_AREA]>,
    /// The tile before each one on its cheapest way, as an index, or [`NO_TILE`].
    prev: Box<[u16; ROOM_AREA]>,
    heap: BinaryHeap<Reverse<(u64, u16)>>,
    /// Where the last search started.
    from: Option<Tile>,
    /// The last search's dismantle a tick. Unit: hit points.
    dismantle: u32,
    /// The last search's plain step cost.
    plain: u8,
    /// Tiles the searches give no way through, whatever stands on them ([`TargetScratch::close`]).
    closed: Vec<Tile>,
}

impl Default for TargetScratch {
    fn default() -> Self {
        Self {
            dist: Box::new([NO_WAY; ROOM_AREA]),
            enter: Box::new([NO_WAY; ROOM_AREA]),
            prev: Box::new([NO_TILE; ROOM_AREA]),
            heap: BinaryHeap::new(),
            from: None,
            dismantle: 0,
            plain: 1,
            closed: Vec::new(),
        }
    }
}

impl TargetScratch {
    /// Closes `tiles` to the following searches, in place of the tiles closed before: no way
    /// enters them, whatever stands there. P11.3's breach closes the tiles its steps failed into
    /// (a creep stands there, which no read of the structures shows); none are closed by default.
    pub fn close(&mut self, tiles: impl IntoIterator<Item = Tile>) {
        self.closed.clear();
        self.closed.extend(tiles);
    }

    /// The cost of the cheapest way from the last search's start to `t`, or [`NO_WAY`].
    #[inline]
    pub fn distance(&self, t: Tile) -> u64 {
        self.dist.get(t.index()).copied().unwrap_or(NO_WAY)
    }

    /// What entering `t` cost in the last search, or [`NO_WAY`].
    #[inline]
    pub fn enter_cost(&self, t: Tile) -> u64 {
        self.enter.get(t.index()).copied().unwrap_or(NO_WAY)
    }

    /// Where the last search started.
    pub fn from(&self) -> Option<Tile> {
        self.from
    }
}

/// Builds the cost of the cheapest way from `from` to every tile of `room` (the room's grid, which
/// blocks every structure that is an obstacle and another player's rampart that is not public,
/// V313) into `s` (module docs): `buildings` (the room's read, [`super::sorties`]'s
/// `room_buildings`) are what stands on the tiles the grid blocks, broken at `dismantle` hits a
/// tick, each tick priced as `plain`. `from` need not be walkable (an edge tile the breaker just
/// entered on). No way enters a tile closed by [`TargetScratch::close`]. [`way_to`], [`choose`],
/// [`way`] and [`in_the_way`] read this search.
///
/// Uses: [`break_ticks`] (the inputs' constants there).
pub fn search(
    buildings: &[Building],
    room: &CostGrid,
    from: Tile,
    dismantle: u32,
    plain: u8,
    s: &mut TargetScratch,
) {
    // The ticks to break each tile the grid blocks, summed in place ([`NO_WAY`] where something
    // on it cannot be broken); then each tile's cost.
    s.enter.fill(0);
    for b in buildings
        .iter()
        .filter(|b| !b.tile.is_edge() && !room.walkable(b.tile))
    {
        let ticks = if breakable(b) {
            break_ticks(u64::from(b.hits), dismantle).unwrap_or(NO_WAY)
        } else if unbreakable_blocker(b) {
            NO_WAY
        } else {
            continue;
        };
        if let Some(cell) = s.enter.get_mut(b.tile.index()) {
            *cell = cell.saturating_add(ticks);
        }
    }
    let step = u64::from(plain.max(1));
    for (i, cell) in s.enter.iter_mut().enumerate() {
        let ticks = *cell;
        *cell = match Tile::from_index(i) {
            Some(t) if room.walkable(t) => u64::from(room.cost(t)),
            Some(_) if ticks > 0 && ticks != NO_WAY => {
                ticks.saturating_mul(step).saturating_add(step)
            }
            _ => NO_WAY,
        };
    }
    for t in &s.closed {
        if let Some(cell) = s.enter.get_mut(t.index()) {
            *cell = NO_WAY;
        }
    }
    s.dist.fill(NO_WAY);
    s.prev.fill(NO_TILE);
    s.heap.clear();
    s.from = Some(from);
    s.dismantle = dismantle;
    s.plain = plain;
    let Ok(start) = u16::try_from(from.index()) else {
        return;
    };
    if let Some(d) = s.dist.get_mut(from.index()) {
        *d = 0;
    }
    s.heap.push(Reverse((0, start)));
    while let Some(Reverse((d, u))) = s.heap.pop() {
        let Some(at) = Tile::from_index(usize::from(u)) else {
            continue;
        };
        if d > s.distance(at) {
            continue; // a stale entry: `at` was reached more cheaply since
        }
        for (_, v) in at.neighbors() {
            let enter = s.enter_cost(v);
            if enter == NO_WAY {
                continue;
            }
            let next = d.saturating_add(enter);
            if next >= s.distance(v) {
                continue;
            }
            let Ok(vi) = u16::try_from(v.index()) else {
                continue;
            };
            if let Some(cell) = s.dist.get_mut(v.index()) {
                *cell = next;
            }
            if let Some(cell) = s.prev.get_mut(v.index()) {
                *cell = u;
            }
            s.heap.push(Reverse((next, vi)));
        }
    }
}

/// Whether `r` is a rampart on `tile` that a strike there hits first (V520).
fn shields(r: &Building, tile: Tile) -> bool {
    r.kind == StructureType::Rampart && r.tile == tile && breakable(r)
}

/// Whether a rampart of `buildings` stands on `tile` and takes a strike at what stands under it
/// first (V520).
pub fn shielded(buildings: &[Building], tile: Tile) -> bool {
    buildings.iter().any(|r| shields(r, tile))
}

/// The cost of the way to `buildings[index]` and its post, from the last [`search`] (module docs):
/// the cheapest post's cost plus breaking the rampart on its tile, at the search's dismantle and
/// plain cost. `None` when it is not a target ([`is_target`]), no post is reached, or a rampart
/// stands on it and the search's dismantle is 0. On a tie the first post in the order of the
/// tiles around it, column by column, wins.
pub fn way_to(
    buildings: &[Building],
    index: usize,
    room: &CostGrid,
    s: &TargetScratch,
) -> Option<(u64, Tile)> {
    let b = buildings.get(index).filter(|b| is_target(b))?;
    let mut shield_cost = 0u64;
    for r in buildings.iter().filter(|r| shields(r, b.tile)) {
        shield_cost =
            shield_cost.saturating_add(break_cost(u64::from(r.hits), s.dismantle, s.plain)?);
    }
    let mut best: Option<(u64, Tile)> = None;
    for dx in -1i16..=1 {
        for dy in -1i16..=1 {
            let (x, y) = (i16::from(b.tile.x()) + dx, i16::from(b.tile.y()) + dy);
            let Some(t) = u8::try_from(x)
                .ok()
                .zip(u8::try_from(y).ok())
                .and_then(|(x, y)| Tile::new(x, y))
            else {
                continue;
            };
            // Its own tile only where the breaker can stand on it; never an edge tile, which the
            // breaker would leave the room from (V151).
            if t.is_edge() || (t == b.tile && !room.walkable(t)) {
                continue;
            }
            let d = s.distance(t);
            if d != NO_WAY && best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, t));
            }
        }
    }
    best.map(|(d, t)| (d.saturating_add(shield_cost), t))
}

/// The breaker's target (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    /// Its index into the buildings.
    pub index: usize,
    pub handle: ObjectHandle,
    /// The tile it is dismantled from.
    pub post: Tile,
    /// The way's cost (module docs). Unit: the grid's step cost.
    pub cost: u64,
}

/// The breaker's target from the last [`search`] (module docs, the user's "Switch when much
/// cheaper"): the target whose way costs least, then the nearest in range of the search's start,
/// then the lower index; but `current` while it is still a target that a way reaches, unless that
/// target [`switches`] for it at `retarget_pct`. `None` when no way reaches any target.
pub fn choose(
    buildings: &[Building],
    current: Option<ObjectHandle>,
    room: &CostGrid,
    retarget_pct: u32,
    s: &TargetScratch,
) -> Option<Choice> {
    let from = s.from?;
    let key = |c: &Choice| {
        let range = buildings
            .get(c.index)
            .map_or(u8::MAX, |b| b.tile.range(from));
        (c.cost, range, c.index)
    };
    let mut best: Option<Choice> = None;
    let mut kept: Option<Choice> = None;
    for (index, b) in buildings.iter().enumerate() {
        let Some((cost, post)) = way_to(buildings, index, room, s) else {
            continue;
        };
        let c = Choice {
            index,
            handle: b.handle,
            post,
            cost,
        };
        if current == Some(b.handle) && kept.is_none() {
            kept = Some(c);
        }
        if best.is_none_or(|x| key(&c) < key(&x)) {
            best = Some(c);
        }
    }
    match (kept, best) {
        (Some(k), Some(b)) if !switches(k.cost, b.cost, retarget_pct) => Some(k),
        (_, b) => b,
    }
}

/// The tiles of the cheapest way from the last [`search`]'s start to `post`, in walking order,
/// the start left out and `post` last, into `out` (cleared first). Returns whether a way reaches
/// it: `true` with `out` empty when `post` is the start, `false` with `out` empty when no way
/// does.
pub fn way(post: Tile, s: &TargetScratch, out: &mut Vec<Tile>) -> bool {
    out.clear();
    let Some(from) = s.from else {
        return false;
    };
    if s.distance(post) == NO_WAY {
        return false;
    }
    let mut at = post;
    for _ in 0..ROOM_AREA {
        if at == from {
            out.reverse();
            return true;
        }
        out.push(at);
        let Some(prev) = s
            .prev
            .get(at.index())
            .copied()
            .filter(|&p| p != NO_TILE)
            .and_then(|p| Tile::from_index(usize::from(p)))
        else {
            break;
        };
        at = prev;
    }
    out.clear();
    false
}

/// What must fall for `choice`, in order, as indexes into `buildings` (module docs), into `out`
/// (cleared first); `tiles` holds the way ([`way`]) afterward. On each tile of the way that `room`
/// blocks, the structures the breaker can break there, ramparts first (V520), then in the
/// buildings' order; then the rampart on the target's tile; then the target. Empty when no way
/// reaches its post, or when `buildings[choice.index]` is no longer the chosen structure.
pub fn in_the_way(
    buildings: &[Building],
    choice: &Choice,
    room: &CostGrid,
    s: &TargetScratch,
    tiles: &mut Vec<Tile>,
    out: &mut Vec<usize>,
) {
    out.clear();
    let Some(target) = buildings
        .get(choice.index)
        .filter(|b| b.handle == choice.handle)
    else {
        tiles.clear();
        return;
    };
    if !way(choice.post, s, tiles) {
        return;
    }
    let push_on = |t: Tile, only_ramparts: bool, out: &mut Vec<usize>| {
        for rampart_pass in [true, false] {
            if !rampart_pass && only_ramparts {
                break;
            }
            for (i, b) in buildings.iter().enumerate() {
                let rampart = b.kind == StructureType::Rampart;
                if b.tile == t && rampart == rampart_pass && breakable(b) {
                    out.push(i);
                }
            }
        }
    };
    for &t in tiles.iter() {
        if !room.walkable(t) {
            push_on(t, false, out);
        }
    }
    push_on(target.tile, true, out);
    out.push(choice.index);
}
