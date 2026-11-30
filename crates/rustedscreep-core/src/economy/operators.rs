//! Power creeps (ROADMAP P9.7, ADR-050): the account's operators, hero units that belong to the
//! account rather than to a room. The user's choices: the bot spends the account's power levels
//! itself, one operator takes every level before another is made, and the operators cast
//! PWR_GENERATE_OPS, PWR_OPERATE_EXTENSION and PWR_OPERATE_TOWER.
//!
//! - **The levels** ([`Operators::plan_account`], the Optional tier). The global power level (GPL,
//!   V458) pays for everything: each operator uses its level + 1 of it (V468). Whenever a level is
//!   free, the bot creates an operator if there is none, else spends the level on the next step of
//!   [`UPGRADE_ORDER`] for the first operator that has one ([`next_upgrade`]). A power level n + 1
//!   needs the operator at level `POWER_INFO[power].level[n]` (V469), and with these three powers
//!   each one's level 3 needs level 7, so the order ends at level 6 ([`order_done`]). Only once
//!   every operator has the whole order does the bot create another, and only for a room with an
//!   active power spawn that has no operator (the user's choice: one operator deepened first).
//! - **Spawning** (the Standard tier). An operator not in the world spawns at its room's power
//!   spawn: an own power spawn the controller's level allows (RCL8, V460, V470), the first such room
//!   (by name) no other operator holds. It never spawns while it cools down from a death (8 real
//!   hours, V471) or while the user's delete waits (a spawn would cancel it, V470, V472).
//! - **In the world** ([`Operators::work_operator`], the Standard tier), one step a tick, the first
//!   that applies:
//!   1. *Renew* once its `ticksToLive` is at most its walk to the power spawn plus
//!      `power_creeps.renew_ticks`: it walks next to the power spawn and calls `renew`, which resets
//!      its life to `POWER_CREEP_LIFE_TIME` (V471). The Critical job takes this step first
//!      ([`Operators::renew_operator`], ADR-050 amendment 1), so a critical bucket that stops the
//!      Standard tier does not let the operator die, which would cost 8 real hours before it could
//!      spawn again. On such a tick the Standard step only adds PWR_GENERATE_OPS.
//!   2. *Enable* its room's controller once, at range 1 (`enableRoom`, V474): no power works in a
//!      room before (V475).
//!   3. *A tower cast* while the towers fight a dangerous hostile they need more than a tick to
//!      kill: PWR_OPERATE_TOWER on the nearest tower ordered to attack whose last cast's effect has
//!      ended, from range 3 (V479).
//!   4. *An extension cast* once the room's extensions miss at least `power_creeps.extension_pct`
//!      of what one cast fills ([`extension_fill`]): PWR_OPERATE_EXTENSION on the terminal or
//!      container holding the most energy, from range 3 (V478). It leaves
//!      `power_creeps.tower_reserve` ops when the tower power is learned.
//!   5. *Ops trips*: when its store has no room for the next PWR_GENERATE_OPS yield it takes the ops
//!      above `power_creeps.ops_keep` to the terminal; below half the keep it takes ops back.
//!   6. *Idle* next to the terminal (or the power spawn), where a creep may shove it.
//!
//!   PWR_GENERATE_OPS goes out on any tick it is ready, its yield fits the store (an overflow is
//!   dropped, V477) and no other cast took the tick: a power creep's intents block nothing, so it
//!   casts while it walks or renews (V481), but it has one `usePower` a tick (V475).
//! - **Cooldowns and effects.** Each power's cooldown is read on an account read and counted from
//!   the bot's own casts in between (`cooldownTime = gameTime + cooldown`, V476); a tower's effect
//!   is taken to end `duration` ticks after the bot's cast. Nothing is read from `effects` (V486).
//!
//! The reads ([`Operators::reads`], for the next tick's snapshot): `Game.powerCreeps` while an own
//! power spawn stands or an operator stood in the world this tick, and on the first tick of a
//! global; the account's data every `power_creeps.read_ticks`, on the tick after an account call
//! and on the first read; a spawned operator's `ticksToLive` until its death tick is known (after a
//! spawn, a renew, a reset); its room's `isPowerEnabled` until it reads true; and its room's
//! terminal on a tick it may cast on it or carry ops.
//!
//! Everything is kept in the heap; a global reset reads the account again. Nothing is persisted,
//! and nothing goes to `Memory` (ADR-050: the game's own `spawn` writes an empty
//! `Memory.powerCreeps[name]`, which the bot leaves).

use rustedscreep_consts::extra::{
    POWER_INFO_GENERATE_OPS, POWER_INFO_OPERATE_EXTENSION, POWER_INFO_OPERATE_TOWER, PowerInfo,
};
use rustedscreep_consts::{
    POWER_CREEP_MAX_LEVEL, Position, PowerType, RoomName, SPAWN_ENERGY_CAPACITY, StructureType,
    TOWER_ENERGY_COST,
};

use crate::config::{MovementConfig, PowerCreepsConfig};
use crate::intents::{CreepIntent, IntentBuffer, Outcome, Target};
use crate::movement::{MoveTo, Movement, Tile};
use crate::scheduler::{Commit, Fault, Tier};
use crate::snapshot::{
    Controller, CreepHandle, ObjectHandle, ObjectKind, OperatorAccount, OperatorWorld, Snapshot,
    StructureHandle, operator_power,
};

/// The order the bot spends an operator's levels in (ADR-050): GENERATE_OPS first, since every
/// other power spends its ops, and its second level before the towers' first, since a tower cast
/// costs 5 times an extension cast. Each entry is a power and the level it reaches.
pub const UPGRADE_ORDER: [(PowerType, u8); 6] = [
    (PowerType::GenerateOps, 1),
    (PowerType::OperateExtension, 1),
    (PowerType::GenerateOps, 2),
    (PowerType::OperateTower, 1),
    (PowerType::OperateExtension, 2),
    (PowerType::OperateTower, 2),
];

/// How hard an operator's moves push past creeps: the least, since it loses a contested tile to a
/// creep with MOVE parts anyway (V482).
const MOVE_PRIORITY: u8 = 1;

/// `renew`, `enableRoom`, `transfer` and `withdraw` reach 1 tile (`isNearTo`, V471, V474, V483).
const NEAR: u8 = 1;

/// The `POWER_INFO` entry of a power the bot uses (V467); `None` for any other.
pub const fn info(power: PowerType) -> Option<&'static PowerInfo> {
    match power {
        PowerType::GenerateOps => Some(&POWER_INFO_GENERATE_OPS),
        PowerType::OperateExtension => Some(&POWER_INFO_OPERATE_EXTENSION),
        PowerType::OperateTower => Some(&POWER_INFO_OPERATE_TOWER),
        _ => None,
    }
}

/// The power an operator at `level` that holds the power levels `learned` (by
/// [`crate::snapshot::OPERATOR_POWERS`] index) takes next: the first step of [`UPGRADE_ORDER`] it
/// has not reached, if its level meets that step's gate; `None` when the gate is not met, the order
/// is done, or the operator is at `POWER_CREEP_MAX_LEVEL` (V469).
///
/// Uses: rustedscreep_consts::POWER_CREEP_MAX_LEVEL; extra::POWER_INFO_* (`level`).
pub fn next_upgrade(level: u32, learned: [u8; 3]) -> Option<PowerType> {
    if level >= POWER_CREEP_MAX_LEVEL {
        return None;
    }
    for (power, reaches) in UPGRADE_ORDER {
        let have = learned.get(operator_power(power)?).copied().unwrap_or(0);
        if have >= reaches {
            continue;
        }
        let gate = info(power)?.level.get(usize::from(have)).copied()?;
        return (level >= gate).then_some(power);
    }
    None
}

/// Whether an operator holding `learned` has every power level [`UPGRADE_ORDER`] gives (or is at
/// `level` `POWER_CREEP_MAX_LEVEL`): only then may another operator be created (ADR-050 (d)).
pub fn order_done(level: u32, learned: [u8; 3]) -> bool {
    level >= POWER_CREEP_MAX_LEVEL
        || UPGRADE_ORDER.iter().all(|&(power, reaches)| {
            operator_power(power)
                .and_then(|i| learned.get(i))
                .is_some_and(|&have| have >= reaches)
        })
}

/// The account's levels its operators use: each uses its level + 1 (V468).
pub fn used_levels(levels: impl IntoIterator<Item = u32>) -> u32 {
    levels
        .into_iter()
        .fold(0u32, |sum, l| sum.saturating_add(l.saturating_add(1)))
}

/// Ops one PWR_GENERATE_OPS cast adds at power level `level` (1 to 5); 0 at level 0.
///
/// Uses: rustedscreep_consts::extra::POWER_INFO_GENERATE_OPS (`effect`).
pub fn ops_yield(level: u8) -> u32 {
    usize::from(level)
        .checked_sub(1)
        .and_then(|i| POWER_INFO_GENERATE_OPS.effect.get(i))
        .copied()
        .unwrap_or(0)
}

/// The most energy one PWR_OPERATE_EXTENSION cast at power level `level` moves into extensions of
/// `capacity` total energy capacity, from a source with enough: `effect[level - 1]` of the capacity
/// (V478), rounded down; 0 at level 0.
///
/// Uses: rustedscreep_consts::extra::POWER_INFO_OPERATE_EXTENSION (`effect`, in thousandths).
pub fn extension_fill(level: u8, capacity: u32) -> u32 {
    let share = usize::from(level)
        .checked_sub(1)
        .and_then(|i| POWER_INFO_OPERATE_EXTENSION.effect.get(i))
        .copied()
        .unwrap_or(0);
    u32::try_from(u64::from(capacity) * u64::from(share) / 1000).unwrap_or(u32::MAX)
}

/// What an operator does this tick, for the console (the first that holds).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Task {
    /// `power_creeps.enabled` is off.
    Off,
    /// Its account data is not read yet in this global.
    #[default]
    Unread,
    /// The user ordered it deleted (V472); the bot leaves it unspawned.
    Deleting,
    /// It died less than 8 real hours ago (V471).
    Cooling,
    /// It has learned none of the powers the bot uses: GPL 1 buys a level-0 operator, whose first
    /// power waits for GPL 2 (ADR-050), so it stays unspawned, costing nothing.
    NoPower,
    /// It stands in the world on another shard (`shard` set, no `room`, V484).
    Elsewhere,
    /// No own power spawn at RCL8 is free for it.
    NoRoom,
    /// A spawn was ordered; waiting to see it in the world.
    Spawning,
    Renewing,
    Enabling,
    /// Walking to, or casting on, a tower while the towers fight.
    Tower,
    /// Walking to, or casting on, the extension power's source.
    Extension,
    /// Taking ops to the terminal.
    Depositing,
    /// Taking ops from the terminal.
    Withdrawing,
    Idle,
}

impl Task {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Unread => "not read yet",
            Self::Deleting => "deleting",
            Self::Cooling => "cooling down",
            Self::NoPower => "no power learned",
            Self::Elsewhere => "on another shard",
            Self::NoRoom => "no power spawn",
            Self::Spawning => "spawning",
            Self::Renewing => "renewing",
            Self::Enabling => "enabling power",
            Self::Tower => "operating towers",
            Self::Extension => "operating extensions",
            Self::Depositing => "storing ops",
            Self::Withdrawing => "fetching ops",
            Self::Idle => "idle",
        }
    }
}

/// An account call the act step makes (rustedscreep-wasm `operators.rs`), each bound with `catch`
/// (V485). `operator` is the index of the operator's row in this tick's
/// `Snapshot::operators.rows()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountOrder {
    /// `PowerCreep.create(name, "operator")`, the name made from `serial` (the tick).
    Create { serial: u32 },
    /// `upgrade(power)` on the operator.
    Upgrade { operator: usize, power: PowerType },
    /// `spawn(powerSpawn)` of the operator at its room's power spawn.
    Spawn {
        operator: usize,
        spawn: StructureHandle,
        room: RoomName,
    },
}

/// A milestone for the log, by this tick's operator row (`Snapshot::operators.rows()`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperatorEvent {
    /// A renew went out.
    Renew { operator: usize, ticks_left: u32 },
    /// `enableRoom` went out.
    Enable { operator: usize, room: RoomName },
}

/// Counters per operator since the global began, for the console.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OperatorStats {
    /// Casts pushed, by [`crate::snapshot::OPERATOR_POWERS`] index.
    pub casts: [u32; 3],
    pub renews: u32,
    pub deposits: u32,
    pub withdraws: u32,
}

/// One operator the module tracks.
#[derive(Clone, Copy, Debug)]
pub struct Operator {
    /// Its key (`crate::snapshot::operator_key`).
    pub key: u64,
    /// Its row in this tick's `Snapshot::operators.rows()`.
    pub row: usize,
    /// Its account data from the last account read.
    pub account: Option<OperatorAccount>,
    /// Its state in the world this tick.
    pub world: Option<OperatorWorld>,
    /// The tick each power is ready again, by [`crate::snapshot::OPERATOR_POWERS`] index.
    pub ready_at: [u32; 3],
    /// The tick it dies, while known (V471: when the tick reaches `ageTime - 1`).
    pub death: Option<u32>,
    /// The room it spawns in or stands in.
    pub home: Option<RoomName>,
    /// No spawn is ordered again before this tick.
    pub spawn_wait: u32,
    pub task: Task,
    pub stats: OperatorStats,
    /// The towers it cast on in this global, each with the tick its effect ends.
    towers: [Option<(StructureHandle, u32)>; TOWERS_TRACKED],
    seen: u32,
    /// The last tick its renew step ran (a walk or a `renew`), so the Standard job leaves it to the
    /// Critical one on that tick.
    renew_tick: Option<u32>,
}

impl Operator {
    fn learned(&self) -> [u8; 3] {
        self.account.map_or([0; 3], |a| a.powers.map(|p| p.level))
    }

    fn level_of(&self, power: PowerType) -> u8 {
        operator_power(power)
            .and_then(|i| self.learned().get(i).copied())
            .unwrap_or(0)
    }

    fn ready(&self, power: PowerType, now: u32) -> bool {
        self.level_of(power) > 0
            && operator_power(power)
                .and_then(|i| self.ready_at.get(i))
                .is_some_and(|&t| now >= t)
    }

    /// Whether this operator, not in the world, may be spawned at tick `at` by what the last
    /// account read showed (its room aside).
    fn may_spawn(&self, at: u32) -> bool {
        self.world.is_none()
            && at >= self.spawn_wait
            && self.account.is_some_and(|a| {
                !a.cooling && !a.deleting && !a.elsewhere && a.powers.iter().any(|p| p.level > 0)
            })
    }
}

/// One room an operator stands in or spawns in, gathered at [`Operators::begin`].
#[derive(Clone, Copy, Debug)]
struct Site {
    room: RoomName,
    /// The own power spawn, if the controller's level allows one.
    power_spawn: Option<(StructureHandle, Position)>,
    controller: Option<(StructureHandle, Position)>,
    terminal: Option<(StructureHandle, Position)>,
    /// The extensions' total energy capacity: the room's less its spawns' (V478 counts every
    /// extension that is not `off`). Unit: energy.
    extension_capacity: u32,
    /// The extensions' room for energy this tick (0 for a full room, which is not read). Unit:
    /// energy.
    extension_missing: u32,
    /// Its own spawns. Unit: spawns.
    spawns: u32,
    /// The container holding the most energy, with its energy.
    container: Option<(ObjectHandle, Position, u32)>,
}

/// The reads the next tick's snapshot makes for the module ([`Operators::reads`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OperatorReads {
    /// Read `Game.powerCreeps` at all.
    pub active: bool,
    /// Read the account data and the GPL.
    pub account: bool,
    /// The operators (by key) whose `ticksToLive` to read.
    pub lives: Vec<u64>,
    /// The rooms whose controller's `isPowerEnabled` to read, sorted.
    pub enabled: Vec<RoomName>,
    /// The rooms whose own terminal to read, sorted.
    pub terminals: Vec<RoomName>,
}

/// The module's state (module docs).
#[derive(Default)]
pub struct Operators {
    time: u32,
    /// `Game.powerCreeps` was read at least once in this global.
    read_once: bool,
    /// `Game.powerCreeps` was read this tick: only then do the operators act.
    read_now: bool,
    /// No `create` or `upgrade` goes out before this tick (after a refusal).
    account_wait: u32,
    /// The tick of an accepted `create` whose operator has not shown yet: no second one meanwhile.
    creating: Option<u32>,
    /// Scratch: the rooms the operators hold.
    taken: Vec<RoomName>,
    /// Each room's last terminal read for the module: the tick and the ops it showed.
    terminals_seen: Vec<(RoomName, u32, u32)>,
    operators: Vec<Operator>,
    /// The rooms with an own power spawn the controller's level allows, sorted, each its spawn.
    spawn_rooms: Vec<(RoomName, StructureHandle, Position)>,
    /// Whether an own power spawn of any level stands.
    any_power_spawn: bool,
    sites: Vec<Site>,
    gpl: Option<u32>,
    account_time: u32,
    /// An account read is wanted on the next tick.
    ask_account: bool,
    /// Rooms whose controller read `isPowerEnabled` true (it never resets, V474).
    enabled: Vec<RoomName>,
    /// Rooms whose terminal the next tick should read.
    want_terminals: Vec<RoomName>,
    orders: Vec<AccountOrder>,
    events: Vec<OperatorEvent>,
    reads: OperatorReads,
}

impl Operators {
    /// Starts the tick: the operators read this tick, matched to last tick's by key, and the rooms
    /// they work in.
    pub fn begin(&mut self, snap: &Snapshot) {
        let now = snap.tick.time;
        self.time = now;
        self.orders.clear();
        self.events.clear();
        self.want_terminals.clear();
        let st = &snap.structures;
        let rooms = &snap.rooms;
        let level_of = |room: RoomName| {
            rooms
                .row_of(room)
                .and_then(|r| rooms.controllers().get(r))
                .and_then(|c| match *c {
                    Controller::Mine { level } => Some(level),
                    _ => None,
                })
        };
        self.spawn_rooms.clear();
        self.any_power_spawn = false;
        for ((&kind, &pos), &h) in st.kinds().iter().zip(st.positions()).zip(st.handles()) {
            if kind != StructureType::PowerSpawn {
                continue;
            }
            self.any_power_spawn = true;
            let room = pos.room_name();
            let active = level_of(room)
                .is_some_and(|l| StructureType::PowerSpawn.controller_structures(u32::from(l)) > 0);
            if active && !self.spawn_rooms.iter().any(|&(r, _, _)| r == room) {
                self.spawn_rooms.push((room, h, pos));
            }
        }
        self.spawn_rooms.sort_by_key(|&(r, _, _)| r.packed_repr());
        let reads = &snap.operators;
        self.read_once |= reads.was_read();
        self.read_now = reads.was_read();
        if !self.read_now {
            // Nothing read (nothing could act, `Operators::reads`): the operators keep their state,
            // but none acts this tick.
            for op in &mut self.operators {
                op.world = None;
            }
            self.sites.clear();
            return;
        }
        for (row, read) in reads.rows().iter().enumerate() {
            let i = match self.operators.binary_search_by_key(&read.key, |o| o.key) {
                Ok(i) => i,
                Err(i) => {
                    self.operators.insert(
                        i,
                        Operator {
                            key: read.key,
                            row,
                            account: None,
                            world: None,
                            ready_at: [0; 3],
                            death: None,
                            home: None,
                            spawn_wait: 0,
                            task: Task::default(),
                            stats: OperatorStats::default(),
                            towers: [None; TOWERS_TRACKED],
                            seen: now,
                            renew_tick: None,
                        },
                    );
                    // A created operator has shown: another may be created.
                    self.creating = None;
                    i
                }
            };
            let Some(op) = self.operators.get_mut(i) else {
                continue;
            };
            op.seen = now;
            op.row = row;
            if let Some(acc) = read.account {
                op.account = Some(acc);
                for (t, p) in op.ready_at.iter_mut().zip(acc.powers) {
                    *t = now.saturating_add(p.cooldown);
                }
            }
            let was_out = op.world.is_some();
            op.world = read.world;
            match read.world {
                Some(w) => {
                    // V471: it dies once the tick reaches `ageTime - 1`, and `ticksToLive` is
                    // `ageTime` less the tick.
                    if let Some(ttl) = w.ticks_to_live {
                        op.death = Some(now.saturating_add(ttl).saturating_sub(1));
                    }
                    op.home = Some(w.pos.room_name());
                }
                None => {
                    op.death = None;
                    if was_out {
                        // It died or was killed: every death sets the spawn cooldown (V471), which
                        // the next account read shows.
                        if let Some(a) = op.account.as_mut() {
                            a.cooling = true;
                        }
                        self.ask_account = true;
                    }
                }
            }
        }
        self.operators.retain(|o| o.seen == now);
        if reads.account_read() {
            self.gpl = reads.gpl();
            self.account_time = now;
            self.ask_account = false;
        }
        // An unspawned operator takes the first room with a usable power spawn no other holds.
        let taken = &mut self.taken;
        taken.clear();
        taken.extend(
            self.operators
                .iter()
                .filter(|o| o.world.is_some())
                .filter_map(|o| o.home),
        );
        for op in self.operators.iter_mut().filter(|o| o.world.is_none()) {
            let keep = op.home.filter(|h| {
                !taken.contains(h) && self.spawn_rooms.iter().any(|&(r, _, _)| r == *h)
            });
            op.home = keep.or_else(|| {
                self.spawn_rooms
                    .iter()
                    .map(|&(r, _, _)| r)
                    .find(|r| !taken.contains(r))
            });
            if let Some(h) = op.home {
                taken.push(h);
            }
        }
        for op in &self.operators {
            let Some(w) = op.world else {
                continue;
            };
            let room = w.pos.room_name();
            if reads.enabled(room) == Some(true) && !self.enabled.contains(&room) {
                self.enabled.push(room);
            }
        }
        self.gather_sites(snap);
        for site in &self.sites {
            if let Some(t) = reads.terminal(site.room) {
                let seen = (site.room, now, t.ops);
                match self.terminals_seen.iter_mut().find(|e| e.0 == site.room) {
                    Some(e) => *e = seen,
                    None => self.terminals_seen.push(seen),
                }
            }
        }
    }

    /// The rooms spawned operators stand in, with what their steps need.
    fn gather_sites(&mut self, snap: &Snapshot) {
        self.sites.clear();
        for op in &self.operators {
            if let Some(w) = op.world {
                let room = w.pos.room_name();
                if !self.sites.iter().any(|s| s.room == room) {
                    self.sites.push(Site {
                        room,
                        power_spawn: None,
                        controller: None,
                        terminal: None,
                        extension_capacity: 0,
                        extension_missing: 0,
                        spawns: 0,
                        container: None,
                    });
                }
            }
        }
        if self.sites.is_empty() {
            return;
        }
        let st = &snap.structures;
        for (row, ((&kind, &pos), &h)) in st
            .kinds()
            .iter()
            .zip(st.positions())
            .zip(st.handles())
            .enumerate()
        {
            let Some(site) = self.sites.iter_mut().find(|s| s.room == pos.room_name()) else {
                continue;
            };
            match kind {
                StructureType::Controller => site.controller = Some((h, pos)),
                StructureType::Terminal => site.terminal = Some((h, pos)),
                StructureType::Spawn => site.spawns = site.spawns.saturating_add(1),
                StructureType::Extension => {
                    let free = st.free_energy().get(row).copied().unwrap_or(0);
                    site.extension_missing = site.extension_missing.saturating_add(free);
                }
                _ => {}
            }
        }
        let rooms = &snap.rooms;
        for site in &mut self.sites {
            site.power_spawn = self
                .spawn_rooms
                .iter()
                .find(|&&(r, _, _)| r == site.room)
                .map(|&(_, h, p)| (h, p));
            let capacity = rooms
                .row_of(site.room)
                .and_then(|r| rooms.energy().get(r))
                .map_or(0, |e| e.capacity);
            site.extension_capacity =
                capacity.saturating_sub(site.spawns.saturating_mul(SPAWN_ENERGY_CAPACITY));
        }
        let objects = &snap.objects;
        for (((&kind, &pos), &h), &amount) in objects
            .kinds()
            .iter()
            .zip(objects.positions())
            .zip(objects.handles())
            .zip(objects.amounts())
        {
            if kind != ObjectKind::Container {
                continue;
            }
            if let Some(site) = self.sites.iter_mut().find(|s| s.room == pos.room_name())
                && site.container.is_none_or(|(_, _, e)| amount > e)
            {
                site.container = Some((h, pos, amount));
            }
        }
    }

    /// The operators, by key.
    pub fn operators(&self) -> &[Operator] {
        &self.operators
    }

    /// One unit per operator, for the Standard job; none on a tick nothing was read.
    pub fn units(&self) -> u32 {
        if !self.read_now {
            return 0;
        }
        u32::try_from(self.operators.len()).unwrap_or(u32::MAX)
    }

    /// The account's GPL from the last account read.
    pub const fn gpl(&self) -> Option<u32> {
        self.gpl
    }

    /// The account's free levels by the last account read: the GPL less the levels its operators
    /// use (V468); `None` before the first read.
    pub fn free_levels(&self) -> Option<u32> {
        let gpl = self.gpl?;
        let used = used_levels(
            self.operators
                .iter()
                .map(|o| o.account.map_or(0, |a| a.level)),
        );
        Some(gpl.saturating_sub(used))
    }

    /// This tick's account calls, in order.
    pub fn orders(&self) -> &[AccountOrder] {
        &self.orders
    }

    /// This tick's events.
    pub fn events(&self) -> &[OperatorEvent] {
        &self.events
    }

    /// The rooms with a usable own power spawn, sorted.
    pub fn spawn_rooms(&self) -> impl Iterator<Item = RoomName> + '_ {
        self.spawn_rooms.iter().map(|&(r, _, _)| r)
    }

    /// The account's levels (the Optional job, module docs): on a tick the account was read, with a
    /// level free and `power_creeps.upgrade` on, one `create` or one `upgrade`.
    pub fn plan_account(&mut self, snap: &Snapshot, cfg: &PowerCreepsConfig, commit: &mut Commit) {
        if !cfg.enabled
            || !cfg.upgrade
            || !snap.operators.account_read()
            || self.time < self.account_wait
        {
            return;
        }
        // Every operator's data must be from this read; a new one shows it on its first.
        if self.operators.iter().any(|o| o.account.is_none()) {
            return;
        }
        if self.free_levels().unwrap_or(0) == 0 {
            return;
        }
        for op in &self.operators {
            let Some(acc) = op.account else {
                continue;
            };
            if let Some(power) = next_upgrade(acc.level, op.learned()) {
                self.orders.push(AccountOrder::Upgrade {
                    operator: op.row,
                    power,
                });
                commit.intents(1);
                self.ask_account = true;
                return;
            }
        }
        let all_done = self
            .operators
            .iter()
            .all(|o| o.account.is_some_and(|a| order_done(a.level, o.learned())));
        let rooms_left = self.spawn_rooms.len() > self.operators.len();
        // An accepted create shows from a later tick (V468): none again until it has, or until
        // `read_ticks` pass.
        let pending = self
            .creating
            .is_some_and(|t| self.time < t.saturating_add(cfg.read_ticks.max(1)));
        if !pending && (self.operators.is_empty() || (all_done && rooms_left)) {
            self.orders.push(AccountOrder::Create { serial: self.time });
            commit.intents(1);
            self.ask_account = true;
        }
    }

    /// Records the act step's result for account order `index` ([`Self::orders`]) and returns
    /// whether it was OK. A refused `create` or `upgrade` holds both for `power_creeps.read_ticks`;
    /// an accepted `create` holds the next until its operator shows; a spawn already waits
    /// `read_ticks` from its order. The account is read on the next tick either way (asked when
    /// the order went out).
    pub fn record_order(
        &mut self,
        index: usize,
        outcome: Outcome,
        cfg: &PowerCreepsConfig,
    ) -> bool {
        let Some(order) = self.orders.get(index).copied() else {
            return false;
        };
        let ok = outcome == Outcome::Ok;
        match order {
            AccountOrder::Create { .. } if ok => self.creating = Some(self.time),
            AccountOrder::Create { .. } | AccountOrder::Upgrade { .. } if !ok => {
                self.account_wait = self.time.saturating_add(cfg.read_ticks.max(1));
            }
            _ => {}
        }
        ok
    }

    /// One operator's tick (the Standard job, module docs). `firing` lists the towers a tower cast
    /// may go to this tick: those the towers' plan orders to attack in a fight worth it (the glue
    /// decides which).
    #[allow(clippy::too_many_arguments)]
    pub fn work_operator(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        firing: &[StructureHandle],
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        cfg: &PowerCreepsConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), Fault> {
        let now = self.time;
        let i = usize::try_from(unit).map_err(|_| Fault::new("unit out of range", unit))?;
        let op = self
            .operators
            .get(i)
            .copied()
            .ok_or(Fault::new("no operator for the unit", unit))?;
        if !cfg.enabled {
            self.set_task(i, Task::Off);
            return Ok(());
        }
        let task = match op.world {
            None => self.spawn_step(i, cfg, commit),
            Some(w) => {
                let mut step = Step {
                    now,
                    snap,
                    movement,
                    buffer,
                    mcfg,
                    commit,
                    cast: false,
                    tier: Tier::Standard,
                };
                self.world_step(i, w, firing, cfg, &mut step)
            }
        };
        self.set_task(i, task);
        Ok(())
    }

    /// One operator's renew step (the Critical `operators renew` job, ADR-050: the user's choice,
    /// so an operator outlives a critical bucket that stops the Standard tier; an operator that
    /// dies cannot spawn again for 8 real hours, V471). Only an operator in the world whose renew
    /// is due ([`Operators::renew_units`]) walks or renews; the Standard job's step then leaves the
    /// renew to it on this tick and casts PWR_GENERATE_OPS alone.
    #[allow(clippy::too_many_arguments)]
    pub fn renew_operator(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        cfg: &PowerCreepsConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), Fault> {
        let i = usize::try_from(unit).map_err(|_| Fault::new("unit out of range", unit))?;
        let op = self
            .operators
            .get(i)
            .copied()
            .ok_or(Fault::new("no operator for the unit", unit))?;
        let Some(w) = op.world else {
            return Ok(());
        };
        if !cfg.enabled {
            return Ok(());
        }
        let mut step = Step {
            now: self.time,
            snap,
            movement,
            buffer,
            mcfg,
            commit,
            cast: false,
            tier: Tier::Critical,
        };
        if self.renew_step(i, w, cfg, &mut step) {
            self.set_task(i, Task::Renewing);
        }
        Ok(())
    }

    /// One unit per operator for the Critical `operators renew` job on a tick one in the world is
    /// due to renew, else none (the job does not run).
    pub fn renew_units(&self, cfg: &PowerCreepsConfig) -> u32 {
        if !self.read_now || !cfg.enabled {
            return 0;
        }
        if self
            .operators
            .iter()
            .any(|o| self.renew_due(o, cfg).is_some())
        {
            u32::try_from(self.operators.len()).unwrap_or(u32::MAX)
        } else {
            0
        }
    }

    /// The power spawn an operator in the world renews at, with its range and the operator's
    /// ticks left, once its `ticksToLive` is at most its walk there plus `power_creeps.renew_ticks`
    /// (module docs). Power creeps have no fatigue (V482), so the walk is one tick a tile.
    fn renew_due(
        &self,
        op: &Operator,
        cfg: &PowerCreepsConfig,
    ) -> Option<(StructureHandle, Position, u32, u32)> {
        let w = op.world?;
        let death = op.death?;
        let room = w.pos.room_name();
        let (spawn, at) = self.sites.iter().find(|s| s.room == room)?.power_spawn?;
        let range = if at.room_name() == room {
            u32::from(Tile::of(w.pos).range(Tile::of(at)))
        } else {
            u32::MAX
        };
        let left = death.saturating_sub(self.time);
        (left <= range.saturating_add(cfg.renew_ticks)).then_some((spawn, at, range, left))
    }

    /// The renew step of operator `i` (in the world as `w`), at most once a tick: true when it
    /// walks to its power spawn or renews this tick, or already did in this tick's other job.
    fn renew_step(
        &mut self,
        i: usize,
        w: OperatorWorld,
        cfg: &PowerCreepsConfig,
        step: &mut Step<'_, '_>,
    ) -> bool {
        let now = step.now;
        let Some(op) = self.operators.get(i).copied() else {
            return false;
        };
        if op.renew_tick == Some(now) {
            return true;
        }
        let Some((spawn, at, range, left)) = self.renew_due(&op, cfg) else {
            return false;
        };
        if range <= u32::from(NEAR) {
            if step.push(w.creep, CreepIntent::Renew { target: spawn }) {
                self.events.push(OperatorEvent::Renew {
                    operator: op.row,
                    ticks_left: left,
                });
                if let Some(o) = self.operators.get_mut(i) {
                    o.death = None;
                    o.stats.renews = o.stats.renews.saturating_add(1);
                }
            }
        } else {
            step.go(w.creep, at, NEAR);
        }
        if let Some(o) = self.operators.get_mut(i) {
            o.renew_tick = Some(now);
        }
        true
    }

    fn set_task(&mut self, i: usize, task: Task) {
        if let Some(op) = self.operators.get_mut(i) {
            op.task = task;
        }
    }

    /// An operator not in the world: its spawn order when one may go out.
    fn spawn_step(&mut self, i: usize, cfg: &PowerCreepsConfig, commit: &mut Commit) -> Task {
        let now = self.time;
        let Some(op) = self.operators.get(i).copied() else {
            return Task::Unread;
        };
        let Some(acc) = op.account else {
            return Task::Unread;
        };
        if acc.deleting {
            return Task::Deleting;
        }
        if acc.cooling {
            return Task::Cooling;
        }
        if acc.elsewhere {
            return Task::Elsewhere;
        }
        if acc.powers.iter().all(|p| p.level == 0) {
            return Task::NoPower;
        }
        let Some((room, spawn, at)) = op
            .home
            .and_then(|h| self.spawn_rooms.iter().copied().find(|&(r, _, _)| r == h))
        else {
            return Task::NoRoom;
        };
        // No power creep may stand on the power spawn's tile (V470): only an operator can.
        let blocked = self
            .operators
            .iter()
            .any(|o| o.world.is_some_and(|w| w.pos == at));
        if blocked || now < op.spawn_wait {
            return Task::Spawning;
        }
        self.orders.push(AccountOrder::Spawn {
            operator: op.row,
            spawn,
            room,
        });
        commit.intents(1);
        self.ask_account = true;
        if let Some(o) = self.operators.get_mut(i) {
            o.spawn_wait = now.saturating_add(cfg.read_ticks.max(1));
        }
        Task::Spawning
    }

    /// An operator in the world: its step this tick (module docs).
    fn world_step(
        &mut self,
        i: usize,
        w: OperatorWorld,
        firing: &[StructureHandle],
        cfg: &PowerCreepsConfig,
        step: &mut Step<'_, '_>,
    ) -> Task {
        let now = step.now;
        let Some(op) = self.operators.get(i).copied() else {
            return Task::Unread;
        };
        let room = w.pos.room_name();
        let site = self.sites.iter().find(|s| s.room == room).copied();
        let Some(site) = site else {
            return Task::Idle;
        };
        let here = Tile::of(w.pos);
        let dist = |at: Position| {
            if at.room_name() == room {
                u32::from(here.range(Tile::of(at)))
            } else {
                u32::MAX
            }
        };
        // PWR_GENERATE_OPS goes out on any tick no other cast takes (module docs).
        let gen_yield = ops_yield(op.level_of(PowerType::GenerateOps));
        let gen_ready = op.ready(PowerType::GenerateOps, now) && gen_yield > 0;
        // 1. Renew: the Critical job's step this tick, or here should that job not have reached it.
        if self.renew_step(i, w, cfg, step) {
            self.generate(i, w, gen_ready, gen_yield, room, step);
            return Task::Renewing;
        }
        // 2. Enable the room's power.
        if !self.enabled.contains(&room) {
            let Some((controller, at)) = site.controller else {
                return Task::Idle;
            };
            if dist(at) <= u32::from(NEAR) {
                if step.push(w.creep, CreepIntent::EnableRoom { target: controller }) {
                    self.events.push(OperatorEvent::Enable {
                        operator: op.row,
                        room,
                    });
                }
            } else {
                step.go(w.creep, at, NEAR);
            }
            // No power works before the room is enabled (V475).
            return Task::Enabling;
        }
        // 3. A tower cast while the towers fight.
        let tower_info = POWER_INFO_OPERATE_TOWER;
        if !firing.is_empty()
            && op.ready(PowerType::OperateTower, now)
            && w.ops >= tower_info.ops
            && let Some((tower, at)) = self.tower_target(i, w, firing, step.snap)
        {
            let range = tower_info.range;
            if dist(at) <= range {
                let cast = CreepIntent::UsePower {
                    power: PowerType::OperateTower,
                    target: Some(Target::Structure(tower)),
                };
                if step.push(w.creep, cast) {
                    self.cast(i, PowerType::OperateTower, now);
                    if let Some(o) = self.operators.get_mut(i) {
                        o.towers_cast(tower, now.saturating_add(tower_info.duration));
                    }
                }
            } else {
                step.go(w.creep, at, u8::try_from(range).unwrap_or(NEAR));
                self.generate(i, w, gen_ready, gen_yield, room, step);
            }
            return Task::Tower;
        }
        // 4. An extension cast.
        let ext_level = op.level_of(PowerType::OperateExtension);
        let ext_info = POWER_INFO_OPERATE_EXTENSION;
        let reserve = if op.level_of(PowerType::OperateTower) > 0 {
            cfg.tower_reserve
        } else {
            0
        };
        let fill = extension_fill(ext_level, site.extension_capacity);
        let need =
            u32::try_from(u64::from(fill) * u64::from(cfg.extension_pct.clamp(1, 100)) / 100)
                .unwrap_or(u32::MAX)
                .max(1);
        let ext_want = ext_level > 0 && site.extension_missing >= need;
        let ext_ops = w.ops >= ext_info.ops.saturating_add(reserve);
        if ext_want && ext_ops && op.ready_at_ok(PowerType::OperateExtension, now) {
            self.ask_terminal(room);
        }
        if ext_want
            && op.ready(PowerType::OperateExtension, now)
            && ext_ops
            && let Some((target, at)) = Self::extension_source(&site, step.snap, need)
        {
            let range = ext_info.range;
            if dist(at) <= range {
                let cast = CreepIntent::UsePower {
                    power: PowerType::OperateExtension,
                    target: Some(target),
                };
                if step.push(w.creep, cast) {
                    self.cast(i, PowerType::OperateExtension, now);
                }
            } else {
                step.go(w.creep, at, u8::try_from(range).unwrap_or(NEAR));
                self.generate(i, w, gen_ready, gen_yield, room, step);
            }
            return Task::Extension;
        }
        // 5. Ops trips.
        let keep = cfg.ops_keep.min(w.capacity);
        let full = gen_yield > 0 && w.free() < gen_yield;
        let low = w.ops < keep / 2;
        // While low, the terminal is read again only when its last read showed ops, or once a
        // `read_ticks`: only this module and a market deal change its ops.
        let worth = self
            .terminals_seen
            .iter()
            .find(|e| e.0 == room)
            .is_none_or(|&(_, t, ops)| ops > 0 || now >= t.saturating_add(cfg.read_ticks.max(1)));
        if (full && w.ops > keep) || (low && worth) {
            self.ask_terminal(room);
        }
        if let (Some((th, tat)), Some(t)) = (site.terminal, step.snap.operators.terminal(room)) {
            if full && w.ops > keep && t.free > 0 {
                let amount = (w.ops - keep).min(t.free);
                if dist(tat) <= u32::from(NEAR) {
                    let give = CreepIntent::Transfer {
                        target: Target::Structure(th),
                        resource: rustedscreep_consts::ResourceType::Ops,
                        amount: Some(amount),
                    };
                    if step.push(w.creep, give)
                        && let Some(o) = self.operators.get_mut(i)
                    {
                        o.stats.deposits = o.stats.deposits.saturating_add(1);
                    }
                } else {
                    step.go(w.creep, tat, NEAR);
                }
                return Task::Depositing;
            }
            if low && t.ops > 0 && w.free() > 0 {
                let amount = t.ops.min(keep - w.ops).min(w.free());
                if amount > 0 {
                    if dist(tat) <= u32::from(NEAR) {
                        let take = CreepIntent::Withdraw {
                            target: th,
                            resource: rustedscreep_consts::ResourceType::Ops,
                            amount: Some(amount),
                        };
                        if step.push(w.creep, take)
                            && let Some(o) = self.operators.get_mut(i)
                        {
                            o.stats.withdraws = o.stats.withdraws.saturating_add(1);
                        }
                    } else {
                        step.go(w.creep, tat, NEAR);
                    }
                    self.generate(i, w, gen_ready, gen_yield, room, step);
                    return Task::Withdrawing;
                }
            }
        }
        // 6. Idle: ops, and a place near the terminal (or the power spawn); in a fight with the
        // tower power learned, near the nearest firing tower, so the next cast needs no walk.
        self.generate(i, w, gen_ready, gen_yield, room, step);
        let tower_post = (op.level_of(PowerType::OperateTower) > 0)
            .then(|| {
                let st = &step.snap.structures;
                firing
                    .iter()
                    .filter_map(|&h| st.positions().get(st.row_of(h)?).copied())
                    .filter(|at| at.room_name() == room)
                    .min_by_key(|&at| here.range(Tile::of(at)))
            })
            .flatten();
        let anchor = tower_post.or_else(|| site.terminal.or(site.power_spawn).map(|(_, at)| at));
        match anchor {
            Some(at) if dist(at) > ext_info.range => {
                step.go(w.creep, at, u8::try_from(ext_info.range).unwrap_or(NEAR));
            }
            Some(at) => step.movement.give_way(
                step.snap,
                w.creep,
                Some((at, u8::try_from(ext_info.range).unwrap_or(NEAR))),
            ),
            None => step.movement.give_way(step.snap, w.creep, None),
        }
        Task::Idle
    }

    /// PWR_GENERATE_OPS this tick if `ready`, its yield fits the store, and no cast took the tick.
    fn generate(
        &mut self,
        i: usize,
        w: OperatorWorld,
        ready: bool,
        gen_yield: u32,
        room: RoomName,
        step: &mut Step<'_, '_>,
    ) {
        if !ready || step.cast || !self.enabled.contains(&room) || w.free() < gen_yield {
            return;
        }
        let cast = CreepIntent::UsePower {
            power: PowerType::GenerateOps,
            target: None,
        };
        if step.push(w.creep, cast) {
            self.cast(i, PowerType::GenerateOps, self.time);
        }
    }

    /// Counts a cast pushed at tick `now`: the power is ready again `cooldown` ticks later (V476).
    fn cast(&mut self, i: usize, power: PowerType, now: u32) {
        let (Some(op), Some(p), Some(info)) = (
            self.operators.get_mut(i),
            operator_power(power),
            info(power),
        ) else {
            return;
        };
        if let Some(t) = op.ready_at.get_mut(p) {
            *t = now.saturating_add(info.cooldown);
        }
        if let Some(n) = op.stats.casts.get_mut(p) {
            *n = n.saturating_add(1);
        }
    }

    fn ask_terminal(&mut self, room: RoomName) {
        if !self.want_terminals.contains(&room) {
            self.want_terminals.push(room);
        }
    }

    /// The nearest firing tower in the operator's room whose effect from the bot's last cast has
    /// ended (module docs).
    fn tower_target(
        &self,
        i: usize,
        w: OperatorWorld,
        firing: &[StructureHandle],
        snap: &Snapshot,
    ) -> Option<(StructureHandle, Position)> {
        let op = self.operators.get(i)?;
        let room = w.pos.room_name();
        let here = Tile::of(w.pos);
        let st = &snap.structures;
        let towers = &snap.towers;
        towers
            .handles()
            .iter()
            .zip(towers.rows())
            .zip(towers.energy())
            .filter(|&((h, _), &energy)| energy >= TOWER_ENERGY_COST && firing.contains(h))
            .filter_map(|((&h, &row), _)| {
                let at = st.positions().get(usize::try_from(row).ok()?).copied()?;
                (at.room_name() == room).then_some((h, at))
            })
            .filter(|&(h, _)| op.tower_until(h).is_none_or(|until| self.time >= until))
            .min_by_key(|&(h, at)| (here.range(Tile::of(at)), h.slot()))
    }

    /// The extension power's source: the room's terminal or its fullest container, whichever holds
    /// more energy, if it holds at least `need`.
    fn extension_source(site: &Site, snap: &Snapshot, need: u32) -> Option<(Target, Position)> {
        let terminal = site.terminal.and_then(|(h, at)| {
            let t = snap.operators.terminal(site.room)?;
            Some((Target::Structure(h), at, t.energy))
        });
        let container = site.container.map(|(h, at, e)| (Target::Object(h), at, e));
        let best = match (terminal, container) {
            (Some(t), Some(c)) => Some(if c.2 > t.2 { c } else { t }),
            (t, c) => t.or(c),
        }?;
        (best.2 >= need).then_some((best.0, best.1))
    }

    /// The reads the next tick's snapshot makes (module docs).
    pub fn reads(&mut self, cfg: &PowerCreepsConfig) -> &OperatorReads {
        let next = self.time.saturating_add(1);
        let r = &mut self.reads;
        let out = self.operators.iter().any(|o| o.world.is_some());
        // The account is due every `read_ticks` while a power spawn stands: the GPL rises only by
        // processing, and an operator needs a power spawn to spawn.
        let due = self.any_power_spawn
            && (self.gpl.is_none()
                || next >= self.account_time.saturating_add(cfg.read_ticks.max(1))
                || self.operators.iter().any(|o| o.account.is_none()));
        let spawnable =
            !self.spawn_rooms.is_empty() && self.operators.iter().any(|o| o.may_spawn(next));
        // Read only while something can act: an operator in the world, a spawn that may go out, an
        // account read asked for or due; and once in a global.
        r.active =
            !self.read_once || (cfg.enabled && (out || spawnable || self.ask_account || due));
        r.account = r.active && (!self.read_once || self.ask_account || due);
        r.lives.clear();
        r.lives.extend(
            self.operators
                .iter()
                .filter(|o| o.world.is_some() && o.death.is_none())
                .map(|o| o.key),
        );
        r.enabled.clear();
        for o in &self.operators {
            if let Some(w) = o.world {
                let room = w.pos.room_name();
                if !self.enabled.contains(&room) && !r.enabled.contains(&room) {
                    r.enabled.push(room);
                }
            }
        }
        r.enabled.sort_by_key(|n| n.packed_repr());
        r.terminals.clear();
        r.terminals.extend_from_slice(&self.want_terminals);
        r.terminals.sort_by_key(|n| n.packed_repr());
        r.terminals.dedup();
        &self.reads
    }
}

impl Operator {
    /// Whether `power`'s cooldown ends by the next tick, so its read is worth asking for now.
    fn ready_at_ok(&self, power: PowerType, now: u32) -> bool {
        self.ready(power, now.saturating_add(1))
    }

    /// When the bot's last cast on `tower` ends, if it cast on it in this global.
    fn tower_until(&self, tower: StructureHandle) -> Option<u32> {
        self.towers
            .iter()
            .flatten()
            .find(|&&(h, _)| h == tower)
            .map(|&(_, until)| until)
    }

    fn towers_cast(&mut self, tower: StructureHandle, until: u32) {
        let slot = self
            .towers
            .iter()
            .position(|e| e.is_some_and(|(h, _)| h == tower))
            .or_else(|| self.towers.iter().position(Option::is_none))
            // At most the towers of one room (6 at RCL8) are cast on: else replace the oldest.
            .or_else(|| {
                self.towers
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, e)| e.map_or(0, |(_, u)| u))
                    .map(|(i, _)| i)
            });
        if let Some(e) = slot.and_then(|i| self.towers.get_mut(i)) {
            *e = Some((tower, until));
        }
    }
}

/// Towers whose effect one operator tracks: an RCL8 room's 6 (`CONTROLLER_STRUCTURES`) and a spare.
const TOWERS_TRACKED: usize = 8;

/// The borrows one operator's world step needs.
struct Step<'a, 'b> {
    now: u32,
    snap: &'a Snapshot,
    movement: &'b mut Movement,
    buffer: &'b mut IntentBuffer,
    mcfg: &'a MovementConfig,
    commit: &'b mut Commit,
    /// A `usePower` went out this tick (one a tick, V475).
    cast: bool,
    /// The tier of the job taking the step, whose CPU pays for its moves.
    tier: Tier,
}

impl Step<'_, '_> {
    /// Pushes `intent` for `creep`; true when the buffer took it.
    fn push(&mut self, creep: CreepHandle, intent: CreepIntent) -> bool {
        let is_cast = matches!(intent, CreepIntent::UsePower { .. });
        if is_cast && self.cast {
            return false;
        }
        let ok = self
            .buffer
            .push(self.snap, creep, intent, self.commit)
            .is_ok();
        if ok && is_cast {
            self.cast = true;
        }
        ok
    }

    fn go(&mut self, creep: CreepHandle, target: Position, range: u8) {
        let to = MoveTo {
            target,
            range,
            priority: MOVE_PRIORITY,
            tier: self.tier,
        };
        let _ = self
            .movement
            .request(self.snap, creep, to, self.mcfg, self.commit);
    }
}
