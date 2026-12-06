//! Tests of the siege breaker's targeting (P11.2, ADR-062). Expected costs come from
//! `MOVE_COST_PLAIN` (a plain step), `DISMANTLE_POWER` (a WORK part's dismantle) and
//! `breaker.retarget_pct`, never bare literals, except the tiles and hits of each scenario.

use rustedscreep_consts::{
    DISMANTLE_POWER, MOVE_COST_PLAIN, MOVE_COST_ROAD, MOVE_COST_SWAMP, Position, ROOM_AREA,
    ROOM_SIZE, RoomCoordinate, RoomName, StructureType,
};

use super::breaker_target::*;
use super::sortie::Building;
use crate::config::BREAKER_MMO;
use crate::movement::{CostGrid, CostProfile, Footprint, TerrainGrid, Tile, structure_footprint};
use crate::snapshot::{
    ObjectHandle, ObjectKey, ObjectKind, ObjectRow, ObjectStatic, Snapshot, TickContext,
};

use StructureType as S;

const ROOM: &str = "E5N5";

/// A plain step's cost at the engine's rates (`MOVE_COST_PLAIN`).
pub(super) const PLAIN: u8 = MOVE_COST_PLAIN as u8;

/// A breaker of 10 unboosted WORK parts. Unit: hit points a tick.
pub(super) const DISMANTLE: u32 = 10 * DISMANTLE_POWER;

/// Every structure type of the API (`StructureType`).
const ALL: [StructureType; 21] = [
    S::Spawn,
    S::Extension,
    S::Road,
    S::Wall,
    S::Rampart,
    S::KeeperLair,
    S::Portal,
    S::Controller,
    S::Link,
    S::Storage,
    S::Tower,
    S::Observer,
    S::PowerBank,
    S::PowerSpawn,
    S::Extractor,
    S::Lab,
    S::Terminal,
    S::Container,
    S::Nuker,
    S::Factory,
    S::InvaderCore,
];

/// A seeded xorshift64, so every run sees the same values.
pub(super) struct Rng(pub(super) u64);

impl Rng {
    pub(super) fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub(super) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

pub(super) fn room() -> RoomName {
    ROOM.parse().expect("room")
}

pub(super) fn tile(x: u8, y: u8) -> Tile {
    Tile::new(x, y).expect("tile")
}

pub(super) fn rates() -> CostProfile {
    let c = |v: u32| u8::try_from(v).expect("small");
    CostProfile {
        road: c(MOVE_COST_ROAD),
        plain: c(MOVE_COST_PLAIN),
        swamp: c(MOVE_COST_SWAMP),
    }
}

/// A plain step's cost as a way's cost.
fn steps(n: u64) -> u64 {
    n * u64::from(PLAIN)
}

/// What breaking one structure of `hits` costs at [`DISMANTLE`]: its ticks, each a plain step. A
/// strike does at most the struck structure's hits (`dismantle.js`, `Math.min(power, hits)`,
/// V595), so each structure's ticks round up on their own.
fn broken(hits: u32) -> u64 {
    steps(u64::from(hits).div_ceil(u64::from(DISMANTLE)))
}

/// Object handles for the buildings of a test: pushed into a snapshot's objects.
pub(super) struct Handles {
    snap: Snapshot,
    next: u128,
}

impl Handles {
    pub(super) fn new() -> Self {
        let mut snap = Snapshot::default();
        snap.begin(TickContext::default());
        Self { snap, next: 1 }
    }

    pub(super) fn handle(&mut self, t: Tile) -> ObjectHandle {
        self.next += 1;
        let pos = Position::new(
            RoomCoordinate::new(t.x()).expect("x"),
            RoomCoordinate::new(t.y()).expect("y"),
            room(),
        );
        self.snap
            .objects
            .push(
                ObjectKey(self.next),
                || {
                    Ok(ObjectStatic {
                        kind: ObjectKind::Hostile(StructureType::Extension),
                        pos,
                    })
                },
                ObjectRow::default(),
            )
            .expect("pushed")
    }

    pub(super) fn building(&mut self, kind: StructureType, t: Tile, hits: u32) -> Building {
        Building {
            handle: self.handle(t),
            kind,
            tile: t,
            hits,
            hits_max: hits,
            energy: 0,
        }
    }
}

/// The room's grid over `raw` terrain (row-major bytes: 0 plain, 1 wall, 2 swamp) for
/// `buildings`, each another player's, its rampart public where `public` says so, as the movement
/// grid blocks them (V313).
pub(super) fn grid_with(
    raw: &[u8],
    buildings: &[Building],
    public: &[bool],
    roads: &[Tile],
) -> CostGrid {
    let terrain = TerrainGrid::from_row_major(raw).expect("length");
    let objects: Vec<(Tile, Footprint)> = buildings
        .iter()
        .enumerate()
        .filter_map(|(i, b)| {
            let open = public.get(i).copied().unwrap_or(false);
            structure_footprint(b.kind, false, open).map(|f| (b.tile, f))
        })
        .chain(roads.iter().map(|&t| (t, Footprint::Road)))
        .collect();
    let mut g = CostGrid::default();
    g.build(&terrain, objects.iter().copied(), rates());
    g
}

/// An open room's grid for `buildings`, none of their ramparts public.
fn grid(buildings: &[Building]) -> CostGrid {
    grid_with(&vec![0u8; ROOM_AREA], buildings, &[], &[])
}

/// The breaker's choice from `from`, at [`DISMANTLE`] and the default margin.
fn pick(
    b: &[Building],
    g: &CostGrid,
    from: Tile,
    current: Option<ObjectHandle>,
    s: &mut TargetScratch,
) -> Option<Choice> {
    search(b, g, from, DISMANTLE, PLAIN, s);
    choose(b, current, g, BREAKER_MMO.retarget_pct, s)
}

/// What must fall for `c`.
fn fall_order(b: &[Building], c: &Choice, g: &CostGrid, s: &TargetScratch) -> Vec<usize> {
    let mut tiles = Vec::new();
    let mut order = Vec::new();
    in_the_way(b, c, g, s, &mut tiles, &mut order);
    order
}

/// The eight tiles around `t`.
fn ring(t: Tile) -> Vec<Tile> {
    t.neighbors().map(|(_, n)| n).collect()
}

#[test]
fn the_economy_structures_are_the_specs() {
    let economy_types = [
        S::Spawn,
        S::Extension,
        S::Link,
        S::Storage,
        S::Terminal,
        S::Container,
        S::Lab,
        S::Factory,
        S::PowerSpawn,
    ];
    for kind in ALL {
        assert_eq!(economy(kind), economy_types.contains(&kind), "{kind:?}");
    }
}

#[test]
fn breaking_costs_its_ticks_as_plain_steps() {
    let d = DISMANTLE;
    assert_eq!(break_ticks(u64::from(d) * 10, d), Some(10));
    // A tick that leaves one hit standing counts whole.
    assert_eq!(break_ticks(u64::from(d) * 10 + 1, d), Some(11));
    assert_eq!(break_cost(u64::from(d) * 10 + 1, d, PLAIN), Some(steps(11)));
    assert_eq!(break_cost(1, d, PLAIN), Some(steps(1)));
    assert_eq!(break_cost(0, d, PLAIN), Some(0));
    assert_eq!(break_ticks(1, 0), None);
    assert_eq!(break_cost(1, 0, PLAIN), None);
    // A plain cost of 0 is priced as 1, as the grid's steps are.
    assert_eq!(break_cost(u64::from(d) * 3, d, 0), Some(3));
}

#[test]
fn a_switch_needs_the_margin() {
    let pct = BREAKER_MMO.retarget_pct;
    let current = 1_000u64;
    let edge = current * u64::from(100 - pct) / 100;
    assert!(switches(current, edge, pct));
    assert!(!switches(current, edge + 1, pct));
    assert!(!switches(current, current, pct));
    // At a cost of 0 nothing beats it.
    assert!(!switches(0, 0, pct));
    // 0: any cheaper way; 100 and above: only one that costs nothing.
    assert!(switches(current, current - 1, 0));
    assert!(!switches(current, current, 0));
    for p in [100, 250] {
        assert!(switches(current, 0, p));
        assert!(!switches(current, 1, p));
    }
    // Never overflows.
    assert!(switches(u64::MAX, 0, pct));
    assert!(!switches(u64::MAX, u64::MAX - 1, pct));
}

/// The extension behind open ground is nearer than the spawn half as far away inside a ring of
/// strong walls: the way, not the range, decides. The spawn's way costs the walk to the ring, its
/// wall broken and a step onto it.
#[test]
fn the_nearest_by_the_way_not_by_range() {
    let mut h = Handles::new();
    let from = tile(10, 25);
    let spawn = tile(16, 25);
    let wall_hits = 3_000_000;
    let mut b = vec![h.building(S::Spawn, spawn, 5_000)];
    for t in ring(spawn) {
        b.push(h.building(S::Wall, t, wall_hits));
    }
    let ext = tile(10, 35);
    b.push(h.building(S::Extension, ext, 1_000));
    let g = grid(&b);
    let mut s = TargetScratch::default();
    let got = pick(&b, &g, from, None, &mut s).expect("a target");
    assert_eq!(b[got.index].kind, S::Extension);
    assert_eq!(got.handle, b[got.index].handle);
    // Range 10 away, so 9 plain steps to a tile next to it.
    assert_eq!(got.cost, steps(9));
    assert_eq!(got.post.range(ext), 1);
    assert_eq!(got.post.range(from), 9);
    // The spawn: 4 steps to the tile before the ring, then the wall broken and a step onto it.
    let (cost, post) = way_to(&b, 0, &g, &s).expect("a way");
    assert_eq!(cost, steps(5) + broken(wall_hits));
    assert_eq!(post.range(spawn), 1);
    assert!(ring(spawn).contains(&post));
}

/// A rampart on the target's tile is broken first (V520): its ticks count in the way's cost, with
/// no step.
#[test]
fn a_rampart_on_the_target_counts() {
    let from = tile(10, 25);
    let near = tile(13, 25);
    let far = tile(10, 33);
    // The far extension: 7 steps. The near spawn: 2 steps and the rampart on it.
    for (shield_ticks, near_wins) in [(2u32, true), (6, false)] {
        let mut h = Handles::new();
        let shield = shield_ticks * DISMANTLE;
        let b = vec![
            h.building(S::Spawn, near, 5_000),
            h.building(S::Rampart, near, shield),
            h.building(S::Extension, far, 1_000),
        ];
        let g = grid(&b);
        let mut s = TargetScratch::default();
        let got = pick(&b, &g, from, None, &mut s).expect("a target");
        let spawn = way_to(&b, 0, &g, &s).expect("a way");
        assert_eq!(spawn.0, steps(2) + broken(shield));
        let ext = way_to(&b, 2, &g, &s).expect("a way");
        assert_eq!(ext.0, steps(7));
        assert_eq!(got.index == 0, near_wins, "shield {shield_ticks} ticks");
        // What must fall for the spawn: its rampart, then the spawn.
        let c = Choice {
            index: 0,
            handle: b[0].handle,
            post: spawn.1,
            cost: spawn.0,
        };
        assert_eq!(fall_order(&b, &c, &g, &s), vec![1, 0]);
        // A choice whose index no longer holds its structure lists nothing.
        let stale = Choice {
            handle: b[2].handle,
            ..c
        };
        assert!(fall_order(&b, &stale, &g, &s).is_empty());
    }
}

/// A wall line across the room with one weak rampart in it: the way crosses there, and what must
/// fall is that rampart, then the spawn.
#[test]
fn the_way_breaks_through_where_it_is_cheapest() {
    let mut h = Handles::new();
    let from = tile(25, 10);
    let spawn = tile(25, 30);
    let gate = tile(30, 20);
    let weak = 10_000;
    let mut b = vec![h.building(S::Spawn, spawn, 5_000)];
    for x in 1..ROOM_SIZE - 1 {
        let t = tile(x, 20);
        if t == gate {
            b.push(h.building(S::Rampart, t, weak));
        } else {
            b.push(h.building(S::Wall, t, 3_000_000));
        }
    }
    let g = grid(&b);
    let mut s = TargetScratch::default();
    let got = pick(&b, &g, from, None, &mut s).expect("a target");
    assert_eq!(got.index, 0);
    // 10 steps to the gate (the last one onto it, after it is broken), then 9 to a tile next to
    // the spawn.
    assert_eq!(got.cost, steps(19) + broken(weak));
    let mut tiles = Vec::new();
    assert!(way(got.post, &s, &mut tiles));
    assert!(tiles.contains(&gate));
    assert_eq!(tiles.last(), Some(&got.post));
    let gate_index = b.iter().position(|x| x.tile == gate).expect("gate");
    assert_eq!(fall_order(&b, &got, &g, &s), vec![gate_index, 0]);
}

/// A rampart over a wall in the way: both fall in turn, the rampart first, and each one's ticks
/// round up on its own, since what is left of the tick that breaks the rampart is lost
/// (`Math.min(power, hits)`, V595).
#[test]
fn stacked_barriers_round_each_one() {
    let mut h = Handles::new();
    let from = tile(10, 25);
    let spawn = tile(25, 25);
    // One hit past a whole number of ticks each: together they would fit one tick fewer.
    let (r_hits, w_hits) = (DISMANTLE * 80 + 1, DISMANTLE * 120 + 1);
    let mut b = vec![h.building(S::Spawn, spawn, 5_000)];
    // A closed ring two tiles out: every tile a wall; one also carries a rampart.
    let gate = tile(23, 25);
    for x in 23..=27 {
        for y in 23..=27 {
            let t = tile(x, y);
            if t.range(spawn) == 2 {
                let hits = if t == gate { w_hits } else { 3_000_000 };
                b.push(h.building(S::Wall, t, hits));
            }
        }
    }
    b.push(h.building(S::Rampart, gate, r_hits));
    let g = grid(&b);
    let mut s = TargetScratch::default();
    let got = pick(&b, &g, from, None, &mut s).expect("a target");
    // 13 steps to the gate (the last onto it) and one more next to the spawn.
    assert_eq!(got.cost, steps(14) + broken(r_hits) + broken(w_hits));
    assert_eq!(broken(r_hits) + broken(w_hits), steps(80 + 1 + 120 + 1));
    let rampart = b.len() - 1;
    let wall = b.iter().position(|x| x.tile == gate).expect("wall");
    assert_eq!(fall_order(&b, &got, &g, &s), vec![rampart, wall, 0]);
}

/// A tile with anything that blocks the way and cannot be dismantled (an invader core, which has
/// no build cost, V594) has no way through, though a rampart over it can be broken.
#[test]
fn an_unbreakable_blocker_under_a_rampart_has_no_way() {
    let mut h = Handles::new();
    let spawn = tile(25, 25);
    let from = tile(10, 25);
    let mut b = vec![h.building(S::Spawn, spawn, 5_000)];
    for t in ring(spawn) {
        b.push(h.building(S::InvaderCore, t, 100_000));
        b.push(h.building(S::Rampart, t, 1_000));
    }
    let g = grid(&b);
    let mut s = TargetScratch::default();
    search(&b, &g, from, DISMANTLE, PLAIN, &mut s);
    assert_eq!(way_to(&b, 0, &g, &s), None);
    // One core a wall instead: the way breaks its rampart, then the wall.
    let gate = tile(24, 25);
    let core = b
        .iter()
        .position(|x| x.tile == gate && x.kind == S::InvaderCore)
        .expect("core");
    b[core].kind = S::Wall;
    b[core].hits = 1_000;
    let g = grid(&b);
    let got = pick(&b, &g, from, None, &mut s).expect("a target");
    assert_eq!(got.cost, steps(14) + broken(1_000) + broken(1_000));
    assert_eq!(got.post, gate);
}

/// A public rampart (V313) on open ground is walked over and never broken; over a wall it still
/// takes the strikes first (V520), so both are broken.
#[test]
fn public_ramparts() {
    let spawn = tile(25, 25);
    let from = tile(10, 25);
    let gate = tile(23, 25);
    for over_a_wall in [false, true] {
        let mut h = Handles::new();
        let mut b = vec![h.building(S::Spawn, spawn, 5_000)];
        let mut public = vec![false];
        for x in 23..=27 {
            for y in 23..=27 {
                let t = tile(x, y);
                if t.range(spawn) == 2 && (t != gate || over_a_wall) {
                    let hits = if t == gate { 2_000 } else { 3_000_000 };
                    b.push(h.building(S::Wall, t, hits));
                    public.push(false);
                }
            }
        }
        b.push(h.building(S::Rampart, gate, 50_000));
        public.push(true);
        let g = grid_with(&vec![0u8; ROOM_AREA], &b, &public, &[]);
        let mut s = TargetScratch::default();
        let got = pick(&b, &g, from, None, &mut s).expect("a target");
        let order = fall_order(&b, &got, &g, &s);
        let rampart = b.len() - 1;
        if over_a_wall {
            assert_eq!(got.cost, steps(14) + broken(50_000) + broken(2_000));
            let wall = b
                .iter()
                .position(|x| x.tile == gate && x.kind == S::Wall)
                .expect("wall");
            assert_eq!(order, vec![rampart, wall, 0]);
        } else {
            assert_eq!(got.cost, steps(14));
            assert_eq!(order, vec![0]);
        }
    }
}

/// The breaker keeps its target while another's way is less than `breaker.retarget_pct` cheaper,
/// switches once it is, takes the nearest when its target falls or no way reaches it, and never
/// leaves an unshielded target at its post.
#[test]
fn the_target_is_kept_within_the_margin() {
    let pct = BREAKER_MMO.retarget_pct;
    let from = tile(10, 10);
    let a = tile(41, 10); // 30 steps
    let ca = steps(30);
    let mut kept = 0;
    let mut switched = 0;
    for k in 1..=30u8 {
        let mut h = Handles::new();
        let b = vec![
            h.building(S::Extension, a, 1_000),
            h.building(S::Extension, tile(10, 10 + k + 1), 1_000),
        ];
        let g = grid(&b);
        let mut s = TargetScratch::default();
        let cb = steps(u64::from(k));
        let none = pick(&b, &g, from, None, &mut s).expect("a target");
        assert_eq!(none.index, usize::from(cb < ca), "k {k}");
        let got = pick(&b, &g, from, Some(b[0].handle), &mut s).expect("a target");
        if switches(ca, cb, pct) {
            assert_eq!((got.index, got.cost), (1, cb), "k {k}");
            switched += 1;
        } else {
            assert_eq!((got.index, got.cost), (0, ca), "k {k}");
            kept += 1;
        }
    }
    // An equal way always keeps it; at any margin up to 90% one way is cheap enough to switch.
    assert!(kept >= 1, "kept {kept}");
    assert!(switched >= 1 || pct > 90, "switched {switched}");
    // At its post an unshielded target's way costs nothing, so nothing takes its place, at any
    // margin; and one it can strike from where it stands takes the place of one a step away.
    let mut h = Handles::new();
    let post = tile(25, 24);
    let b = vec![
        h.building(S::Extension, tile(25, 25), 1_000),
        h.building(S::Extension, tile(25, 22), 1_000),
    ];
    let g = grid(&b);
    let mut s = TargetScratch::default();
    search(&b, &g, post, DISMANTLE, PLAIN, &mut s);
    for margin in [0, pct, 100] {
        let got = choose(&b, Some(b[0].handle), &g, margin, &s);
        assert_eq!(got.map(|c| (c.index, c.cost)), Some((0, 0)));
        let other = choose(&b, Some(b[1].handle), &g, margin, &s);
        assert_eq!(other.map(|c| c.index), Some(0));
    }
    // Fallen (gone from the read, or no hits): the nearest.
    let far = vec![b[1]];
    let g = grid(&far);
    let got = pick(&far, &g, post, Some(b[0].handle), &mut s).expect("a target");
    assert_eq!(got.handle, b[1].handle);
    let mut dead = b.clone();
    dead[0].hits = 0;
    let g = grid(&dead);
    let got = pick(&dead, &g, post, Some(b[0].handle), &mut s).expect("a target");
    assert_eq!(got.index, 1);
}

/// With no way to its target (sealed in walls without hits, which nothing breaks) the breaker
/// takes the nearest it can reach, however far.
#[test]
fn an_unreachable_target_is_left() {
    let mut h = Handles::new();
    let near = tile(14, 25);
    let mut b = vec![h.building(S::Spawn, near, 5_000)];
    for t in ring(near) {
        b.push(h.building(S::Wall, t, 0));
    }
    let far = tile(40, 40);
    b.push(h.building(S::Storage, far, 10_000));
    let g = grid(&b);
    let mut s = TargetScratch::default();
    let got = pick(&b, &g, tile(10, 25), Some(b[0].handle), &mut s).expect("a target");
    assert_eq!(way_to(&b, 0, &g, &s), None);
    assert_eq!(got.handle, b[b.len() - 1].handle);
}

/// With no dismantle only what the breaker can walk to is a target: a shielded or walled one has
/// no way.
#[test]
fn no_dismantle_breaks_nothing() {
    let mut h = Handles::new();
    let shielded = tile(12, 25);
    let walled = tile(30, 25);
    let open = tile(10, 40);
    let mut b = vec![
        h.building(S::Spawn, shielded, 5_000),
        h.building(S::Rampart, shielded, 1),
        h.building(S::Terminal, walled, 3_000),
    ];
    for t in ring(walled) {
        b.push(h.building(S::Wall, t, 1));
    }
    b.push(h.building(S::Lab, open, 500));
    let g = grid(&b);
    let mut s = TargetScratch::default();
    search(&b, &g, tile(10, 25), 0, PLAIN, &mut s);
    assert_eq!(way_to(&b, 0, &g, &s), None);
    assert_eq!(way_to(&b, 2, &g, &s), None);
    let got = choose(&b, None, &g, BREAKER_MMO.retarget_pct, &s).expect("a target");
    assert_eq!(b[got.index].kind, S::Lab);
    assert_eq!(got.cost, steps(14));
}

/// Towers, the controller, ramparts, walls, roads and a structure with no hits are never targets,
/// however near; the container further off is.
#[test]
fn only_economy_structures_with_hits_are_targets() {
    let mut h = Handles::new();
    let from = tile(25, 25);
    let b = vec![
        h.building(S::Tower, tile(26, 25), 3_000),
        h.building(S::Controller, tile(24, 25), 0),
        h.building(S::Rampart, tile(25, 26), 1_000),
        h.building(S::Wall, tile(25, 24), 1_000),
        h.building(S::Road, tile(26, 26), 5_000),
        h.building(S::Observer, tile(24, 24), 500),
        h.building(S::Extension, tile(26, 24), 0),
        h.building(S::Container, tile(25, 35), 250_000),
    ];
    let g = grid(&b);
    let mut s = TargetScratch::default();
    let got = pick(&b, &g, from, None, &mut s).expect("a target");
    assert_eq!(b[got.index].kind, S::Container);
    for (i, x) in b.iter().enumerate() {
        assert_eq!(is_target(x), i == b.len() - 1, "{:?}", x.kind);
    }
}

/// A container is walkable, so the breaker standing on it is at its post; a spawn's own tile is
/// never a post, and no post is an edge tile, even with the breaker on one.
#[test]
fn posts() {
    let mut h = Handles::new();
    let c = tile(20, 20);
    let b = vec![h.building(S::Container, c, 250_000)];
    let g = grid(&b);
    let mut s = TargetScratch::default();
    let got = pick(&b, &g, c, None, &mut s).expect("a target");
    assert_eq!((got.post, got.cost), (c, 0));
    let mut tiles = Vec::new();
    assert!(way(got.post, &s, &mut tiles));
    assert!(tiles.is_empty());
    assert_eq!(fall_order(&b, &got, &g, &s), vec![0]);
    // A spawn beside the west edge, the breaker on the edge next to it.
    let spawn = tile(1, 25);
    let b = vec![h.building(S::Spawn, spawn, 5_000)];
    let g = grid(&b);
    let edge = tile(0, 25);
    let got = pick(&b, &g, edge, None, &mut s).expect("a target");
    assert!(!got.post.is_edge());
    assert_ne!(got.post, spawn);
    assert_eq!(got.post.range(spawn), 1);
    assert_eq!(got.cost, steps(1));
    assert!(way(got.post, &s, &mut tiles));
    assert_eq!(tiles, vec![got.post]);
}

/// Whether the engine lets the breaker dismantle `x` (V593 to V595): hits to lose and a build
/// cost, written here from the rows rather than taken from the module.
fn dismantlable(x: &Building) -> bool {
    x.hits > 0 && x.kind.construction_cost().is_some()
}

/// Whether `x` blocks a creep of another player (V313, V230): an obstacle type, a portal, or a
/// rampart that is not public.
fn blocks(x: &Building, public: bool) -> bool {
    x.kind.is_obstacle() || x.kind == S::Portal || (x.kind == S::Rampart && !public)
}

/// A reference search: every tile's cost found by relaxing every edge until nothing changes. A
/// tile the grid blocks costs each structure on it that blocks the way or shields it (a rampart)
/// broken in turn, each rounded up on its own, then a plain step; nothing passes a tile where a
/// blocker cannot be dismantled, or where nothing is to be broken.
fn reference(b: &[Building], public: &[bool], g: &CostGrid, from: Tile) -> Vec<u64> {
    let mut ticks = vec![Some(0u64); ROOM_AREA];
    for (i, x) in b.iter().enumerate() {
        if g.walkable(x.tile) || x.tile.is_edge() {
            continue;
        }
        let shields = x.kind == S::Rampart;
        let cell = &mut ticks[x.tile.index()];
        if blocks(x, public[i]) || shields {
            if dismantlable(x) {
                *cell = cell.map(|t| t + u64::from(x.hits).div_ceil(u64::from(DISMANTLE)));
            } else if blocks(x, public[i]) {
                *cell = None;
            }
        }
    }
    let enter = |t: Tile| -> Option<u64> {
        if g.walkable(t) {
            Some(u64::from(g.cost(t)))
        } else {
            match ticks[t.index()] {
                Some(n) if n > 0 => Some(steps(n) + steps(1)),
                _ => None,
            }
        }
    };
    let mut dist = vec![NO_WAY; ROOM_AREA];
    dist[from.index()] = 0;
    loop {
        let mut changed = false;
        for i in 0..ROOM_AREA {
            let u = Tile::from_index(i).expect("tile");
            if dist[i] == NO_WAY {
                continue;
            }
            for (_, v) in u.neighbors() {
                if let Some(e) = enter(v)
                    && dist[i] + e < dist[v.index()]
                {
                    dist[v.index()] = dist[i] + e;
                    changed = true;
                }
            }
        }
        if !changed {
            return dist;
        }
    }
}

/// Random rooms of plain, swamp and wall terrain, roads, walls, public and other ramparts, invader
/// cores and economy structures, each structure off the terrain's walls as the engine builds them
/// (`checkConstructionSite`): the search's costs match the reference's; every target's cost is
/// its cheapest post's plus its rampart; the choice is the cheapest, or the current target within
/// the margin, and the same on a second call; its way's steps are moves; and what must fall is,
/// in order, every structure to break on each blocked tile of the way, ramparts first, then the
/// target's rampart and the target, and their ticks with the way's steps add up to its cost.
#[test]
fn random_rooms_match_a_reference_search() {
    let mut rng = Rng(0x5eed_b4ea_4e12);
    let kinds = [
        S::Wall,
        S::Wall,
        S::Rampart,
        S::Rampart,
        S::Spawn,
        S::Extension,
        S::Container,
        S::Tower,
        S::Storage,
        S::Lab,
        S::InvaderCore,
    ];
    let pct = BREAKER_MMO.retarget_pct;
    let mut s = TargetScratch::default();
    let mut chosen = 0;
    let mut stacked = 0;
    let mut current_kept = 0;
    for case in 0..80 {
        let mut raw = vec![0u8; ROOM_AREA];
        for cell in raw.iter_mut() {
            *cell = match rng.below(10) {
                0 => 1,     // wall
                1 | 2 => 2, // swamp
                _ => 0,
            };
        }
        let mut h = Handles::new();
        let mut b = Vec::new();
        let mut public = Vec::new();
        let mut roads = Vec::new();
        for _ in 0..rng.below(160) + 20 {
            let (x, y) = (rng.below(48) as u8 + 1, rng.below(48) as u8 + 1);
            if raw[usize::from(y) * usize::from(ROOM_SIZE) + usize::from(x)] == 1 {
                continue; // nothing but a road is built on a natural wall
            }
            let kind = kinds[rng.below(kinds.len() as u64) as usize];
            let hits = match rng.below(6) {
                // A wall of a novice area's border has no hits; a rampart at 0 is gone.
                0 if kind != S::Rampart => 0,
                0 | 1 => 1 + rng.below(u64::from(DISMANTLE) * 3) as u32,
                _ => 1 + rng.below(3_000_000) as u32,
            };
            b.push(h.building(kind, tile(x, y), hits));
            public.push(kind == S::Rampart && rng.below(4) == 0);
            if rng.below(6) == 0 {
                roads.push(tile(rng.below(48) as u8 + 1, rng.below(48) as u8 + 1));
            }
        }
        // Every other room: a line of strong walls across a row, whose one cheap gate is a weak
        // wall under a weak rampart, so ways across it break a tile of two structures.
        if case % 2 == 0 {
            let row = rng.below(40) as u8 + 5;
            let gate = rng.below(48) as u8 + 1;
            for x in 1..ROOM_SIZE - 1 {
                if raw[usize::from(row) * usize::from(ROOM_SIZE) + usize::from(x)] == 1 {
                    continue;
                }
                let t = tile(x, row);
                let hits = if x == gate {
                    DISMANTLE * 2 + 1
                } else {
                    3_000_000
                };
                b.push(h.building(S::Wall, t, hits));
                public.push(false);
                if x == gate {
                    b.push(h.building(S::Rampart, t, DISMANTLE + 1));
                    public.push(false);
                }
            }
        }
        let g = grid_with(&raw, &b, &public, &roads);
        let from = tile(rng.below(50) as u8, rng.below(50) as u8);
        search(&b, &g, from, DISMANTLE, PLAIN, &mut s);
        let want = reference(&b, &public, &g, from);
        for (i, &w) in want.iter().enumerate() {
            let t = Tile::from_index(i).expect("tile");
            assert_eq!(s.distance(t), w, "case {case}, tile {t:?}");
        }
        // Each target's cost by brute force over its posts.
        let shield_of = |t: Tile| -> u64 {
            b.iter()
                .filter(|r| r.kind == S::Rampart && r.tile == t && r.hits > 0)
                .map(|r| broken(r.hits))
                .sum()
        };
        let mut best: Option<u64> = None;
        let mut costs = vec![None; b.len()];
        for (i, x) in b.iter().enumerate() {
            let post = x
                .tile
                .neighbors()
                .map(|(_, n)| n)
                .chain(g.walkable(x.tile).then_some(x.tile))
                .filter(|n| !n.is_edge())
                .map(|n| want[n.index()])
                .min()
                .filter(|&d| d != NO_WAY);
            let target = matches!(
                x.kind,
                S::Spawn | S::Extension | S::Container | S::Storage | S::Lab
            ) && x.hits > 0;
            let expected = post.filter(|_| target).map(|d| d + shield_of(x.tile));
            let got = way_to(&b, i, &g, &s).map(|(c, _)| c);
            assert_eq!(got, expected, "case {case}, building {i}");
            costs[i] = expected;
            if let Some(c) = expected {
                best = Some(best.map_or(c, |m| m.min(c)));
            }
        }
        let got = choose(&b, None, &g, pct, &s);
        assert_eq!(got.map(|c| c.cost), best, "case {case}");
        let Some(first) = got else { continue };
        chosen += 1;
        // A random current target: kept within the margin, else the best.
        let current = (!b.is_empty()).then(|| rng.below(b.len() as u64) as usize);
        let with = choose(&b, current.map(|i| b[i].handle), &g, pct, &s).expect("a target");
        match current.and_then(|i| costs[i].map(|c| (i, c))) {
            Some((i, c)) if !switches(c, first.cost, pct) => {
                assert_eq!((with.index, with.cost), (i, c), "case {case}");
                current_kept += 1;
            }
            _ => assert_eq!(with, first, "case {case}"),
        }
        // The same inputs give the same choice.
        assert_eq!(choose(&b, None, &g, pct, &s), got);
        // What must fall for every target a way reaches, the choices among them.
        let every = (0..b.len()).filter_map(|i| {
            way_to(&b, i, &g, &s).map(|(cost, post)| Choice {
                index: i,
                handle: b[i].handle,
                post,
                cost,
            })
        });
        for c in every.chain([first, with]) {
            let mut tiles = Vec::new();
            let mut order = Vec::new();
            in_the_way(&b, &c, &g, &s, &mut tiles, &mut order);
            let mut at = from;
            for &t in &tiles {
                assert_eq!(at.range(t), 1, "case {case}: steps are moves");
                assert!(!t.is_edge());
                at = t;
            }
            assert!(tiles.last().is_none_or(|&t| t == c.post));
            // What must fall, written out: on each blocked tile of the way, its ramparts, then the
            // rest it can break; then the target's rampart; then the target.
            let breakable = |x: &Building| {
                dismantlable(x) && (matches!(x.kind, S::Rampart | S::Wall) || x.kind.is_obstacle())
            };
            let mut expected = Vec::new();
            let mut cost = 0u64;
            for &t in &tiles {
                if g.walkable(t) {
                    cost += u64::from(g.cost(t));
                    continue;
                }
                let on: Vec<usize> = (0..b.len())
                    .filter(|&i| b[i].tile == t && breakable(&b[i]))
                    .collect();
                if on.len() > 1 {
                    stacked += 1;
                }
                expected.extend(on.iter().filter(|&&i| b[i].kind == S::Rampart));
                expected.extend(on.iter().filter(|&&i| b[i].kind != S::Rampart));
                cost += on.iter().map(|&i| broken(b[i].hits)).sum::<u64>() + steps(1);
            }
            let target = b[c.index].tile;
            expected.extend(
                (0..b.len())
                    .filter(|&i| b[i].kind == S::Rampart && b[i].tile == target && b[i].hits > 0),
            );
            expected.push(c.index);
            cost += shield_of(target);
            assert_eq!(order, expected, "case {case}");
            assert_eq!(cost, c.cost, "case {case}");
        }
    }
    assert!(chosen > 40, "only {chosen} rooms had a target");
    assert!(stacked > 0, "no way broke a tile of two structures");
    assert!(current_kept > 0, "no random current target was kept");
}
