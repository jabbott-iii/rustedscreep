//! Tests of formations and heal distribution (P10.3, ADR-055, `offense::formation`,
//! `offense::heal`). Expected values derive from `MOVE_POWER` and `MOVE_COST_*` (fatigue),
//! `HEAL_POWER` and `RANGED_HEAL_POWER` (heals), `ATTACK_POWER`, `RANGED_ATTACK_POWER` and
//! `DISMANTLE_POWER` (strike and exposure), `TOWER_POWER_ATTACK` with the falloff constants
//! (through `defense::tower_amount`), `BODYPART_HITS`, `CREEP_RANGED_ACTION_RANGE`, and the
//! `BOOSTS` table (through `ResourceType::boost`).
//!
//! The scenario tests walk formations through a model of the engine's movement: a creep with
//! fatigue or no live MOVE part is refused (V50); a move into a tile whose creep does not move is
//! refused, back along the chain (V52, V525, V526); a move adds the destination's rate times the
//! creep's weight, destroyed parts included (V54, V523); and each tick removes `MOVE_POWER` per live
//! MOVE part, times its boost (V55, V524).

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    ATTACK_POWER, Boost, CREEP_RANGED_ACTION_RANGE, DISMANTLE_POWER, Direction, HEAL_POWER,
    MOVE_COST_PLAIN, MOVE_COST_ROAD, MOVE_COST_SWAMP, MOVE_POWER, Part, Position,
    RANGED_ATTACK_POWER, RANGED_HEAL_POWER, ROOM_AREA, ROOM_SIZE, ResourceType, RoomCoordinate,
    RoomName, TOWER_FALLOFF_RANGE, TOWER_OPTIMAL_RANGE, TOWER_POWER_ATTACK, Terrain,
};

use super::formation::{
    Gait, Hold, MAX_MEMBERS, Member, PERMUTATIONS, Step, duo_step, exposure, facing, group_holds,
    pace, quad_anchor, quad_regroup, quad_step, rearrange,
};
use super::heal::{HealPlan, plan_heals};
use crate::config::OFFENSE_MMO;
use crate::defense::{Power, damage_taken, effective_hits, tower_amount};
use crate::movement::{
    CostGrid, CostProfile, Dial, FlowField, Footprint, Goal, TerrainGrid, Tile, UNREACHED,
};
use crate::snapshot::BodyPartRead;

const ROOM: &str = "E5N5";

fn room(name: &str) -> RoomName {
    name.parse().expect("room")
}

fn tile(x: u8, y: u8) -> Tile {
    Tile::new(x, y).expect("tile")
}

fn at(name: &str, t: Tile) -> Position {
    Position::new(
        RoomCoordinate::new(t.x()).expect("x"),
        RoomCoordinate::new(t.y()).expect("y"),
        room(name),
    )
}

fn plain(part: Part) -> BodyPartRead {
    BodyPartRead { part, boost: None }
}

fn boosted(part: Part, boost: ResourceType) -> BodyPartRead {
    BodyPartRead {
        part,
        boost: Some(boost),
    }
}

/// A body of `(part, count)` runs, the first run first, unboosted.
fn body(runs: &[(Part, usize)]) -> Vec<BodyPartRead> {
    runs.iter()
        .flat_map(|&(p, n)| std::iter::repeat_n(plain(p), n))
        .collect()
}

fn full(parts: &[BodyPartRead]) -> u32 {
    u32::try_from(parts.len()).expect("small") * BODYPART_HITS
}

fn member<'a>(t: Tile, parts: &'a [BodyPartRead]) -> Member<'a> {
    Member {
        pos: at(ROOM, t),
        hits: full(parts),
        fatigue: 0,
        parts,
    }
}

/// The four places of a quad whose anchor is `anchor`: top-left, top-right, bottom-left,
/// bottom-right.
fn block_of(anchor: Tile) -> [Tile; 4] {
    let (x, y) = (anchor.x(), anchor.y());
    [
        tile(x, y),
        tile(x + 1, y),
        tile(x, y + 1),
        tile(x + 1, y + 1),
    ]
}

/// A quad of these bodies on the block at `anchor`, at full hits and no fatigue.
fn quad_at(parts: &[Vec<BodyPartRead>], anchor: Tile) -> Vec<Member<'_>> {
    parts
        .iter()
        .zip(block_of(anchor))
        .map(|(p, t)| member(t, p))
        .collect()
}

/// The engine's fatigue rates as the movement cost profile (V54, V154).
fn rates() -> CostProfile {
    let c = |v: u32| u8::try_from(v).expect("small");
    CostProfile {
        road: c(MOVE_COST_ROAD),
        plain: c(MOVE_COST_PLAIN),
        swamp: c(MOVE_COST_SWAMP),
    }
}

/// A seeded xorshift64, so every run sees the same values.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
}

// ---------------------------------------------------------------------------------------------
// The engine model.

/// One creep of the model.
#[derive(Clone)]
struct Creep {
    tile: Tile,
    hits: u32,
    fatigue: u32,
    parts: Vec<BodyPartRead>,
}

/// A room of the model: its grid, each tile's fatigue rate, the formation's creeps (members in
/// order), and other creeps that never move.
struct World {
    grid: CostGrid,
    blocks: CostGrid,
    rate: Vec<u32>,
    creeps: Vec<Creep>,
    others: Vec<Tile>,
}

impl World {
    /// A room from a terrain closure over (x, y) (raw masks) and road tiles.
    fn new(terrain: impl Fn(u8, u8) -> u8, roads: &[Tile]) -> Self {
        let mut raw = Vec::with_capacity(ROOM_AREA);
        for y in 0..ROOM_SIZE {
            for x in 0..ROOM_SIZE {
                raw.push(terrain(x, y));
            }
        }
        let terrain_grid = TerrainGrid::from_row_major(&raw).expect("length");
        let objects: Vec<(Tile, Footprint)> = roads.iter().map(|&t| (t, Footprint::Road)).collect();
        let mut grid = CostGrid::default();
        grid.build(&terrain_grid, objects.iter().copied(), rates());
        let mut blocks = CostGrid::default();
        blocks.fill_blocks(&grid);
        let swamp = Terrain::Swamp as u8;
        let rate = (0..ROOM_AREA)
            .map(|i| {
                let t = Tile::from_index(i).expect("in room");
                if roads.contains(&t) {
                    MOVE_COST_ROAD
                } else if terrain(t.x(), t.y()) & swamp != 0 {
                    MOVE_COST_SWAMP
                } else {
                    MOVE_COST_PLAIN
                }
            })
            .collect();
        Self {
            grid,
            blocks,
            rate,
            creeps: Vec::new(),
            others: Vec::new(),
        }
    }

    fn add(&mut self, t: Tile, parts: Vec<BodyPartRead>) {
        let hits = full(&parts);
        self.creeps.push(Creep {
            tile: t,
            hits,
            fatigue: 0,
            parts,
        });
    }

    fn members(&self) -> Vec<Member<'_>> {
        self.creeps
            .iter()
            .map(|c| Member {
                pos: at(ROOM, c.tile),
                hits: c.hits,
                fatigue: c.fatigue,
                parts: &c.parts,
            })
            .collect()
    }

    fn taken(&self, t: Tile) -> bool {
        self.others.contains(&t)
    }

    fn rate_at(&self, t: Tile) -> u32 {
        self.rate.get(t.index()).copied().expect("in room")
    }

    /// One tick of the engine's movement for these moves (module docs). Returns which creeps moved.
    fn tick(&mut self, moves: &[Option<Direction>]) -> Vec<bool> {
        let n = self.creeps.len();
        let dest: Vec<Option<Tile>> = (0..n)
            .map(|i| {
                let d = moves.get(i).copied().flatten()?;
                Some(self.creeps[i].tile.step(d).expect("in room"))
            })
            .collect();
        for i in 0..n {
            for j in i + 1..n {
                if dest[i].is_some() {
                    assert_ne!(dest[i], dest[j], "two moves into one tile");
                }
            }
        }
        let gait = |c: &Creep| Gait::of(&c.parts, c.hits);
        let mut failed: Vec<bool> = (0..n)
            .map(|i| {
                let Some(to) = dest[i] else {
                    return false;
                };
                let c = &self.creeps[i];
                c.fatigue > 0
                    || gait(c).moves == 0
                    || !self.grid.walkable(to)
                    || self.others.contains(&to)
            })
            .collect();
        // A move into a tile whose creep does not move fails, back along the chain (V52, V526).
        loop {
            let mut changed = false;
            for i in 0..n {
                let Some(to) = dest[i] else { continue };
                if failed[i] {
                    continue;
                }
                let blocked = (0..n).any(|j| {
                    j != i && self.creeps[j].tile == to && (dest[j].is_none() || failed[j])
                });
                if blocked {
                    failed[i] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut moved = vec![false; n];
        for i in 0..n {
            if let (Some(to), false) = (dest[i], failed[i]) {
                let g = gait(&self.creeps[i]);
                let rate = self.rate_at(to);
                let c = &mut self.creeps[i];
                c.tile = to;
                c.fatigue += g.weight * rate;
                moved[i] = true;
            }
        }
        for c in &mut self.creeps {
            let g = Gait::of(&c.parts, c.hits);
            c.fatigue = c.fatigue.saturating_sub(MOVE_POWER * g.moves);
        }
        moved
    }
}

fn open(_: u8, _: u8) -> u8 {
    0
}

fn field_to(grid: &CostGrid, goal: Tile, range: u8) -> FlowField {
    let mut field = FlowField::default();
    let mut dial = Dial::default();
    let reached = field.compute(grid, Goal { tile: goal, range }, &mut dial);
    assert!(reached > 0, "the goal is reachable");
    field
}

// ---------------------------------------------------------------------------------------------
// Gaits and pace.

#[test]
fn permutations_are_every_order_once() {
    let mut seen = PERMUTATIONS.to_vec();
    assert_eq!(seen[0], [0, 1, 2, 3], "the first is no change");
    for p in &seen {
        let mut sorted = *p;
        sorted.sort_unstable();
        assert_eq!(sorted, [0, 1, 2, 3], "{p:?} is an order of four places");
    }
    let listed = seen.clone();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 24, "every order once");
    assert_eq!(seen, listed, "in lexicographic order");
}

/// Uses: BODYPART_HITS (the front parts are destroyed first, V283), the `BOOSTS` table's MOVE
/// `fatigue` multiplier. The weight counts destroyed parts (V523); the moves count live MOVE parts
/// only, boosted ones by their multiplier (V55, V524).
#[test]
fn a_gait_counts_destroyed_weight_and_live_moves() {
    let parts = body(&[
        (Part::Tough, 2),
        (Part::Attack, 3),
        (Part::Carry, 1),
        (Part::Move, 4),
    ]);
    let whole = Gait::of(&parts, full(&parts));
    assert_eq!(
        whole,
        Gait {
            weight: 5,
            moves: 4
        }
    );
    // The TOUGH parts destroyed: they still weigh.
    let hurt = Gait::of(&parts, full(&parts) - 2 * BODYPART_HITS);
    assert_eq!(hurt, whole);
    // MOVE first in the body: destroying it removes its fatigue removal, not its weight (none).
    let front_moves = body(&[(Part::Move, 2), (Part::Work, 4), (Part::Move, 2)]);
    let lost = Gait::of(&front_moves, full(&front_moves) - BODYPART_HITS);
    assert_eq!(
        lost,
        Gait {
            weight: 4,
            moves: 3
        }
    );
    // A boosted MOVE part counts its multiplier.
    let Some(Boost::Move(m)) = ResourceType::CatalyzedZynthiumAlkalide.boost() else {
        panic!("XZHO2 boosts MOVE");
    };
    let quick = vec![
        plain(Part::Work),
        plain(Part::Work),
        boosted(Part::Move, ResourceType::CatalyzedZynthiumAlkalide),
    ];
    assert_eq!(
        Gait::of(&quick, full(&quick)),
        Gait {
            weight: 2,
            moves: m
        }
    );
}

/// Uses: MOVE_POWER, MOVE_COST_ROAD, MOVE_COST_PLAIN, MOVE_COST_SWAMP. A tick-by-tick run of the
/// fatigue rules (V50, V54, V55) gives the same ticks as `Gait::step_ticks` for every small gait.
#[test]
fn step_ticks_follow_the_fatigue_rules() {
    for weight in 0..=12u32 {
        for moves in 0..=8u32 {
            for rate in [MOVE_COST_ROAD, MOVE_COST_PLAIN, MOVE_COST_SWAMP] {
                let gait = Gait { weight, moves };
                if moves == 0 {
                    assert_eq!(gait.step_ticks(rate), None);
                    continue;
                }
                // Step on tick 0, then count the ticks until fatigue is 0 at a tick's start.
                let mut fatigue = rate * weight;
                fatigue = fatigue.saturating_sub(MOVE_POWER * moves);
                let mut ticks = 1;
                while fatigue > 0 {
                    fatigue = fatigue.saturating_sub(MOVE_POWER * moves);
                    ticks += 1;
                }
                assert_eq!(gait.step_ticks(rate), Some(ticks), "{gait:?} rate {rate}");
            }
        }
    }
    // A body with one MOVE part for each other part walks a tile a tick on plain, and the rate
    // over MOVE_POWER on swamp.
    let even = Gait {
        weight: 5,
        moves: 5,
    };
    assert_eq!(
        even.step_ticks(MOVE_COST_PLAIN),
        Some(MOVE_COST_PLAIN / MOVE_POWER)
    );
    assert_eq!(
        even.step_ticks(MOVE_COST_SWAMP),
        Some(MOVE_COST_SWAMP / MOVE_POWER)
    );
    assert_eq!(even.step_ticks(MOVE_COST_ROAD), Some(1));
}

#[test]
fn the_pace_is_the_slowest_members() {
    let quick = body(&[(Part::Attack, 4), (Part::Move, 4)]);
    let slow = body(&[(Part::Attack, 4), (Part::Move, 1)]);
    let none = body(&[(Part::Attack, 4)]);
    let members = [member(tile(10, 10), &quick), member(tile(11, 10), &slow)];
    let want = Gait {
        weight: 4,
        moves: 1,
    }
    .step_ticks(MOVE_COST_PLAIN);
    assert_eq!(pace(&members, MOVE_COST_PLAIN), want);
    assert_eq!(pace(&members[..1], MOVE_COST_PLAIN), Some(1));
    let stuck = [member(tile(10, 10), &quick), member(tile(11, 10), &none)];
    assert_eq!(pace(&stuck, MOVE_COST_PLAIN), None);
    assert_eq!(pace(&[], MOVE_COST_PLAIN), None);
}

// ---------------------------------------------------------------------------------------------
// Moving together.

/// Four bodies of different paces: on plain 1, 2, 1 and 2 ticks a step; on swamp 5, 10, 5 and 10.
fn quad_bodies() -> Vec<Vec<BodyPartRead>> {
    vec![
        body(&[(Part::Work, 10), (Part::Move, 10)]),
        body(&[(Part::Work, 10), (Part::Move, 5)]),
        body(&[(Part::Heal, 6), (Part::Move, 6)]),
        body(&[(Part::Tough, 2), (Part::Heal, 4), (Part::Move, 3)]),
    ]
}

/// A room with a swamp band across the way and a road after it.
fn mixed_world() -> (World, Vec<Tile>) {
    let swamp = Terrain::Swamp as u8;
    let roads: Vec<Tile> = (28..=34)
        .flat_map(|x| (20..=30).map(move |y| tile(x, y)))
        .collect();
    // The band spans the room, so no way goes around it.
    let world = World::new(
        |x, _| {
            if (18..=22).contains(&x) { swamp } else { 0 }
        },
        &roads,
    );
    (world, roads)
}

/// Walks the quad in `world` (its creeps, three or four on one block) to `goal` with `quad_step`
/// through the engine model, and checks on every tick that it stays on one block, that the model
/// refuses none of its moves, and that it moves again exactly when its slowest member is ready:
/// the gap after each step is the largest of the members' `Gait::step_ticks` for their own
/// destinations (V50, V54, V55). Returns the steps and the members' steps onto swamp.
fn walk_in_step(world: &mut World, goal: Tile) -> (u32, u32) {
    let n = world.creeps.len();
    let field = field_to(&world.blocks, goal, 0);
    let mut last_move: Option<(u32, u32)> = None; // (tick, gap the slowest needs)
    let mut steps = 0;
    let mut swamp_steps = 0;
    for now in 0..2_000u32 {
        let members = world.members();
        assert!(quad_anchor(&members).is_some(), "one block at tick {now}");
        let step = quad_step(&members, &field, &world.blocks, &world.grid, |t| {
            world.taken(t)
        });
        drop(members);
        match step {
            Step::Hold(Hold::Arrived) => {
                let (anchor, _) = quad_anchor(&world.members()).expect("block");
                assert_eq!(anchor, goal);
                return (steps, swamp_steps);
            }
            Step::Hold(Hold::Tired) => {
                let (moved_at, gap) = last_move.expect("tired only after a step");
                assert!(
                    now < moved_at + gap,
                    "waits only for the slowest, tick {now}"
                );
            }
            Step::Move(moves) => {
                if let Some((moved_at, gap)) = last_move {
                    assert_eq!(now, moved_at + gap, "moves as soon as the slowest is ready");
                }
                assert!(moves[n..].iter().all(Option::is_none), "only members move");
                let gap = world
                    .creeps
                    .iter()
                    .zip(moves)
                    .map(|(c, d)| {
                        let to = c
                            .tile
                            .step(d.expect("every member moves"))
                            .expect("in room");
                        if world.rate_at(to) == MOVE_COST_SWAMP {
                            swamp_steps += 1;
                        }
                        Gait::of(&c.parts, c.hits)
                            .step_ticks(world.rate_at(to))
                            .expect("moves")
                    })
                    .max()
                    .expect("members");
                let moved = world.tick(&moves);
                assert!(moved.iter().all(|&m| m), "the engine refuses no move");
                last_move = Some((now, gap));
                steps += 1;
                continue;
            }
            other => panic!("unexpected {other:?} at tick {now}"),
        }
        world.tick(&[None; MAX_MEMBERS]);
    }
    panic!("the quad never arrived");
}

/// The P10 gate's fatigue-sync test: a quad of four paces crosses plain, a swamp band and a road
/// in step ([`walk_in_step`]).
#[test]
fn a_quad_crosses_mixed_ground_in_step() {
    let (mut world, _) = mixed_world();
    for (parts, t) in quad_bodies().into_iter().zip(block_of(tile(8, 24))) {
        world.add(t, parts);
    }
    let (steps, swamp_steps) = walk_in_step(&mut world, tile(40, 24));
    assert!(steps >= 32, "walked the way: {steps}");
    assert!(swamp_steps > 0, "crossed the swamp");
}

/// The same walk with a member whose MOVE parts are boosted (each counts its `BOOSTS` fatigue
/// multiplier) and one that lost a MOVE part at the front of its body (V283: damage empties the
/// first parts first; its weight stays, V523, and its fatigue removal drops, V524), and again with
/// a quad down to three members.
#[test]
fn a_damaged_boosted_or_short_quad_crosses_in_step() {
    let Some(Boost::Move(m)) = ResourceType::CatalyzedZynthiumAlkalide.boost() else {
        panic!("XZHO2 boosts MOVE");
    };
    let mut quick = body(&[(Part::Work, 12)]);
    quick.extend(std::iter::repeat_n(
        boosted(Part::Move, ResourceType::CatalyzedZynthiumAlkalide),
        3,
    ));
    let hurt = body(&[(Part::Move, 2), (Part::Heal, 6), (Part::Move, 4)]);
    let (mut world, _) = mixed_world();
    let mut bodies = quad_bodies();
    bodies[1] = quick.clone();
    bodies[3] = hurt.clone();
    for (parts, t) in bodies.into_iter().zip(block_of(tile(8, 24))) {
        world.add(t, parts);
    }
    world.creeps[3].hits = full(&hurt) - BODYPART_HITS;
    assert_eq!(
        Gait::of(&quick, full(&quick)),
        Gait {
            weight: 12,
            moves: 3 * m
        }
    );
    assert_eq!(
        Gait::of(&hurt, world.creeps[3].hits),
        Gait {
            weight: 6,
            moves: 5
        }
    );
    let (steps, swamp_steps) = walk_in_step(&mut world, tile(40, 24));
    assert!(steps >= 32 && swamp_steps > 0);
    // Three members left on three tiles of one block move by the same rules.
    let (mut world, _) = mixed_world();
    for (parts, t) in quad_bodies().into_iter().zip(block_of(tile(8, 24))).take(3) {
        world.add(t, parts);
    }
    let (steps, swamp_steps) = walk_in_step(&mut world, tile(40, 24));
    assert!(steps >= 32 && swamp_steps > 0);
}

/// Without the sync, the same quad comes apart: each member is sent the block's step on every
/// tick, the engine refuses the fatigued ones and the members behind them, and the faster row goes
/// on (V50, V52). This is why `quad_step` waits for all.
#[test]
fn without_the_sync_a_quad_comes_apart() {
    let (mut world, _) = mixed_world();
    for (parts, t) in quad_bodies().into_iter().zip(block_of(tile(8, 24))) {
        world.add(t, parts);
    }
    let field = field_to(&world.blocks, tile(40, 24), 0);
    for _ in 0..100 {
        let Some((anchor, _)) = quad_anchor(&world.members()) else {
            return;
        };
        let next = field.steps(&world.blocks, anchor).first().expect("a step");
        let d = anchor.direction_to(next).expect("adjacent");
        world.tick(&[Some(d); MAX_MEMBERS]);
    }
    panic!("the quad held together without the sync");
}

/// A duo walks as a train: the member nearer the goal leads and the other steps into the tile it
/// left, so they stay adjacent on every tick, and both wait for the slower. Sent back, the other
/// member leads.
#[test]
fn a_duo_walks_as_a_train_and_backs_off() {
    let (mut world, _) = mixed_world();
    world.add(tile(10, 12), body(&[(Part::Attack, 10), (Part::Move, 5)]));
    world.add(tile(9, 12), body(&[(Part::Heal, 5), (Part::Move, 5)]));
    let walk = |world: &mut World, field: &FlowField, want_lead: usize| -> u32 {
        for now in 0..2_000u32 {
            let members = world.members();
            assert_eq!(members[0].pos.get_range_to(members[1].pos), 1, "adjacent");
            let step = duo_step(&members, field, &world.grid, |t| world.taken(t));
            drop(members);
            match step {
                Step::Hold(Hold::Arrived) => return now,
                Step::Hold(Hold::Tired) => {
                    world.tick(&[None; MAX_MEMBERS]);
                }
                Step::Move(moves) => {
                    let (lead, tail) = (&world.creeps[want_lead], &world.creeps[1 - want_lead]);
                    let lead_to = lead.tile.step(moves[want_lead].expect("lead moves"));
                    assert_eq!(
                        tail.tile.step(moves[1 - want_lead].expect("tail moves")),
                        Some(lead.tile),
                        "the tail steps into the lead's tile"
                    );
                    assert!(
                        field.distance(lead_to.expect("in room")) < field.distance(lead.tile),
                        "the lead gets nearer"
                    );
                    let moved = world.tick(&moves);
                    assert!(moved.iter().all(|&m| m), "the engine refuses no move");
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        panic!("the duo never arrived");
    };
    let forward = field_to(&world.grid, tile(40, 12), 1);
    let ticks = walk(&mut world, &forward, 0);
    assert!(ticks > 0);
    // Back home: the healer, now behind, is nearer the goal and leads.
    let back = field_to(&world.grid, tile(3, 12), 1);
    walk(&mut world, &back, 1);
}

#[test]
fn a_formation_holds_for_its_cause() {
    let world = World::new(open, &[]);
    let parts = quad_bodies();
    let moves_first = body(&[(Part::Move, 1), (Part::Work, 4)]);
    let field = field_to(&world.blocks, tile(30, 30), 0);
    let free = |_: Tile| false;
    let quad = quad_at(&parts, tile(10, 10));
    assert!(matches!(
        quad_step(&quad, &field, &world.blocks, &world.grid, free),
        Step::Move(_)
    ));
    // Apart: one member a tile off the block.
    let mut apart = quad.clone();
    apart[3].pos = at(ROOM, tile(13, 11));
    assert_eq!(
        quad_step(&apart, &field, &world.blocks, &world.grid, free),
        Step::Hold(Hold::Apart)
    );
    // Apart: one member in another room.
    let mut away = quad.clone();
    away[2].pos = at("E6N5", tile(10, 11));
    assert_eq!(
        quad_step(&away, &field, &world.blocks, &world.grid, free),
        Step::Hold(Hold::Apart)
    );
    // Arrived.
    let there = quad_at(&parts, tile(30, 30));
    assert_eq!(
        quad_step(&there, &field, &world.blocks, &world.grid, free),
        Step::Hold(Hold::Arrived)
    );
    // Tired, and Immobile before Tired.
    let mut tired = quad.clone();
    tired[1].fatigue = 2;
    assert_eq!(
        quad_step(&tired, &field, &world.blocks, &world.grid, free),
        Step::Hold(Hold::Tired)
    );
    let mut immobile = tired.clone();
    immobile[0] = Member {
        hits: full(&moves_first) - BODYPART_HITS,
        ..member(tile(10, 10), &moves_first)
    };
    assert_eq!(
        quad_step(&immobile, &field, &world.blocks, &world.grid, free),
        Step::Hold(Hold::Immobile)
    );
    // No path: the goal walled off from the block's side of the room.
    let wall = Terrain::Wall as u8;
    let walled = World::new(|x, _| if x == 25 { wall } else { 0 }, &[]);
    let mut beyond = FlowField::default();
    beyond.compute(
        &walled.blocks,
        Goal {
            tile: tile(30, 30),
            range: 0,
        },
        &mut Dial::default(),
    );
    assert_eq!(beyond.distance(tile(10, 10)), UNREACHED);
    assert_eq!(
        quad_step(&quad, &beyond, &walled.blocks, &walled.grid, free),
        Step::Hold(Hold::NoPath)
    );
    // Blocked: a creep outside the quad on every next step's new tiles.
    let blocked = quad_step(&quad, &field, &world.blocks, &world.grid, |t| {
        t.x() >= 12 || t.y() >= 12
    });
    assert_eq!(blocked, Step::Hold(Hold::Blocked));
}

#[test]
fn a_duo_holds_for_its_cause() {
    let world = World::new(open, &[]);
    let attacker = body(&[(Part::Attack, 5), (Part::Move, 5)]);
    let healer = body(&[(Part::Heal, 5), (Part::Move, 5)]);
    let moves_first = body(&[(Part::Move, 1), (Part::Heal, 4)]);
    let field = field_to(&world.grid, tile(30, 10), 1);
    let free = |_: Tile| false;
    let duo = [
        member(tile(10, 10), &attacker),
        member(tile(9, 10), &healer),
    ];
    assert!(matches!(
        duo_step(&duo, &field, &world.grid, free),
        Step::Move(_)
    ));
    let hold = |members: &[Member<'_>], taken: &dyn Fn(Tile) -> bool| {
        duo_step(members, &field, &world.grid, taken)
    };
    // Apart: two tiles apart, in two rooms, or one member alone.
    let far = [duo[0], member(tile(8, 10), &healer)];
    assert_eq!(hold(&far, &free), Step::Hold(Hold::Apart));
    let away = [
        duo[0],
        Member {
            pos: at("E6N5", tile(9, 10)),
            ..duo[1]
        },
    ];
    assert_eq!(hold(&away, &free), Step::Hold(Hold::Apart));
    assert_eq!(hold(&duo[..1], &free), Step::Hold(Hold::Apart));
    // Arrived: either member within the goal's range.
    let there = [
        member(tile(29, 10), &attacker),
        member(tile(28, 10), &healer),
    ];
    assert_eq!(hold(&there, &free), Step::Hold(Hold::Arrived));
    // Tired, and Immobile before Tired.
    let tired = [
        duo[0],
        Member {
            fatigue: 2,
            ..duo[1]
        },
    ];
    assert_eq!(hold(&tired, &free), Step::Hold(Hold::Tired));
    let immobile = [
        Member {
            hits: full(&moves_first) - BODYPART_HITS,
            ..member(tile(10, 10), &moves_first)
        },
        tired[1],
    ];
    assert_eq!(hold(&immobile, &free), Step::Hold(Hold::Immobile));
    // Blocked: every next step of the lead taken.
    assert_eq!(
        hold(&duo, &|t: Tile| t.x() == 11),
        Step::Hold(Hold::Blocked)
    );
    // No path: the goal walled off.
    let wall = Terrain::Wall as u8;
    let walled = World::new(|x, _| if x == 25 { wall } else { 0 }, &[]);
    let mut beyond = FlowField::default();
    beyond.compute(
        &walled.grid,
        Goal {
            tile: tile(30, 10),
            range: 1,
        },
        &mut Dial::default(),
    );
    assert_eq!(
        duo_step(&duo, &beyond, &walled.grid, free),
        Step::Hold(Hold::NoPath)
    );
}

/// A creep outside the quad on the best step's tiles: the quad takes another of the field's equal
/// steps rather than move into it, and never orders a move into a taken tile.
#[test]
fn a_quad_steps_around_a_taken_tile() {
    let world = World::new(open, &[]);
    let parts = quad_bodies();
    let quad = quad_at(&parts, tile(10, 10));
    // A goal straight ahead: up-right, right and down-right are equally good first steps.
    let field = field_to(&world.blocks, tile(30, 10), 0);
    assert_eq!(field.steps(&world.blocks, tile(10, 10)).tiles().count(), 3);
    let first = field
        .steps(&world.blocks, tile(10, 10))
        .first()
        .expect("a step");
    let d = tile(10, 10).direction_to(first).expect("adjacent");
    let new_tiles: Vec<Tile> = quad
        .iter()
        .map(|m| Tile::of(m.pos).step(d).expect("in room"))
        .filter(|t| !quad.iter().any(|m| Tile::of(m.pos) == *t))
        .collect();
    let blocker = new_tiles[0];
    match quad_step(&quad, &field, &world.blocks, &world.grid, |t| t == blocker) {
        Step::Move(moves) => {
            for (m, d) in quad.iter().zip(moves) {
                let to = Tile::of(m.pos).step(d.expect("moves")).expect("in room");
                assert_ne!(to, blocker);
            }
        }
        other => panic!("expected another step, got {other:?}"),
    }
}

/// After a room crossing the members stand apart; the regroup block is the nearest free 2×2 block
/// around the lead, each member sent to the place it reaches soonest. Walls and taken tiles are
/// never in the block; a member in another room counts as farthest.
#[test]
fn a_quad_regroups_on_the_nearest_free_block() {
    let wall = Terrain::Wall as u8;
    let world = World::new(|x, y| if (x, y) == (21, 20) { wall } else { 0 }, &[]);
    let parts = quad_bodies();
    let members = [
        member(tile(20, 20), &parts[0]),
        member(tile(22, 22), &parts[1]),
        member(tile(18, 21), &parts[2]),
        Member {
            pos: at("E6N5", tile(1, 20)),
            ..member(tile(1, 20), &parts[3])
        },
    ];
    let taken = |t: Tile| t == tile(19, 19);
    let tiles = quad_regroup(&members, 0, &world.grid, taken)
        .expect("a block")
        .map(|t| t.expect("a tile for each of four members"));
    let mut sorted = tiles;
    sorted.sort();
    let x = sorted.iter().map(|t| t.x()).min().expect("tiles");
    let y = sorted.iter().map(|t| t.y()).min().expect("tiles");
    let mut want = [
        tile(x, y),
        tile(x + 1, y),
        tile(x, y + 1),
        tile(x + 1, y + 1),
    ];
    want.sort();
    assert_eq!(sorted, want, "one 2×2 block");
    for t in tiles {
        assert!(world.grid.walkable(t) && !taken(t), "{t:?} is free");
    }
    // The block keeps the farthest walk in the lead's room as short as any free block's.
    let walk = |tiles: &[Tile; 4]| {
        members[..3]
            .iter()
            .zip(tiles)
            .map(|(m, t)| Tile::of(m.pos).range(*t))
            .max()
            .expect("members")
    };
    let best = walk(&tiles);
    for ax in 18..=22u8 {
        for ay in 18..=22u8 {
            let block = [
                tile(ax, ay),
                tile(ax + 1, ay),
                tile(ax, ay + 1),
                tile(ax + 1, ay + 1),
            ];
            if !block.iter().all(|&t| world.grid.walkable(t) && !taken(t)) {
                continue;
            }
            for perm in &PERMUTATIONS {
                let assigned = perm.map(|p| block[usize::from(p)]);
                assert!(walk(&assigned) >= best, "no block is nearer: {block:?}");
            }
        }
    }
    // Three members get three distinct tiles of one free block, and nothing for a fourth.
    let three = quad_regroup(&members[..3], 0, &world.grid, taken).expect("a block");
    assert_eq!(three[3], None);
    let mut placed: Vec<Tile> = three.iter().flatten().copied().collect();
    placed.sort();
    placed.dedup();
    assert_eq!(placed.len(), 3);
    let x = placed.iter().map(|t| t.x()).min().expect("tiles");
    let y = placed.iter().map(|t| t.y()).min().expect("tiles");
    let block = block_of(tile(x, y));
    assert!(
        placed
            .iter()
            .all(|t| block.contains(t) && world.grid.walkable(*t) && !taken(*t))
    );
    assert_eq!(quad_regroup(&members[..2], 0, &world.grid, taken), None);
}

/// The audit's H1: just after a crossing, two members stand on the new room's edge tiles (a creep
/// that ends a tick there changes rooms, V151) and two are still in the old room. Their own tiles
/// are not free for the block: every tile it gives is walkable, off the edge.
#[test]
fn a_regroup_never_keeps_members_on_the_edge() {
    let world = World::new(open, &[]);
    let parts = quad_bodies();
    let members = [
        member(tile(0, 20), &parts[0]),
        member(tile(0, 21), &parts[1]),
        Member {
            pos: at("W1N1", tile(49, 20)),
            ..member(tile(49, 20), &parts[2])
        },
        Member {
            pos: at("W1N1", tile(49, 21)),
            ..member(tile(49, 21), &parts[3])
        },
    ];
    let tiles = quad_regroup(&members, 0, &world.grid, |_| false).expect("a block");
    for t in tiles.iter().flatten() {
        assert!(world.grid.walkable(*t) && !t.is_edge(), "{t:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// Trading places.

/// The P10 gate's rotation test, "face": two dismantlers behind two healers, the target on the
/// healers' side. The members trade places so both dismantlers face the target, and the engine
/// moves all four (closed cycles of movers, V525).
#[test]
fn a_quad_rotates_to_face_the_target() {
    let mut world = World::new(open, &[]);
    let dismantler = body(&[(Part::Work, 10), (Part::Move, 10)]);
    let healer = body(&[(Part::Heal, 10), (Part::Move, 10)]);
    world.add(tile(10, 10), dismantler.clone());
    world.add(tile(11, 10), healer.clone());
    world.add(tile(10, 11), dismantler.clone());
    world.add(tile(11, 11), healer.clone());
    let target = tile(12, 10);
    let members = world.members();
    let tiles: Vec<Tile> = members.iter().map(|m| Tile::of(m.pos)).collect();
    let mut front = [false; 4];
    facing(&tiles, target, &mut front);
    assert_eq!(
        front,
        [false, true, false, true],
        "the right column faces the target"
    );
    let moves = rearrange(&members, &[0; 4], &front, OFFENSE_MMO.rotate_margin).expect("rotates");
    drop(members);
    let moved = world.tick(&moves);
    for (i, c) in world.creeps.iter().enumerate() {
        assert_eq!(moved[i], moves[i].is_some());
        let is_dismantler = c.parts == dismantler;
        assert_eq!(
            c.tile.x() == 11,
            is_dismantler,
            "member {i} at {:?}",
            c.tile
        );
    }
    let after = world.members();
    let strike: u32 = after
        .iter()
        .filter(|m| Tile::of(m.pos).range(target) == 1)
        .map(|m| m.power().dismantle_damage())
        .sum();
    assert_eq!(strike, 2 * 10 * DISMANTLE_POWER, "both dismantlers strike");
    // Facing the target already: nothing to gain, so it stays put.
    let mut front = [false; 4];
    let tiles: Vec<Tile> = after.iter().map(|m| Tile::of(m.pos)).collect();
    facing(&tiles, target, &mut front);
    assert_eq!(rearrange(&after, &[0; 4], &front, 0), None);
}

/// The P10 gate's rotation test, "shield": a hurt member on the tile every tower reaches at full
/// power would die there; the members trade places so it stands where it lives, even at the cost
/// of the facing tiles' strike power. A member with fatigue keeps its tile.
#[test]
fn a_quad_rotates_a_dying_member_out_of_reach() {
    let mut world = World::new(open, &[]);
    let attacker = body(&[(Part::Attack, 10), (Part::Move, 10)]);
    let healer = body(&[(Part::Heal, 10), (Part::Move, 10)]);
    for (t, p) in block_of(tile(10, 10))
        .into_iter()
        .zip([&attacker, &healer, &healer, &healer])
    {
        world.add(t, p.clone());
    }
    // Two towers at the optimal range of the top row: the bottom row is one falloff step away.
    let optimal = TOWER_OPTIMAL_RANGE;
    let towers = [
        (tile(10, 10 - optimal), TOWER_POWER_ATTACK),
        (tile(11, 10 - optimal), TOWER_POWER_ATTACK),
    ];
    let full_shot = 2 * TOWER_POWER_ATTACK;
    let far_shot = 2 * tower_amount(TOWER_POWER_ATTACK, u32::from(optimal) + 1);
    assert!(far_shot < full_shot);
    // The attacker lives through the far shot but not the full one.
    let hurt = far_shot + 1;
    world.creeps[0].hits = hurt;
    let members = world.members();
    let tiles: Vec<Tile> = members.iter().map(|m| Tile::of(m.pos)).collect();
    let hit: Vec<u32> = tiles
        .iter()
        .map(|&t| exposure(t, &towers, &[], 1))
        .collect();
    assert_eq!(hit, vec![full_shot, full_shot, far_shot, far_shot]);
    assert_eq!(members[0].effective_hits(), hurt);
    let mut front = [false; 4];
    facing(&tiles, tile(10, 10 - optimal), &mut front);
    let moves = rearrange(&members, &hit, &front, OFFENSE_MMO.rotate_margin).expect("rotates");
    drop(members);
    world.tick(&moves);
    assert_eq!(
        world.creeps[0].tile.y(),
        11,
        "the attacker steps back out of the full shot"
    );
    // With fatigue, the attacker cannot move: it keeps its tile, whatever the others do.
    let members: Vec<Member<'_>> = block_of(tile(10, 10))
        .into_iter()
        .zip([&attacker, &healer, &healer, &healer])
        .enumerate()
        .map(|(i, (t, p))| Member {
            hits: if i == 0 { hurt } else { full(p) },
            fatigue: if i == 0 { 2 } else { 0 },
            ..member(t, p)
        })
        .collect();
    let stuck = rearrange(&members, &hit, &front, 0);
    assert!(
        stuck.is_none_or(|m| m[0].is_none()),
        "a tired member keeps its tile"
    );
}

/// "Otherwise stay put unless the weakest member gains more than a configured margin": with no
/// death to prevent and no strike to gain, a rotation that gives the weakest member less than the
/// margin is refused, and one that gives more is taken.
#[test]
fn small_gains_wait_for_the_margin() {
    let healer = body(&[(Part::Heal, 10), (Part::Move, 10)]);
    let hurt = 15 * BODYPART_HITS;
    let members: Vec<Member<'_>> = block_of(tile(10, 10))
        .into_iter()
        .enumerate()
        .map(|(i, t)| Member {
            hits: if i == 0 { hurt } else { full(&healer) },
            ..member(t, &healer)
        })
        .collect();
    let margin = OFFENSE_MMO.rotate_margin;
    let front = [false; 4];
    // Member 0's tile takes `margin` more than member 3's: the gain equals the margin, not more.
    let low = 100;
    let even = [low + margin, low, low, low];
    assert_eq!(rearrange(&members, &even, &front, margin), None);
    // One more hit point on that tile, and the hurt member moves to the safer tile.
    let more = [low + margin + 1, low, low, low];
    let moves = rearrange(&members, &more, &front, margin).expect("rotates");
    assert!(moves[0].is_some());
    // A margin of 0 takes any gain.
    let tiny = [low + 1, low, low, low];
    assert!(rearrange(&members, &tiny, &front, 0).is_some());
}

/// Seeded random duos, trios and quads: every rotation sends each member to another member's tile
/// next to it, keeps every tile used once, moves only members that can move, never loses more
/// members than staying put, and the engine moves every member it sends (V525). With no rotation,
/// no arrangement keeps more members alive than staying put.
#[test]
fn rotations_are_legal_and_never_worse() {
    let mut rng = Rng(0x5eed_f00d_cafe_0001);
    let kinds = [
        Part::Attack,
        Part::Work,
        Part::Heal,
        Part::RangedAttack,
        Part::Tough,
    ];
    for case in 0..400 {
        let n = 2 + usize::try_from(rng.below(3)).expect("small");
        let mut block = [tile(20, 20), tile(21, 20), tile(20, 21), tile(21, 21)];
        for i in (1..4).rev() {
            let j = usize::try_from(rng.below(i as u64 + 1)).expect("small");
            block.swap(i, j);
        }
        let bodies: Vec<Vec<BodyPartRead>> = (0..n)
            .map(|_| {
                let mut parts = Vec::new();
                for _ in 0..1 + rng.below(6) {
                    let k = kinds[usize::try_from(rng.below(5)).expect("small")];
                    if k == Part::Tough && rng.chance(50) {
                        parts.push(boosted(k, ResourceType::CatalyzedGhodiumAlkalide));
                    } else {
                        parts.push(plain(k));
                    }
                }
                for _ in 0..rng.below(4) {
                    parts.push(plain(Part::Move));
                }
                parts
            })
            .collect();
        let members: Vec<Member<'_>> = bodies
            .iter()
            .zip(block)
            .map(|(p, t)| Member {
                hits: 1 + u32::try_from(rng.below(u64::from(full(p)))).expect("small"),
                fatigue: if rng.chance(25) { 2 } else { 0 },
                ..member(t, p)
            })
            .collect();
        let hit: Vec<u32> = (0..n)
            .map(|_| u32::try_from(rng.below(3_000)).expect("small"))
            .collect();
        let front: Vec<bool> = (0..n).map(|_| rng.chance(50)).collect();
        let margin = u32::try_from(rng.below(300)).expect("small");
        let lives = |place: &[usize]| -> usize {
            (0..n)
                .filter(|&i| hit[place[i]] < members[i].effective_hits())
                .count()
        };
        let stay: Vec<usize> = (0..n).collect();
        match rearrange(&members, &hit, &front, margin) {
            Some(moves) => {
                let mut place = vec![0usize; n];
                for i in 0..n {
                    let from = block[i];
                    let to = match moves[i] {
                        Some(d) => {
                            assert!(members[i].can_move(), "case {case}: member {i} moves");
                            from.step(d).expect("in room")
                        }
                        None => from,
                    };
                    place[i] = block[..n]
                        .iter()
                        .position(|&t| t == to)
                        .unwrap_or_else(|| panic!("case {case}: member {i} to a member's tile"));
                }
                let mut used = place.clone();
                used.sort_unstable();
                used.dedup();
                assert_eq!(used.len(), n, "case {case}: each tile once");
                assert!(lives(&place) >= lives(&stay), "case {case}: never worse");
                assert!(moves[n..].iter().all(Option::is_none));
                // The engine moves every member sent.
                let mut world = World::new(open, &[]);
                for (i, p) in bodies.iter().enumerate() {
                    world.add(block[i], p.clone());
                    world.creeps[i].hits = members[i].hits;
                    world.creeps[i].fatigue = members[i].fatigue;
                }
                let moved = world.tick(&moves);
                for i in 0..n {
                    assert_eq!(moved[i], moves[i].is_some(), "case {case}: member {i}");
                }
            }
            None => {
                for perm in &PERMUTATIONS {
                    if perm[n..]
                        .iter()
                        .enumerate()
                        .any(|(k, &p)| usize::from(p) != n + k)
                    {
                        continue;
                    }
                    let place: Vec<usize> = perm[..n].iter().map(|&p| usize::from(p)).collect();
                    if (0..n).any(|i| place[i] != i && !members[i].can_move()) {
                        continue;
                    }
                    assert!(
                        lives(&place) <= lives(&stay),
                        "case {case}: {perm:?} saves more"
                    );
                }
            }
        }
    }
}

/// Uses: ATTACK_POWER, RANGED_ATTACK_POWER, CREEP_RANGED_ACTION_RANGE. The towers' values are
/// V239's pinned examples (towers/attack.js at a90d26f): 600 within range 5, 300 at range 15, and
/// 150 from range 20 on.
#[test]
fn exposure_sums_every_shot_in_reach() {
    let at_tile = tile(20, 20);
    let towers = [
        (tile(20, 15), TOWER_POWER_ATTACK),
        (tile(20, 35), TOWER_POWER_ATTACK),
        (tile(45, 20), TOWER_POWER_ATTACK),
    ];
    assert_eq!(exposure(at_tile, &towers, &[], 0), 600 + 300 + 150);
    let foe = Power {
        attack: 3,
        ranged: 2,
        ..Power::default()
    };
    let reach = CREEP_RANGED_ACTION_RANGE;
    let foes = [
        (tile(21, 21), foe),
        (tile(20 + reach, 20), foe),
        (tile(20 + reach + 1, 20), foe),
    ];
    assert_eq!(
        exposure(at_tile, &[], &foes, 0),
        3 * ATTACK_POWER + 2 * 2 * RANGED_ATTACK_POWER,
        "melee next to it, ranged within 3, nothing beyond"
    );
    // A step later, a foe that can move reaches one tile farther: melee from 2, ranged from 4.
    let near = [(tile(22, 20), foe), (tile(20 + reach + 1, 20), foe)];
    assert_eq!(
        exposure(at_tile, &[], &near, 1),
        3 * ATTACK_POWER + 2 * 2 * RANGED_ATTACK_POWER
    );
    assert_eq!(exposure(at_tile, &[], &near, 0), 2 * RANGED_ATTACK_POWER);
}

/// Face and shield together, with the target diagonal to the block (one facing tile) and the
/// next tick's exposure from towers and a foe that can move: the hurt dismantler would die on the
/// tiles the foe reaches, so the whole one takes the facing tile.
#[test]
fn a_quad_faces_a_corner_target_and_shields_the_hurt() {
    let dismantler = body(&[(Part::Work, 10), (Part::Move, 10)]);
    let healer = body(&[(Part::Heal, 10), (Part::Move, 10)]);
    let block = block_of(tile(10, 10));
    let target = tile(12, 12);
    let mut front = [false; 4];
    facing(&block, target, &mut front);
    assert_eq!(
        front,
        [false, false, false, true],
        "only the bottom-right tile touches it"
    );
    let towers = [(tile(10, 10 - TOWER_OPTIMAL_RANGE), TOWER_POWER_ATTACK)];
    let brute = Power {
        attack: 20,
        ..Power::default()
    };
    // Two tiles from the right column: next tick it reaches the right column, not the left.
    let foes = [(tile(13, 11), brute)];
    let hit: Vec<u32> = block
        .iter()
        .map(|&t| exposure(t, &towers, &foes, 1))
        .collect();
    let melee = 20 * ATTACK_POWER;
    assert_eq!(hit[1] - hit[0], melee);
    assert_eq!(hit[3] - hit[2], melee);
    // The hurt dismantler lives on the left column and dies on the right.
    let hurt = hit[0].max(hit[2]) + 1;
    assert!(hurt <= hit[1].min(hit[3]));
    let members = [
        Member {
            hits: hurt,
            ..member(block[0], &dismantler)
        },
        member(block[1], &dismantler),
        member(block[2], &healer),
        member(block[3], &healer),
    ];
    let moves = rearrange(&members, &hit, &front, OFFENSE_MMO.rotate_margin).expect("rotates");
    let land = |i: usize| match moves[i] {
        Some(d) => block[i].step(d).expect("in room"),
        None => block[i],
    };
    assert_eq!(land(1), block[3], "the whole dismantler faces the target");
    assert!(
        matches!(land(0), t if t == block[0] || t == block[2]),
        "the hurt one stays left"
    );
}

#[test]
fn group_formations_ahead_wait_for_the_rear() {
    let spread = OFFENSE_MMO.group_spread;
    assert_eq!(spread, u32::from(CREEP_RANGED_ACTION_RANGE));
    let s = u8::try_from(spread).expect("small");
    let leads = [
        (at(ROOM, tile(10 + s + 1, 10)), Some(20)), // ahead and too far: holds
        (at(ROOM, tile(10, 10)), Some(30)),         // the rear
        (at(ROOM, tile(10 + s, 10)), Some(25)),     // ahead but within the spread
        (at(ROOM, tile(10, 10 + s + 1)), Some(30)), // as far back as the rear: never holds
        (at(ROOM, tile(40, 40)), None),             // no way: neither holds nor holds back
    ];
    let mut holds = [false; 5];
    group_holds(&leads, spread, &mut holds);
    assert_eq!(holds, [true, false, false, false, false]);
    // A formation with no way does not become the rear, so it holds nobody back.
    let stuck = [
        (at(ROOM, tile(10 + s + 1, 10)), Some(20)),
        (at(ROOM, tile(10, 10)), None),
    ];
    let mut holds = [true; 2];
    group_holds(&stuck, spread, &mut holds);
    assert_eq!(holds, [false, false]);
    // Across a room border by world coordinates: (49, 10) of E5N5 is next to (0, 10) of E6N5.
    let across = [
        (at(ROOM, tile(48, 10)), Some(10)),
        (at("E6N5", tile(1 + s, 10)), Some(5)),
    ];
    let mut holds = [false; 2];
    group_holds(&across, spread, &mut holds);
    assert_eq!(holds, [false, true], "{} tiles apart", s + 3);
    let mut none: [bool; 0] = [];
    group_holds(&[], spread, &mut none);
}

/// Uses: TOWER_POWER_ATTACK, TOWER_FALLOFF and TOWER_FALLOFF_RANGE (through `tower_amount`),
/// CREEP_RANGED_ACTION_RANGE.
#[test]
fn the_formation_defaults_derive_from_the_constants() {
    assert_eq!(
        OFFENSE_MMO.rotate_margin,
        tower_amount(TOWER_POWER_ATTACK, u32::from(TOWER_FALLOFF_RANGE)),
        "one tower's shot at its longest range"
    );
    assert_eq!(
        OFFENSE_MMO.group_spread,
        u32::from(CREEP_RANGED_ACTION_RANGE)
    );
}

// ---------------------------------------------------------------------------------------------
// Heal distribution.

fn heals_of(plan: &HealPlan) -> Vec<Option<(u8, bool, u32)>> {
    plan.orders
        .iter()
        .map(|o| o.map(|o| (o.target, o.ranged, o.amount)))
        .collect()
}

/// The P10 gate's heal-distribution test: one member would die to its incoming damage unless
/// healed; the plan puts enough heal on it to live, the rest where it helps most, and every heal
/// is the healer's `HEAL_POWER` per part (V288).
#[test]
fn heals_go_to_the_member_in_danger() {
    let healer = body(&[(Part::Heal, 10), (Part::Move, 10)]);
    let tank = body(&[(Part::Attack, 15), (Part::Move, 15)]);
    let tiles = block_of(tile(10, 10));
    let members = [
        member(tiles[0], &tank),
        member(tiles[1], &healer),
        member(tiles[2], &healer),
        member(tiles[3], &healer),
    ];
    let one = 10 * HEAL_POWER;
    // The tank takes its hits plus one healer's worth less one: one healer keeps it alive, and
    // the others' heals raise the weakest member's hits further.
    let incoming = [full(&tank) + one - 1, 0, 0, 0];
    let plan = plan_heals(&members, &[false, true, true, true], &incoming);
    assert_eq!(plan.alive, 4);
    let on_tank: u32 = plan
        .orders
        .iter()
        .flatten()
        .filter(|o| o.target == 0)
        .map(|o| o.amount)
        .sum();
    assert!(on_tank >= one, "at least one healer's heal");
    assert_eq!(on_tank, 3 * one, "every heal on the member nearest death");
    for o in plan.orders.iter().flatten() {
        assert!(!o.ranged);
        assert_eq!(o.amount, one);
    }
    assert_eq!(plan.orders[0], None, "the tank strikes and does not heal");
}

/// Pre-healing: every member at full hits, one under fire. The heals land on it in the same tick
/// as the damage (V287), so it keeps more hits than with no heal.
#[test]
fn a_full_member_under_fire_is_healed_in_advance() {
    let healer = body(&[(Part::Heal, 5), (Part::Move, 5)]);
    let members = [member(tile(10, 10), &healer), member(tile(11, 10), &healer)];
    let shot = TOWER_POWER_ATTACK;
    assert!(shot < full(&healer), "it lives through the shot");
    let plan = plan_heals(&members, &[true, true], &[0, shot]);
    assert_eq!(
        heals_of(&plan),
        vec![
            Some((1, false, 5 * HEAL_POWER)),
            Some((1, false, 5 * HEAL_POWER)),
            None,
            None
        ]
    );
    // Nothing incoming and nobody hurt: every plan ties, and each healer heals the first member
    // in its reach.
    let calm = plan_heals(&members, &[true, true], &[0, 0]);
    assert_eq!(calm.orders[0].map(|o| o.target), Some(0));
    assert_eq!(calm.orders[1].map(|o| o.target), Some(0));
}

/// Uses: HEAL_POWER, TOWER_POWER_ATTACK. ADR-055 amendment 1: an attacker that already lost hits
/// is healed before the smaller healer, the weakest by effective hits, is healed in advance. The
/// old order (the weakest first) would have kept the heal on the healer, as computed here.
#[test]
fn a_member_with_a_loss_is_healed_before_the_weakest_is_guarded() {
    let healer = body(&[(Part::Heal, 5), (Part::Move, 5)]);
    let tank = body(&[(Part::Attack, 15), (Part::Move, 15)]);
    let lost = 3 * BODYPART_HITS;
    let members = [
        Member {
            hits: full(&tank) - lost,
            ..member(tile(10, 10), &tank)
        },
        member(tile(11, 10), &healer),
    ];
    let shot = TOWER_POWER_ATTACK;
    let heal = 5 * HEAL_POWER;
    assert!(heal < lost && shot < full(&healer));
    let plan = plan_heals(&members, &[false, true], &[shot, shot]);
    assert_eq!(heals_of(&plan)[1], Some((0, false, heal)), "the loss first");
    // The old order's pick: the weakest member's effective hits are higher with the healer's heal
    // on itself (no TOUGH, so effective hits are hits).
    let weakest_if = |on_tank: u32, on_healer: u32| {
        (full(&tank) - lost - shot + on_tank).min(full(&healer) - shot + on_healer)
    };
    assert!(weakest_if(0, heal) > weakest_if(heal, 0));
    assert_eq!(plan.weakest, weakest_if(heal, 0));
}

/// Uses: HEAL_POWER. Two members carry a loss and two healers each heal less than the larger one:
/// the healers split, one heal each, since that leaves the least loss on either.
#[test]
fn heals_split_where_that_lowers_the_largest_loss() {
    let healer = body(&[(Part::Heal, 1), (Part::Move, 1)]);
    let tank = body(&[(Part::Attack, 5), (Part::Move, 5)]);
    let tiles = block_of(tile(10, 10));
    let members = [
        member(tiles[0], &healer),
        member(tiles[1], &healer),
        Member {
            hits: full(&tank) - (HEAL_POWER + 8),
            ..member(tiles[2], &tank)
        },
        Member {
            hits: full(&tank) - (HEAL_POWER + 3),
            ..member(tiles[3], &tank)
        },
    ];
    let plan = plan_heals(&members, &[true, true, false, false], &[0; 4]);
    let mut on = [0u32; 4];
    for o in plan.orders.iter().flatten() {
        on[usize::from(o.target)] += o.amount;
    }
    assert_eq!(on, [0, 0, HEAL_POWER, HEAL_POWER]);
}

/// Uses: HEAL_POWER, RANGED_HEAL_POWER, CREEP_RANGED_ACTION_RANGE. A healer two or three tiles
/// away heals at range, a healer farther away or in another room cannot, and a healer that strikes
/// does not heal.
#[test]
fn heals_reach_by_range() {
    let healer = body(&[(Part::Heal, 4), (Part::Move, 4)]);
    let hurt = body(&[(Part::Attack, 4), (Part::Move, 4)]);
    let reach = CREEP_RANGED_ACTION_RANGE;
    let wounded = Member {
        hits: BODYPART_HITS,
        ..member(tile(10, 10), &hurt)
    };
    for (gap, want) in [
        (1, Some((0, false, 4 * HEAL_POWER))),
        (2, Some((0, true, 4 * RANGED_HEAL_POWER))),
        (reach, Some((0, true, 4 * RANGED_HEAL_POWER))),
        (reach + 1, Some((1, false, 4 * HEAL_POWER))), // out of reach: it heals itself
    ] {
        let members = [wounded, member(tile(10 + gap, 10), &healer)];
        let plan = plan_heals(&members, &[false, true], &[0, 0]);
        assert_eq!(
            plan.orders[1].map(|o| (o.target, o.ranged, o.amount)),
            want,
            "gap {gap}"
        );
    }
    let other_room = [
        wounded,
        Member {
            pos: at("E6N5", tile(11, 10)),
            ..member(tile(11, 10), &healer)
        },
    ];
    let plan = plan_heals(&other_room, &[false, true], &[0, 0]);
    assert_eq!(plan.orders[1].map(|o| o.target), Some(1));
    let striking = plan_heals(
        &[wounded, member(tile(11, 10), &healer)],
        &[false, false],
        &[0, 0],
    );
    assert_eq!(striking.orders, [None; MAX_MEMBERS]);
}

/// Uses: the `BOOSTS` table's TOUGH `damage` ratio (through `effective_hits`). Two members with
/// equal hits, one with boosted TOUGH parts in front: the unboosted one is nearer death by
/// effective hits, so the single heal goes to it.
#[test]
fn boosted_tough_counts_in_who_is_weakest() {
    let mut armored = vec![boosted(Part::Tough, ResourceType::CatalyzedGhodiumAlkalide); 5];
    armored.extend(body(&[(Part::Attack, 5), (Part::Move, 10)]));
    let bare = body(&[(Part::Tough, 5), (Part::Attack, 5), (Part::Move, 10)]);
    // The healer's own hits stay above both, so it is never the weakest.
    let healer = body(&[(Part::Heal, 2), (Part::Move, 20)]);
    let hits = full(&bare) - 3 * BODYPART_HITS;
    let members = [
        Member {
            hits,
            ..member(tile(10, 10), &armored)
        },
        Member {
            hits,
            ..member(tile(11, 10), &bare)
        },
        member(tile(10, 11), &healer),
    ];
    assert!(members[0].effective_hits() > members[1].effective_hits());
    let plan = plan_heals(&members, &[false, false, true], &[0, 0, 0]);
    assert_eq!(plan.orders[2].map(|o| o.target), Some(1));
}

/// The audit's M4: two healers two tiles apart, nobody hurt, nothing incoming. Every plan ties on
/// what it keeps alive, so the fewest `rangedHeal` orders win: each heals itself, keeping its
/// `rangedAttack` (V44, V356).
#[test]
fn ties_prefer_heal_to_ranged_heal() {
    let healer = body(&[(Part::Heal, 3), (Part::RangedAttack, 3), (Part::Move, 6)]);
    let members = [member(tile(10, 10), &healer), member(tile(12, 10), &healer)];
    let plan = plan_heals(&members, &[true, true], &[0, 0]);
    assert_eq!(
        heals_of(&plan),
        vec![
            Some((0, false, 3 * HEAL_POWER)),
            Some((1, false, 3 * HEAL_POWER)),
            None,
            None
        ]
    );
}

/// When the weakest member is out of reach, the heal goes where it restores the most lost hits
/// instead of spilling over a maximum: the member missing more than a heal's worth, not the one
/// missing less.
#[test]
fn heals_restore_lost_hits_before_spilling() {
    let healer = body(&[(Part::Heal, 1), (Part::Move, 1)]);
    let tank = body(&[(Part::Attack, 10), (Part::Move, 10)]);
    let one = HEAL_POWER;
    let members = [
        member(tile(10, 10), &healer),
        Member {
            hits: full(&tank) - (one - 2),
            ..member(tile(11, 10), &tank)
        },
        Member {
            hits: full(&tank) - (one + 5),
            ..member(tile(10, 11), &tank)
        },
        Member {
            hits: BODYPART_HITS,
            ..member(tile(30, 30), &tank)
        },
    ];
    let plan = plan_heals(&members, &[true, false, false, false], &[0; 4]);
    assert_eq!(
        plan.weakest, BODYPART_HITS,
        "the far member stays the weakest"
    );
    assert_eq!(heals_of(&plan)[0], Some((2, false, one)));
}

/// Seeded random formations: every order is legal (an allowed healer with live HEAL parts, a
/// target in its room within reach, `rangedHeal` exactly beyond range 1, the power of its parts),
/// every allowed healer heals, and no other way to assign the heals keeps more members alive,
/// leaves less loss on the member that carries the most (ADR-055 amendment 1), or leaves the
/// weakest more effective hits (an independent search over every assignment).
#[test]
fn heal_plans_are_legal_and_best() {
    let mut rng = Rng(0x0dd_ba11_5eed_0002);
    // Cases where the least loss left (criterion 2) picks another weakest than the old order.
    let mut decided_by_loss = 0;
    for case in 0..300 {
        let n = 1 + usize::try_from(rng.below(4)).expect("small");
        let bodies: Vec<Vec<BodyPartRead>> = (0..n)
            .map(|_| {
                let mut parts = Vec::new();
                for _ in 0..rng.below(3) {
                    parts.push(boosted(Part::Tough, ResourceType::CatalyzedGhodiumAlkalide));
                }
                for _ in 0..1 + rng.below(4) {
                    parts.push(plain(Part::Attack));
                }
                for _ in 0..rng.below(4) {
                    if rng.chance(30) {
                        parts.push(boosted(
                            Part::Heal,
                            ResourceType::CatalyzedLemergiumAlkalide,
                        ));
                    } else {
                        parts.push(plain(Part::Heal));
                    }
                }
                parts.push(plain(Part::Move));
                parts
            })
            .collect();
        let members: Vec<Member<'_>> = bodies
            .iter()
            .map(|p| {
                let t = tile(
                    20 + u8::try_from(rng.below(6)).expect("small"),
                    20 + u8::try_from(rng.below(6)).expect("small"),
                );
                Member {
                    hits: 1 + u32::try_from(rng.below(u64::from(full(p)))).expect("small"),
                    ..member(t, p)
                }
            })
            .collect();
        let healers: Vec<bool> = (0..n).map(|_| rng.chance(70)).collect();
        let incoming: Vec<u32> = (0..n)
            .map(|_| u32::try_from(rng.below(1_500)).expect("small"))
            .collect();
        let plan = plan_heals(&members, &healers, &incoming);
        // Each healer's options, as the rules give them.
        let options: Vec<Vec<(usize, bool, u32)>> = (0..n)
            .map(|h| {
                let power = members[h].power();
                if !healers[h] || power.heal == 0 {
                    return Vec::new();
                }
                (0..n)
                    .filter_map(|t| {
                        let r = members[h].pos.get_range_to(members[t].pos);
                        if r <= 1 {
                            Some((t, false, power.heal * HEAL_POWER))
                        } else if r <= u32::from(CREEP_RANGED_ACTION_RANGE) {
                            Some((t, true, power.heal * RANGED_HEAL_POWER))
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .collect();
        for h in 0..n {
            match plan.orders[h] {
                Some(o) => {
                    let o = (usize::from(o.target), o.ranged, o.amount);
                    assert!(options[h].contains(&o), "case {case}: healer {h} {o:?}");
                }
                None => assert!(options[h].is_empty(), "case {case}: healer {h} idle"),
            }
        }
        // The best over every assignment by every criterion (alive, least largest loss left,
        // weakest, useful heal, fewest ranged heals), searched independently with no pruning
        // (ADR-055 amendment 1: a member's loss is its maximum less its hits at the tick's start
        // plus its heals, capped).
        let outcome = |gains: &[u32], ranged: i64| -> (u32, i64, u32, i64, i64) {
            let mut alive = 0;
            let mut largest_loss = 0i64;
            let mut weakest = u32::MAX;
            let mut useful = 0i64;
            for (t, m) in members.iter().enumerate() {
                let max = i64::from(m.hits_max());
                largest_loss =
                    largest_loss.max(max - (i64::from(m.hits) + i64::from(gains[t])).min(max));
                let left =
                    i64::from(m.hits) - i64::from(damage_taken(m.parts, m.hits, incoming[t]));
                useful += i64::from(gains[t]).min(max - left).max(0);
                let end = (left + i64::from(gains[t])).min(max);
                if end > 0 {
                    alive += 1;
                    weakest =
                        weakest.min(effective_hits(m.parts, u32::try_from(end).expect("small")));
                }
            }
            let weakest = if alive == 0 { 0 } else { weakest };
            (alive, -largest_loss, weakest, useful, -ranged)
        };
        let mut best = (0, i64::MIN, 0, i64::MIN, i64::MIN);
        // The old order's best (alive, weakest), for the coverage count.
        let mut old_best = (0, 0);
        let mut pick = vec![0usize; n];
        'plans: loop {
            let mut gains = vec![0u32; n];
            let mut ranged = 0i64;
            for h in 0..n {
                if let Some(&(t, r, amount)) = options[h].get(pick[h]) {
                    gains[t] += amount;
                    ranged += i64::from(r);
                }
            }
            let o = outcome(&gains, ranged);
            best = best.max(o);
            old_best = old_best.max((o.0, o.2));
            // The next assignment: count up, the last healer fastest.
            let mut h = n;
            loop {
                if h == 0 {
                    break 'plans;
                }
                h -= 1;
                if pick[h] + 1 < options[h].len() {
                    pick[h] += 1;
                    break;
                }
                pick[h] = 0;
            }
        }
        assert_eq!((plan.alive, plan.weakest), (best.0, best.2), "case {case}");
        let mut gains = vec![0u32; n];
        let mut ranged = 0i64;
        for o in plan.orders.iter().flatten() {
            gains[usize::from(o.target)] += o.amount;
            ranged += i64::from(o.ranged);
        }
        // Every criterion, so the pruning of plans worse on the first two changes nothing.
        assert_eq!(
            outcome(&gains, ranged),
            best,
            "case {case}: the plan's own outcome"
        );
        decided_by_loss += usize::from(old_best != (best.0, best.2));
    }
    assert!(decided_by_loss > 0, "criterion 2 never decided a case");
}
