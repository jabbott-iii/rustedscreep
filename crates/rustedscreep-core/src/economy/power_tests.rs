//! Tests of power processing (P9.6, ADR-049, `economy::power`). Expected values derive from the
//! constants (`POWER_SPAWN_ENERGY_RATIO`, `POWER_SPAWN_ENERGY_CAPACITY`,
//! `POWER_SPAWN_POWER_CAPACITY`, `CARRY_CAPACITY`, `TERMINAL_CAPACITY`, `CONTROLLER_STRUCTURES`)
//! and the power config. The world below plays the engine's side as V456 to V460 read it: any call
//! the engine would refuse is a model error, and a source hauler is played by `feed`, the energy
//! that reaches the power spawn a tick through the overflow (`economy::Hauling::set_overflows`).

use rustedscreep_consts::{
    CARRY_CAPACITY, ErrorCode, POWER_SPAWN_ENERGY_CAPACITY, POWER_SPAWN_ENERGY_RATIO,
    POWER_SPAWN_POWER_CAPACITY, Part, Position, ROOM_AREA, RoomCoordinate, RoomName,
    SPAWN_ENERGY_CAPACITY, StructureType, TERMINAL_CAPACITY, extension_energy_capacity,
};

use super::labs::hauler_body;
use super::power::Why as PowerWhy;
use super::power::*;
use crate::config::{MOVEMENT_MMO, POWER_MMO, PowerConfig, SPAWN_MMO};
use crate::intents::{CreepIntent, IntentBuffer, Outcome, Target};
use crate::movement::{Footprint, Movement, ShoveCaps, Tile};
use crate::planner::rules::{allowed, earliest_level};
use crate::scheduler::Commit;
use crate::snapshot::{
    Controller, CreepRow, CreepStore, ObjectKey, PowerSpawnState, PowerTerminal, RoomEnergy,
    Snapshot, StructureHandle, StructureStatic, TickContext,
};
use crate::spawning::{Body, BodySpec, Identity, Role, Spawner};

use rustedscreep_consts::ResourceType as R;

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

const HOME: &str = "E2N2";
const SPAWN: (u8, u8) = (30, 30);
const TERMINAL: (u8, u8) = (26, 24);
const POWER_SPAWN: (u8, u8) = (28, 24);

/// The first level that allows a power spawn (`CONTROLLER_STRUCTURES`, V460).
fn power_level() -> u8 {
    earliest_level(StructureType::PowerSpawn, 0).expect("a power spawn is allowed")
}

fn capacity_at(level: u8) -> u32 {
    allowed(StructureType::Spawn, level) * SPAWN_ENERGY_CAPACITY
        + allowed(StructureType::Extension, level) * extension_energy_capacity(u32::from(level))
}

#[derive(Clone, Copy, Debug)]
struct Creep {
    key: u128,
    at: Position,
    carry: u32,
    energy: u32,
    /// Its power.
    other: u32,
    spawning: bool,
}

struct World {
    time: u32,
    level: u8,
    terminal: bool,
    spawn: bool,
    t_power: u32,
    /// Everything else the terminal holds. Unit: units.
    t_rest: u32,
    sp_energy: u32,
    sp_power: u32,
    /// The energy that reaches the power spawn a tick while the overflow lists it, at most what
    /// it wants (a source hauler with a load the controller container has no room for).
    feed: u32,
    /// The account's power (`user.power`, V457, V458).
    account: u32,
    creeps: Vec<Creep>,
    reads: Vec<RoomName>,
    snap: Snapshot,
    movement: Movement,
    spawner: Spawner,
    buffer: IntentBuffer,
    module: Powers,
    cfg: PowerConfig,
    standard: bool,
    spawn_creeps: bool,
    /// What the next calls return: `None` plays the engine.
    refuse: Option<ErrorCode>,
    terminal_handle: Option<StructureHandle>,
    spawn_handle: Option<StructureHandle>,
    /// This tick's overflow delivery (energy), applied at the end of the tick.
    fed: u32,
    /// Ticks a call was applied, and ticks the room was read.
    calls: Vec<u32>,
    read_at: Vec<u32>,
    /// The overflow's want each tick it was set.
    wants: Vec<u32>,
    /// All the energy the overflow brought.
    fed_total: u32,
}

impl World {
    /// The room at the first level that allows a power spawn, with a terminal holding `power` and
    /// a power spawn holding `sp_power` and `sp_energy`.
    fn new(power: u32, sp_power: u32, sp_energy: u32) -> Self {
        let mut w = Self {
            time: 400_000,
            level: power_level(),
            terminal: true,
            spawn: true,
            t_power: power,
            t_rest: 0,
            sp_energy,
            sp_power,
            feed: 0,
            account: 0,
            creeps: Vec::new(),
            reads: Vec::new(),
            snap: Snapshot::default(),
            movement: Movement::default(),
            spawner: Spawner::default(),
            buffer: IntentBuffer::default(),
            module: Powers::default(),
            cfg: POWER_MMO,
            standard: true,
            spawn_creeps: true,
            refuse: None,
            terminal_handle: None,
            spawn_handle: None,
            fed: 0,
            calls: Vec::new(),
            read_at: Vec::new(),
            wants: Vec::new(),
            fed_total: 0,
        };
        // The first tick reads nothing; it asks for the room's read on the next.
        w.tick();
        w
    }

    fn home(&self) -> RoomName {
        room(HOME)
    }

    fn t_free(&self) -> u32 {
        TERMINAL_CAPACITY - self.t_power - self.t_rest
    }

    /// The power the room holds in all: terminal, power spawn and haulers.
    fn total(&self) -> u32 {
        self.t_power + self.sp_power + self.creeps.iter().map(|c| c.other).sum::<u32>()
    }

    fn take_snapshot(&mut self) {
        let home = self.home();
        self.snap
            .begin(TickContext::from_raw(self.time, 20, 500.0, 10_000));
        for c in &self.creeps {
            let r = CreepRow {
                pos: c.at,
                my: true,
                spawning: c.spawning,
                fatigue: 0,
            };
            let id = Identity {
                role: Role::PowerHauler,
                home,
                remote: None,
                serial: c.key as u64,
            };
            let row = self.snap.creeps.len();
            self.snap
                .creeps
                .push_named(ObjectKey(c.key), r, || Some(id))
                .expect("creep");
            if !c.spawning {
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
            self.snap.power.push(home);
            self.read_at.push(self.time);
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
        self.terminal_handle = None;
        if self.terminal {
            let at = pos(home, TERMINAL.0, TERMINAL.1);
            let h = self
                .snap
                .structures
                .push(ObjectKey(12), || {
                    Ok(StructureStatic {
                        kind: StructureType::Terminal,
                        pos: at,
                    })
                })
                .expect("terminal");
            self.terminal_handle = Some(h);
            if read {
                assert!(self.snap.power.set_terminal(PowerTerminal {
                    handle: h,
                    at,
                    power: self.t_power,
                    free: self.t_free(),
                }));
            }
        }
        self.spawn_handle = None;
        if self.spawn {
            let at = pos(home, POWER_SPAWN.0, POWER_SPAWN.1);
            let h = self
                .snap
                .structures
                .push(ObjectKey(13), || {
                    Ok(StructureStatic {
                        kind: StructureType::PowerSpawn,
                        pos: at,
                    })
                })
                .expect("power spawn");
            self.spawn_handle = Some(h);
            if read {
                assert!(self.snap.power.set_spawn(PowerSpawnState {
                    handle: h,
                    at,
                    energy: self.sp_energy,
                    power: self.sp_power,
                }));
            }
        }
        self.snap.finish();
    }

    fn begin(&mut self) {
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
            let blocked: Vec<(Tile, Footprint)> = [SPAWN, TERMINAL, POWER_SPAWN]
                .into_iter()
                .map(|(x, y)| (tile(x, y), Footprint::Blocked))
                .collect();
            self.movement.set_objects(r, blocked);
        }
        self.buffer.begin(&self.snap);
        self.spawner.begin(&self.snap, &SPAWN_MMO);
        self.module.begin(&self.snap);
    }

    fn work(&mut self) {
        let mut commit = Commit::default();
        for u in 0..self.module.units() {
            self.module
                .plan_room(u, &self.snap, &mut self.spawner, &self.cfg, self.standard)
                .expect("plan");
        }
        // The overflow: a source hauler's load reaches the spawn, at most its want (the hauler's
        // claim, `Hauling`), only on a tick the Standard tier runs (a Standard task).
        self.fed = 0;
        let mut delivered = Vec::new();
        for &(r, h, _, want) in self.module.overflows() {
            assert_eq!(
                Some(h),
                self.spawn_handle,
                "the overflow is the power spawn"
            );
            assert!(
                self.standard,
                "an overflow only while the Standard tier runs"
            );
            self.wants.push(want);
            let n = self.feed.min(want);
            if n > 0 {
                self.fed = n;
                delivered.push(r);
            }
        }
        if self.standard && self.module.has_work(&self.snap, &self.cfg) {
            for u in 0..self.module.units() {
                self.module
                    .work_room(
                        u,
                        &self.snap,
                        &mut self.movement,
                        &mut self.buffer,
                        &self.cfg,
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
        self.reads = self
            .module
            .reads(&self.cfg, self.standard, &delivered)
            .to_vec();
    }

    /// The engine's side of the tick (V456 to V459), then the model's spawn.
    fn apply(&mut self) {
        let orders: Vec<_> = self.module.orders().to_vec();
        assert!(orders.len() <= 1, "one call a tick for one power spawn");
        for (i, o) in orders.iter().enumerate() {
            assert_eq!(Some(o.spawn), self.spawn_handle);
            if let Some(code) = self.refuse {
                let _ = self
                    .module
                    .record_process(i, Outcome::Failed(code), &self.cfg);
                continue;
            }
            assert!(
                allowed(StructureType::PowerSpawn, self.level) > 0,
                "below its level (V460)"
            );
            assert!(self.sp_power >= 1, "no power (V456)");
            assert!(
                self.sp_energy >= POWER_SPAWN_ENERGY_RATIO,
                "no energy (V456)"
            );
            self.sp_power -= 1;
            self.sp_energy -= POWER_SPAWN_ENERGY_RATIO;
            self.account += 1;
            self.calls.push(self.time);
            let _ = self.module.record_process(i, Outcome::Ok, &self.cfg);
        }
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
                    assert_eq!(resource, R::Power, "only power");
                    let c = self.creeps[i];
                    let room_left = c.carry * CARRY_CAPACITY - c.other - c.energy;
                    let n = amount.expect("an amount from the terminal");
                    assert!(n <= self.t_power, "more than the terminal holds (V400)");
                    assert!(n <= room_left, "more than the hauler holds (V400)");
                    self.t_power -= n;
                    self.creeps[i].other += n;
                }
                CreepIntent::Transfer {
                    target: Target::Structure(target),
                    resource,
                    amount: None,
                } => {
                    let c = self.creeps[i];
                    let power = resource == R::Power;
                    let carried = if power { c.other } else { c.energy };
                    assert!(carried > 0, "a transfer of nothing");
                    if Some(target) == self.terminal_handle {
                        let n = carried.min(self.t_free());
                        if power {
                            self.t_power += n;
                            self.creeps[i].other -= n;
                        } else {
                            self.t_rest += n;
                            self.creeps[i].energy -= n;
                        }
                    } else {
                        assert_eq!(Some(target), self.spawn_handle, "a power spawn");
                        assert!(power, "the power hauler brings no energy");
                        let room = POWER_SPAWN_POWER_CAPACITY - self.sp_power;
                        assert!(room > 0, "a transfer into a full spawn (V459: ERR_FULL)");
                        let n = carried.min(room);
                        self.sp_power += n;
                        self.creeps[i].other -= n;
                    }
                }
                other => panic!("an intent the power hauler does not make: {other:?}"),
            }
        }
        // The overflow's energy lands after the tick's calls (the transfer clamps, V459).
        self.sp_energy += self.fed;
        self.fed_total += self.fed;
        assert!(
            self.sp_energy <= POWER_SPAWN_ENERGY_CAPACITY,
            "past the spawn's energy capacity: {}",
            self.sp_energy
        );
        if self.spawn_creeps {
            for (role, body, _) in self.requests() {
                assert_eq!(role, Role::PowerHauler);
                let key = 1000 + self.creeps.len() as u128;
                self.creeps.push(Creep {
                    key,
                    at: pos(self.home(), SPAWN.0 + 1, SPAWN.1),
                    carry: body.count(Part::Carry) as u32,
                    energy: 0,
                    other: 0,
                    spawning: false,
                });
            }
        }
    }

    fn tick(&mut self) {
        self.begin();
        self.work();
        self.apply();
        self.time += 1;
    }

    fn requests(&self) -> Vec<(Role, Body, u8)> {
        (0..self.spawner.stats().requests)
            .filter_map(|i| self.spawner.request_at(i))
            .map(|r| {
                let BodySpec::Exact(b) = r.body else {
                    panic!("the power hauler's body is exact");
                };
                (r.role, b, r.priority)
            })
            .collect()
    }

    fn room(&self) -> &PowerRoom {
        self.module.rooms().first().expect("the room")
    }

    /// Ticks until `done` holds, at most `limit`; panics past it.
    fn run_until(&mut self, limit: u32, done: impl Fn(&Self) -> bool) {
        for _ in 0..limit {
            if done(self) {
                return;
            }
            self.tick();
        }
        panic!("not done in {limit} ticks: {:?}", self.room().why);
    }
}

/// A room whose terminal holds power and whose power spawn gets more than a call's energy a tick
/// processes it all, one call a tick: one power hauler at `PRIORITY_POWER_HAULER`, each load at
/// most a full spawn's (`POWER_SPAWN_POWER_CAPACITY`) and only into room for it, every call with
/// its power and energy at hand (the world panics otherwise), the account's power up by the power
/// held, `POWER_SPAWN_ENERGY_RATIO` energy a call, and the job ending out of power.
#[test]
fn a_room_processes_its_terminals_power_as_the_energy_comes() {
    let start = 2 * POWER_SPAWN_POWER_CAPACITY + POWER_SPAWN_POWER_CAPACITY / 2;
    let mut w = World::new(start, 0, 0);
    w.feed = POWER_SPAWN_ENERGY_RATIO + POWER_SPAWN_ENERGY_RATIO / 5;
    w.run_until(5, |w| w.room().active);
    assert_eq!(w.room().why, PowerWhy::Processing);
    let reqs = w.requests();
    assert!(
        reqs.iter()
            .all(|&(role, _, p)| role == Role::PowerHauler && p == PRIORITY_POWER_HAULER),
        "{reqs:?}"
    );
    w.run_until(10 * start, |w| w.total() == 0);
    assert_eq!(w.account, start, "every unit processed once");
    assert_eq!(w.calls.len() as u32, start);
    for pair in w.calls.windows(2) {
        assert!(pair[1] > pair[0], "one call a tick: {pair:?}");
    }
    assert_eq!(w.room().stats.refused, 0);
    assert_eq!(w.room().stats.requests, 1, "one hauler");
    // Three loads: two whole ones and the rest, each into a spawn with room for it.
    assert_eq!(w.room().stats.withdraws, 3);
    w.run_until(3 * POWER_MMO.read_ticks, |w| !w.room().active);
    assert_eq!(w.room().why, PowerWhy::Idle);
}

/// With less than a call's energy a tick, the energy sets the pace: every call has its energy (the
/// world panics otherwise), the overflow never wants more than the power on hand can use
/// (`held × POWER_SPAWN_ENERGY_RATIO` less the spawn's energy, and at most its room), so all it
/// ever brings is what the power needs, and once the power is gone no more comes.
#[test]
fn the_energy_sets_the_pace_and_no_more_comes_than_the_power_uses() {
    let power = POWER_SPAWN_POWER_CAPACITY / 5;
    let mut w = World::new(power, 0, 0);
    w.feed = POWER_SPAWN_ENERGY_RATIO / 5;
    let need = power * POWER_SPAWN_ENERGY_RATIO;
    w.run_until(2 * need / w.feed + 200, |w| w.total() == 0);
    assert_eq!(w.account, power);
    assert_eq!(w.fed_total, need, "no energy beyond what the power uses");
    for &want in &w.wants {
        assert!(
            want <= need && want <= POWER_SPAWN_ENERGY_CAPACITY,
            "{want}"
        );
    }
    // Spread out: about one call every RATIO / feed ticks.
    let span = w.calls.last().expect("calls") - w.calls.first().expect("calls");
    assert!(
        span >= (power - 1) * (POWER_SPAWN_ENERGY_RATIO / w.feed) - POWER_SPAWN_ENERGY_RATIO,
        "{span}"
    );
    let before = w.wants.len();
    for _ in 0..POWER_MMO.read_ticks + 2 {
        w.tick();
    }
    assert_eq!(w.wants.len(), before, "no overflow with no power left");
    assert_eq!(w.room().stats.refused, 0);
}

/// A spawn that holds both processes them with no read between the cadence's: one call a tick
/// from the local model, as many calls as its power and energy pay for, and no more reads than
/// `power.read_ticks` asks for, since no hauler works and nothing is delivered.
#[test]
fn processing_needs_no_read() {
    let power = POWER_SPAWN_POWER_CAPACITY;
    let energy = POWER_SPAWN_ENERGY_CAPACITY;
    let calls = power.min(energy / POWER_SPAWN_ENERGY_RATIO);
    let mut w = World::new(0, power, energy);
    let ticks = calls + 2 * POWER_MMO.read_ticks;
    for _ in 0..ticks {
        w.tick();
    }
    assert_eq!(w.calls.len() as u32, calls);
    for pair in w.calls.windows(2) {
        assert_eq!(pair[1], pair[0] + 1, "back to back: {pair:?}");
    }
    let reads = w.read_at.len() as u32;
    assert!(
        reads <= ticks / POWER_MMO.read_ticks + 1,
        "{reads} reads in {ticks} ticks"
    );
    assert_eq!(w.room().stats.requests, 0, "no load to carry");
}

/// The hauler is asked for only when the spawn has room for a whole load (or for all the terminal
/// holds), only while the Standard tier runs, only with the level and `power.enabled`, and never
/// twice; it withdraws only what the spawn has room for.
#[test]
fn the_hauler_is_asked_for_only_with_room_for_a_load() {
    let cap = POWER_MMO.hauler_carry * CARRY_CAPACITY;
    assert!(
        cap >= POWER_SPAWN_POWER_CAPACITY,
        "two CARRY parts fill a spawn"
    );
    // Half a spawn of power standing, plenty in the terminal: no room for a whole load.
    let mut w = World::new(10 * cap, POWER_SPAWN_POWER_CAPACITY / 2, 0);
    for _ in 0..20 {
        w.tick();
    }
    assert_eq!(w.room().stats.requests, 0);
    // A little power in the terminal and room for all of it: one hauler, one load of it.
    let little = POWER_SPAWN_POWER_CAPACITY / 4;
    let mut w = World::new(little, POWER_SPAWN_POWER_CAPACITY - little, 0);
    w.run_until(100, |w| {
        w.t_power == 0 && w.creeps.iter().all(|c| c.other == 0)
    });
    assert_eq!(w.room().stats.requests, 1);
    assert_eq!(w.sp_power, POWER_SPAWN_POWER_CAPACITY);
    // Without the Standard tier, or off, or below the level: none.
    for case in 0..3 {
        let mut w = World::new(cap, 0, 0);
        w.spawn_creeps = false;
        match case {
            0 => w.standard = false,
            1 => w.cfg.enabled = false,
            _ => w.level = power_level() - 1,
        }
        for _ in 0..10 {
            w.tick();
        }
        assert_eq!(w.room().stats.requests, 0, "case {case}");
    }
    // The upkeep is the hauler's body while one is wanted or lives, 0 otherwise.
    let body = hauler_body(capacity_at(power_level()), POWER_MMO.hauler_carry)
        .expect("a body")
        .cost();
    let mut w = World::new(cap, 0, 0);
    w.spawn_creeps = false;
    w.tick();
    assert_eq!(w.module.upkeeps(), &[(w.home(), u64::from(body))]);
    let mut idle = World::new(0, 0, 0);
    idle.tick();
    assert_eq!(idle.module.upkeeps(), &[(idle.home(), 0)]);
}

/// A refused call holds the room's calls for `power.read_ticks` and starts the hold once; the
/// calls go on after it.
#[test]
fn a_refused_call_holds_the_room() {
    let mut w = World::new(0, POWER_SPAWN_POWER_CAPACITY, POWER_SPAWN_ENERGY_CAPACITY);
    w.refuse = Some(ErrorCode::RclNotEnough);
    w.run_until(5, |w| w.room().stats.refused > 0);
    let refused_at = w.time - 1;
    for _ in 0..POWER_MMO.read_ticks - 1 {
        w.tick();
    }
    assert_eq!(w.room().stats.refused, 1, "held, no second call");
    w.refuse = None;
    w.run_until(POWER_MMO.read_ticks + 5, |w| !w.calls.is_empty());
    assert!(
        w.calls[0] >= refused_at + POWER_MMO.read_ticks,
        "{w:?}",
        w = w.calls
    );
}

/// Below the level that allows it, a standing power spawn is inactive (V460): no call, no
/// overflow and no hauler, and the room shows it; a level-8 room with no power spawn wants one
/// once its terminal holds `power.build_min`, not before, and never with `power.enabled` off.
#[test]
fn the_level_and_the_build_gate() {
    let mut w = World::new(0, POWER_SPAWN_POWER_CAPACITY, POWER_SPAWN_ENERGY_CAPACITY);
    w.level = power_level() - 1;
    w.feed = POWER_SPAWN_ENERGY_RATIO;
    for _ in 0..POWER_MMO.read_ticks + 2 {
        w.tick();
    }
    assert!(w.calls.is_empty());
    assert!(w.wants.is_empty());
    assert_eq!(w.room().why, PowerWhy::Inactive);
    for (held, enabled, wants) in [
        (POWER_MMO.build_min - 1, true, false),
        (POWER_MMO.build_min, true, true),
        (POWER_MMO.build_min, false, false),
    ] {
        let mut w = World::new(held, 0, 0);
        w.spawn = false;
        w.cfg.enabled = enabled;
        for _ in 0..3 {
            w.tick();
        }
        assert_eq!(w.room().wants, wants, "{held} held, enabled {enabled}");
        if enabled {
            assert_eq!(w.room().why, PowerWhy::NoSpawn);
        }
        let home = w.home();
        assert_eq!(w.module.wants_power().contains(&home), wants);
    }
    // A standing spawn is wanted whatever the terminal holds.
    let mut w = World::new(0, 0, 0);
    w.tick();
    assert!(w.room().wants);
}

/// With `power.enabled` off a hauler's power goes back to the terminal: no call, no overflow, and
/// no new load.
#[test]
fn off_takes_the_haulers_power_back_to_the_terminal() {
    let mut w = World::new(0, 0, POWER_SPAWN_ENERGY_CAPACITY);
    w.cfg.enabled = false;
    let carried = POWER_SPAWN_POWER_CAPACITY / 2;
    w.creeps.push(Creep {
        key: 2000,
        at: pos(w.home(), SPAWN.0 + 1, SPAWN.1),
        carry: POWER_MMO.hauler_carry,
        energy: 0,
        other: carried,
        spawning: false,
    });
    w.run_until(100, |w| w.creeps.iter().all(|c| c.other == 0));
    assert_eq!(w.t_power, carried);
    assert_eq!(w.sp_power, 0);
    assert!(w.calls.is_empty() && w.wants.is_empty());
    assert_eq!(w.room().why, PowerWhy::Off);
}
