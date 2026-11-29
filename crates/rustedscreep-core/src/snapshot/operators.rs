//! The account's operators as the snapshot reads them (P9.7, ADR-050).
//!
//! An operator is a power creep: a hero unit that belongs to the account rather than to a room. It
//! is listed in `Game.powerCreeps` whether or not it stands in the world (V473). While it stands in a
//! room it is "spawned", and rustedscreep-wasm also pushes it into [`super::Creeps`] with no
//! identity, so movement and the intent buffer drive it as they drive a creep (no role's scan picks
//! up a row with no identity). Its row in [`OperatorSites`] then carries its handle there.
//!
//! What is read, and when (`economy::operators::Operators::reads` asks for it):
//! - Every tick the module is active (an own power spawn stands, or an operator stood in the world
//!   last tick): each operator's name (its key between ticks, [`operator_key`]) and whether it is
//!   spawned; for a spawned one its position, its ops and the rest of its store, and its
//!   `ticksToLive` while the module does not know its death tick.
//! - On an account tick ([`OperatorSites::account_read`]): each operator's level, its spawn cooldown
//!   and pending delete, the level and cooldown of each power the bot uses ([`OPERATOR_POWERS`]),
//!   and the account's global power level (GPL, `Game.gpl.level`).
//! - For the rooms the module names: the controller's `isPowerEnabled`, and the own terminal's
//!   energy, ops and free room.

use rustedscreep_consts::{Position, PowerType, RoomName};

use super::tables::{CreepHandle, StructureHandle};

/// The powers the bot uses (ADR-050), in the order of their index in [`OperatorAccount::powers`].
pub const OPERATOR_POWERS: [PowerType; 3] = [
    PowerType::GenerateOps,
    PowerType::OperateExtension,
    PowerType::OperateTower,
];

/// The index of `power` in [`OPERATOR_POWERS`], or `None` for a power the bot does not use.
pub const fn operator_power(power: PowerType) -> Option<usize> {
    match power {
        PowerType::GenerateOps => Some(0),
        PowerType::OperateExtension => Some(1),
        PowerType::OperateTower => Some(2),
        _ => None,
    }
}

/// The key an operator keeps between ticks: the 64-bit FNV-1a hash of its name's UTF-8 bytes. The
/// account's names are unique (V468), and a collision between two of a handful of names is not a
/// practical concern; the glue reads the name each tick, so a key never outlives its name.
pub fn operator_key(name: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    name.iter()
        .fold(OFFSET, |h, &b| (h ^ u64::from(b)).wrapping_mul(PRIME))
}

/// One power the bot uses, as an operator holds it (`powers[id]`, V486).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OperatorPower {
    /// Its level, 0 when not learned. Unit: power levels (at most 5).
    pub level: u8,
    /// Ticks left before it can be cast again (`cooldown`, 0 when ready). Unit: ticks.
    pub cooldown: u32,
}

/// An operator's account data, read on an account tick (module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OperatorAccount {
    /// Its level: the number of `upgrade`s it took. Unit: operator levels (at most
    /// `POWER_CREEP_MAX_LEVEL`).
    pub level: u32,
    /// The powers of [`OPERATOR_POWERS`], by index.
    pub powers: [OperatorPower; 3],
    /// It died or was killed less than `POWER_CREEP_SPAWN_COOLDOWN` (8 real hours) ago: the game
    /// shows `spawnCooldownTime` only while it lies in the future, and `spawn` returns ERR_TIRED
    /// (V470, V473).
    pub cooling: bool,
    /// The user ordered it deleted (`deleteTime` is set, V472). The bot never spawns it, since a spawn
    /// cancels the delete (V470).
    pub deleting: bool,
    /// It stands in the world on another shard: `shard` is set while this shard shows no `room`
    /// (V484). The bot never spawns it here.
    pub elsewhere: bool,
}

/// A spawned operator's state in the world, read every tick it stands there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperatorWorld {
    /// Its handle in [`super::Creeps`].
    pub creep: CreepHandle,
    /// Its row there this tick.
    pub row: u32,
    pub pos: Position,
    /// Ops in its store (`store.getUsedCapacity("ops")`). Unit: ops.
    pub ops: u32,
    /// Everything in its store (`store.getUsedCapacity()`). Unit: units.
    pub used: u32,
    /// Its store's capacity (`store.getCapacity()`: `POWER_CREEP_STORE_PER_LEVEL × (level + 1)`,
    /// V469). Unit: units.
    pub capacity: u32,
    /// `ticksToLive`, read only while the module asks for it (after a spawn, a renew, a reset).
    pub ticks_to_live: Option<u32>,
}

impl OperatorWorld {
    /// Room left in its store. Unit: units.
    pub const fn free(&self) -> u32 {
        self.capacity.saturating_sub(self.used)
    }
}

/// One of the account's operators this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperatorRead {
    /// Its key ([`operator_key`]).
    pub key: u64,
    /// Its account data on an account tick; `None` on other ticks.
    pub account: Option<OperatorAccount>,
    /// Its state while it stands in the world.
    pub world: Option<OperatorWorld>,
}

/// An own terminal the operator module asked for: its energy, ops and free room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperatorTerminal {
    pub handle: StructureHandle,
    pub at: Position,
    /// Its energy (`store.getUsedCapacity("energy")`). Unit: energy.
    pub energy: u32,
    /// Its ops (`store.getUsedCapacity("ops")`). Unit: ops.
    pub ops: u32,
    /// Its free room for anything (`store.getFreeCapacity()`, V401). Unit: units.
    pub free: u32,
}

/// The account's operators this tick (module docs).
#[derive(Default)]
pub struct OperatorSites {
    read: bool,
    account: bool,
    gpl: Option<u32>,
    rows: Vec<OperatorRead>,
    enabled: Vec<(RoomName, bool)>,
    terminal_rooms: Vec<RoomName>,
    terminals: Vec<OperatorTerminal>,
}

impl OperatorSites {
    pub(super) fn begin(&mut self) {
        self.read = false;
        self.account = false;
        self.gpl = None;
        self.rows.clear();
        self.enabled.clear();
        self.terminal_rooms.clear();
        self.terminals.clear();
    }

    /// Marks `Game.powerCreeps` read this tick, with the account data when `account` holds.
    pub fn set_read(&mut self, account: bool) {
        self.read = true;
        self.account = account;
    }

    /// Whether `Game.powerCreeps` was read this tick: on other ticks [`Self::rows`] is empty
    /// because nothing was read, not because there is no operator.
    pub const fn was_read(&self) -> bool {
        self.read
    }

    /// Whether this tick's read included the account data ([`OperatorRead::account`], the GPL).
    pub const fn account_read(&self) -> bool {
        self.account
    }

    /// Records the account's GPL (`Game.gpl.level`) on an account tick.
    pub fn set_gpl(&mut self, level: u32) {
        self.gpl = Some(level);
    }

    /// The account's GPL, if read this tick. Unit: power levels.
    pub const fn gpl(&self) -> Option<u32> {
        self.gpl
    }

    /// Adds an operator's read.
    pub fn push(&mut self, row: OperatorRead) {
        self.rows.push(row);
    }

    /// This tick's operators, in the order `Game.powerCreeps` gave them.
    pub fn rows(&self) -> &[OperatorRead] {
        &self.rows
    }

    /// Records whether `room`'s controller has power enabled (`isPowerEnabled`, V474, V486).
    pub fn set_enabled(&mut self, room: RoomName, enabled: bool) {
        match self.enabled.iter_mut().find(|(r, _)| *r == room) {
            Some(e) => e.1 = enabled,
            None => self.enabled.push((room, enabled)),
        }
    }

    /// Whether `room`'s controller has power enabled, if it was read this tick.
    pub fn enabled(&self, room: RoomName) -> Option<bool> {
        self.enabled
            .iter()
            .find(|(r, _)| *r == room)
            .map(|&(_, e)| e)
    }

    /// Names the rooms whose own terminal this tick's pass reads for the module.
    pub fn set_terminal_rooms(&mut self, rooms: &[RoomName]) {
        self.terminal_rooms.clear();
        self.terminal_rooms.extend_from_slice(rooms);
    }

    /// Whether the own terminal of `room` is read this tick.
    pub fn wants_terminal(&self, room: RoomName) -> bool {
        self.terminal_rooms.contains(&room)
    }

    /// Records the own terminal of `terminal.at`'s room, if that room was named. Returns whether it
    /// was taken.
    pub fn set_terminal(&mut self, terminal: OperatorTerminal) -> bool {
        let room = terminal.at.room_name();
        if !self.wants_terminal(room) || self.terminal(room).is_some() {
            return false;
        }
        self.terminals.push(terminal);
        true
    }

    /// `room`'s terminal, if read this tick.
    pub fn terminal(&self, room: RoomName) -> Option<&OperatorTerminal> {
        self.terminals.iter().find(|t| t.at.room_name() == room)
    }
}
