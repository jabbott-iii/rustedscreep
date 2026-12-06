//! Tests of the nuker (P10.7, ADR-059, `offense::nukes`). Expected values derive from the
//! constants (`NUKE_RANGE`, `NUKE_LAND_TIME`, `NUKER_COOLDOWN`, `NUKE_DAMAGE`,
//! `CONTROLLER_NUKE_BLOCKED_UPGRADE`, `NUKER_ENERGY_CAPACITY`, `NUKER_GHODIUM_CAPACITY`,
//! `CARRY_CAPACITY`, `CREEP_SPAWN_TIME`, `CREEP_LIFE_TIME`) and the config. The engine model
//! below plays nukes/tick.js at a90d26f (V566): its loop over the 5×5 square, a rampart first.

use rustedscreep_consts::{
    CARRY_CAPACITY, CONTROLLER_NUKE_BLOCKED_UPGRADE, CREEP_LIFE_TIME, CREEP_SPAWN_TIME,
    MAX_CREEP_SIZE, NUKE_DAMAGE_RANGE_0, NUKE_DAMAGE_RANGE_2, NUKE_LAND_TIME, NUKE_RANGE,
    NUKER_COOLDOWN, NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY, Part, Position, ROOM_AREA,
    ROOM_SIZE, ResourceType as R, RoomCoordinate, RoomName, SPAWN_ENERGY_CAPACITY, SPAWN_HITS,
    StructureType, TERMINAL_CAPACITY, TOWER_ENERGY_COST, TOWER_HITS, extension_energy_capacity,
};

use super::budget::OffenseBudget;
use super::formation::MAX_MEMBERS;
use super::nukes::*;
use super::sortie::Building;
use super::sorties::Sorties;
use super::targets::{TargetHome, Targets};
use crate::config::{
    LABS_MMO, MOVEMENT_MMO, NUKES_MMO, NukesConfig, OFFENSE_MMO, OffenseConfig, SPAWN_MMO,
};
use crate::economy::{Labs, lab_pick, lab_pick_with};
use crate::expansion::{Atlas, RoomIntel};
use crate::intents::{CreepIntent, IntentBuffer, Outcome, Target};
use crate::movement::{Footprint, Movement, ShoveCaps, Tile};
use crate::offense::allies::Allies;
use crate::planner::build::Gates;
use crate::planner::layout::Gate;
use crate::planner::rules::allowed;
use crate::scheduler::Commit;
use crate::signing::RecordLoad;
use crate::snapshot::{
    Controller, CreepRow, CreepStore, LAB_RESOURCES, NukerState, NukerTerminal, ObjectHandle,
    ObjectKey, ObjectKind, ObjectRow, ObjectStatic, RoomEnergy, RoomStatus, Snapshot, SortieRead,
    StructureHandle, StructureStatic, TickContext, lab_resource,
};
use crate::spawning::{Body, BodySpec, Identity, Role, Spawner};

fn room(name: &str) -> RoomName {
    name.parse().expect("room")
}

fn pos(r: RoomName, x: u8, y: u8) -> Position {
    Position::new(
        RoomCoordinate::new(x).expect("x"),
        RoomCoordinate::new(y).expect("y"),
        r,
    )
}

fn tile(x: u8, y: u8) -> Tile {
    Tile::new(x, y).expect("tile")
}

fn ncfg() -> NukesConfig {
    NUKES_MMO
}

// ----- The rules ------------------------------------------------------------------------------

/// V557: a square of `NUKE_RANGE` rooms on the world axes, its edge included, across the W/E and
/// N/S lines as the room names count them (W0 is next to E0).
#[test]
fn the_range_is_a_square_of_nuke_range() {
    let from = room("E0N0");
    let r = NUKE_RANGE;
    for (to, inside) in [
        (format!("E{r}N0"), true),
        (format!("E{}N0", r + 1), false),
        (format!("E{r}S{}", r - 1), true),
        (format!("W{}N{}", r - 1, r), true),
        (format!("W{r}N0"), false),
        (format!("E0S{}", r), false),
        (format!("E0S{}", r - 1), true),
    ] {
        assert_eq!(in_nuke_range(from, room(&to)), inside, "{to}");
        assert_eq!(in_nuke_range(room(&to), from), inside, "symmetric: {to}");
    }
}

/// V564, V568: a nuke launched on T is seen landed on T + `NUKE_LAND_TIME`; the landing sets
/// `upgradeBlocked` to its processing tick plus `CONTROLLER_NUKE_BLOCKED_UPGRADE`, and a safe mode
/// call is refused while the getter (`upgradeBlocked - Game.time`) is above 0.
#[test]
fn the_landing_and_the_blocked_safe_mode() {
    let launch = 7_000_000;
    let lands = lands_at(launch);
    assert_eq!(lands, launch + NUKE_LAND_TIME);
    let processed = lands - 1;
    let upgrade_blocked = processed + CONTROLLER_NUKE_BLOCKED_UPGRADE;
    let refused = |t: u32| upgrade_blocked > t;
    let last = blocked_until(lands);
    assert!(refused(last) && !refused(last + 1));
    assert!(refused(lands));
    // A squad whole in the room `entry_ticks` after the landing (or after a late arrival)
    // fights to the last refused tick.
    for steps in [1, OFFENSE_MMO.rally_steps, 40] {
        let o = OffenseConfig {
            rally_steps: steps,
            ..OFFENSE_MMO
        };
        let entry = steps + o.rally_range + 2 * MAX_MEMBERS as u32;
        assert_eq!(entry_ticks(&o), entry);
        assert_eq!(
            covered_ticks(&o),
            last + 1 - (lands + entry),
            "{steps} steps"
        );
        assert_eq!(
            window_left(lands, lands - 50, &o),
            covered_ticks(&o),
            "early"
        );
        let late = 20;
        assert_eq!(
            window_left(lands, lands + late, &o),
            covered_ticks(&o).saturating_sub(late),
            "late"
        );
        assert_eq!(window_left(lands, last, &o), 0, "too late");
    }
}

/// V558, V559: a launch sets the cooldown to `NUKER_COOLDOWN` and the landing `NUKE_LAND_TIME`
/// after it; from a cooldown read on any tick of the flight, the landing comes back exactly, and
/// none once the nuke has landed.
#[test]
fn a_flight_comes_back_from_the_cooldown() {
    let launch = 5_000_000;
    let cooldown_at = |now: u32| launch + NUKER_COOLDOWN - now;
    for k in [1, 2, NUKE_LAND_TIME / 2, NUKE_LAND_TIME - 1] {
        let now = launch + k;
        assert_eq!(
            in_flight(now, cooldown_at(now)),
            Some(lands_at(launch)),
            "{k}"
        );
    }
    for k in [NUKE_LAND_TIME, NUKE_LAND_TIME + 1, NUKER_COOLDOWN - 1] {
        let now = launch + k;
        assert_eq!(in_flight(now, cooldown_at(now)), None, "{k}");
    }
    assert_eq!(in_flight(launch, 0), None);
}

/// V566: `NUKE_DAMAGE[0]` on the landing, `NUKE_DAMAGE[2]` at ranges 1 and 2, nothing beyond.
#[test]
fn the_damage_by_range() {
    assert_eq!(damage_at(0), NUKE_DAMAGE_RANGE_0);
    assert_eq!(damage_at(1), NUKE_DAMAGE_RANGE_2);
    assert_eq!(damage_at(2), NUKE_DAMAGE_RANGE_2);
    assert_eq!(damage_at(3), 0);
    assert_eq!(damage_at(u8::MAX), 0);
}

// ----- The aim --------------------------------------------------------------------------------

/// Object handles for buildings: pushed into a snapshot's objects.
struct Handles {
    snap: Snapshot,
    next: u128,
}

impl Handles {
    fn new() -> Self {
        let mut snap = Snapshot::default();
        snap.begin(TickContext::default());
        Self { snap, next: 1 }
    }

    fn building(&mut self, kind: StructureType, t: Tile, hits: u32) -> Building {
        self.next += 1;
        let handle: ObjectHandle = self
            .snap
            .objects
            .push(
                ObjectKey(self.next),
                || {
                    Ok(ObjectStatic {
                        kind: ObjectKind::Hostile(kind),
                        pos: pos(room("E5N5"), t.x(), t.y()),
                    })
                },
                ObjectRow::default(),
            )
            .expect("pushed");
        Building {
            handle,
            kind,
            tile: t,
            hits,
            hits_max: hits,
            energy: if kind == StructureType::Tower {
                TOWER_ENERGY_COST
            } else {
                0
            },
        }
    }
}

/// The engine's landing (nukes/tick.js L39-60, V566), on a copy: per tile of the 5×5 square, a
/// rampart takes the damage first and every other structure the damage less the rampart's hits
/// before the hit, while that is above 0. What fell, in [`Hit`]'s terms.
fn engine_land(buildings: &[Building], at: Tile) -> (Hit, Vec<Building>) {
    let mut left = buildings.to_vec();
    let mut hit = Hit::default();
    for dx in -2i32..=2 {
        for dy in -2i32..=2 {
            let (x, y) = (i32::from(at.x()) + dx, i32::from(at.y()) + dy);
            let Some(t) = u8::try_from(x)
                .ok()
                .zip(u8::try_from(y).ok())
                .and_then(|(x, y)| Tile::new(x, y))
            else {
                continue;
            };
            let range = dx.unsigned_abs().max(dy.unsigned_abs());
            let mut damage = if range == 0 {
                NUKE_DAMAGE_RANGE_0
            } else {
                NUKE_DAMAGE_RANGE_2
            } as i64;
            if let Some(r) = left
                .iter_mut()
                .find(|b| b.tile == t && b.kind == StructureType::Rampart)
            {
                let rampart_hits = r.hits as i64;
                r.hits = (rampart_hits - damage).max(0) as u32;
                damage -= rampart_hits;
            }
            if damage > 0 {
                for b in left
                    .iter_mut()
                    .filter(|b| b.tile == t && b.kind != StructureType::Rampart)
                {
                    b.hits = (b.hits as i64 - damage).max(0) as u32;
                }
            }
        }
    }
    left.retain(|b| {
        if b.hits > 0 {
            return true;
        }
        match b.kind {
            StructureType::Tower => hit.towers += 1,
            StructureType::Spawn => hit.spawns += 1,
            StructureType::Rampart => hit.ramparts += 1,
            _ => {}
        }
        // Judged as it stood: `objective` asks for hits above 0.
        let stood = Building { hits: 1, ..*b };
        if stood.objective() {
            hit.value += b.value();
        }
        false
    });
    (hit, left)
}

/// A lone tower falls to any landing within 2 tiles: the best is the lowest tile of them
/// (column-major, `Tile::index`), and the landing removes it.
#[test]
fn a_lone_tower_is_hit_from_the_lowest_tile_in_reach() {
    let mut h = Handles::new();
    let t = tile(20, 30);
    let mut b = vec![h.building(StructureType::Tower, t, TOWER_HITS)];
    let a = aim(&b, &mut AimScratch::default()).expect("an aim");
    assert_eq!(a.tile, tile(20 - REACH, 30 - REACH));
    assert_eq!(a.hit.towers, 1);
    assert_eq!(land(&mut b, a.tile), a.hit);
    assert!(b.is_empty());
}

/// V566's rampart: one of `NUKE_DAMAGE[2]` hits shields its tower from the ring but not from the
/// center, where the rest (`NUKE_DAMAGE[0]` less its hits) destroys both. One hit point more on
/// the rampart than the center's damage, and nothing falls anywhere.
#[test]
fn a_rampart_shields_its_tile_by_its_hits() {
    let mut h = Handles::new();
    let t = tile(25, 25);
    let tower = h.building(StructureType::Tower, t, TOWER_HITS);
    let rampart = h.building(StructureType::Rampart, t, NUKE_DAMAGE_RANGE_2);
    let b = vec![tower, rampart];
    let a = aim(&b, &mut AimScratch::default()).expect("an aim");
    assert_eq!(a.tile, t, "only the center reaches the tower");
    assert_eq!(a.hit.towers, 1);
    assert_eq!(a.hit.ramparts, 1);
    let ring = engine_land(&b, tile(26, 25)).0;
    assert_eq!(ring.towers, 0);
    assert_eq!(ring.ramparts, 1, "the rampart of exactly the damage falls");
    let mut strong = b.clone();
    strong[1].hits = NUKE_DAMAGE_RANGE_0 + 1;
    assert_eq!(aim(&strong, &mut AimScratch::default()), None);
}

/// The user's order: the most towers first, then spawns, then build cost.
#[test]
fn towers_then_spawns_then_value() {
    let mut h = Handles::new();
    let mut b = vec![
        h.building(StructureType::Tower, tile(10, 10), TOWER_HITS),
        h.building(StructureType::Tower, tile(13, 10), TOWER_HITS),
    ];
    for x in 39..=41 {
        b.push(h.building(StructureType::Spawn, tile(x, 40), SPAWN_HITS));
    }
    b.push(h.building(StructureType::Tower, tile(40, 41), TOWER_HITS));
    let a = aim(&b, &mut AimScratch::default()).expect("an aim");
    assert_eq!(
        a.hit.towers, 2,
        "two towers beat one tower and three spawns"
    );
    // With no tower, a spawn beats more value in extensions.
    let mut b = vec![h.building(StructureType::Spawn, tile(5, 5), SPAWN_HITS)];
    let ext_cost = StructureType::Extension.construction_cost().expect("cost");
    let spawn_cost = StructureType::Spawn.construction_cost().expect("cost");
    let n = spawn_cost / ext_cost + 2;
    for i in 0..n {
        b.push(h.building(
            StructureType::Extension,
            tile(30 + (i % 5) as u8, 30 + (i / 5) as u8),
            1_000,
        ));
    }
    assert!(u64::from(n * ext_cost) > u64::from(spawn_cost));
    let a = aim(&b, &mut AimScratch::default()).expect("an aim");
    assert_eq!((a.hit.spawns, a.hit.towers), (1, 0));
    // A wall falls but is worth nothing: alone it is no aim.
    let w = vec![h.building(StructureType::Wall, tile(1, 1), 1)];
    assert_eq!(aim(&w, &mut AimScratch::default()), None);
}

/// A tiny seeded generator (no ambient randomness in tests either).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u32) -> u32 {
        (self.next() % u64::from(n.max(1))) as u32
    }
}

/// Over seeded rooms: `land` agrees with the engine's loop on every tile tried (what falls and
/// what is left, hit point for hit point), the aim's hit is what landing there destroys, and no
/// tile of the room destroys more in the user's order.
#[test]
fn the_aim_is_the_best_landing_by_the_engines_loop() {
    let kinds = [
        StructureType::Tower,
        StructureType::Spawn,
        StructureType::Extension,
        StructureType::Storage,
        StructureType::Lab,
        StructureType::Wall,
    ];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for seed in 0..40 {
        let mut h = Handles::new();
        let mut b = Vec::new();
        let n = 3 + rng.below(25);
        for _ in 0..n {
            // Every tile, the edges and corners included (V558: a landing may be on 0 to 49).
            let t = tile(rng.below(50) as u8, rng.below(50) as u8);
            if b.iter().any(|x: &Building| x.tile == t) {
                continue;
            }
            let kind = kinds[rng.below(kinds.len() as u32) as usize];
            let hits = match kind {
                StructureType::Wall => 1 + rng.below(3 * NUKE_DAMAGE_RANGE_0),
                _ => 1_000 + rng.below(10_000),
            };
            b.push(h.building(kind, t, hits));
            if rng.below(3) == 0 {
                let r = rng.below(2 * NUKE_DAMAGE_RANGE_0);
                b.push(h.building(StructureType::Rampart, t, r.max(1)));
            }
        }
        let a = aim(&b, &mut AimScratch::default());
        let mut best = Hit::default();
        for index in 0..ROOM_AREA {
            let t = Tile::from_index(index).expect("tile");
            let (engine, left) = engine_land(&b, t);
            if index % 97 == 0 || a.is_some_and(|a| a.tile == t) {
                let mut mine = b.clone();
                let near: Vec<_> = b
                    .iter()
                    .filter(|x| x.tile.range(t) <= 2)
                    .map(|x| (x.kind, x.tile, x.hits))
                    .collect();
                assert_eq!(land(&mut mine, t), engine, "seed {seed}, {t:?}: {near:?}");
                let hits = |v: &[Building]| {
                    let mut v: Vec<(usize, u32)> =
                        v.iter().map(|b| (b.tile.index(), b.hits)).collect();
                    v.sort_unstable();
                    v
                };
                assert_eq!(hits(&mine), hits(&left), "seed {seed}, {t:?}");
            }
            best = best.max(engine);
        }
        match a {
            Some(a) => {
                assert_eq!(a.hit, engine_land(&b, a.tile).0, "seed {seed}");
                assert_eq!(a.hit, best, "seed {seed}");
            }
            None => assert!(!best.any(), "seed {seed}"),
        }
    }
}

// ----- The covers -----------------------------------------------------------------------------

/// A cover's target after the landing, its last booking tick, and the hold it puts on squads.
#[test]
fn a_cover_holds_squads_until_the_landing() {
    let lands = 3_000_000;
    let target = room("E6N5");
    let other = room("E7N5");
    let c = Cover {
        home: room("E5N5"),
        target: Some(target),
        lands,
        towers_left: 1,
        ramparts_left: 2,
        capped: true,
        searching: false,
        destroyed: Destroyed::default(),
    };
    assert_eq!(c.last_entry(), blocked_until(lands));
    let open = Cover { capped: false, ..c };
    assert_eq!(open.last_entry(), lands + CREEP_LIFE_TIME);
    let covers = [c];
    assert!(held_by(&covers, &[], target, lands - 1));
    assert!(
        !held_by(&covers, &[], target, lands),
        "the code of tick L sees it landed"
    );
    assert!(!held_by(&covers, &[], other, lands - 1));
    let lost = [Cover {
        target: None,
        searching: true,
        ..c
    }];
    assert!(
        held_by(&lost, &[], other, lands - 1),
        "a lost nuke holds every squad bound in its range"
    );
    assert!(
        !held_by(&lost, &[other], other, lands - 1),
        "but not one bound for a cleared room"
    );
    assert!(!held_by(&lost, &[], other, lands));
    let far = room(&format!("E{}N5", 5 + NUKE_RANGE + 1));
    assert!(
        !held_by(&lost, &[], far, lands - 1),
        "nor one bound out of its range"
    );
}

/// The booking's reservation: the longest lead any squad could need, and the longest a sortie
/// lives (its stage, its boost and a creep life), before the landing.
#[test]
fn the_slot_is_held_from_the_longest_lead_and_a_life() {
    let lands = 9_000_000;
    let o = OFFENSE_MMO;
    let n = ncfg();
    let lead = MAX_MEMBERS as u32 * MAX_CREEP_SIZE * CREEP_SPAWN_TIME
        + o.max_distance * u32::from(ROOM_SIZE)
        + n.lead_ticks;
    assert_eq!(max_lead(&o, &n), lead);
    let life = o.stage_ticks + o.boost_ticks + CREEP_LIFE_TIME;
    assert_eq!(reserve_from(lands, &o, &n), lands - lead - life);
    assert_eq!(reserve_from(0, &o, &n), 0);
}

/// The power spawn keeps the overflow in its room; the nuker takes it only where the power spawn
/// takes nothing.
#[test]
fn the_power_spawn_comes_first_in_the_overflow() {
    let (a, b) = (room("E1N1"), room("E2N2"));
    let p = pos(a, 1, 1);
    let mut snap = Snapshot::default();
    snap.begin(TickContext::default());
    let handles: Vec<StructureHandle> = (1..=4u128)
        .map(|k| {
            snap.structures
                .push(ObjectKey(k), || {
                    Ok(StructureStatic {
                        kind: StructureType::Nuker,
                        pos: pos(a, k as u8, 1),
                    })
                })
                .expect("pushed")
        })
        .collect();
    let h = |n: usize| handles[n - 1];
    let power = [(a, h(1), p, 100), (b, h(2), p, 0)];
    let nukers = [(a, h(3), p, 500), (b, h(4), p, 700)];
    let mut out = Vec::new();
    merge_overflows(&power, &nukers, &mut out);
    assert_eq!(out, vec![(a, h(1), p, 100), (b, h(4), p, 700)]);
}

/// The planner places the nuker where a room wants one even with `planner.late` off, and
/// everywhere with it on.
#[test]
fn the_nukers_gate() {
    let off = Gates::from_config(&crate::config::PLANNER_MMO);
    assert!(
        !off.on(Gate::Late),
        "the MMO profile keeps planner.late off"
    );
    assert!(off.with_nuker(true).on(Gate::Late));
    assert!(!off.with_nuker(false).on(Gate::Late));
    let on = Gates { late: true, ..off };
    assert!(on.with_nuker(false).on(Gate::Late));
}

/// The labs make the ghodium a nuker lacks only after every boost compound, from its chain (ZK
/// from Z and K, UL from U and L, then G, V563).
#[test]
fn ghodium_comes_after_the_boosts() {
    let mut stock = [0u32; LAB_RESOURCES.len()];
    for kind in [R::Zynthium, R::Keanium, R::Utrium, R::Lemergium] {
        stock[lab_resource(kind).expect("a lab resource")] = 3_000;
    }
    let none = crate::config::LabsConfig {
        goal_xgho2: 0,
        goal_xzh2o: 0,
        goal_xzho2: 0,
        goal_xlho2: 0,
        goal_xkho2: 0,
        goal_xuh2o: 0,
        goal_xgh2o: 0,
        ..LABS_MMO
    };
    assert_eq!(lab_pick(&stock, &none), None);
    assert_eq!(
        lab_pick_with(&stock, &none, 0),
        None,
        "a goal of 0 is no target"
    );
    let step = lab_pick_with(&stock, &none, NUKER_GHODIUM_CAPACITY).expect("a step");
    assert!(
        matches!(step.product, R::ZynthiumKeanite | R::UtriumLemergite),
        "{step:?}"
    );
    // ZK and UL on hand: G itself.
    stock[lab_resource(R::ZynthiumKeanite).expect("lab")] = 1_000;
    stock[lab_resource(R::UtriumLemergite).expect("lab")] = 1_000;
    let step = lab_pick_with(&stock, &none, NUKER_GHODIUM_CAPACITY).expect("a step");
    assert_eq!(step.product, R::Ghodium);
    // With a boost short, the boost's chain comes first whatever the nuker lacks.
    let mut boosts = stock;
    for kind in [R::Hydrogen, R::Oxygen, R::Catalyst] {
        boosts[lab_resource(kind).expect("lab")] = 3_000;
    }
    assert_eq!(
        lab_pick_with(&boosts, &LABS_MMO, NUKER_GHODIUM_CAPACITY),
        lab_pick(&boosts, &LABS_MMO)
    );
}

// ----- The fill -------------------------------------------------------------------------------

const HOME: &str = "E2N2";
const SPAWN: (u8, u8) = (30, 30);
const TERMINAL: (u8, u8) = (26, 24);
const NUKER: (u8, u8) = (28, 24);

#[derive(Clone, Copy, Debug)]
struct Creep {
    key: u128,
    at: Position,
    carry: u32,
    energy: u32,
    /// Its ghodium.
    other: u32,
}

/// One room at RCL8 with a terminal and a nuker, played as the engine would (V559, V560): the
/// overflow's energy lands within the nuker's want, a hauler's ghodium comes from the terminal
/// and goes in with an amount within the nuker's free room.
struct World {
    time: u32,
    level: u8,
    t_ghodium: u32,
    n_energy: u32,
    n_ghodium: u32,
    cooldown_until: u32,
    /// Whether the nuker stands.
    has_nuker: bool,
    feed: u32,
    creeps: Vec<Creep>,
    reads: Vec<RoomName>,
    snap: Snapshot,
    movement: Movement,
    spawner: Spawner,
    buffer: IntentBuffer,
    module: Nukes,
    ocfg: OffenseConfig,
    nuker_handle: Option<StructureHandle>,
    terminal_handle: Option<StructureHandle>,
    goals: Vec<(RoomName, u32)>,
}

fn capacity_at(level: u8) -> u32 {
    allowed(StructureType::Spawn, level) * SPAWN_ENERGY_CAPACITY
        + allowed(StructureType::Extension, level) * extension_energy_capacity(u32::from(level))
}

impl World {
    fn new(t_ghodium: u32, n_energy: u32, n_ghodium: u32) -> Self {
        let mut w = Self {
            time: 600_000,
            level: 8,
            t_ghodium,
            n_energy,
            n_ghodium,
            cooldown_until: 0,
            has_nuker: true,
            feed: 0,
            creeps: Vec::new(),
            reads: Vec::new(),
            snap: Snapshot::default(),
            movement: Movement::default(),
            spawner: Spawner::default(),
            buffer: IntentBuffer::default(),
            module: Nukes::default(),
            ocfg: OffenseConfig {
                enabled: true,
                ..OFFENSE_MMO
            },
            nuker_handle: None,
            terminal_handle: None,
            goals: Vec::new(),
        };
        w.tick();
        w
    }

    fn home(&self) -> RoomName {
        room(HOME)
    }

    fn take_snapshot(&mut self) {
        let home = self.home();
        self.snap
            .begin(TickContext::from_raw(self.time, 20, 500.0, 10_000));
        for c in &self.creeps {
            let r = CreepRow {
                pos: c.at,
                my: true,
                spawning: false,
                fatigue: 0,
            };
            let id = Identity {
                role: Role::NukeHauler,
                home,
                remote: None,
                serial: c.key as u64,
            };
            let row = self.snap.creeps.len();
            self.snap
                .creeps
                .push_named(ObjectKey(c.key), r, || Some(id))
                .expect("creep");
            self.snap.creeps.set_store(
                row,
                CreepStore {
                    energy: c.energy,
                    capacity: c.carry * CARRY_CAPACITY,
                    other: c.other,
                    other_kind: None,
                },
            );
        }
        let row = self
            .snap
            .rooms
            .push(home, Controller::Mine { level: self.level });
        let capacity = capacity_at(self.level);
        self.snap.rooms.set_energy(
            row,
            RoomEnergy {
                available: capacity,
                capacity,
            },
        );
        let read = self.reads.contains(&home);
        if read {
            self.snap.nukers.push(home);
        }
        let spawn = self
            .snap
            .structures
            .push(ObjectKey(10), || {
                Ok(StructureStatic {
                    kind: StructureType::Spawn,
                    pos: pos(home, SPAWN.0, SPAWN.1),
                })
            })
            .expect("spawn");
        self.snap.spawns.push(spawn, 0, false);
        let at = pos(home, TERMINAL.0, TERMINAL.1);
        let t = self
            .snap
            .structures
            .push(ObjectKey(12), || {
                Ok(StructureStatic {
                    kind: StructureType::Terminal,
                    pos: at,
                })
            })
            .expect("terminal");
        self.terminal_handle = Some(t);
        if read {
            assert!(self.snap.nukers.set_terminal(NukerTerminal {
                handle: t,
                at,
                ghodium: self.t_ghodium,
            }));
        }
        if !self.has_nuker {
            self.nuker_handle = None;
            self.snap.finish();
            return;
        }
        let at = pos(home, NUKER.0, NUKER.1);
        let n = self
            .snap
            .structures
            .push(ObjectKey(13), || {
                Ok(StructureStatic {
                    kind: StructureType::Nuker,
                    pos: at,
                })
            })
            .expect("nuker");
        self.nuker_handle = Some(n);
        if read {
            assert!(self.snap.nukers.set_nuker(NukerState {
                handle: n,
                at,
                energy: self.n_energy,
                ghodium: self.n_ghodium,
                cooldown: self.cooldown_until.saturating_sub(self.time),
            }));
        }
        self.snap.finish();
    }

    fn tick(&mut self) {
        self.take_snapshot();
        let mcfg = MOVEMENT_MMO;
        self.movement.begin(&self.snap, &mcfg);
        let mut rooms = Vec::new();
        self.movement.first_reads(&mcfg, &mut rooms);
        let mut again = Vec::new();
        self.movement.rescans(&mcfg, &mut again);
        rooms.extend(again);
        for &r in &rooms {
            assert!(self.movement.set_terrain(r, &[0u8; ROOM_AREA]));
            self.movement.set_statics(r, []);
            let blocked: Vec<(Tile, Footprint)> = [SPAWN, TERMINAL, NUKER]
                .into_iter()
                .map(|(x, y)| (tile(x, y), Footprint::Blocked))
                .collect();
            self.movement.set_objects(r, blocked);
        }
        self.buffer.begin(&self.snap);
        self.spawner.begin(&self.snap, &SPAWN_MMO);
        self.module.begin(&self.snap);
        let mut commit = Commit::default();
        for u in 0..self.module.units() {
            self.module
                .plan_room(u, &self.snap, &mut self.spawner, &self.ocfg, &ncfg(), true)
                .expect("plan");
        }
        self.goals = self.module.ghodium_goals().to_vec();
        let mut delivered = Vec::new();
        let mut fed = 0;
        for &(r, h, _, want) in self.module.overflows() {
            assert_eq!(Some(h), self.nuker_handle, "the overflow is the nuker");
            assert!(
                want <= NUKER_ENERGY_CAPACITY - self.n_energy,
                "within its room"
            );
            fed = self.feed.min(want);
            if fed > 0 {
                delivered.push(r);
            }
        }
        if self.module.has_work() {
            for u in 0..self.module.units() {
                self.module
                    .work_room(
                        u,
                        &self.snap,
                        &mut self.movement,
                        &mut self.buffer,
                        &ncfg(),
                        &MOVEMENT_MMO,
                        &mut commit,
                    )
                    .expect("work");
            }
        }
        let caps = ShoveCaps::from_cpu_left([100.0; 3]);
        self.movement.resolve(
            &self.snap,
            &mut self.buffer,
            &MOVEMENT_MMO,
            caps,
            &mut commit,
        );
        self.buffer.resolve();
        self.reads = self.module.reads(&ncfg(), true, &delivered).to_vec();
        self.apply(fed);
        self.time += 1;
    }

    /// The engine's side (V559, V560), then the model's spawn.
    fn apply(&mut self, fed: u32) {
        let planned: Vec<_> = self.buffer.planned().copied().collect();
        for issue in planned {
            let i = issue.actor as usize;
            if i >= self.creeps.len() {
                continue;
            }
            match issue.intent {
                CreepIntent::Move { direction } => {
                    let c = &mut self.creeps[i];
                    let t = Tile::of(c.at).step(direction).expect("in the room");
                    c.at = pos(c.at.room_name(), t.x(), t.y());
                }
                CreepIntent::Withdraw {
                    target,
                    resource,
                    amount,
                } => {
                    assert_eq!(Some(target), self.terminal_handle, "only from the terminal");
                    assert_eq!(resource, R::Ghodium, "only ghodium");
                    let c = self.creeps[i];
                    let n = amount.expect("an amount");
                    assert!(n <= self.t_ghodium, "more than the terminal holds");
                    assert!(n <= c.carry * CARRY_CAPACITY - c.other - c.energy);
                    self.t_ghodium -= n;
                    self.creeps[i].other += n;
                }
                CreepIntent::Transfer {
                    target: Target::Structure(target),
                    resource,
                    amount,
                } => {
                    let c = self.creeps[i];
                    if Some(target) == self.nuker_handle {
                        assert_eq!(resource, R::Ghodium);
                        let free = NUKER_GHODIUM_CAPACITY - self.n_ghodium;
                        let n = amount.unwrap_or(c.other.min(free));
                        assert!(n <= free, "V560: an amount above the free room is refused");
                        assert!(n <= c.other);
                        self.n_ghodium += n;
                        self.creeps[i].other -= n;
                    } else {
                        assert_eq!(Some(target), self.terminal_handle);
                        let n = if resource == R::Ghodium {
                            c.other
                        } else {
                            c.energy
                        };
                        assert!(n <= TERMINAL_CAPACITY);
                        if resource == R::Ghodium {
                            self.t_ghodium += n;
                            self.creeps[i].other = 0;
                        } else {
                            self.creeps[i].energy = 0;
                        }
                    }
                }
                other => panic!("an intent the hauler does not make: {other:?}"),
            }
        }
        self.n_energy += fed;
        assert!(self.n_energy <= NUKER_ENERGY_CAPACITY);
        for i in 0..self.spawner.stats().requests {
            let Some(r) = self.spawner.request_at(i) else {
                continue;
            };
            assert_eq!(r.role, Role::NukeHauler);
            assert_eq!(r.priority, PRIORITY_NUKE_HAULER);
            let BodySpec::Exact(b) = r.body else {
                panic!("an exact body");
            };
            let b: Body = b;
            self.creeps.push(Creep {
                key: 1000 + self.creeps.len() as u128,
                at: pos(self.home(), SPAWN.0 + 1, SPAWN.1),
                carry: b.count(Part::Carry) as u32,
                energy: 0,
                other: 0,
            });
        }
    }

    fn room(&self) -> &NukerRoom {
        self.module.rooms().first().expect("the room")
    }
}

/// The nuker fills: the overflow brings its energy within its want, one hauler at
/// `PRIORITY_NUKE_HAULER` carries the terminal's ghodium in loads of at most its CARRY parts'
/// worth, each transfer within the free room, and the labs' goal is the ghodium still missing.
#[test]
fn a_nuker_fills_from_the_overflow_and_the_terminal() {
    let mut w = World::new(NUKER_GHODIUM_CAPACITY + 777, 0, 0);
    w.feed = 2_000;
    for _ in 0..3 {
        w.tick();
    }
    assert!(w.room().wants);
    assert_eq!(w.goals, vec![(w.home(), NUKER_GHODIUM_CAPACITY)]);
    for _ in 0..2_000 {
        if w.n_ghodium == NUKER_GHODIUM_CAPACITY {
            break;
        }
        w.tick();
    }
    assert_eq!(w.n_ghodium, NUKER_GHODIUM_CAPACITY);
    assert_eq!(w.t_ghodium, 777, "nothing more than the nuker lacks");
    assert_eq!(w.creeps.len(), 1, "one hauler");
    assert!(
        w.creeps.iter().all(|c| c.other == 0),
        "nothing left in hand"
    );
    let cap = ncfg().hauler_carry * CARRY_CAPACITY;
    assert!(w.room().stats.withdraws >= NUKER_GHODIUM_CAPACITY.div_ceil(cap));
    for _ in 0..3 {
        w.tick();
    }
    assert_eq!(w.goals, vec![(w.home(), 0)], "no goal once full");
    // The energy: the overflow's feed until full, never past it.
    w.feed = NUKER_ENERGY_CAPACITY;
    for _ in 0..(2 * ncfg().read_ticks) {
        w.tick();
    }
    assert_eq!(w.n_energy, NUKER_ENERGY_CAPACITY);
    w.cooldown_until = 0;
    w.reads.push(w.home());
    w.tick();
    assert!(w.room().ready(w.time));
}

/// "Once offense is on": no room wants a nuker while offense is off unless one stands; a room at
/// RCL7 never does.
#[test]
fn a_nuker_is_wanted_once_offense_is_on() {
    let mut w = World::new(0, 0, 0);
    w.ocfg.enabled = false;
    w.tick();
    assert!(w.room().wants, "a nuker stands");
    let mut module = Nukes::default();
    let mut snap = Snapshot::default();
    snap.begin(TickContext::from_raw(1, 20, 500.0, 10_000));
    let home = room(HOME);
    for (level, on, wants) in [(8, true, true), (8, false, false), (7, true, false)] {
        snap.begin(TickContext::from_raw(1, 20, 500.0, 10_000));
        snap.rooms.push(home, Controller::Mine { level });
        snap.structures
            .push(ObjectKey(12), || {
                Ok(StructureStatic {
                    kind: StructureType::Terminal,
                    pos: pos(home, TERMINAL.0, TERMINAL.1),
                })
            })
            .expect("terminal");
        snap.finish();
        module.begin(&snap);
        let ocfg = OffenseConfig {
            enabled: on,
            ..OFFENSE_MMO
        };
        let mut spawner = Spawner::default();
        spawner.begin(&snap, &SPAWN_MMO);
        for u in 0..module.units() {
            module
                .plan_room(u, &snap, &mut spawner, &ocfg, &ncfg(), true)
                .expect("plan");
        }
        assert_eq!(
            module.wants_nuker().contains(&home),
            wants,
            "level {level}, offense {on}"
        );
    }
}

/// After a reset: a nuker whose cooldown shows a nuke in flight gives the flight back exactly,
/// lost; it is a cover that holds every squad until the landing; once the landing is seen it is
/// logged.
#[test]
fn a_reset_rebuilds_the_flight_from_the_cooldown() {
    let mut w = World::new(0, 0, 0);
    let launch = w.time - 1_234;
    w.cooldown_until = launch + NUKER_COOLDOWN;
    w.reads.push(w.home());
    w.tick();
    let f = *w.module.flights().first().expect("a flight");
    assert_eq!(f.lands, lands_at(launch));
    assert_eq!(f.target, None);
    assert_eq!(w.module.covers().len(), 1);
    assert!(held_by(w.module.covers(), &[], room("E3N3"), w.time));
    assert!(
        w.module
            .events()
            .iter()
            .any(|e| matches!(e, NukeEvent::Lost { lands, .. } if *lands == f.lands))
    );
}

// ----- The launch -----------------------------------------------------------------------------

const TARGET: &str = "E4N2";

/// The launch end to end on one home and one target whose owner could activate safe mode: an
/// attempt asks the observers for the target, the next tick's whole read aims at its tower, and
/// the sortie judged on what the landing leaves (no tower, its fight capped) goes, so the launch
/// is ordered; the act step's OK makes it a flight and a cover.
#[test]
fn a_safe_mode_target_gets_a_nuke_and_a_cover() {
    let home = room(HOME);
    let target = room(TARGET);
    let now = 2_000_000;
    let ocfg = OffenseConfig {
        enabled: true,
        ..OFFENSE_MMO
    };
    // The atlas: the target owned by bob at RCL8 with a tower, safe mode charges ready.
    let mut atlas = Atlas::default();
    let mut e = RoomIntel::new(target, now);
    e.known = true;
    e.controller = Controller::Foreign { level: 8 };
    e.controller_tile = Some(tile(25, 25));
    e.sources = [Some(tile(10, 10)), Some(tile(40, 40)), None, None];
    e.user = atlas.intern("bob");
    e.towers = 1;
    e.safe_charges = 1;
    atlas.put(e);
    let mut allies = Allies::default();
    allies.loaded(RecordLoad::Empty).expect("empty");
    let mut targets = Targets::default();
    let homes = [TargetHome {
        room: home,
        level: 8,
        status: RoomStatus::Normal,
    }];
    targets.rank(&atlas, 1, &homes, &allies, now, &ocfg);
    let t = *targets.list().first().expect("ranked");
    assert!(t.safe_ready, "{t:?}");
    // `launched`: the tick of a launch the engine took (V558: both stores emptied, the cooldown
    // started).
    let snap_at = |time: u32, look: bool, holder: Option<&str>, launched: Option<u32>| {
        let mut snap = Snapshot::default();
        snap.begin(TickContext::from_raw(time, 20, 500.0, 10_000));
        let row = snap.rooms.push(home, Controller::Mine { level: 8 });
        let capacity = capacity_at(8);
        snap.rooms.set_energy(
            row,
            RoomEnergy {
                available: capacity,
                capacity,
            },
        );
        snap.nukers.push(home);
        // An own observer at RCL8 reaches the target (a look needs one).
        snap.structures
            .push(ObjectKey(14), || {
                Ok(StructureStatic {
                    kind: StructureType::Observer,
                    pos: pos(home, 30, 20),
                })
            })
            .expect("observer");
        let at = pos(home, NUKER.0, NUKER.1);
        let n = snap
            .structures
            .push(ObjectKey(13), || {
                Ok(StructureStatic {
                    kind: StructureType::Nuker,
                    pos: at,
                })
            })
            .expect("nuker");
        let (energy, ghodium, cooldown) = match launched {
            Some(t) => (0, 0, t + NUKER_COOLDOWN - time),
            None => (NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY, 0),
        };
        snap.nukers.set_nuker(NukerState {
            handle: n,
            at,
            energy,
            ghodium,
            cooldown,
        });
        if look {
            let row = snap.rooms.push(target, Controller::Foreign { level: 8 });
            let holder = holder.and_then(|h| snap.rooms.intern_user(h.to_string()));
            snap.rooms.set_sortie(
                row,
                SortieRead {
                    read: true,
                    whole: true,
                    holder,
                    safe_mode: 0,
                    ..SortieRead::default()
                },
            );
            snap.nukes.push_room(target);
            for (k, kind, x, y, hits) in [
                (100u128, StructureType::Tower, 20u8, 20u8, 3_000u32),
                (101, StructureType::Spawn, 30, 30, 5_000),
            ] {
                snap.objects
                    .push(
                        ObjectKey(k),
                        || {
                            Ok(ObjectStatic {
                                kind: ObjectKind::Hostile(kind),
                                pos: pos(target, x, y),
                            })
                        },
                        ObjectRow {
                            amount: TOWER_ENERGY_COST,
                            total: hits,
                            hits,
                        },
                    )
                    .expect("pushed");
            }
        }
        snap.finish();
        snap
    };
    let mut budget = OffenseBudget::default();
    let snap = snap_at(now, false, None, None);
    budget.begin(&snap, None, &ocfg);
    budget.set_income(home, 10_000_000, &ocfg);
    let labs = Labs::default();
    let mut sorties = Sorties::default();
    sorties.begin(&snap, &ocfg);
    let mut nukes = Nukes::default();
    nukes.begin(&snap);
    let mut commit = Commit::default();
    nukes.launch(
        &snap,
        &mut sorties,
        &targets,
        &atlas,
        &labs,
        &budget,
        &allies,
        &ocfg,
        &ncfg(),
        &mut commit,
    );
    assert_eq!(nukes.looks(), [target], "{:?}", nukes.last_refusal);
    assert_eq!(nukes.room_reads(), [target]);
    assert!(nukes.orders().is_empty());
    // The next tick: the room read whole, the aim on the tower, the order.
    let snap = snap_at(now + 1, true, Some("bob"), None);
    sorties.begin(&snap, &ocfg);
    nukes.begin(&snap);
    nukes.launch(
        &snap,
        &mut sorties,
        &targets,
        &atlas,
        &labs,
        &budget,
        &allies,
        &ocfg,
        &ncfg(),
        &mut commit,
    );
    let o = *nukes.orders().first().unwrap_or_else(|| {
        panic!("an order: {:?}", nukes.last_refusal);
    });
    assert_eq!((o.home, o.target), (home, target));
    assert!(
        o.tile.range(tile(20, 20)) <= 2,
        "the tower in reach: {:?}",
        o.tile
    );
    assert_eq!((o.hit.towers, o.towers_left), (1, 0));
    assert!(o.capped, "its owner could activate safe mode");
    let logged = nukes.launched(0, Outcome::Ok, &ncfg());
    assert!(
        matches!(logged, Some(NukeEvent::Launched { .. })),
        "{logged:?}"
    );
    let f = *nukes.flights().first().expect("a flight");
    assert_eq!((f.target, f.lands), (Some(target), lands_at(now + 1)));
    assert!(
        nukes
            .events()
            .iter()
            .any(|e| matches!(e, NukeEvent::Launched { target: t, .. } if *t == target))
    );
    // The next tick it is a cover that holds the target's squads until the landing.
    let snap = snap_at(now + 2, false, None, Some(now + 1));
    nukes.begin(&snap);
    assert_eq!(nukes.covers().len(), 1);
    sorties.begin(&snap, &ocfg);
    sorties.set_covers(nukes.covers(), nukes.cleared());
    assert!(sorties.held(target));
    assert!(!sorties.held(home));
    // Had the processor dropped the launch, the nuker's read shows no nuke in flight: the flight
    // goes (the audit's L5).
    let mut dropped = Nukes::default();
    dropped.begin(&snap_at(now + 1, false, None, None));
    dropped.push_flight(*nukes.flights().first().expect("a flight"));
    dropped.begin(&snap_at(now + 2, false, None, None));
    assert!(dropped.flights().is_empty());
    assert!(
        dropped
            .events()
            .iter()
            .any(|e| matches!(e, NukeEvent::NotLaunched { target: t, .. } if *t == target))
    );
    // The read's holder an ally, or nobody: no launch (the hot-path review).
    for (holder, why) in [
        (Some("bob"), NoNuke::Spared(target)),
        (None, NoNuke::Unheld(target)),
    ] {
        let mut allies = Allies::default();
        allies.loaded(RecordLoad::Empty).expect("empty");
        let mut sorties = Sorties::default();
        let mut nukes = Nukes::default();
        let snap = snap_at(now, false, None, None);
        nukes.begin(&snap);
        nukes.launch(
            &snap,
            &mut sorties,
            &targets,
            &atlas,
            &labs,
            &budget,
            &allies,
            &ocfg,
            &ncfg(),
            &mut commit,
        );
        assert_eq!(nukes.looks(), [target]);
        // Made an ally during the look.
        if holder.is_some() {
            allies.add("bob").expect("added");
        }
        let snap = snap_at(now + 1, true, holder, None);
        nukes.begin(&snap);
        nukes.launch(
            &snap,
            &mut sorties,
            &targets,
            &atlas,
            &labs,
            &budget,
            &allies,
            &ocfg,
            &ncfg(),
            &mut commit,
        );
        assert!(nukes.orders().is_empty(), "{holder:?}");
        assert_eq!(nukes.last_refusal, Some(why));
    }
}

/// A nuker built in this global starts with `NUKER_COOLDOWN` (V559), which a reset would read as a
/// nuke in flight: one that appears in a room tracked before is no flight, and only a reset's first
/// read (the room never tracked before) looks for one.
#[test]
fn a_new_nuker_is_no_nuke_in_flight() {
    let mut w = World::new(0, 0, 0);
    w.has_nuker = false;
    w.tick();
    w.tick();
    w.has_nuker = true;
    w.cooldown_until = w.time + NUKER_COOLDOWN;
    w.reads.push(w.home());
    w.tick();
    assert!(w.room().fresh);
    assert!(w.module.flights().is_empty(), "{:?}", w.module.flights());
    assert!(w.module.covers().is_empty());
    for _ in 0..(2 * ncfg().read_ticks) {
        w.tick();
    }
    assert!(w.module.flights().is_empty());
}

/// The booked sortie (module docs): before the reservation a regular launch skips the covered
/// target for the next; in it, before the longest lead, nothing is judged and no other target is
/// tried; due, the booking is planned on what the landing leaves and goes as far as the budget's
/// CPU check (the base load's mean, which a native test does not warm); past the cover's last tick
/// the covered target is an ordinary one again.
#[test]
fn a_booked_sortie_waits_for_its_lead_and_holds_the_slot() {
    use super::sorties::NoLaunch;
    use crate::config::{MOVEMENT_MMO, SCOUT_MMO};
    let home = room(HOME);
    let covered = room(TARGET);
    let other = room("E2N4");
    let t0 = 3_000_000;
    let ocfg = OffenseConfig {
        enabled: true,
        ..OFFENSE_MMO
    };
    // The covered target ranks first (no tower), the other after it (one).
    let atlas_of = |rooms: &[(RoomName, u8)]| {
        let mut atlas = Atlas::default();
        for &(name, towers) in rooms {
            let mut e = RoomIntel::new(name, t0);
            e.known = true;
            e.controller = Controller::Foreign { level: 6 };
            e.controller_tile = Some(tile(25, 25));
            e.sources = [Some(tile(10, 10)), None, None, None];
            e.user = atlas.intern("bob");
            e.towers = towers;
            atlas.put(e);
        }
        atlas
    };
    let both = atlas_of(&[(covered, 0), (other, 1)]);
    let alone = atlas_of(&[(covered, 0)]);
    let mut allies = Allies::default();
    allies.loaded(RecordLoad::Empty).expect("empty");
    let homes = [TargetHome {
        room: home,
        level: 8,
        status: RoomStatus::Normal,
    }];
    let snap_at = |time: u32| {
        let mut snap = Snapshot::default();
        snap.begin(TickContext::from_raw(time, 20, 500.0, 10_000));
        let row = snap.rooms.push(home, Controller::Mine { level: 8 });
        let capacity = capacity_at(8);
        snap.rooms.set_energy(
            row,
            RoomEnergy {
                available: capacity,
                capacity,
            },
        );
        snap.finish();
        snap
    };
    let mut budget = OffenseBudget::default();
    budget.begin(&snap_at(t0), None, &ocfg);
    budget.set_income(home, 10_000_000, &ocfg);
    let labs = Labs::default();
    let lands = t0 + 10 * CREEP_LIFE_TIME;
    let cover = Cover {
        home,
        target: Some(covered),
        lands,
        towers_left: 0,
        ramparts_left: 0,
        capped: false,
        searching: false,
        destroyed: Destroyed::default(),
    };
    let launch_at = |now: u32, atlas: &Atlas, budget: &mut OffenseBudget| {
        let snap = snap_at(now);
        budget.begin(&snap, None, &ocfg);
        budget.set_income(home, 10_000_000, &ocfg);
        let mut targets = Targets::default();
        targets.rank(atlas, 1, &homes, &allies, now, &ocfg);
        let mut sorties = Sorties::default();
        sorties.begin(&snap, &ocfg);
        sorties.set_covers(&[cover], &[]);
        let mut movement = Movement::default();
        let mut commit = Commit::default();
        sorties.launch(
            &snap,
            budget,
            &targets,
            atlas,
            &labs,
            &mut movement,
            &ocfg,
            &ncfg(),
            &crate::config::BREAKER_MMO,
            &SCOUT_MMO,
            &MOVEMENT_MMO,
            &mut commit,
        );
        sorties.last_refusal
    };
    // The room an attempt's last refusal names (a plan refused, or the budget's check reached).
    let names = |r: Option<NoLaunch>| match r {
        Some(NoLaunch::Budget(t, _) | NoLaunch::Plan(t, _) | NoLaunch::Stock(t, ..)) => Some(t),
        _ => None,
    };
    // Before the reservation: the covered target is skipped, the other tried.
    let before = reserve_from(lands, &ocfg, &ncfg()) - 1;
    assert_eq!(names(launch_at(before, &both, &mut budget)), Some(other));
    // In the reservation, before the longest lead: no target tried at all.
    let early = lands - max_lead(&ocfg, &ncfg()) - 1;
    assert_eq!(
        launch_at(early, &both, &mut budget),
        Some(NoLaunch::Early(covered, lands))
    );
    // Due: the booking, planned on what the landing leaves (no tower), reaches the budget.
    let r = launch_at(lands - 1, &both, &mut budget);
    assert!(
        matches!(r, Some(NoLaunch::Budget(t, _)) if t == covered),
        "{r:?}"
    );
    // Past its last tick the cover holds nothing back: alone, the covered target is tried.
    let r = launch_at(cover.last_entry() + 1, &alone, &mut budget);
    assert_eq!(names(r), Some(covered), "{r:?}");
    // Before the reservation, alone, it is not.
    assert_ne!(names(launch_at(before, &alone, &mut budget)), Some(covered));
}

/// The atlas and ranking of the search and Approach tests: `E4N2` owned by bob at RCL8 with
/// `towers` towers and `ramparts` ramparts, read at `now`.
fn ranked_target(now: u32, towers: u8, ramparts: u8, ocfg: &OffenseConfig) -> (Atlas, Targets) {
    let mut atlas = Atlas::default();
    let mut e = RoomIntel::new(room(TARGET), now);
    e.known = true;
    e.controller = Controller::Foreign { level: 8 };
    e.controller_tile = Some(tile(25, 25));
    e.sources = [Some(tile(10, 10)), Some(tile(40, 40)), None, None];
    e.user = atlas.intern("bob");
    e.towers = towers;
    e.ramparts = ramparts;
    atlas.put(e);
    let mut allies = Allies::default();
    allies.loaded(RecordLoad::Empty).expect("empty");
    let mut targets = Targets::default();
    let homes = [TargetHome {
        room: room(HOME),
        level: 8,
        status: RoomStatus::Normal,
    }];
    targets.rank(&atlas, 1, &homes, &allies, now, ocfg);
    assert_eq!(targets.list().len(), 1);
    (atlas, targets)
}

/// The search after a reset (module docs; the reviews): a look that does not come back is a miss,
/// not a room looked at; a nuke there from the nuker's room with its landing tick finds the flight;
/// a read with none clears the room, and with every candidate cleared the search ends and the
/// cleared room is held no more.
#[test]
fn a_lost_nuke_is_found_by_its_launch_room_and_landing() {
    let home = room(HOME);
    let target = room(TARGET);
    let now = 4_000_000;
    let launch = now - 2_000;
    let lands = lands_at(launch);
    let ocfg = OffenseConfig {
        enabled: true,
        ..OFFENSE_MMO
    };
    let (atlas, targets) = ranked_target(now, 1, 0, &ocfg);
    let mut allies = Allies::default();
    allies.loaded(RecordLoad::Empty).expect("empty");
    let labs = Labs::default();
    let budget = OffenseBudget::default();
    // `seen`: the target's nukes read, with or without the nuke.
    let snap_at = |time: u32, seen: Option<bool>| {
        let mut snap = Snapshot::default();
        snap.begin(TickContext::from_raw(time, 20, 500.0, 10_000));
        snap.rooms.push(home, Controller::Mine { level: 8 });
        snap.nukers.push(home);
        let at = pos(home, NUKER.0, NUKER.1);
        let n = snap
            .structures
            .push(ObjectKey(13), || {
                Ok(StructureStatic {
                    kind: StructureType::Nuker,
                    pos: at,
                })
            })
            .expect("nuker");
        snap.nukers.set_nuker(NukerState {
            handle: n,
            at,
            energy: 0,
            ghodium: 0,
            cooldown: launch + NUKER_COOLDOWN - time,
        });
        snap.structures
            .push(ObjectKey(14), || {
                Ok(StructureStatic {
                    kind: StructureType::Observer,
                    pos: pos(home, 30, 20),
                })
            })
            .expect("observer");
        if let Some(with_nuke) = seen {
            snap.rooms.push(target, Controller::Foreign { level: 8 });
            snap.nukes.push_room(target);
            if with_nuke {
                snap.nukes.push(crate::snapshot::NukeSeen {
                    at: pos(target, 24, 26),
                    launch_room: home,
                    time_to_land: lands - time,
                });
            }
        }
        snap.finish();
        snap
    };
    let step = |nukes: &mut Nukes, time: u32, seen: Option<bool>| {
        let snap = snap_at(time, seen);
        let mut sorties = Sorties::default();
        sorties.begin(&snap, &ocfg);
        nukes.begin(&snap);
        let mut commit = Commit::default();
        nukes.launch(
            &snap,
            &mut sorties,
            &targets,
            &atlas,
            &labs,
            &budget,
            &allies,
            &ocfg,
            &ncfg(),
            &mut commit,
        );
    };
    // Found after misses.
    let mut nukes = Nukes::default();
    step(&mut nukes, now, None);
    assert!(nukes.flights().first().is_some_and(|f| f.target.is_none()));
    assert_eq!(nukes.looks(), [target]);
    assert_eq!(nukes.nuke_reads(), [target]);
    assert!(
        nukes.room_reads().is_empty(),
        "a search reads no room whole"
    );
    let mut t = now;
    for _ in 0..(MAX_MISSES_FOR_TESTS - 1) * 5 {
        t += 1;
        step(&mut nukes, t, None);
    }
    assert!(
        nukes.look().is_some_and(|l| l.room == target),
        "still looked for"
    );
    assert!(nukes.cleared().is_empty(), "a miss clears nothing");
    assert!(
        held_by(nukes.covers(), nukes.cleared(), target, t),
        "and still holds it"
    );
    t += 1;
    step(&mut nukes, t, Some(true));
    let f = *nukes.flights().first().expect("a flight");
    assert_eq!((f.target, f.tile), (Some(target), Some(tile(24, 26))));
    assert!(
        nukes
            .events()
            .iter()
            .any(|e| matches!(e, NukeEvent::Found { target: x, .. } if *x == target))
    );
    // A read with no nuke clears the room; the search ends and holds it no more.
    let mut nukes = Nukes::default();
    step(&mut nukes, now, None);
    step(&mut nukes, now + 1, Some(false));
    assert_eq!(nukes.cleared(), [target]);
    step(&mut nukes, now + 2, None);
    assert!(nukes.flights().first().is_some_and(|f| f.gave_up));
    assert!(!held_by(nukes.covers(), nukes.cleared(), target, now + 2));
}

/// The audit's H1: a booked squad's Approach verdict is judged on what the landing leaves. A duo
/// rebuilt from its names in the room before a target of 6 towers and ramparts (each of
/// `offense.rampart_hits`) aborts on the atlas's counts; with a cover whose landing leaves neither,
/// it goes.
#[test]
fn a_booked_squads_approach_is_judged_after_the_landing() {
    use crate::config::{MOVEMENT_MMO, SCOUT_MMO};
    use crate::snapshot::{BodyPartRead, BodyRead};
    let home = room(HOME);
    let target = room(TARGET);
    let now = 5_000_000;
    let ocfg = OffenseConfig {
        enabled: true,
        ..OFFENSE_MMO
    };
    let (atlas, targets) = ranked_target(now, 6, 10, &ocfg);
    let body = |runs: &[(Part, usize)]| {
        let parts: Vec<BodyPartRead> = runs
            .iter()
            .flat_map(|&(part, n)| std::iter::repeat_n(BodyPartRead { part, boost: None }, n))
            .collect();
        BodyRead::of(&parts).expect("a body")
    };
    let snap = {
        let mut snap = Snapshot::default();
        snap.begin(TickContext::from_raw(now, 20, 500.0, 10_000));
        snap.rooms.push(home, Controller::Mine { level: 8 });
        let rally = room("E3N2");
        for (k, role, b) in [
            (
                1u128,
                Role::Attacker,
                body(&[(Part::Attack, 25), (Part::Move, 25)]),
            ),
            (2, Role::Healer, body(&[(Part::Heal, 25), (Part::Move, 25)])),
        ] {
            let row = snap.creeps.len();
            snap.creeps
                .push_named(
                    ObjectKey(k),
                    CreepRow {
                        pos: pos(rally, 40, 25),
                        my: true,
                        spawning: false,
                        fatigue: 0,
                    },
                    || {
                        Some(Identity {
                            role,
                            home,
                            remote: Some(target),
                            serial: k as u64,
                        })
                    },
                )
                .expect("creep");
            snap.creeps.set_body(row, b);
            snap.creeps.set_death(row, now + CREEP_LIFE_TIME - 100);
        }
        snap.finish();
        snap
    };
    let verdict = |covers: &[Cover]| {
        let mut sorties = Sorties::default();
        sorties.begin(&snap, &ocfg);
        sorties.set_covers(covers, &[]);
        let mut movement = Movement::default();
        let mut commit = Commit::default();
        sorties
            .judge(
                0,
                &snap,
                &atlas,
                &targets,
                &mut movement,
                &ocfg,
                &crate::config::BREAKER_MMO,
                &SCOUT_MMO,
                &MOVEMENT_MMO,
                &mut commit,
            )
            .expect("judged");
        sorties
            .list()
            .first()
            .and_then(|s| s.verdict)
            .expect("a verdict")
    };
    let v0 = verdict(&[]);
    assert!(!v0.go(), "6 towers at hand beat an unboosted duo: {v0:?}");
    let cover = Cover {
        home,
        target: Some(target),
        lands: now + 10,
        towers_left: 0,
        ramparts_left: 0,
        capped: false,
        searching: false,
        destroyed: Destroyed::default(),
    };
    let v = verdict(&[cover]);
    assert!(v.go(), "{v:?}");
}

/// ADR-054 amendment 1: a novice home's targets are novice rooms, at which the engine refuses a
/// launch (V556, V591), so the nuker passes them by with no look; the same room at normal status,
/// from a normal home, gets the look.
#[test]
fn a_novice_target_gets_no_nuke() {
    let home = room(HOME);
    let target = room(TARGET);
    let now = 2_000_000;
    let ocfg = OffenseConfig {
        enabled: true,
        ..OFFENSE_MMO
    };
    let snap = {
        let mut snap = Snapshot::default();
        snap.begin(TickContext::from_raw(now, 20, 500.0, 10_000));
        let row = snap.rooms.push(home, Controller::Mine { level: 8 });
        let capacity = capacity_at(8);
        snap.rooms.set_energy(
            row,
            RoomEnergy {
                available: capacity,
                capacity,
            },
        );
        snap.nukers.push(home);
        snap.structures
            .push(ObjectKey(14), || {
                Ok(StructureStatic {
                    kind: StructureType::Observer,
                    pos: pos(home, 30, 20),
                })
            })
            .expect("observer");
        let at = pos(home, NUKER.0, NUKER.1);
        let n = snap
            .structures
            .push(ObjectKey(13), || {
                Ok(StructureStatic {
                    kind: StructureType::Nuker,
                    pos: at,
                })
            })
            .expect("nuker");
        snap.nukers.set_nuker(NukerState {
            handle: n,
            at,
            energy: NUKER_ENERGY_CAPACITY,
            ghodium: NUKER_GHODIUM_CAPACITY,
            cooldown: 0,
        });
        snap.finish();
        snap
    };
    let mut allies = Allies::default();
    allies.loaded(RecordLoad::Empty).expect("empty");
    let labs = Labs::default();
    for status in [RoomStatus::Novice, RoomStatus::Normal] {
        let mut atlas = Atlas::default();
        let mut e = RoomIntel::new(target, now);
        e.known = true;
        e.status = status;
        e.controller = Controller::Foreign { level: 8 };
        e.controller_tile = Some(tile(25, 25));
        e.sources = [Some(tile(10, 10)), Some(tile(40, 40)), None, None];
        e.user = atlas.intern("bob");
        e.towers = 1;
        e.safe_charges = 1;
        atlas.put(e);
        let mut targets = Targets::default();
        let homes = [TargetHome {
            room: home,
            level: 8,
            status,
        }];
        targets.rank(&atlas, 1, &homes, &allies, now, &ocfg);
        assert_eq!(
            targets.list().first().map(|t| t.room),
            Some(target),
            "{status:?}: ranked from a home of its status"
        );
        let mut budget = OffenseBudget::default();
        budget.begin(&snap, None, &ocfg);
        let mut sorties = Sorties::default();
        sorties.begin(&snap, &ocfg);
        let mut nukes = Nukes::default();
        nukes.begin(&snap);
        let mut commit = Commit::default();
        nukes.launch(
            &snap,
            &mut sorties,
            &targets,
            &atlas,
            &labs,
            &budget,
            &allies,
            &ocfg,
            &ncfg(),
            &mut commit,
        );
        if status == RoomStatus::Novice {
            assert!(nukes.looks().is_empty(), "no look at a novice room");
            assert_eq!(nukes.last_refusal, Some(NoNuke::NoTarget));
        } else {
            assert_eq!(nukes.looks(), [target], "{:?}", nukes.last_refusal);
        }
        assert!(nukes.orders().is_empty());
    }
}
