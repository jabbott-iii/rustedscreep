//! Tests of the siege breaker's launch controller and its sortie (P11.5, ADR-065): the launch's
//! cap, cooldown and gates, the judgment before it goes in, the checks on entering, and a breaker
//! that breaches, dismantles its target, and walks out the way it came, played tick by tick
//! against a model of the engine's `move` and `dismantle` (V48, V151, V593 to V595); and the
//! report each sortie ends with (P11.6, ADR-066). Expected values come from the constants and the
//! config.

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    CREEP_LIFE_TIME, DISMANTLE_POWER, MOVE_COST_PLAIN, MOVE_POWER, Part, Position, ROOM_AREA,
    RoomCoordinate, RoomName, SPAWN_ENERGY_CAPACITY, StructureType, extension_energy_capacity,
};

use super::allies::Allies;
use super::boosts::{NoPlan, Shape};
use super::breaker_survival::Why as BreakerWhy;
use super::budget::{OffenseBudget, Refusal};
use super::sortie::{Abort, Phase};
use super::sorties::{NoLaunch, SortieEvent, Sorties};
use super::targets::{TargetHome, Targets};
use super::telemetry::{End, Planned, Spend};
use crate::config::{
    BREAKER_MMO, BreakerConfig, Config, MMO, MOVEMENT_MMO, NUKES_MMO, OFFENSE_MMO, OffenseConfig,
    SCHEDULER_MMO, SCOUT_MMO, SPAWN_MMO,
};
use crate::economy::Labs;
use crate::expansion::{Atlas, RoomIntel};
use crate::intents::{ActLog, CreepIntent, IntentBuffer, Outcome};
use crate::movement::{
    Footprint, Movement, RouteOutcome, RouteQuery, RouteRooms, RouteSearch, Tile,
};
use crate::scheduler::{Budget, Commit, TickRecord, TickStats};
use crate::signing::RecordLoad;
use crate::snapshot::{
    BodyPartRead, BodyRead, Controller, CreepRow, ObjectKey, ObjectKind, ObjectRow, ObjectStatic,
    RoomEnergy, RoomStatus, Snapshot, SortieRead, TickContext,
};
use crate::spawning::{Identity, Role, Spawner};

const HOME: &str = "E2N2";
const TARGET: &str = "E3N2";
/// The target's spawn, the breaker's objective, and the edge tile the breaker enters by.
const SPAWN: (u8, u8) = (6, 25);
const ENTRY: (u8, u8) = (0, 25);
const SPAWN_KEY: u128 = 500;
const BREAKER_KEY: u128 = 900;
const DEFENDER_KEY: u128 = 901;
/// The home's level: every compound and part a breaker could need is within its capacity.
const LEVEL: u8 = 8;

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

/// The offense config of these tests: offense on, no squad allowed, so every attempt goes on to a
/// breaker's, and a short base-load mean (the budget's tests' three loops), so the launch's CPU
/// check is ready at once.
fn ocfg() -> OffenseConfig {
    OffenseConfig {
        enabled: true,
        max_sorties: 0,
        cpu_mean_loops: 3,
        ..OFFENSE_MMO
    }
}

/// The scheduler's record of a finished loop of 2 CPU (the budget's tests' `record`).
fn record(time: u32, loop_index: u32) -> TickRecord {
    let ctx = TickContext::from_raw(time, 20, 500.0, 10_000);
    TickRecord {
        time,
        loop_index,
        budget: Budget::compute(&ctx, &SCHEDULER_MMO, loop_index),
        stats: TickStats::default(),
        spent: 2.0,
        committed: 0.0,
        optional: 0.0,
        clock_broken: false,
    }
}

/// A route search over open plains in a straight line (the claimer tests' router).
struct Line;

impl RouteSearch for Line {
    fn search(
        &mut self,
        q: &RouteQuery,
        _rooms: &RouteRooms<'_>,
        path: &mut Vec<Position>,
    ) -> RouteOutcome {
        path.clear();
        let near = |p: Position| {
            let (a, b) = (p.world_coords(), q.to.world_coords());
            (a.0 - b.0).abs().max((a.1 - b.1).abs()) <= i32::from(q.range)
        };
        let mut cur = q.from;
        while !near(cur) {
            let (wx, wy) = cur.world_coords();
            let (gx, gy) = q.to.world_coords();
            let next = Position::checked_from_world_coords(
                wx + (gx - wx).signum(),
                wy + (gy - wy).signum(),
            )
            .expect("world");
            path.push(next);
            cur = next;
        }
        RouteOutcome::Found
    }
}

/// The breaker, the defender, and the target's spawn as the engine holds them.
struct World {
    time: u32,
    atlas: Atlas,
    allies: Allies,
    targets: Targets,
    budget: OffenseBudget,
    sorties: Sorties,
    movement: Movement,
    buffer: IntentBuffer,
    labs: Labs,
    config: Config,
    /// The breaker: where it stands, its fatigue, its body, and the tick it dies.
    breaker: Option<(Position, u32)>,
    body: Vec<BodyPartRead>,
    death: u32,
    /// Its hits as read, when not whole.
    own_hits: Option<u32>,
    /// An armed defender in the target room.
    defender: bool,
    /// Another player's power creep in the target room (`FIND_HOSTILE_POWER_CREEPS`, V600).
    power_creeps: bool,
    /// The ally list is trusted (loaded, combat.md): `Sorties::work` sends strikes only then.
    trusted: bool,
    /// The target spawn's hits, while it stands.
    spawn: Option<u32>,
    /// The engine refuses the breaker's every step, as a creep standing on each tile it steps to
    /// would: it stays, with no fatigue added (a failed move is still billed, V34).
    held: bool,
    /// What the last tick's `Sorties::reads` asked of the target room: whole, and the ids.
    read: Option<(bool, Vec<ObjectKey>)>,
    /// Each tick's intents and whether its read was whole.
    log: Vec<(u32, Vec<CreepIntent>, bool)>,
    /// The scheduler's loops so far, for the budget's base-load mean.
    loops: u32,
    /// Each tick's drawings after the work (P12's `visuals`), and the paths' scratch.
    canvas: crate::visuals::Canvas,
    path: Vec<Tile>,
}

impl World {
    fn new(time: u32) -> Self {
        let target = room(TARGET);
        let mut atlas = Atlas::default();
        let mut e = RoomIntel::new(target, time);
        e.known = true;
        e.controller = Controller::Foreign { level: 5 };
        e.controller_tile = Tile::new(25, 25);
        e.sources = [Tile::new(10, 10), None, None, None];
        e.user = atlas.intern("bob");
        e.towers = 0;
        atlas.put(e);
        let mut allies = Allies::default();
        allies.loaded(RecordLoad::Empty).expect("empty");
        let mut movement = Movement::default();
        movement.set_router(Box::new(Line));
        let mut w = Self {
            time,
            atlas,
            allies,
            targets: Targets::default(),
            budget: OffenseBudget::default(),
            sorties: Sorties::default(),
            movement,
            buffer: IntentBuffer::default(),
            labs: Labs::default(),
            config: Config {
                offense: ocfg(),
                ..MMO.config
            },
            breaker: None,
            body: Vec::new(),
            death: 0,
            own_hits: None,
            defender: false,
            power_creeps: false,
            trusted: true,
            spawn: None,
            held: false,
            read: None,
            log: Vec::new(),
            loops: 0,
            canvas: crate::visuals::Canvas::default(),
            path: Vec::new(),
        };
        w.rank();
        // The home was first seen a creep life ago, so its balance is open (ADR-053), and the base
        // load's mean holds its loops.
        w.time = time - CREEP_LIFE_TIME;
        let snap = w.snapshot(10_000);
        w.budget.begin(&snap, None, &w.config.offense);
        let n = w.config.offense.cpu_mean_loops;
        for i in 0..n {
            // One record a tick: the mean takes each tick's once.
            w.time = time - n + i;
            w.budget_begin(&snap);
        }
        w.time = time;
        w
    }

    /// The budget's tick: the last loop's record and the home's income.
    fn budget_begin(&mut self, snap: &Snapshot) {
        let ocfg = self.config.offense;
        self.loops += 1;
        let rec = record(self.time.saturating_sub(1), self.loops);
        self.budget.begin(snap, Some(&rec), &ocfg);
        self.budget.set_income(room(HOME), 10_000_000, &ocfg);
    }

    fn rank(&mut self) {
        let homes = [TargetHome {
            room: room(HOME),
            level: LEVEL,
            status: RoomStatus::Normal,
        }];
        self.targets.rank(
            &self.atlas,
            1,
            &homes,
            &self.allies,
            self.time,
            &self.config.offense,
        );
    }

    /// This tick's snapshot: the home, and the target room as the last tick's reads asked (on a
    /// read that is not whole, only what it named by id), with the breaker and the defender.
    fn snapshot(&self, bucket: u32) -> Snapshot {
        let home = room(HOME);
        let target = room(TARGET);
        let mut snap = Snapshot::default();
        snap.begin(TickContext::from_raw(
            self.time,
            20,
            500.0,
            i32::try_from(bucket).expect("bucket"),
        ));
        let row = snap.rooms.push(home, Controller::Mine { level: LEVEL });
        let level = u32::from(LEVEL);
        let capacity = StructureType::Spawn.controller_structures(level) * SPAWN_ENERGY_CAPACITY
            + StructureType::Extension.controller_structures(level)
                * extension_energy_capacity(level);
        snap.rooms.set_energy(
            row,
            RoomEnergy {
                available: capacity,
                capacity,
            },
        );
        let inside = self.breaker.is_some_and(|(p, _)| p.room_name() == target);
        if inside && let Some((whole, ids)) = &self.read {
            let row = snap.rooms.push(target, Controller::Foreign { level: 5 });
            let holder = snap.rooms.intern_user(String::from("bob"));
            snap.rooms.set_sortie(
                row,
                SortieRead {
                    read: true,
                    whole: *whole,
                    holder,
                    safe_mode: 0,
                    power_creeps: *whole && self.power_creeps,
                },
            );
            let named = *whole || ids.contains(&ObjectKey(SPAWN_KEY));
            if let Some(hits) = self.spawn.filter(|_| named) {
                snap.objects
                    .push(
                        ObjectKey(SPAWN_KEY),
                        || {
                            Ok(ObjectStatic {
                                kind: ObjectKind::Hostile(StructureType::Spawn),
                                pos: pos(target, SPAWN.0, SPAWN.1),
                            })
                        },
                        ObjectRow {
                            amount: 0,
                            total: rustedscreep_consts::SPAWN_HITS,
                            hits,
                        },
                    )
                    .expect("spawn");
            }
        }
        if let Some((at, fatigue)) = self.breaker {
            let identity = Identity {
                role: Role::Breaker,
                home,
                remote: Some(target),
                serial: 1,
            };
            let row = CreepRow {
                pos: at,
                my: true,
                spawning: false,
                fatigue,
            };
            snap.creeps
                .push_named(ObjectKey(BREAKER_KEY), row, || Some(identity))
                .expect("breaker");
            let r = snap.creeps.len() - 1;
            snap.creeps
                .set_body(r, BodyRead::of(&self.body).expect("body"));
            let whole = u32::try_from(self.body.len()).expect("small") * BODYPART_HITS;
            snap.creeps
                .set_own_hits(r, self.own_hits.unwrap_or(whole), whole);
            snap.creeps.set_death(r, self.death);
        }
        if self.defender && inside {
            let row = CreepRow {
                pos: pos(target, 30, 30),
                my: false,
                spawning: false,
                fatigue: 0,
            };
            snap.creeps
                .push(ObjectKey(DEFENDER_KEY), row)
                .expect("defender");
            let r = snap.creeps.len() - 1;
            let attack = BodyPartRead {
                part: Part::Attack,
                boost: None,
            };
            snap.creeps
                .set_body(r, BodyRead::of(&[attack]).expect("body"));
        }
        snap.finish();
        snap
    }

    /// One tick: the snapshot, the movement's reads of the rooms it was asked for (plains, the
    /// spawn's tile blocked while it stands), the sorties' plan, work, judgment and reads, then the
    /// engine: the dismantle from the tile the breaker stood on, then the step, and an edge tile
    /// moves it to the next room (V151).
    fn tick(&mut self) -> Vec<CreepIntent> {
        let snap = self.snapshot(10_000);
        let ocfg = self.config.offense;
        let mcfg = MOVEMENT_MMO;
        self.budget_begin(&snap);
        self.sorties.begin(&snap, &ocfg);
        self.movement.begin(&snap, &mcfg);
        let mut rooms = Vec::new();
        self.movement.first_reads(&mcfg, &mut rooms);
        let target = room(TARGET);
        let blocked: Vec<(Tile, Footprint)> = self
            .spawn
            .map(|_| {
                (
                    Tile::new(SPAWN.0, SPAWN.1).expect("tile"),
                    Footprint::Blocked,
                )
            })
            .into_iter()
            .collect();
        for &r in &rooms {
            assert!(self.movement.set_terrain(r, &[0u8; ROOM_AREA]));
            self.movement.set_statics(r, []);
            let objects = if r == target {
                blocked.clone()
            } else {
                Vec::new()
            };
            self.movement.set_objects(r, objects);
        }
        self.movement.rescans(&mcfg, &mut rooms);
        for &r in &rooms {
            let objects = if r == target {
                blocked.clone()
            } else {
                Vec::new()
            };
            self.movement.set_objects(r, objects);
        }
        let mut spawner = Spawner::default();
        spawner.begin(&snap, &SPAWN_MMO);
        self.sorties.plan(
            &snap,
            &mut self.budget,
            &self.atlas,
            &self.allies,
            &self.labs,
            &mut spawner,
            true,
            true,
            &ocfg,
        );
        self.buffer.begin(&snap);
        let mut commit = Commit::default();
        for unit in 0..self.sorties.units() {
            self.sorties
                .work(
                    unit,
                    &snap,
                    &mut self.movement,
                    &mut self.buffer,
                    &self.labs,
                    true,
                    self.trusted,
                    &self.config,
                    &mcfg,
                    &mut commit,
                )
                .expect("work");
        }
        self.canvas.begin();
        crate::visuals::draw_offense(
            &mut self.canvas,
            &self.sorties,
            &self.movement,
            &snap,
            &crate::config::VISUALS_MMO,
            &mut self.path,
        );
        for unit in 0..self.sorties.units() {
            self.sorties
                .judge(
                    unit,
                    &snap,
                    &self.atlas,
                    &self.targets,
                    &mut self.movement,
                    &ocfg,
                    &self.config.breaker,
                    &SCOUT_MMO,
                    &mcfg,
                    &mut commit,
                )
                .expect("judge");
        }
        let whole_now = snap
            .rooms
            .row_of(target)
            .and_then(|r| snap.rooms.sortie_reads().get(r))
            .is_some_and(|r| r.read && r.whole);
        let reads = self.sorties.reads(&ocfg).to_vec();
        self.read = reads.iter().find(|r| r.0 == target).map(|&(_, whole)| {
            assert_eq!(
                self.sorties.towerless().contains(&target),
                !whole,
                "a breaker's read that is not whole leaves the towers out"
            );
            let ids = self
                .sorties
                .read_ids()
                .iter()
                .filter(|(r, _)| *r == target)
                .map(|&(_, k)| k)
                .collect();
            (whole, ids)
        });
        // The engine.
        let mut issued = Vec::new();
        let mut act = ActLog::default();
        self.buffer.issue(&mut act, |issue| {
            issued.push(issue.intent);
            Some(Outcome::Ok)
        });
        let dismantle = self.dismantle();
        let weight = u32::try_from(self.body.iter().filter(|p| p.part != Part::Move).count())
            .expect("small");
        let moves = u32::try_from(self.body.iter().filter(|p| p.part == Part::Move).count())
            .expect("small");
        let held = self.held;
        if let Some((at, fatigue)) = self.breaker.as_mut() {
            for intent in &issued {
                match *intent {
                    CreepIntent::Dismantle { .. } => {
                        let hits = self.spawn.expect("a dismantle hits the spawn");
                        assert!(
                            Tile::of(*at).range(Tile::new(SPAWN.0, SPAWN.1).expect("tile")) <= 1,
                            "a dismantle within range 1 (V593)"
                        );
                        self.spawn = hits.checked_sub(dismantle).filter(|&h| h > 0);
                    }
                    CreepIntent::Move { .. } if held => {
                        assert_eq!(*fatigue, 0, "no step while tired");
                    }
                    CreepIntent::Move { direction } => {
                        assert_eq!(*fatigue, 0, "no step while tired");
                        let to = Tile::of(*at).step(direction).expect("in the room");
                        *at = pos(at.room_name(), to.x(), to.y());
                        *fatigue = weight * MOVE_COST_PLAIN;
                    }
                    other => panic!("a breaker orders only dismantle and move: {other:?}"),
                }
            }
            *fatigue = fatigue.saturating_sub(moves * MOVE_POWER);
            let t = Tile::of(*at);
            if let Some(side) = t.side() {
                let next = at
                    .room_name()
                    .checked_add(side.room_offset())
                    .expect("room");
                let across = t.across().expect("an edge tile");
                *at = pos(next, across.x(), across.y());
            }
        }
        self.log.push((self.time, issued.clone(), whole_now));
        self.time += 1;
        issued
    }

    /// The breaker's dismantle a tick: `DISMANTLE_POWER` a WORK part, unboosted.
    fn dismantle(&self) -> u32 {
        DISMANTLE_POWER
            * u32::try_from(self.body.iter().filter(|p| p.part == Part::Work).count())
                .expect("small")
    }

    /// A launch attempt at this tick, with `breaker` and a bucket of `bucket`.
    fn launch(&mut self, breaker: BreakerConfig, bucket: u32) {
        let snap = self.snapshot(bucket);
        let ocfg = self.config.offense;
        self.budget_begin(&snap);
        self.sorties.begin(&snap, &ocfg);
        let mut commit = Commit::default();
        self.sorties.launch(
            &snap,
            &mut self.budget,
            &self.targets,
            &self.atlas,
            &self.labs,
            &mut self.movement,
            &ocfg,
            &NUKES_MMO,
            &breaker,
            &SCOUT_MMO,
            &MOVEMENT_MMO,
            &mut commit,
        );
    }

    fn phase(&self) -> Option<Phase> {
        self.sorties.list().first().map(|s| s.phase)
    }
}

/// A world with a breaker launched at `TARGET`: the cooldown over at once, the plan's body ready
/// to stand at the rally.
fn launched() -> World {
    let mut w = World::new(3_000_000);
    let cfg = BreakerConfig {
        cooldown_ticks: 0,
        ..BREAKER_MMO
    };
    w.config.breaker = cfg;
    w.launch(cfg, 10_000);
    assert_eq!(w.sorties.last_breaker_refusal, None);
    let s = w.sorties.list().first().expect("a breaker's sortie");
    let p = s.breaker.as_ref().and_then(|b| b.plan).expect("its plan");
    w.body = p
        .body
        .parts()
        .iter()
        .map(|&part| BodyPartRead { part, boost: None })
        .collect();
    assert!(p.loads().next().is_none(), "no tower: no boost");
    w.death = w.time + CREEP_LIFE_TIME;
    w.breaker = Some((s.rally.expect("a rally"), 0));
    w.time += 1;
    w
}

/// SPEC §4b's launch: "a configurable cooldown ..., a max of one active breaker per target room,
/// and a global cap. It is gated on energy reserves, boost stock, and a healthy bucket." The
/// cooldown runs from the global's first tick; the cap and the one sortie a target room hold; the
/// budget's bucket gate and the plan's energy refuse; `breaker.max_active` at 0 is off.
#[test]
fn a_breaker_launches_within_its_cap_cooldown_and_gates() {
    let target = room(TARGET);
    let ocfg = ocfg();
    let mut w = World::new(3_000_000);
    let t0 = w.time;
    // The global's first tick starts the cooldown.
    w.launch(BREAKER_MMO, 10_000);
    assert_eq!(
        w.sorties.last_refusal,
        Some(NoLaunch::Full),
        "no squad allowed"
    );
    assert_eq!(
        w.sorties.last_breaker_refusal,
        Some(NoLaunch::Cooldown(t0 + BREAKER_MMO.cooldown_ticks))
    );
    assert!(w.sorties.list().is_empty());
    // A low bucket: the budget refuses (ADR-053's `offense.bucket_min`).
    w.time = t0 + BREAKER_MMO.cooldown_ticks;
    w.launch(BREAKER_MMO, ocfg.bucket_min - 1);
    assert_eq!(
        w.sorties.last_breaker_refusal,
        Some(NoLaunch::Budget(
            target,
            Refusal::Bucket {
                bucket: ocfg.bucket_min - 1,
                min: ocfg.bucket_min
            }
        ))
    );
    // A healthy bucket: one breaker, the plan's body and energy.
    w.time += ocfg.launch_ticks;
    w.launch(BREAKER_MMO, 10_000);
    assert_eq!(w.sorties.last_breaker_refusal, None);
    let s = w.sorties.list().first().expect("launched");
    assert_eq!(
        (s.shape, s.phase, s.wanted, s.target),
        (Shape::Breaker, Phase::Stage, 1, target)
    );
    let p = s.breaker.as_ref().and_then(|b| b.plan).expect("a plan");
    assert_eq!(s.record.charged, p.energy);
    assert!(w.sorties.events().iter().any(|e| matches!(
        e,
        SortieEvent::Launched { shape: Shape::Breaker, energy, .. } if *energy == p.energy
    )));
    let launched_at = w.time;
    // The cap.
    w.time += ocfg.launch_ticks;
    w.launch(BREAKER_MMO, 10_000);
    assert_eq!(w.sorties.last_breaker_refusal, Some(NoLaunch::BreakersFull));
    // A higher cap: the cooldown since the launch, then the one target is held.
    let two = BreakerConfig {
        max_active: 2,
        ..BREAKER_MMO
    };
    w.time += ocfg.launch_ticks;
    w.launch(two, 10_000);
    assert_eq!(
        w.sorties.last_breaker_refusal,
        Some(NoLaunch::Cooldown(launched_at + BREAKER_MMO.cooldown_ticks))
    );
    w.time = launched_at + BREAKER_MMO.cooldown_ticks;
    w.launch(two, 10_000);
    assert_eq!(w.sorties.last_breaker_refusal, Some(NoLaunch::NoTarget));
    assert_eq!(w.sorties.list().len(), 1);
    // Off.
    w.time += ocfg.launch_ticks;
    w.launch(
        BreakerConfig {
            max_active: 0,
            ..BREAKER_MMO
        },
        10_000,
    );
    assert_eq!(w.sorties.last_breaker_refusal, Some(NoLaunch::BreakersOff));

    // A balance below any breaker's cost (one WORK and one MOVE part): the budget's gates before
    // the plan pass, and no plan fits the energy.
    let mut poor = World::new(3_000_000);
    let free = BreakerConfig {
        cooldown_ticks: 0,
        ..BREAKER_MMO
    };
    let snap = poor.snapshot(10_000);
    poor.budget_begin(&snap);
    let allowance = u64::from(Part::Work.cost() + Part::Move.cost() - 1);
    let income = (allowance * 100).div_ceil(u64::from(ocfg.income_pct.clamp(1, 100)));
    poor.budget.set_income(room(HOME), income, &ocfg);
    poor.sorties.begin(&snap, &ocfg);
    let mut commit = Commit::default();
    poor.sorties.launch(
        &snap,
        &mut poor.budget,
        &poor.targets,
        &poor.atlas,
        &poor.labs,
        &mut poor.movement,
        &ocfg,
        &NUKES_MMO,
        &free,
        &SCOUT_MMO,
        &MOVEMENT_MMO,
        &mut commit,
    );
    assert_eq!(
        poor.sorties.last_breaker_refusal,
        Some(NoLaunch::Plan(target, NoPlan::Energy))
    );
    // Offense off: no attempt.
    let mut off = World::new(3_000_000);
    off.config.offense.enabled = false;
    let snap = off.snapshot(10_000);
    off.sorties.begin(&snap, &off.config.offense);
    off.sorties.launch(
        &snap,
        &mut off.budget,
        &off.targets,
        &off.atlas,
        &off.labs,
        &mut off.movement,
        &off.config.offense,
        &NUKES_MMO,
        &free,
        &SCOUT_MMO,
        &MOVEMENT_MMO,
        &mut commit,
    );
    assert_eq!(off.sorties.last_breaker_refusal, Some(NoLaunch::Off));
}

/// The approach (ADR-065): out at its rally, the breaker waits for its judgment after the boosts
/// (`Sorties::judge`, which runs after the work), which holds (its plan's); then it goes in, and
/// the room is read whole from then on. Entering a room an armed defender holds, it turns back
/// (`Abort::Defended`) and orders nothing there.
#[test]
fn a_breaker_turns_back_from_an_armed_defender() {
    let mut w = launched();
    w.tick();
    assert_eq!(w.phase(), Some(Phase::Approach));
    let s = w.sorties.list().first().expect("sortie");
    assert_eq!(s.breaker.as_ref().and_then(|b| b.ready), Some(Ok(())));
    assert!(w.read.is_none(), "not going in before its judgment");
    w.tick();
    assert!(
        w.read.as_ref().is_some_and(|(whole, _)| *whole),
        "judged ready and past its rally, its room is read whole"
    );
    w.breaker = Some((pos(room(TARGET), ENTRY.0, ENTRY.1), 0));
    w.defender = true;
    let issued = w.tick();
    assert!(w.sorties.events().iter().any(|e| matches!(
        e,
        SortieEvent::Aborted {
            why: Abort::Defended,
            ..
        }
    )));
    assert_eq!(w.phase(), Some(Phase::Leave));
    assert!(
        !issued
            .iter()
            .any(|i| matches!(i, CreepIntent::Dismantle { .. })),
        "no strike"
    );
}

/// The fight (ADR-063, ADR-064, ADR-065): from the edge tile it entered by, the breaker steps off
/// at once, walks to its post next to the spawn, and dismantles it, one `dismantle` and at most
/// one step a tick; between whole reads, the spawn is read by id. The spawn falls after
/// `ceil(hits / dismantle)` strikes and counts as destroyed at its build cost; with no economy
/// structure left the sortie leaves, and the breaker walks out back along the tiles it came by.
#[test]
fn a_breaker_dismantles_its_target_and_walks_out_the_way_it_came() {
    let mut w = launched();
    // A tick at the rally for its judgment after the boosts, one to go in.
    w.tick();
    w.tick();
    let target = room(TARGET);
    let hits = 3 * w.dismantle() - 1;
    w.spawn = Some(hits);
    w.breaker = Some((pos(target, ENTRY.0, ENTRY.1), 0));
    let first = w.tick();
    assert_eq!(w.phase(), Some(Phase::Breach));
    assert!(
        first.iter().any(|i| matches!(i, CreepIntent::Move { .. })),
        "it steps off the edge on its first tick (V151)"
    );
    let mut strikes = 0;
    let mut partial_with_spawn = false;
    // Every tile it stood on in the room, in order, and the one it struck from.
    let mut path = vec![Tile::new(ENTRY.0, ENTRY.1).expect("tile")];
    path.extend(w.breaker.map(|(p, _)| Tile::of(p)));
    let mut post = None;
    while w.breaker.is_some_and(|(p, _)| p.room_name() == target) {
        assert!(w.time < 3_000_000 + 300, "it leaves the room");
        let before = w.breaker.map(|(p, _)| Tile::of(p));
        let issued = w.tick();
        let dismantles = issued
            .iter()
            .filter(|i| matches!(i, CreepIntent::Dismantle { .. }))
            .count();
        let moves = issued
            .iter()
            .filter(|i| matches!(i, CreepIntent::Move { .. }))
            .count();
        assert!(dismantles <= 1 && moves <= 1, "{issued:?}");
        if dismantles > 0 {
            strikes += 1;
            post = before;
            if w.log.last().is_some_and(|(_, _, whole)| !*whole) {
                partial_with_spawn = true;
            }
        }
        if let Some((p, _)) = w.breaker
            && p.room_name() == target
            && path.last() != Some(&Tile::of(p))
        {
            path.push(Tile::of(p));
        }
    }
    assert_eq!(w.phase(), Some(Phase::Leave));
    assert_eq!(strikes, hits.div_ceil(w.dismantle()) as usize);
    assert!(w.spawn.is_none());
    assert!(
        partial_with_spawn,
        "struck on a read that is not whole, by id"
    );
    let s = w.sorties.list().first().expect("sortie");
    assert_eq!(s.record.destroyed, 1);
    assert_eq!(
        s.record.value,
        u64::from(StructureType::Spawn.construction_cost().expect("cost"))
    );
    assert_eq!(s.breaker.as_ref().map(|b| b.kills()), Some(1));
    // Out back along the tiles it came by: the way in to its post, then the same tiles back. The
    // step onto the entry's edge tile moves it to the home at once (V151).
    let post = post.expect("a post");
    let at_post = path.iter().position(|&t| t == post).expect("on its path");
    let (walk_in, walk_out) = path.split_at(at_post + 1);
    let mut expected: Vec<Tile> = walk_in.iter().rev().skip(1).copied().collect();
    expected.pop();
    let xy = |t: &Tile| (t.x(), t.y());
    assert_eq!(
        walk_out,
        expected.as_slice(),
        "back along its trail: {:?}",
        path.iter().map(xy).collect::<Vec<_>>()
    );
    assert_eq!(
        w.breaker.map(|(p, _)| p.room_name()),
        Some(room(HOME)),
        "out by the edge it entered by"
    );
}

/// A power creep in the room at the breaker's entry (ADR-065, ADR-061's contract: its plan counts
/// only towers) turns it back, as an armed defender does.
#[test]
fn a_power_creep_at_entry_turns_it_back() {
    let mut w = launched();
    w.tick();
    w.tick();
    w.power_creeps = true;
    w.breaker = Some((pos(room(TARGET), ENTRY.0, ENTRY.1), 0));
    let issued = w.tick();
    assert!(w.sorties.events().iter().any(|e| matches!(
        e,
        SortieEvent::Aborted {
            why: Abort::Defended,
            ..
        }
    )));
    assert_eq!(w.phase(), Some(Phase::Leave));
    assert!(
        !issued
            .iter()
            .any(|i| matches!(i, CreepIntent::Dismantle { .. }))
    );
}

/// With the ally list not trusted (not loaded yet, combat.md: the list is checked before every
/// strike), a breaker in its target room walks its way but sends no `dismantle`: the spawn keeps
/// its hits and nothing counts as destroyed.
#[test]
fn an_untrusted_ally_list_sends_no_dismantle() {
    let mut w = launched();
    w.tick();
    w.tick();
    let target = room(TARGET);
    let hits = 3 * w.dismantle();
    w.spawn = Some(hits);
    w.trusted = false;
    w.breaker = Some((pos(target, ENTRY.0, ENTRY.1), 0));
    let mut steps = 0;
    for _ in 0..40 {
        let issued = w.tick();
        assert!(
            !issued
                .iter()
                .any(|i| matches!(i, CreepIntent::Dismantle { .. })),
            "no strike while the list is not trusted"
        );
        steps += issued
            .iter()
            .filter(|i| matches!(i, CreepIntent::Move { .. }))
            .count();
    }
    assert!(steps > 0, "it still walks its way");
    assert_eq!(w.spawn, Some(hits));
    let s = w.sorties.list().first().expect("sortie");
    assert_eq!(s.record.destroyed, 0);
}

/// The walk out (ADR-065, the hot-path review): a breaker whose steps out leave it where it stood
/// (a creep on its way) orders `breaker.stuck_ticks` of them in a row, then gives the way up to
/// the movement's walk home, with no more raw steps.
#[test]
fn a_breaker_held_on_its_way_out_gives_it_up() {
    let mut w = launched();
    // A tick at the rally for its judgment after the boosts, one to go in.
    w.tick();
    w.tick();
    let target = room(TARGET);
    w.spawn = Some(w.dismantle());
    w.breaker = Some((pos(target, ENTRY.0, ENTRY.1), 0));
    while w.phase() != Some(Phase::Leave) {
        assert!(w.time < 3_000_000 + 300, "it leaves once the spawn falls");
        w.tick();
    }
    assert!(
        w.breaker.is_some_and(|(p, _)| p.room_name() == target),
        "still in the room"
    );
    w.held = true;
    let stuck = w.config.breaker.stuck_ticks;
    let mut steps = 0;
    for _ in 0..stuck * 4 + 10 {
        steps += w
            .tick()
            .iter()
            .filter(|i| matches!(i, CreepIntent::Move { .. }))
            .count();
    }
    assert_eq!(
        steps, stuck as usize,
        "{stuck} steps out, then the movement's"
    );
    assert!(w.breaker.is_some_and(|(p, _)| p.room_name() == target));
}

/// The combat log (P12): in the room, the breach's first plan logs its target, the spawn, once;
/// its fall logs once, with the spawn's tile; the way out shows the tiles left to walk, to the
/// edge tile it entered by; and the
/// breaker gone from the game (not recycled) logs one member lost with none left.
#[test]
fn a_breaker_logs_its_target_its_fall_and_its_loss() {
    let mut w = launched();
    w.tick();
    w.tick();
    let target = room(TARGET);
    w.spawn = Some(w.dismantle());
    w.breaker = Some((pos(target, ENTRY.0, ENTRY.1), 0));
    let spawn = Tile::new(SPAWN.0, SPAWN.1).expect("tile");
    let mut aims = 0;
    let mut falls = Vec::new();
    while w.phase() != Some(Phase::Leave) {
        assert!(w.time < 3_000_000 + 300, "it leaves once the spawn falls");
        w.tick();
        for e in w.sorties.events() {
            match *e {
                SortieEvent::Strikes {
                    kind, at, breaker, ..
                } => {
                    assert_eq!((kind, at, breaker), (StructureType::Spawn, spawn, true));
                    aims += 1;
                }
                SortieEvent::Fell { kind, at, .. } => falls.push((kind, at)),
                _ => {}
            }
        }
    }
    assert_eq!(aims, 1, "one target, logged once");
    assert_eq!(falls, vec![(StructureType::Spawn, spawn)]);
    // Leaving: its way out, next tile first, ends on the edge tile it came in by.
    w.tick();
    let s = w.sorties.list().first().expect("sortie");
    let out = s
        .breaker
        .as_ref()
        .map(|b| b.way_out().to_vec())
        .expect("a breaker");
    assert_eq!(
        out.last(),
        Some(&Tile::new(ENTRY.0, ENTRY.1).expect("tile")),
        "{out:?}"
    );
    // The tile it stepped to stays first until the next tick's step (`breaker_step_out`), so the
    // first tile is the one it stands on or the next one.
    let at = w.breaker.map(|(p, _)| Tile::of(p)).expect("in the room");
    assert!(out.first().is_some_and(|t| t.range(at) <= 1), "{out:?}");
    assert_eq!(s.members().count(), 1);
    // It dies.
    w.breaker = None;
    w.tick();
    let lost: Vec<_> = w
        .sorties
        .events()
        .iter()
        .filter_map(|e| match *e {
            SortieEvent::Lost { lost, left, .. } => Some((lost, left)),
            _ => None,
        })
        .collect();
    assert_eq!(lost, vec![(1, 0)]);
}

/// The overlay (P12's `visuals`): walking to its rally, the breaker shows its label and its path
/// ahead on its field; in its target room, its target's square on the spawn with its kind, its
/// post's ring, the spawn numbered 1 (the only structure that must fall), and its way from its
/// tile to the post; nothing for a squad's strike.
#[test]
fn a_breaker_sortie_is_drawn() {
    use crate::visuals::{CircleInk, Point, PolyInk, RectInk, TextInk};
    let mut w = launched();
    // The glue's cache policy (fields kept), which this world leaves at the default (none kept).
    w.movement
        .set_cache(&MOVEMENT_MMO, &crate::config::CACHE_MMO);
    w.tick();
    let (at, _) = w.breaker.expect("a breaker");
    let text = |w: &World, r: RoomName| -> String {
        w.canvas
            .rooms()
            .find(|(n, _)| *n == r)
            .map(|(_, s)| s.to_owned())
            .unwrap_or_default()
    };
    let home_text = text(&w, at.room_name());
    let circle = format!(
        r#"{{"t":"c","x":{},"y":{},"s":{}}}"#,
        at.x().u8(),
        at.y().u8(),
        CircleInk::Breaker.style()
    );
    assert!(home_text.contains(&circle), "{home_text}");
    assert!(
        home_text.contains(&format!(r#""text":"{HOME} > {TARGET}: approach""#)),
        "{home_text}"
    );
    assert!(
        !home_text.contains(PolyInk::Path.style()),
        "at its rally it has arrived: no path"
    );
    let target = room(TARGET);
    // Judged ready, it walks on toward its target on a move request: its path ahead starts on its
    // tile.
    w.tick();
    let home_text = text(&w, at.room_name());
    assert!(
        home_text.contains(&format!(
            r#"{{"t":"p","points":[[{},{}],"#,
            at.x().u8(),
            at.y().u8()
        )) && home_text.contains(PolyInk::Path.style()),
        "{home_text}"
    );
    w.spawn = Some(3 * w.dismantle());
    w.breaker = Some((pos(target, ENTRY.0, ENTRY.1), 0));
    w.tick();
    // Drawn from the snapshot, before the engine moves it.
    let (drawn_at, _) = w.breaker.expect("in the room");
    w.tick();
    assert_eq!(w.phase(), Some(Phase::Breach));
    let room_text = text(&w, target);
    let spawn = Point::tile(Tile::new(SPAWN.0, SPAWN.1).expect("tile"));
    let square = format!(
        r#"{{"t":"r","x":{},"y":{},"w":1,"h":1,"s":{}}}"#,
        f64::from(spawn.x - 5) / 10.0,
        f64::from(spawn.y - 5) / 10.0,
        RectInk::Target.style()
    );
    assert!(room_text.contains(&square), "{room_text}");
    assert!(room_text.contains(r#""text":"spawn""#), "{room_text}");
    assert!(
        room_text.contains(&format!(
            r#"{{"t":"t","text":"1","x":{},"y":{},"s":{}}}"#,
            SPAWN.0,
            f64::from(spawn.y + 2) / 10.0,
            TextInk::Order.style()
        )),
        "{room_text}"
    );
    let s = w.sorties.list().first().expect("sortie");
    let b = s.breaker.as_deref().expect("a breaker");
    let a = b.breach().aim().expect("an aim");
    let post = Point::tile(a.post);
    assert!(
        room_text.contains(&format!(
            r#"{{"t":"c","x":{},"y":{},"s":{}}}"#,
            post.x / 10,
            post.y / 10,
            CircleInk::Ring.style()
        )),
        "{room_text}"
    );
    if !b.breach().way_left().is_empty() {
        assert!(
            room_text.contains(&format!(
                r#"{{"t":"p","points":[[{},{}],"#,
                drawn_at.x().u8(),
                drawn_at.y().u8()
            )) && room_text.contains(PolyInk::Way.style()),
            "{room_text}"
        );
    }
    assert!(!room_text.contains(RectInk::Strike.style()));
    assert_eq!(w.canvas.dropped(), 0);
}

/// The entry check (ADR-065, the hot-path review): a breaker that stands in its target room with
/// no whole read of it is not formed, so no unread room passes the check for armed defenders; on
/// the next tick in the room, with the room read whole, it goes in.
#[test]
fn a_breaker_goes_in_only_on_a_whole_read() {
    let mut w = launched();
    // A tick at the rally for its judgment after the boosts, one to go in.
    w.tick();
    w.tick();
    let target = room(TARGET);
    w.read = None;
    w.breaker = Some((pos(target, ENTRY.0, ENTRY.1), 0));
    w.tick();
    assert_eq!(w.phase(), Some(Phase::Approach), "no read: not in yet");
    assert!(
        w.read.as_ref().is_some_and(|(whole, _)| *whole),
        "the next read is whole"
    );
    // The edge took it back across (V151); it returns.
    w.breaker = Some((pos(target, ENTRY.0, ENTRY.1), 0));
    w.tick();
    assert_eq!(w.phase(), Some(Phase::Breach));
}

/// The user's "Rebuild, finish, leave" (ADR-065): after a reset, a breaker standing in its target
/// room is rebuilt as a breaker's sortie in its fight, holds until its room is read whole, then
/// plans and goes on.
#[test]
fn a_breaker_in_its_target_room_is_rebuilt_and_goes_on() {
    let mut w = World::new(3_000_000);
    let target = room(TARGET);
    w.body = [Part::Work, Part::Work, Part::Move, Part::Move]
        .into_iter()
        .map(|part| BodyPartRead { part, boost: None })
        .collect();
    w.death = w.time + CREEP_LIFE_TIME / 2;
    w.spawn = Some(rustedscreep_consts::SPAWN_HITS);
    w.breaker = Some((pos(target, 3, 25), 0));
    let first = w.tick();
    assert!(w.sorties.events().iter().any(|e| matches!(
        e,
        SortieEvent::Rebuilt {
            phase: Phase::Breach,
            members: 1,
            ..
        }
    )));
    let s = w.sorties.list().first().expect("rebuilt");
    assert_eq!((s.shape, s.phase), (Shape::Breaker, Phase::Breach));
    assert!(first.is_empty(), "no read yet: it holds");
    assert!(
        w.read.as_ref().is_some_and(|(whole, _)| *whole),
        "it asks for a whole read"
    );
    let next = w.tick();
    assert!(
        next.iter().any(|i| matches!(i, CreepIntent::Move { .. })),
        "it walks to its post: {next:?}"
    );
}

/// SPEC §4b's telemetry (P11.6, ADR-066): when the breaker's sortie ends, its report holds what its
/// body cost, the launch's plan, the strikes, their dismantle and the hits they took off as read,
/// the first kill, and what fell, with its end. The test world has no spawn at home to recycle the
/// breaker, so its disappearance there counts as a death.
#[test]
fn a_breaker_sortie_ends_with_its_report() {
    let mut w = launched();
    let plan = w
        .sorties
        .list()
        .first()
        .and_then(|s| s.breaker.as_ref())
        .and_then(|b| b.plan)
        .expect("its plan");
    w.tick();
    w.tick();
    let target = room(TARGET);
    let needed = 3;
    let hits = needed * w.dismantle() - 1;
    w.spawn = Some(hits);
    w.breaker = Some((pos(target, ENTRY.0, ENTRY.1), 0));
    let entered = w.time;
    while w.breaker.is_some_and(|(p, _)| p.room_name() == target) {
        assert!(w.time < 3_000_000 + 300, "it leaves the room");
        w.tick();
    }
    assert_eq!(w.phase(), Some(Phase::Leave));
    assert!(w.sorties.reports().is_empty(), "no report before it ends");
    w.breaker = None;
    let ended = w.time;
    w.tick();
    assert!(w.sorties.list().is_empty());
    let [r] = w.sorties.reports() else {
        panic!("one report: {:?}", w.sorties.reports());
    };
    assert_eq!((r.home, r.target), (room(HOME), target));
    assert_eq!((r.end, r.died, r.ended), (End::Cleared, true, ended));
    let spend = Spend::of_body(&w.body);
    assert_eq!(r.spend, Some(spend));
    let parts: u32 = plan.body.parts().iter().map(|p| p.cost()).sum();
    assert_eq!((spend.energy, spend.compounds), (parts, 0), "no boost");
    assert_eq!(r.plan, Some(Planned::of(&plan)));
    let f = r.fight.expect("it fought");
    assert_eq!(f.entered, entered);
    assert_eq!(f.strikes, needed);
    assert_eq!(f.dealt, needed * w.dismantle());
    assert_eq!(f.taken_off, hits, "no repair: every hit it had");
    let (ticks, strikes) = f.first_kill.expect("its first kill");
    assert_eq!(strikes, needed);
    assert!(ticks >= needed && ticks < f.ticks, "{f:?}");
    assert_eq!((f.hits_in, f.hits), (f.hits_in, f.hits_in), "no fire");
    assert_eq!(f.barriers, 0);
    assert_eq!(r.kills, 1);
    assert_eq!(
        r.value,
        StructureType::Spawn.construction_cost().expect("cost")
    );
}

/// ADR-065's audit L5, closed by P11.6 (ADR-066): a breaker whose rules make it leave on the tick its
/// strike fells the target (here its TOUGH part's hits are gone, ADR-064's first rules) has that
/// strike settled by one read of the target by id on the next tick, so the kill counts; nothing
/// more is read on the way out.
#[test]
fn a_kill_on_the_tick_it_leaves_is_counted() {
    let mut w = launched();
    // A TOUGH part in front (ADR-061's body order), in place of its first WORK part (the body may
    // have every part `MAX_CREEP_SIZE` allows).
    assert_eq!(w.body.first().map(|p| p.part), Some(Part::Work));
    w.body[0] = BodyPartRead {
        part: Part::Tough,
        boost: None,
    };
    let whole = u32::try_from(w.body.len()).expect("small") * BODYPART_HITS;
    w.tick();
    w.tick();
    let target = room(TARGET);
    let needed = 3;
    w.spawn = Some(needed * w.dismantle() - 1);
    w.breaker = Some((pos(target, ENTRY.0, ENTRY.1), 0));
    w.tick();
    let mut strikes = 0;
    while strikes + 1 < needed {
        assert!(w.time < 3_000_000 + 300, "it reaches its post");
        let issued = w.tick();
        strikes += issued
            .iter()
            .filter(|i| matches!(i, CreepIntent::Dismantle { .. }))
            .count() as u32;
    }
    // Its TOUGH part's hits are gone as it strikes the last time.
    w.own_hits = Some(whole - BODYPART_HITS);
    let issued = w.tick();
    assert!(
        issued
            .iter()
            .any(|i| matches!(i, CreepIntent::Dismantle { .. }))
    );
    assert!(w.spawn.is_none(), "the last strike felled it");
    assert_eq!(w.phase(), Some(Phase::Leave));
    let s = w.sorties.list().first().expect("sortie");
    assert_eq!(s.abort, Some(Abort::Breaker(BreakerWhy::ToughGone)));
    assert_eq!(s.record.destroyed, 0, "not seen to fall yet");
    assert_eq!(
        w.read,
        Some((false, vec![ObjectKey(SPAWN_KEY)])),
        "one read of what it struck, by id, without the towers"
    );
    w.tick();
    let s = w.sorties.list().first().expect("sortie");
    assert_eq!(s.record.destroyed, 1, "the kill counts");
    assert_eq!(
        s.record.value,
        u64::from(StructureType::Spawn.construction_cost().expect("cost"))
    );
    let f = s.breaker.as_ref().and_then(|b| b.fight).expect("its fight");
    assert_eq!(f.first_kill.map(|(_, n)| n), Some(needed));
    assert_eq!(f.strikes, needed);
    assert_eq!(w.read, None, "nothing more read on the way out");
    w.breaker = None;
    w.tick();
    let [r] = w.sorties.reports() else {
        panic!("one report");
    };
    assert_eq!(r.end, End::Breaker(BreakerWhy::ToughGone));
    assert_eq!((r.kills, r.fight.map(|f| f.tough)), (1, Some(0)));
}
