//! Tests of power creeps (P9.7, ADR-050, `economy::operators`). Expected values derive from the
//! constants (`POWER_INFO_*` in `rustedscreep_consts::extra`, `POWER_CREEP_LIFE_TIME`,
//! `POWER_CREEP_MAX_LEVEL`, `POWER_LEVEL_MULTIPLY`, `POWER_LEVEL_POW`, `POWER_CREEP_STORE_PER_LEVEL`,
//! `CONTROLLER_STRUCTURES`, `extension_energy_capacity`) and the power creep config. The world below
//! plays the engine's side as V466 to V483 read it: a call or a cast the engine would refuse is a
//! model error, and so is an ops overflow (V477) or an operator's death of age (V471).

use rustedscreep_consts::extra::{
    POWER_CREEP_STORE_PER_LEVEL, POWER_INFO_GENERATE_OPS, POWER_INFO_OPERATE_EXTENSION,
    POWER_INFO_OPERATE_TOWER,
};
use rustedscreep_consts::{
    POWER_CREEP_LIFE_TIME, POWER_CREEP_MAX_LEVEL, POWER_LEVEL_MULTIPLY, POWER_LEVEL_POW, Position,
    PowerType, ROOM_AREA, ROOM_SIZE, ResourceType, RoomCoordinate, RoomName, SPAWN_ENERGY_CAPACITY,
    StructureType, TERMINAL_CAPACITY, extension_energy_capacity,
};

use super::operators::*;
use crate::config::{MOVEMENT_MMO, POWER_CREEPS_MMO, PowerCreepsConfig};
use crate::intents::{CreepIntent, IntentBuffer, Outcome, Rejected, Target};
use crate::movement::{Footprint, Movement, ShoveCaps, Tile};
use crate::planner::rules::{allowed, earliest_level};
use crate::scheduler::Commit;
use crate::snapshot::{
    Controller, CreepRow, OPERATOR_POWERS, ObjectHandle, ObjectKey, ObjectKind, ObjectRow,
    ObjectStatic, OperatorAccount, OperatorPower, OperatorRead, OperatorTerminal, OperatorWorld,
    RoomEnergy, Snapshot, StructureHandle, StructureStatic, TickContext, operator_key,
};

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
const CONTROLLER: (u8, u8) = (12, 12);
const CONTAINER: (u8, u8) = (40, 40);
const TOWERS: [(u8, u8); 2] = [(22, 28), (34, 28)];

/// The first level that allows a power spawn (`CONTROLLER_STRUCTURES`, V460): RCL8.
fn power_level() -> u8 {
    earliest_level(StructureType::PowerSpawn, 0).expect("a power spawn is allowed")
}

/// The GPL that `power` processed gives (V458).
fn gpl_of(power: u32) -> u32 {
    let mut l = 0;
    while POWER_LEVEL_MULTIPLY * (l + 1u32).pow(POWER_LEVEL_POW) <= power {
        l += 1;
    }
    l
}

/// Power processed for GPL `level`.
fn power_for(level: u32) -> u32 {
    POWER_LEVEL_MULTIPLY * level.pow(POWER_LEVEL_POW)
}

/// Ticks a dead operator waits before it may spawn again, in the model: the engine's 8 real hours
/// (`POWER_CREEP_SPAWN_COOLDOWN`, milliseconds) are not ticks, so any long wait will do.
const COOL_TICKS: u32 = 10_000;

/// An operator as the engine holds it.
#[derive(Clone, Debug)]
struct Op {
    key: u64,
    level: u32,
    powers: [u8; 3],
    cooldown_time: [u32; 3],
    spawned: bool,
    at: Position,
    ops: u32,
    age_time: u32,
    cooling_until: u32,
    deleting: bool,
}

/// How the model answers account calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Answer {
    /// As the engine (V468 to V470).
    #[default]
    Engine,
    /// Every `create` and `upgrade` refused with ERR_NOT_ENOUGH_RESOURCES.
    Refuse,
}

impl Op {
    fn capacity(&self) -> u32 {
        POWER_CREEP_STORE_PER_LEVEL * (self.level + 1)
    }
}

struct World {
    time: u32,
    /// The account's power processed (V458).
    power: u32,
    ops: Vec<Op>,
    /// Operators created, each with the tick it shows from: the next tick (V468), or `show_delay`
    /// ticks later.
    created: Vec<(u32, Op)>,
    show_delay: u32,
    answer: Answer,
    /// Ticks the module asked for any read.
    active_ticks: u32,
    enabled: bool,
    ext_count: u32,
    ext_energy: u32,
    t_energy: u32,
    t_ops: u32,
    container: u32,
    /// The towers' energy, and the tick each one's effect ends.
    tower_energy: [u32; 2],
    tower_until: [u32; 2],
    fighting: bool,
    /// In a fight, only this tower is ordered to attack (by `TOWERS` index); `None` for both.
    only: Option<usize>,
    /// The extensions lose this much energy every 100 ticks (spawning), and the haulers bring this
    /// much a tick.
    drain: u32,
    refill: u32,
    /// The Standard and Optional tiers run (false: a critical bucket, only the Critical job).
    standard: bool,
    snap: Snapshot,
    movement: Movement,
    buffer: IntentBuffer,
    module: Operators,
    cfg: PowerCreepsConfig,
    reads: OperatorReads,
    handles: Handles,
    /// Operator rows in this tick's creeps, by index into `ops`.
    rows: Vec<(usize, usize)>,
    log: Log,
}

#[derive(Default)]
struct Handles {
    terminal: Option<StructureHandle>,
    power_spawn: Option<StructureHandle>,
    controller: Option<StructureHandle>,
    towers: Vec<StructureHandle>,
    container: Option<ObjectHandle>,
}

#[derive(Default, Debug)]
struct Log {
    creates: u32,
    upgrades: Vec<(u32, PowerType)>,
    spawns: Vec<u32>,
    renews: Vec<(u32, u32)>,
    enables: Vec<u32>,
    casts: Vec<(u32, PowerType)>,
    /// Extension casts: (tick, from the container, energy sent).
    fills: Vec<(u32, bool, u32)>,
    tower_casts: Vec<(u32, usize)>,
    deposits: u32,
    withdraws: u32,
    dropped: u32,
    deaths: u32,
    /// Account calls the model refused.
    refused: u32,
}

impl World {
    fn new(power: u32) -> Self {
        let level = power_level();
        let ext_count = allowed(StructureType::Extension, level);
        let ext_capacity = ext_count * extension_energy_capacity(u32::from(level));
        Self {
            time: 500_000,
            power,
            ops: Vec::new(),
            created: Vec::new(),
            show_delay: 1,
            answer: Answer::default(),
            active_ticks: 0,
            enabled: false,
            ext_count,
            ext_energy: ext_capacity,
            t_energy: 20_000,
            t_ops: 0,
            container: 1_000,
            tower_energy: [1_000; 2],
            tower_until: [0; 2],
            fighting: false,
            only: None,
            drain: 0,
            refill: 0,
            standard: true,
            snap: Snapshot::default(),
            movement: Movement::default(),
            buffer: IntentBuffer::default(),
            module: Operators::default(),
            cfg: POWER_CREEPS_MMO,
            reads: OperatorReads::default(),
            handles: Handles::default(),
            rows: Vec::new(),
            log: Log::default(),
        }
    }

    /// A world with one operator already made: `level` and its powers, unspawned.
    fn with_operator(power: u32, powers: [u8; 3]) -> Self {
        let mut w = Self::new(power);
        let level = powers.iter().map(|&p| u32::from(p)).sum();
        w.ops.push(Op {
            key: operator_key(b"Op"),
            level,
            powers,
            cooldown_time: [0; 3],
            spawned: false,
            at: pos(w.home(), POWER_SPAWN.0, POWER_SPAWN.1),
            ops: 0,
            age_time: 0,
            cooling_until: 0,
            deleting: false,
        });
        w
    }

    fn home(&self) -> RoomName {
        room(HOME)
    }

    fn level(&self) -> u8 {
        power_level()
    }

    fn ext_capacity(&self) -> u32 {
        self.ext_count * extension_energy_capacity(u32::from(self.level()))
    }

    fn gpl(&self) -> u32 {
        gpl_of(self.power)
    }

    fn used(&self) -> u32 {
        self.ops.iter().map(|o| o.level + 1).sum::<u32>() + self.created.len() as u32
    }

    fn take_snapshot(&mut self) {
        let home = self.home();
        self.snap
            .begin(TickContext::from_raw(self.time, 20, 500.0, 10_000));
        // The operators first, as rustedscreep-wasm reads them right after `Game.creeps`.
        self.rows.clear();
        if self.reads.active {
            let account = self.reads.account;
            self.snap.operators.set_read(account);
            if account {
                self.snap.operators.set_gpl(self.gpl());
            }
            for (i, op) in self.ops.iter().enumerate() {
                let account = account.then(|| OperatorAccount {
                    level: op.level,
                    powers: [0, 1, 2].map(|p| OperatorPower {
                        level: op.powers[p],
                        cooldown: op.cooldown_time[p].saturating_sub(self.time),
                    }),
                    cooling: self.time < op.cooling_until,
                    deleting: op.deleting,
                    elsewhere: false,
                });
                let world = if op.spawned {
                    let row = self.snap.creeps.len();
                    let creep = self
                        .snap
                        .creeps
                        .push(
                            ObjectKey(9_000 + u128::from(op.key as u32)),
                            CreepRow {
                                pos: op.at,
                                my: true,
                                spawning: false,
                                fatigue: 0,
                            },
                        )
                        .expect("operator row");
                    self.rows.push((row, i));
                    Some(OperatorWorld {
                        creep,
                        row: row as u32,
                        pos: op.at,
                        ops: op.ops,
                        used: op.ops,
                        capacity: op.capacity(),
                        ticks_to_live: self
                            .reads
                            .lives
                            .contains(&op.key)
                            .then(|| op.age_time - self.time),
                    })
                } else {
                    None
                };
                self.snap.operators.push(OperatorRead {
                    key: op.key,
                    account,
                    world,
                });
            }
            for &r in &self.reads.enabled {
                self.snap.operators.set_enabled(r, self.enabled);
            }
            let terminals = self.reads.terminals.clone();
            self.snap.operators.set_terminal_rooms(&terminals);
        }
        let row = self.snap.rooms.push(
            home,
            Controller::Mine {
                level: self.level(),
            },
        );
        let capacity = self.ext_capacity() + SPAWN_ENERGY_CAPACITY;
        self.snap.rooms.set_energy(
            row,
            RoomEnergy {
                available: self.ext_energy + SPAWN_ENERGY_CAPACITY,
                capacity,
            },
        );
        let mut key = 10u128;
        let mut structure = |snap: &mut Snapshot, kind: StructureType, at: (u8, u8)| {
            key += 1;
            snap.structures
                .push(ObjectKey(key), || {
                    Ok(StructureStatic {
                        kind,
                        pos: pos(home, at.0, at.1),
                    })
                })
                .expect("structure")
        };
        let spawn = structure(&mut self.snap, StructureType::Spawn, SPAWN);
        self.snap.spawns.push(spawn, 0, false);
        self.handles.controller = Some(structure(
            &mut self.snap,
            StructureType::Controller,
            CONTROLLER,
        ));
        let t = structure(&mut self.snap, StructureType::Terminal, TERMINAL);
        self.handles.terminal = Some(t);
        if self.snap.operators.wants_terminal(home) {
            assert!(self.snap.operators.set_terminal(OperatorTerminal {
                handle: t,
                at: pos(home, TERMINAL.0, TERMINAL.1),
                energy: self.t_energy,
                ops: self.t_ops,
                free: TERMINAL_CAPACITY - self.t_energy - self.t_ops,
            }));
        }
        self.handles.power_spawn = Some(structure(
            &mut self.snap,
            StructureType::PowerSpawn,
            POWER_SPAWN,
        ));
        self.handles.towers.clear();
        for (i, &at) in TOWERS.iter().enumerate() {
            let h = structure(&mut self.snap, StructureType::Tower, at);
            let row = self.snap.structures.len() - 1;
            self.snap.towers.push(h, row as u32, self.tower_energy[i]);
            self.handles.towers.push(h);
        }
        // The extensions, filled in order; a full room reads no free energy (P2.4).
        let per = extension_energy_capacity(u32::from(self.level()));
        let mut left = self.ext_energy;
        let full = self.ext_energy >= self.ext_capacity();
        for i in 0..self.ext_count {
            let x = 2 + (i % 40) as u8;
            let y = 45 + (i / 40) as u8;
            structure(&mut self.snap, StructureType::Extension, (x, y));
            let row = self.snap.structures.len() - 1;
            let held = left.min(per);
            left -= held;
            if !full {
                self.snap.structures.set_free_energy(row, per - held);
            }
        }
        self.handles.container = Some(
            self.snap
                .objects
                .push(
                    ObjectKey(500),
                    || {
                        Ok(ObjectStatic {
                            kind: ObjectKind::Container,
                            pos: pos(home, CONTAINER.0, CONTAINER.1),
                        })
                    },
                    ObjectRow {
                        amount: self.container,
                        total: 0,
                        hits: 0,
                    },
                )
                .expect("container"),
        );
        self.snap.finish();
    }

    fn begin(&mut self) {
        if self.reads.active {
            self.active_ticks += 1;
        }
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
            let mut blocked: Vec<(Tile, Footprint)> = [
                SPAWN,
                TERMINAL,
                POWER_SPAWN,
                CONTROLLER,
                TOWERS[0],
                TOWERS[1],
            ]
            .into_iter()
            .map(|(x, y)| (tile(x, y), Footprint::Blocked))
            .collect();
            for i in 0..self.ext_count {
                blocked.push((
                    tile(2 + (i % 40) as u8, 45 + (i / 40) as u8),
                    Footprint::Blocked,
                ));
            }
            self.movement.set_objects(r, blocked);
        }
        self.buffer.begin(&self.snap);
        self.module.begin(&self.snap);
    }

    fn work(&mut self) {
        let mut commit = Commit::default();
        // The Critical renew job first, as the glue runs it.
        for u in 0..self.module.renew_units(&self.cfg) {
            self.module
                .renew_operator(
                    u,
                    &self.snap,
                    &mut self.movement,
                    &mut self.buffer,
                    &self.cfg,
                    &MOVEMENT_MMO,
                    &mut commit,
                )
                .expect("renew");
        }
        if self.standard {
            self.standard_work(&mut commit);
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
        self.reads = self.module.reads(&self.cfg).clone();
    }

    /// The Standard job's steps and the Optional job's account plan.
    fn standard_work(&mut self, commit: &mut Commit) {
        self.module.plan_account(&self.snap, &self.cfg, commit);
        // A fight: both towers ordered to attack (the glue's `firing`).
        let firing: Vec<StructureHandle> = if self.fighting {
            match self.only {
                Some(t) => vec![self.handles.towers[t]],
                None => self.handles.towers.clone(),
            }
        } else {
            Vec::new()
        };
        for u in 0..self.module.units() {
            self.module
                .work_operator(
                    u,
                    &self.snap,
                    &firing,
                    &mut self.movement,
                    &mut self.buffer,
                    &self.cfg,
                    &MOVEMENT_MMO,
                    commit,
                )
                .expect("work");
        }
    }

    /// The operator at index `i` of `ops`, from this tick's row in `Snapshot::operators.rows()`.
    fn op_of_row(&self, row: usize) -> usize {
        let key = self.snap.operators.rows()[row].key;
        self.ops
            .iter()
            .position(|o| o.key == key)
            .expect("an operator")
    }

    /// The engine's side of the tick (V466 to V483).
    fn apply(&mut self) {
        let now = self.time;
        let orders: Vec<_> = self.module.orders().to_vec();
        for (i, o) in orders.iter().enumerate() {
            let account_call = matches!(
                o,
                AccountOrder::Create { .. } | AccountOrder::Upgrade { .. }
            );
            if self.answer == Answer::Refuse && account_call {
                self.log.refused += 1;
                let refused = Outcome::Failed(rustedscreep_consts::ErrorCode::NotEnough);
                let _ = self.module.record_order(i, refused, &self.cfg);
                continue;
            }
            match *o {
                AccountOrder::Create { .. } => {
                    assert!(self.gpl() > self.used(), "create with no free level (V468)");
                    self.created.push((
                        now + self.show_delay,
                        Op {
                            key: operator_key(format!("Op{now}").as_bytes()),
                            level: 0,
                            powers: [0; 3],
                            cooldown_time: [0; 3],
                            spawned: false,
                            at: pos(self.home(), POWER_SPAWN.0, POWER_SPAWN.1),
                            ops: 0,
                            age_time: 0,
                            cooling_until: 0,
                            deleting: false,
                        },
                    ));
                    self.log.creates += 1;
                }
                AccountOrder::Upgrade { operator, power } => {
                    assert!(
                        self.gpl() > self.used(),
                        "upgrade with no free level (V469)"
                    );
                    let oi = self.op_of_row(operator);
                    let p = OPERATOR_POWERS
                        .iter()
                        .position(|&q| q == power)
                        .expect("a power the bot uses");
                    let op = &mut self.ops[oi];
                    assert!(op.level < POWER_CREEP_MAX_LEVEL, "at the max level (V469)");
                    assert!(op.powers[p] < 5, "the power at level 5 (V469)");
                    let gate = info(power).expect("info").level[usize::from(op.powers[p])];
                    assert!(op.level >= gate, "below the power's gate (V469)");
                    op.level += 1;
                    op.powers[p] += 1;
                    self.log.upgrades.push((now, power));
                }
                AccountOrder::Spawn {
                    operator, spawn, ..
                } => {
                    let oi = self.op_of_row(operator);
                    assert_eq!(Some(spawn), self.handles.power_spawn, "the power spawn");
                    let at = pos(self.home(), POWER_SPAWN.0, POWER_SPAWN.1);
                    assert!(
                        !self.ops.iter().any(|o| o.spawned && o.at == at),
                        "a power creep on the power spawn's tile (V470)"
                    );
                    let op = &mut self.ops[oi];
                    assert!(!op.spawned, "already spawned (V470: ERR_BUSY)");
                    assert!(now >= op.cooling_until, "cooling down (V470: ERR_TIRED)");
                    assert!(!op.deleting, "a spawn would cancel the delete (V470)");
                    op.spawned = true;
                    op.at = at;
                    op.age_time = now + POWER_CREEP_LIFE_TIME;
                    self.log.spawns.push(now);
                }
            }
            let _ = self.module.record_order(i, Outcome::Ok, &self.cfg);
        }
        let planned: Vec<_> = self.buffer.planned().copied().collect();
        for issue in planned {
            let row = issue.actor as usize;
            let Some(&(_, oi)) = self.rows.iter().find(|&&(r, _)| r == row) else {
                panic!("an intent for a creep that is not an operator: {issue:?}");
            };
            let home = self.home();
            let near = |a: Position, b: (u8, u8), r: u8| Tile::of(a).range(tile(b.0, b.1)) <= r;
            match issue.intent {
                CreepIntent::Move { direction } => {
                    let op = &mut self.ops[oi];
                    let t = Tile::of(op.at).step(direction).expect("in the room");
                    op.at = pos(home, t.x(), t.y());
                }
                CreepIntent::Renew { target } => {
                    assert_eq!(Some(target), self.handles.power_spawn);
                    let op = &mut self.ops[oi];
                    assert!(near(op.at, POWER_SPAWN, 1), "renew from afar (V471)");
                    self.log.renews.push((now, op.age_time - now));
                    op.age_time = now + POWER_CREEP_LIFE_TIME;
                }
                CreepIntent::EnableRoom { target } => {
                    assert_eq!(Some(target), self.handles.controller);
                    assert!(
                        near(self.ops[oi].at, CONTROLLER, 1),
                        "enable from afar (V474)"
                    );
                    self.enabled = true;
                    self.log.enables.push(now);
                }
                CreepIntent::UsePower { power, target } => {
                    assert!(self.enabled, "a cast before enableRoom (V475)");
                    let p = OPERATOR_POWERS
                        .iter()
                        .position(|&q| q == power)
                        .expect("a power the bot uses");
                    let info = info(power).expect("info");
                    let ext_capacity = self.ext_capacity();
                    let op = &mut self.ops[oi];
                    assert!(op.powers[p] > 0, "a power not learned (V475)");
                    assert!(now >= op.cooldown_time[p], "cast while cooling (V475)");
                    assert!(op.ops >= info.ops, "too few ops (V475)");
                    let level = op.powers[p];
                    match power {
                        PowerType::GenerateOps => {
                            assert_eq!(target, None);
                            op.ops += ops_yield(level);
                            let cap = op.capacity();
                            if op.ops > cap {
                                self.log.dropped += op.ops - cap;
                                op.ops = cap;
                            }
                        }
                        PowerType::OperateExtension => {
                            let (at, from_container) = match target {
                                Some(Target::Structure(t)) => {
                                    assert_eq!(Some(t), self.handles.terminal);
                                    (TERMINAL, false)
                                }
                                Some(Target::Object(c)) => {
                                    assert_eq!(Some(c), self.handles.container);
                                    (CONTAINER, true)
                                }
                                other => panic!("an extension source: {other:?}"),
                            };
                            assert!(near(op.at, at, info.range as u8), "out of range (V475)");
                            let source = if from_container {
                                self.container
                            } else {
                                self.t_energy
                            };
                            let limit = source.min(extension_fill(level, ext_capacity));
                            let sent = limit.min(ext_capacity - self.ext_energy);
                            assert!(sent > 0, "a cast that fills nothing (V478)");
                            self.ext_energy += sent;
                            if from_container {
                                self.container -= sent;
                            } else {
                                self.t_energy -= sent;
                            }
                            op.ops -= info.ops;
                            self.log.fills.push((now, from_container, sent));
                        }
                        PowerType::OperateTower => {
                            let Some(Target::Structure(t)) = target else {
                                panic!("a tower target");
                            };
                            let ti = self
                                .handles
                                .towers
                                .iter()
                                .position(|&h| h == t)
                                .expect("a tower");
                            assert!(near(op.at, TOWERS[ti], info.range as u8), "out of range");
                            op.ops -= info.ops;
                            self.tower_until[ti] = now + info.duration;
                            self.log.tower_casts.push((now, ti));
                        }
                        other => panic!("a power the bot does not use: {other:?}"),
                    }
                    op.cooldown_time[p] = now + info.cooldown;
                    self.log.casts.push((now, power));
                }
                CreepIntent::Transfer {
                    target: Target::Structure(t),
                    resource: ResourceType::Ops,
                    amount: Some(n),
                } => {
                    assert_eq!(Some(t), self.handles.terminal);
                    let op = &mut self.ops[oi];
                    assert!(near(op.at, TERMINAL, 1));
                    assert!(n <= op.ops);
                    op.ops -= n;
                    self.t_ops += n;
                    self.log.deposits += 1;
                }
                CreepIntent::Withdraw {
                    target,
                    resource: ResourceType::Ops,
                    amount: Some(n),
                } => {
                    assert_eq!(Some(target), self.handles.terminal);
                    let op = &mut self.ops[oi];
                    assert!(near(op.at, TERMINAL, 1));
                    assert!(n <= self.t_ops && op.ops + n <= op.capacity());
                    self.t_ops -= n;
                    op.ops += n;
                    self.log.withdraws += 1;
                }
                other => panic!("an intent an operator does not make: {other:?}"),
            }
        }
        // Death of age (V471), the room's energy, and the new operators.
        for op in &mut self.ops {
            if op.spawned && now + 1 >= op.age_time {
                op.spawned = false;
                op.ops = 0;
                op.cooling_until = now + COOL_TICKS;
                self.log.deaths += 1;
            }
        }
        if self.drain > 0 && now.is_multiple_of(100) {
            self.ext_energy = self.ext_energy.saturating_sub(self.drain);
        }
        self.ext_energy = (self.ext_energy + self.refill).min(self.ext_capacity());
        let (show, wait): (Vec<_>, Vec<_>) =
            self.created.drain(..).partition(|&(at, _)| now + 1 >= at);
        self.created = wait;
        self.ops.extend(show.into_iter().map(|(_, op)| op));
    }

    fn tick(&mut self) {
        self.begin();
        self.work();
        self.apply();
        self.time += 1;
    }

    fn run(&mut self, ticks: u32) {
        for _ in 0..ticks {
            self.tick();
        }
    }
}

/// The power levels an operator holds after `steps` upgrades of the order.
fn after(steps: usize) -> [u8; 3] {
    let mut learned = [0u8; 3];
    for &(power, _) in UPGRADE_ORDER.iter().take(steps) {
        let p = OPERATOR_POWERS
            .iter()
            .position(|&q| q == power)
            .expect("power");
        learned[p] += 1;
    }
    learned
}

#[test]
fn the_order_takes_an_operator_to_level_6_and_stops() {
    let mut learned = [0u8; 3];
    let mut taken = Vec::new();
    for level in 0..POWER_CREEP_MAX_LEVEL {
        match next_upgrade(level, learned) {
            Some(power) => {
                let p = OPERATOR_POWERS
                    .iter()
                    .position(|&q| q == power)
                    .expect("power");
                let gate = info(power).expect("info").level[usize::from(learned[p])];
                assert!(level >= gate, "{power:?} at level {level} below its gate");
                learned[p] += 1;
                taken.push(power);
            }
            None => break,
        }
    }
    let order: Vec<PowerType> = UPGRADE_ORDER.iter().map(|&(p, _)| p).collect();
    assert_eq!(taken, order);
    let level = taken.len() as u32;
    assert!(order_done(level, learned));
    assert_eq!(next_upgrade(level, learned), None);
    // Each power's next level needs more than the order gives (V467: level[2] is 7).
    for (p, &power) in OPERATOR_POWERS.iter().enumerate() {
        let gate = info(power).expect("info").level[usize::from(learned[p])];
        assert!(
            gate > level,
            "{power:?}'s next gate {gate} is within the order's level"
        );
    }
    // Part way, the order is not done; at the max level nothing more is taken.
    assert!(!order_done(3, after(3)));
    assert_eq!(next_upgrade(POWER_CREEP_MAX_LEVEL, [0; 3]), None);
    assert!(order_done(POWER_CREEP_MAX_LEVEL, [0; 3]));
    // A gate not met waits: level 1 with GENERATE_OPS 1 cannot take GENERATE_OPS 2 (gate 2).
    assert_eq!(
        next_upgrade(2, after(2)),
        Some(PowerType::GenerateOps),
        "GENERATE_OPS 2 at level 2"
    );
    assert_eq!(
        next_upgrade(1, after(2)),
        None,
        "GENERATE_OPS 2 needs level 2"
    );
}

#[test]
fn the_power_numbers_follow_power_info() {
    assert_eq!(used_levels([]), 0);
    assert_eq!(used_levels([0]), 1, "a new operator uses one level (V468)");
    assert_eq!(used_levels([6, 0]), 8);
    assert_eq!(ops_yield(0), 0);
    let capacity = allowed(StructureType::Extension, power_level())
        * extension_energy_capacity(u32::from(power_level()));
    assert_eq!(extension_fill(0, capacity), 0);
    for level in 1u8..=5 {
        let i = usize::from(level - 1);
        assert_eq!(ops_yield(level), POWER_INFO_GENERATE_OPS.effect[i]);
        assert_eq!(
            extension_fill(level, capacity),
            capacity * POWER_INFO_OPERATE_EXTENSION.effect[i] / 1000
        );
    }
    // The pinned example of ADR-050: a level-1 cast at RCL8 moves 2400 (60 × 200 × 0.2).
    assert_eq!(extension_fill(1, capacity), 2400);
}

#[test]
fn free_levels_buy_one_operator_deepened_first() {
    let mut w = World::new(0);
    w.run(300);
    assert_eq!(w.log.creates, 0, "no level, no operator");
    // GPL 1: one operator, level 0.
    w.power = power_for(1);
    w.run(300);
    assert_eq!(w.log.creates, 1);
    assert_eq!(w.ops.len(), 1);
    assert_eq!(w.ops[0].level, 0);
    // GPL 7: the whole order, one level at a time, in order.
    let order_levels = UPGRADE_ORDER.len() as u32;
    w.power = power_for(order_levels + 1);
    w.run(300 * (order_levels + 1));
    let taken: Vec<PowerType> = w.log.upgrades.iter().map(|&(_, p)| p).collect();
    let order: Vec<PowerType> = UPGRADE_ORDER.iter().map(|&(p, _)| p).collect();
    assert_eq!(taken, order);
    assert_eq!(w.ops[0].level, order_levels);
    assert_eq!(w.module.free_levels(), Some(0));
    // A level more, with no second power spawn room: it stays free.
    w.power = power_for(order_levels + 2);
    w.run(500);
    assert_eq!(w.log.creates, 1, "no second operator without a second room");
    assert_eq!(w.log.upgrades.len(), UPGRADE_ORDER.len());
    assert_eq!(w.module.free_levels(), Some(1));
    // `upgrade` off: a new GPL is not spent.
    let mut w = World::new(power_for(1));
    w.cfg.upgrade = false;
    w.run(300);
    assert_eq!(w.log.creates, 0);
}

#[test]
fn an_operator_spawns_enables_its_room_and_makes_ops() {
    let mut w = World::with_operator(power_for(2), after(1));
    w.run(5);
    assert_eq!(w.log.spawns.len(), 1, "spawned once");
    assert!(w.ops[0].spawned);
    // It walks to the controller and enables the room before any cast.
    w.run(60);
    assert_eq!(w.log.enables.len(), 1);
    let first_cast = w.log.casts.first().map(|&(t, _)| t).expect("a cast");
    assert!(
        first_cast >= w.log.enables[0],
        "no cast before the room is enabled"
    );
    // Then GENERATE_OPS on every cooldown.
    let start = w.time;
    let window = 20 * POWER_INFO_GENERATE_OPS.cooldown;
    w.run(window);
    let casts = w
        .log
        .casts
        .iter()
        .filter(|&&(t, p)| t >= start && p == PowerType::GenerateOps)
        .count() as u32;
    assert_eq!(casts, window / POWER_INFO_GENERATE_OPS.cooldown);
    // Every cast's yield is in its store (no other cast, no trip).
    assert_eq!(w.ops[0].ops, w.log.casts.len() as u32 * ops_yield(1));
    assert_eq!(w.log.dropped, 0, "no ops dropped (V477)");
}

#[test]
fn an_operator_renews_in_time_for_many_lives() {
    let mut w = World::with_operator(power_for(2), after(1));
    let lives = 4;
    w.run(lives * POWER_CREEP_LIFE_TIME);
    assert_eq!(w.log.deaths, 0, "it never dies of age");
    assert!(w.log.renews.len() as u32 >= lives - 1, "{:?}", w.log.renews);
    // It turns back once its life is its walk plus the margin, so it renews with the margin left
    // or more, and no more than a walk across the room (`ROOM_SIZE` tiles) besides.
    for &(_, left) in &w.log.renews {
        assert!(left >= w.cfg.renew_ticks, "renewed with {left} ticks left");
        assert!(
            left <= u32::from(ROOM_SIZE) + w.cfg.renew_ticks,
            "renewed with {left} ticks left"
        );
    }
    assert_eq!(w.log.spawns.len(), 1, "one spawn for every life");
}

#[test]
fn an_operator_renews_while_only_the_critical_tier_runs() {
    let mut w = World::with_operator(power_for(2), after(1));
    // Spawned, its room enabled and a first cast made with every tier running (as above).
    w.run(65);
    assert_eq!(w.log.spawns.len(), 1);
    assert_eq!(w.log.enables.len(), 1);
    // Then a critical bucket stops the Standard and Optional tiers for several lives (ADR-050:
    // the renew is Critical, since a death waits 8 real hours to spawn again, V471).
    w.standard = false;
    let casts = w.log.casts.len();
    let lives = 3;
    w.run(lives * POWER_CREEP_LIFE_TIME);
    assert_eq!(w.log.deaths, 0, "it never dies of age");
    assert!(w.log.renews.len() as u32 >= lives, "{:?}", w.log.renews);
    for &(_, left) in &w.log.renews {
        assert!(left >= w.cfg.renew_ticks, "renewed with {left} ticks left");
        assert!(
            left <= u32::from(ROOM_SIZE) + w.cfg.renew_ticks,
            "renewed with {left} ticks left"
        );
    }
    // The Critical job only walks and renews: no cast, no trip.
    assert_eq!(w.log.casts.len(), casts);
    assert_eq!(w.log.deposits + w.log.withdraws, 0);
    // With every tier back, the Standard step casts again.
    w.standard = true;
    w.run(2 * POWER_INFO_GENERATE_OPS.cooldown);
    assert!(w.log.casts.len() > casts);
}

#[test]
fn extension_casts_fill_from_the_fullest_source() {
    let learned = after(2); // GENERATE_OPS 1, OPERATE_EXTENSION 1
    let mut w = World::with_operator(power_for(4), learned);
    w.ops[0].ops = 40;
    w.run(80);
    assert!(w.enabled);
    let fill = extension_fill(1, w.ext_capacity());
    let need = fill * w.cfg.extension_pct / 100;
    // Missing less than the need: no cast.
    w.ext_energy = w.ext_capacity() - (need - 1);
    w.run(100);
    assert!(w.log.fills.is_empty(), "a cast for less than the need");
    // Missing a whole fill, with the terminal fuller than the container: from the terminal.
    w.container = 1_000;
    w.t_energy = 20_000;
    w.ext_energy = 0;
    let t_before = w.t_energy;
    w.run(60);
    assert!(!w.log.fills.is_empty(), "a fill");
    for &(_, from_container, sent) in &w.log.fills {
        assert!(!from_container, "the terminal held more");
        assert_eq!(sent, fill, "one cast moves effect × capacity (V478)");
    }
    let sent: u32 = w.log.fills.iter().map(|f| f.2).sum();
    assert_eq!(w.t_energy, t_before - sent);
    // The container fuller: from the container.
    w.container = 30_000;
    w.ext_energy = 0;
    let n = w.log.fills.len();
    w.run(2 * POWER_INFO_OPERATE_EXTENSION.cooldown + 20);
    assert!(
        w.log.fills[n..].iter().all(|&(_, c, _)| c),
        "{:?}",
        &w.log.fills[n..]
    );
    assert!(w.log.fills.len() > n);
    // Casts are a cooldown apart at least.
    for pair in w.log.fills.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= POWER_INFO_OPERATE_EXTENSION.cooldown);
    }
    assert_eq!(w.log.dropped, 0);
}

#[test]
fn tower_casts_only_while_fighting_and_the_reserve_holds() {
    let learned = after(UPGRADE_ORDER.len());
    let mut w = World::with_operator(power_for(8), learned);
    let reserve = w.cfg.tower_reserve;
    w.ops[0].ops = reserve + POWER_INFO_OPERATE_EXTENSION.ops;
    w.run(80);
    // Extensions drained with no fight: one extension cast, then none below the reserve.
    w.ext_energy = 0;
    w.run(200);
    assert!(
        w.log.tower_casts.is_empty(),
        "no tower cast without a fight"
    );
    let ext_casts = w.log.fills.len();
    assert!(ext_casts >= 1);
    assert!(
        w.ops[0].ops >= reserve,
        "the reserve is kept: {}",
        w.ops[0].ops
    );
    // A fight: each tower is cast on, a cooldown apart, again only once its effect ends.
    w.fighting = true;
    let start = w.time;
    w.run(POWER_INFO_OPERATE_TOWER.duration + 40);
    let casts: Vec<(u32, usize)> = w
        .log
        .tower_casts
        .iter()
        .copied()
        .filter(|&(t, _)| t >= start)
        .collect();
    assert!(casts.len() >= 2, "{casts:?}");
    let mut seen = [false; 2];
    for &(_, ti) in &casts {
        seen[ti] = true;
    }
    assert!(seen.iter().all(|&s| s), "both towers: {casts:?}");
    for pair in casts.windows(2) {
        assert!(pair[1].0 - pair[0].0 >= POWER_INFO_OPERATE_TOWER.cooldown);
    }
    for ti in 0..2 {
        let times: Vec<u32> = casts.iter().filter(|c| c.1 == ti).map(|c| c.0).collect();
        for pair in times.windows(2) {
            assert!(
                pair[1] - pair[0] >= POWER_INFO_OPERATE_TOWER.duration,
                "tower {ti} recast before its effect ended: {times:?}"
            );
        }
    }
    // The fight ends: no more tower casts.
    w.fighting = false;
    let n = w.log.tower_casts.len();
    w.run(200);
    assert_eq!(w.log.tower_casts.len(), n);
}

#[test]
fn a_full_store_takes_its_ops_to_the_terminal() {
    let learned = after(3); // GENERATE_OPS 2, OPERATE_EXTENSION 1
    let mut w = World::with_operator(power_for(4), learned);
    let cap = POWER_CREEP_STORE_PER_LEVEL * (3 + 1);
    w.ops[0].ops = cap - 1;
    w.run(400);
    assert!(w.log.deposits >= 1, "it took its surplus to the terminal");
    assert!(w.t_ops > 0);
    assert!(w.ops[0].ops <= cap);
    assert_eq!(w.log.dropped, 0, "no ops dropped (V477)");
    // Low on ops with ops in the terminal: it takes some back.
    w.ops[0].ops = 0;
    w.t_ops = 500;
    w.run(100);
    assert!(w.log.withdraws >= 1);
}

#[test]
fn no_spawn_while_cooling_deleting_or_off() {
    let mut w = World::with_operator(power_for(2), after(1));
    w.ops[0].cooling_until = w.time + 1_000;
    w.run(500);
    assert!(w.log.spawns.is_empty(), "spawned while cooling");
    w.run(600);
    assert_eq!(w.log.spawns.len(), 1, "spawned once the cooldown ended");
    let mut w = World::with_operator(power_for(2), after(1));
    w.ops[0].deleting = true;
    w.run(500);
    assert!(
        w.log.spawns.is_empty(),
        "spawned while the user's delete waits"
    );
    let mut w = World::with_operator(power_for(2), after(1));
    w.cfg.enabled = false;
    w.run(500);
    assert!(w.log.spawns.is_empty() && w.log.casts.is_empty());
    assert!(w.module.operators().iter().all(|o| o.task == Task::Off));
}

#[test]
fn the_module_reads_nothing_without_a_power_spawn() {
    let mut w = World::new(power_for(1));
    w.run(2);
    assert!(w.reads.active, "a power spawn stands");
    // A global asks for a read until one is made; then, with no power spawn and no operator in
    // the world, it reads nothing.
    let mut m = Operators::default();
    let mut snap = Snapshot::default();
    m.begin(&snap);
    assert!(
        m.reads(&POWER_CREEPS_MMO).active,
        "no read yet in this global"
    );
    snap.begin(TickContext::from_raw(1, 20, 500.0, 10_000));
    snap.operators.set_read(true);
    snap.operators.set_gpl(0);
    m.begin(&snap);
    assert!(!m.reads(&POWER_CREEPS_MMO).active);
    assert_eq!(m.free_levels(), Some(0));
}

#[test]
fn use_power_takes_the_target_its_power_needs() {
    let mut w = World::with_operator(power_for(2), after(1));
    w.run(3);
    let creep = w.snap.operators.rows()[0].world.expect("spawned").creep;
    let mut commit = Commit::default();
    let t = w.handles.terminal.expect("terminal");
    let cases = [
        (
            CreepIntent::UsePower {
                power: PowerType::GenerateOps,
                target: Some(Target::Structure(t)),
            },
            Rejected::WrongTarget,
        ),
        (
            CreepIntent::UsePower {
                power: PowerType::OperateExtension,
                target: None,
            },
            Rejected::WrongTarget,
        ),
        (
            CreepIntent::UsePower {
                power: PowerType::OperateTower,
                target: Some(Target::Structure(t)),
            },
            Rejected::WrongTarget,
        ),
        (CreepIntent::Renew { target: t }, Rejected::WrongTarget),
        (CreepIntent::EnableRoom { target: t }, Rejected::WrongTarget),
    ];
    w.buffer.begin(&w.snap);
    for (intent, want) in cases {
        assert_eq!(
            w.buffer.push(&w.snap, creep, intent, &mut commit),
            Err(want),
            "{intent:?}"
        );
    }
    let ops = CreepIntent::UsePower {
        power: PowerType::GenerateOps,
        target: None,
    };
    assert!(w.buffer.push(&w.snap, creep, ops, &mut commit).is_ok());
}

#[test]
fn a_refused_account_call_waits_its_read_ticks() {
    let mut w = World::new(power_for(1));
    w.answer = Answer::Refuse;
    let run = 10 * w.cfg.read_ticks;
    w.run(run);
    assert!(w.log.refused >= 2, "it tried again: {}", w.log.refused);
    assert!(
        w.log.refused <= run / w.cfg.read_ticks + 1,
        "{} refused calls in {run} ticks: no more than one a read_ticks",
        w.log.refused
    );
    // Once the engine takes it, one operator.
    w.answer = Answer::Engine;
    w.run(3 * w.cfg.read_ticks);
    assert_eq!(w.log.creates, 1);
}

#[test]
fn one_create_waits_for_its_operator_to_show() {
    // The operator shows well after the next tick (V468's next-tick visibility is inferred), yet
    // within `read_ticks`: one create, not one an account read.
    let mut w = World::new(power_for(2));
    w.show_delay = w.cfg.read_ticks / 2;
    w.run(4 * w.cfg.read_ticks);
    assert_eq!(w.log.creates, 1, "a second create before the first showed");
    assert_eq!(w.ops.len(), 1);
}

#[test]
fn an_operator_with_no_power_stays_unspawned() {
    // GPL 1 buys a level-0 operator and nothing else (V468): it stays out of the world.
    let mut w = World::with_operator(power_for(1), [0; 3]);
    w.run(500);
    assert!(w.log.spawns.is_empty(), "spawned with no power");
    assert_eq!(w.module.free_levels(), Some(0));
    assert!(w.module.operators().iter().all(|o| o.task == Task::NoPower));
}

#[test]
fn nothing_is_read_while_nothing_can_act() {
    // One operator cooling down a long time and no level free: only the account's cadence reads.
    let mut w = World::with_operator(power_for(2), after(1));
    w.ops[0].cooling_until = w.time + 100_000;
    let run = 10 * w.cfg.read_ticks;
    w.run(run);
    assert!(w.log.spawns.is_empty());
    assert!(
        w.active_ticks <= run / w.cfg.read_ticks + 2,
        "{} read ticks in {run}",
        w.active_ticks
    );
    // In the world, it is read every tick.
    let mut w = World::with_operator(power_for(2), after(1));
    w.run(20);
    let before = w.active_ticks;
    w.run(100);
    assert_eq!(w.active_ticks - before, 100);
    // Off, nothing is read once the global's first read is made.
    let mut w = World::with_operator(power_for(2), after(1));
    w.cfg.enabled = false;
    w.run(300);
    assert!(
        w.active_ticks <= 1,
        "{} read ticks with the module off",
        w.active_ticks
    );
}

#[test]
fn a_tower_cast_goes_to_a_firing_tower_and_again_as_its_effect_ends() {
    let learned = after(UPGRADE_ORDER.len());
    let mut w = World::with_operator(power_for(8), learned);
    w.ops[0].ops = 200;
    w.run(80);
    w.fighting = true;
    w.only = Some(1);
    let start = w.time;
    let duration = POWER_INFO_OPERATE_TOWER.duration;
    w.run(3 * duration);
    let casts: Vec<(u32, usize)> = w
        .log
        .tower_casts
        .iter()
        .copied()
        .filter(|&(t, _)| t >= start)
        .collect();
    assert!(casts.len() >= 2, "{casts:?}");
    assert!(
        casts.iter().all(|&(_, t)| t == 1),
        "a cast on a tower not firing: {casts:?}"
    );
    // The effect lasts while `endTime > gameTime` (V479), so the next cast lands on the tick it ends.
    for pair in casts.windows(2) {
        assert_eq!(pair[1].0 - pair[0].0, duration, "{casts:?}");
    }
}
