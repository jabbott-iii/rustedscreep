//! Power processing (ROADMAP P9.6, ADR-049): each owned room with an own power spawn at RCL8
//! processes the power its terminal holds, which raises the account's global power level (GPL:
//! level L needs `POWER_LEVEL_MULTIPLY × L^POWER_LEVEL_POW` power processed in all, V458), the
//! level that later allows power creeps (P9.7). The user's four choices: only the power the
//! terminal already holds, only the energy the upgraders cannot spend, the source haulers bring
//! the energy and a power hauler the power, and the power spawn built once it has work.
//!
//! - **Processing** ([`PowerRoom::process`]). One `processPower` call takes 1 power and
//!   `POWER_SPAWN_ENERGY_RATIO` (50) energy from the power spawn and adds 1 to the account's
//!   power (V456, V457; a power creep's PWR_OPERATE_POWER would take more, V461, and the bot has
//!   none). A spawn processes once a tick at most. The module orders one call every tick the
//!   Standard tier runs while the spawn holds both, so it never needs a read to keep going: after
//!   a read it counts the power and energy each call takes (the local model), and the next read
//!   replaces the count. Each call is an intent (0.2 CPU, V462), so the CPU follows the power
//!   processed, which only the energy limits.
//! - **The energy** ([`Powers::overflows`], the user's choice: only the energy the upgraders
//!   cannot spend). The power spawn joins the source haulers' deliveries after the controller
//!   container (`economy::Hauling::set_overflows`): a hauler takes its load there only while the
//!   container stands with no room for it, and never a load the container gave. At RCL8 the
//!   upgraders spend at most `CONTROLLER_MAX_UPGRADE_PER_TICK` a tick (V188), so what fills the
//!   container past that is exactly what they cannot spend; the module measures that surplus at
//!   the container instead of estimating it per creep life, so the upgraders never wait for it.
//!   The spawn takes no more energy than the power on hand can use: at most
//!   `held × POWER_SPAWN_ENERGY_RATIO` less what it holds, and at most `POWER_SPAWN_ENERGY_CAPACITY`;
//!   each hauler's transfer carries its claim as the amount, so the rest of a load stays in the
//!   hauler, and a hauler bound there keeps going while the spawn still takes its load.
//! - **The power hauler** ([`Role::PowerHauler`], name code `o`, priority
//!   [`PRIORITY_POWER_HAULER`], below the factory hauler). The lab hauler's body (CARRY and MOVE
//!   parts, a MOVE for every 2 CARRY, up to `power.hauler_carry`, 2: 100 power, a full spawn). One
//!   a room, requested while there is a load to carry ([`PowerRoom::has_work`]) and the Standard
//!   tier runs. An empty one ([`PowerRoom::task`]) withdraws power from the terminal, with the
//!   amount, when the power spawn has room for a whole load (or for all the terminal holds), so
//!   it makes one trip a load; a loaded one transfers it to the power spawn, with no amount, or
//!   back to the terminal when the spawn is full or `power.enabled` is off (V459: a power spawn
//!   takes only energy and power). Its body is left out of the upgraders' budget while it lives
//!   or is wanted ([`Powers::upkeeps`], `economy::Upgrading::set_power`).
//! - **Building the power spawn** ([`Powers::wants_power`]): a room wants one (`planner.power`
//!   places it only there, `planner::build::Gates::with_power`) once an own power spawn stands in
//!   it, or once its terminal holds at least `power.build_min` power.
//!
//! The reads (the snapshot's `PowerSites`): a room is tracked once it has an own power spawn, an
//! own terminal at a level that allows a power spawn (`CONTROLLER_STRUCTURES`, RCL8, V460), or a
//! power hauler. It is read (the power spawn's energy and power, the terminal's power and free
//! room) on the tick after one that asks for it ([`Powers::reads`]): the tick after a source
//! hauler's transfer into the power spawn, every tick the Standard tier runs while its power
//! hauler is out of the spawn with work, and otherwise once `power.read_ticks` have passed since
//! its last read. Processing needs no read (the local model above).
//!
//! One tick, as rustedscreep-wasm drives it:
//! 1. [`Powers::begin`] after the snapshot: the rooms, this tick's read of each, and each room's
//!    power haulers.
//! 2. The Critical `power` job runs [`Powers::plan_room`] per room, before the hauling job and the
//!    spawn plan: whether power is on hand (the job), whether the room wants a power spawn, the
//!    upkeep, the overflow, and the hauler's request. Then [`Powers::overflows`] goes to the
//!    haulers.
//! 3. The Standard `power work` job runs [`Powers::work_room`] per room: the call
//!    ([`Powers::orders`], which the act step issues as `processPower`) and, in a room read this
//!    tick, the hauler's move, withdraw or transfer.
//! 4. [`Powers::reads`]: the rooms the next tick's snapshot reads.
//!
//! Everything is kept in the heap. After a global reset a room's first read sets the count again,
//! and nothing is lost: the power and energy stay in the structures. Nothing is read from or
//! written to `Memory`.

use rustedscreep_consts::{
    CARRY_CAPACITY, POWER_SPAWN_ENERGY_CAPACITY, POWER_SPAWN_ENERGY_RATIO,
    POWER_SPAWN_POWER_CAPACITY, Position, ResourceType, RoomName, StructureType,
};

use super::labs::hauler_body;
use crate::config::{MovementConfig, PowerConfig};
use crate::intents::{CreepIntent, IntentBuffer, Outcome, Target};
use crate::movement::{MoveTo, Movement, Tile};
use crate::scheduler::{Commit, Fault, Tier};
use crate::snapshot::{Controller, CreepHandle, CreepStore, PowerRead, Snapshot, StructureHandle};
use crate::spawning::{BodySpec, EnergyBudget, Role, SpawnRequest, Spawner};

/// The spawn priority of a power hauler: below the factory hauler (63), so a room's labs and
/// factory are served before its power.
pub const PRIORITY_POWER_HAULER: u8 = 62;

/// How hard the power hauler's moves push past other creeps: as the factory hauler's.
const HAULER_MOVE_PRIORITY: u8 = 2;

/// Withdrawing and transferring reach 1 tile (`isNearTo`, V399, V400).
const NEAR: u8 = 1;

/// What a room's power spawn does, from its last read (module docs). The order is the order of
/// the checks, so a room shows the first that holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Why {
    /// `power.enabled` is off.
    Off,
    /// Not read yet in this global.
    #[default]
    Unread,
    /// The controller's level allows no power spawn (below RCL8): one standing is inactive (V460).
    Inactive,
    /// No own power spawn stands (the room may want one built, [`PowerRoom::wants`]).
    NoSpawn,
    /// Power is on hand: the power spawn processes it as the energy comes.
    Processing,
    /// No power in the terminal, the power spawn or the hauler.
    Idle,
}

impl Why {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Unread => "not read yet",
            Self::Inactive => "below its level",
            Self::NoSpawn => "no power spawn",
            Self::Processing => "processing",
            Self::Idle => "idle",
        }
    }
}

/// Why a room stopped processing, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// No power is left in the terminal, the power spawn or the hauler.
    OutOfPower,
    /// `power.enabled` was turned off, the power spawn is gone, or the level no longer allows it.
    Off,
}

impl Stop {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OutOfPower => "out of power",
            Self::Off => "off",
        }
    }
}

/// A power hauler of this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    pub handle: CreepHandle,
    pub serial: u64,
    pub row: usize,
    pub at: Position,
    pub spawning: bool,
    /// Its store: [`CreepStore::other`] is the power it holds, the only thing it takes.
    pub store: CreepStore,
}

/// One task of an empty power hauler ([`PowerRoom::task`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Task {
    /// Withdraw this much power from the terminal, for the power spawn.
    Load(u32),
}

/// One room's counters for the console.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PowerStats {
    pub reads: u32,
    /// Reads asked for by a source hauler's transfer into the power spawn.
    pub deliveries: u32,
    pub requests: u32,
    pub processed: u32,
    pub refused: u32,
    pub withdraws: u32,
    pub transfers: u32,
}

/// One `StructurePowerSpawn.processPower()` call for the act step (V456).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessOrder {
    pub room: RoomName,
    pub spawn: StructureHandle,
    /// The power spawn's row in this tick's structures (its JS object).
    pub row: u32,
}

/// A change in a room's processing, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerEvent {
    /// Power came on hand: what the room held.
    Started { room: RoomName, held: u32 },
    /// The room stopped: the calls ordered since it started, and why.
    Stopped {
        room: RoomName,
        processed: u32,
        stop: Stop,
    },
}

/// Where a hauler's load goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dest {
    Spawn,
    Terminal,
}

/// One room the module tracks.
#[derive(Clone, Debug)]
pub struct PowerRoom {
    pub name: RoomName,
    /// Whether this tick read the room.
    pub read: bool,
    /// The last read: its terminal and power spawn, the spawn's stock counted down by each call
    /// ordered since (the local model, module docs).
    pub seen: Option<PowerRead>,
    pub seen_time: u32,
    /// Whether power is on hand to process, at the last read (the job).
    pub active: bool,
    /// Calls ordered since the job started.
    pub processed: u32,
    pub why: Why,
    /// Whether the room wants a power spawn built ([`Powers::wants_power`]).
    pub wants: bool,
    /// The room's energy capacity at the last plan. Unit: energy.
    pub capacity: u32,
    pub haulers: Vec<Member>,
    /// Whether the hauler had work at the last work run (a task or a load).
    pub busy: bool,
    /// The tick of the last call ordered in this global.
    pub last_process: Option<u32>,
    /// No call until this tick (after a refused one).
    pub held_until: u32,
    /// Whether the power spawn takes the haulers' spare energy this tick ([`Powers::overflows`]).
    pub overflow: bool,
    /// Whether the room's controller level allows a power spawn (`CONTROLLER_STRUCTURES`), this
    /// tick: one in a room below it is inactive (V460) and gets no call.
    pub allowed: bool,
    seen_tick: u32,
    pub stats: PowerStats,
}

/// The power module's state for one global.
#[derive(Default)]
pub struct Powers {
    time: u32,
    rooms: Vec<PowerRoom>,
    events: Vec<PowerEvent>,
    orders: Vec<ProcessOrder>,
    reads: Vec<RoomName>,
    overflows: Vec<(RoomName, StructureHandle, Position, u32)>,
    wanted: Vec<RoomName>,
    upkeeps: Vec<(RoomName, u64)>,
}

impl Powers {
    /// Starts the tick (module docs, step 1).
    pub fn begin(&mut self, snap: &Snapshot) {
        self.time = snap.tick.time;
        self.events.clear();
        self.orders.clear();
        self.upkeeps.clear();
        self.overflows.clear();
        let now = self.time;
        let st = &snap.structures;
        let rooms = &snap.rooms;
        let allows = |name: RoomName| {
            rooms
                .row_of(name)
                .and_then(|r| rooms.controllers().get(r))
                .is_some_and(|c| match *c {
                    Controller::Mine { level } => {
                        StructureType::PowerSpawn.controller_structures(u32::from(level)) > 0
                    }
                    _ => false,
                })
        };
        for (&kind, pos) in st.kinds().iter().zip(st.positions()) {
            let name = pos.room_name();
            let tracked = match kind {
                StructureType::PowerSpawn => true,
                StructureType::Terminal => allows(name),
                _ => false,
            };
            if tracked {
                self.track(name, now);
            }
        }
        for room in &mut self.rooms {
            room.haulers.clear();
            room.read = false;
        }
        let creeps = &snap.creeps;
        for (row, (id, (&mine, &h))) in creeps
            .identities()
            .iter()
            .zip(creeps.my().iter().zip(creeps.handles()))
            .enumerate()
        {
            let Some(id) = id.filter(|id| id.role == Role::PowerHauler && mine) else {
                continue;
            };
            let Some(&at) = creeps.positions().get(row) else {
                continue;
            };
            let spawning = creeps.spawning().get(row).copied().unwrap_or(true);
            let store = creeps.stores().get(row).copied().unwrap_or_default();
            let ri = self.track(id.home, now);
            if let Some(room) = self.rooms.get_mut(ri) {
                room.haulers.push(Member {
                    handle: h,
                    serial: id.serial,
                    row,
                    at,
                    spawning,
                    store,
                });
            }
        }
        // A room dropped (no power spawn, no terminal at RCL8, no hauler) costs the upgraders
        // nothing more.
        for r in &self.rooms {
            if r.seen_tick != now {
                self.upkeeps.push((r.name, 0));
            }
        }
        self.rooms.retain(|r| r.seen_tick == now);
        for room in &mut self.rooms {
            room.haulers.sort_by_key(|m| m.serial);
            room.allowed = allows(room.name);
            if let Some(read) = snap.power.get(room.name) {
                room.read = true;
                room.seen = Some(*read);
                room.seen_time = now;
                room.stats.reads = room.stats.reads.saturating_add(1);
            }
        }
    }

    /// The index of `room`, added when missing; marks it tracked this tick.
    fn track(&mut self, room: RoomName, now: u32) -> usize {
        let key = room.packed_repr();
        match self
            .rooms
            .binary_search_by_key(&key, |r| r.name.packed_repr())
        {
            Ok(i) => {
                if let Some(r) = self.rooms.get_mut(i) {
                    r.seen_tick = now;
                }
                i
            }
            Err(i) => {
                self.rooms.insert(
                    i,
                    PowerRoom {
                        name: room,
                        read: false,
                        seen: None,
                        seen_time: 0,
                        active: false,
                        processed: 0,
                        why: Why::default(),
                        wants: false,
                        capacity: 0,
                        haulers: Vec::new(),
                        busy: false,
                        last_process: None,
                        held_until: 0,
                        overflow: false,
                        allowed: false,
                        seen_tick: now,
                        stats: PowerStats::default(),
                    },
                );
                i
            }
        }
    }

    /// The rooms, by name.
    pub fn rooms(&self) -> &[PowerRoom] {
        &self.rooms
    }

    /// The jobs' units: one a room.
    pub fn units(&self) -> u32 {
        u32::try_from(self.rooms.len()).unwrap_or(u32::MAX)
    }

    /// This tick's starts and stops.
    pub fn events(&self) -> &[PowerEvent] {
        &self.events
    }

    /// This tick's calls, for the act step.
    pub fn orders(&self) -> &[ProcessOrder] {
        &self.orders
    }

    /// Each room's power upkeep over a creep life (its hauler's body while one lives or is
    /// wanted), 0 while it has none, from this tick's plan runs and the rooms dropped at `begin`,
    /// for `economy::Upgrading::set_power`.
    pub fn upkeeps(&self) -> &[(RoomName, u64)] {
        &self.upkeeps
    }

    /// The power spawns that take the energy the controller container has no room for this tick,
    /// from the plan runs (module docs): room, power spawn, its place, and how much more it takes,
    /// for `economy::Hauling::set_overflows`.
    pub fn overflows(&self) -> &[(RoomName, StructureHandle, Position, u32)] {
        &self.overflows
    }

    /// The rooms that want a power spawn built (module docs), sorted by packed name, from the
    /// last plan runs: `economy::placement::Placement::set_power_rooms` takes them.
    pub fn wants_power(&mut self) -> &[RoomName] {
        self.wanted.clear();
        self.wanted
            .extend(self.rooms.iter().filter(|r| r.wants).map(|r| r.name));
        &self.wanted
    }

    /// The Critical half of unit `unit`'s tick (module docs, step 2): on a read tick the job and
    /// whether the room wants a power spawn; the upkeep; the overflow while `standard` (the
    /// Standard tier runs this tick, which delivers it); and the hauler's request while
    /// `standard`.
    pub fn plan_room(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        spawner: &mut Spawner,
        cfg: &PowerConfig,
        standard: bool,
    ) -> Result<(), Fault> {
        let ri = usize::try_from(unit).map_err(|_| Fault::new("unit out of range", unit))?;
        let Self {
            rooms,
            events,
            overflows,
            upkeeps,
            ..
        } = self;
        let r = rooms
            .get_mut(ri)
            .ok_or(Fault::new("no room for the unit", unit))?;
        let name = r.name;
        if let Some(row) = snap.rooms.row_of(name)
            && let Some(e) = snap.rooms.energy().get(row)
        {
            r.capacity = e.capacity;
        }
        if r.read || !cfg.enabled {
            r.advance(cfg, events);
            // Whether the room wants a power spawn changes only with what a read sees.
            r.wants = cfg.enabled
                && r.seen.is_some_and(|s| {
                    s.spawn.is_some() || s.terminal.is_some_and(|t| t.power >= cfg.build_min)
                });
        }
        r.why = r.why_now(cfg);
        let cap = cfg.hauler_carry.saturating_mul(CARRY_CAPACITY);
        let work = cfg.enabled && r.has_work(cap, cfg);
        let body = (work || !r.haulers.is_empty())
            .then(|| hauler_body(r.capacity, cfg.hauler_carry))
            .flatten();
        upkeeps.push((name, body.map_or(0, |b| u64::from(b.cost()))));
        r.overflow = false;
        if standard
            && cfg.enabled
            && r.allowed
            && r.active
            && let Some(sp) = r.seen.and_then(|s| s.spawn)
            && snap.structures.row_of(sp.handle).is_some()
        {
            // No more energy than the power on hand can use.
            let usable = u64::from(r.held())
                .saturating_mul(u64::from(POWER_SPAWN_ENERGY_RATIO))
                .saturating_sub(u64::from(sp.energy));
            let want = POWER_SPAWN_ENERGY_CAPACITY
                .saturating_sub(sp.energy)
                .min(u32::try_from(usable).unwrap_or(u32::MAX));
            if want > 0 {
                r.overflow = true;
                overflows.push((name, sp.handle, sp.at, want));
            }
        }
        if standard
            && work
            && r.haulers.is_empty()
            && let Some(body) = body
            && spawner
                .request(SpawnRequest {
                    home: name,
                    role: Role::PowerHauler,
                    remote: None,
                    body: BodySpec::Exact(body),
                    budget: EnergyBudget::Capacity,
                    priority: PRIORITY_POWER_HAULER,
                })
                .is_some()
        {
            r.stats.requests = r.stats.requests.saturating_add(1);
        }
        Ok(())
    }

    /// Whether the Standard work has a room to work: one with a call to order
    /// ([`PowerRoom::can_process`]), or read this tick with a hauler out of the spawn.
    pub fn has_work(&self, snap: &Snapshot, cfg: &PowerConfig) -> bool {
        self.rooms.iter().any(|r| {
            r.can_process(self.time, snap, cfg) || (r.read && r.haulers.iter().any(|m| !m.spawning))
        })
    }

    /// The Standard half of unit `unit`'s tick (module docs, step 3): the call while the power
    /// spawn holds a call's power and energy, then, in a room read this tick, the oldest
    /// hauler's move, withdraw or transfer. Call the units in order, one a room
    /// ([`Self::units`]).
    #[allow(clippy::too_many_arguments)]
    pub fn work_room(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        cfg: &PowerConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), Fault> {
        let now = self.time;
        let ri = usize::try_from(unit).map_err(|_| Fault::new("unit out of range", unit))?;
        let r = self
            .rooms
            .get_mut(ri)
            .ok_or(Fault::new("no room for the unit", unit))?;
        r.process(now, snap, cfg, &mut self.orders, commit);
        if !r.read {
            return Ok(());
        }
        let Some(h) = r.haulers.first().copied().filter(|m| !m.spawning) else {
            r.busy = false;
            return Ok(());
        };
        let Some(seen) = r.seen else {
            r.busy = false;
            return Ok(());
        };
        let here = Tile::of(h.at);
        let near =
            |at: Position| at.room_name() == h.at.room_name() && here.range(Tile::of(at)) <= NEAR;
        let store = h.store;
        // A load first: its power, or energy it should not hold.
        if store.energy > 0 || store.other > 0 {
            let kind = if store.other > 0 {
                ResourceType::Power
            } else {
                ResourceType::Energy
            };
            let Some(dest) = r.delivery(kind, cfg.enabled) else {
                // Nowhere to put it (a full terminal): no read is kept going for it.
                r.busy = false;
                return Ok(());
            };
            r.busy = true;
            let (target, at) = match (dest, seen.spawn, seen.terminal) {
                (Dest::Spawn, Some(sp), _) => (sp.handle, sp.at),
                (_, _, Some(t)) => (t.handle, t.at),
                _ => {
                    r.busy = false;
                    return Ok(());
                }
            };
            if !near(at) {
                go(snap, movement, h.handle, at, mcfg, commit);
                return Ok(());
            }
            if buffer
                .push(
                    snap,
                    h.handle,
                    CreepIntent::Transfer {
                        target: Target::Structure(target),
                        resource: kind,
                        amount: None,
                    },
                    commit,
                )
                .is_ok()
            {
                r.stats.transfers = r.stats.transfers.saturating_add(1);
            }
            return Ok(());
        }
        let cap = cfg.hauler_carry.saturating_mul(CARRY_CAPACITY);
        let task = r.task(store.free_all(), cap, cfg);
        r.busy = task.is_some();
        let (Some(Task::Load(n)), Some(t)) = (task, seen.terminal) else {
            return Ok(());
        };
        if !near(t.at) {
            go(snap, movement, h.handle, t.at, mcfg, commit);
            return Ok(());
        }
        if buffer
            .push(
                snap,
                h.handle,
                CreepIntent::Withdraw {
                    target: t.handle,
                    resource: ResourceType::Power,
                    amount: Some(n),
                },
                commit,
            )
            .is_ok()
        {
            r.stats.withdraws = r.stats.withdraws.saturating_add(1);
        }
        Ok(())
    }

    /// Records the act step's result for order `index` ([`Self::orders`]): a call that was not OK
    /// holds the room's calls for `power.read_ticks` (module docs). Returns whether this call
    /// started the hold.
    pub fn record_process(&mut self, index: usize, outcome: Outcome, cfg: &PowerConfig) -> bool {
        if outcome == Outcome::Ok {
            return false;
        }
        let Some(order) = self.orders.get(index).copied() else {
            return false;
        };
        let until = self.time.saturating_add(cfg.read_ticks.max(1));
        match self.rooms.iter_mut().find(|r| r.name == order.room) {
            Some(r) => {
                r.stats.refused = r.stats.refused.saturating_add(1);
                let started = r.held_until <= self.time;
                r.held_until = until;
                started
            }
            None => false,
        }
    }

    /// The rooms the next tick's snapshot reads (module docs), sorted by packed name: while
    /// `standard` (the Standard tier ran this tick, so the hauler's work could run), those whose
    /// hauler is out of the spawn with work ([`PowerRoom::can_act`]); while `power.enabled` is
    /// on, those in `delivered` (a source hauler's transfer into the power spawn went out this
    /// tick, `economy::HaulView::filled`) and those whose `power.read_ticks` read is due.
    pub fn reads(
        &mut self,
        cfg: &PowerConfig,
        standard: bool,
        delivered: &[RoomName],
    ) -> &[RoomName] {
        let next = self.time.saturating_add(1);
        self.reads.clear();
        let cap = cfg.hauler_carry.saturating_mul(CARRY_CAPACITY);
        for r in &mut self.rooms {
            let cadence =
                r.seen.is_none() || next >= r.seen_time.saturating_add(cfg.read_ticks.max(1));
            let fed = cfg.enabled && delivered.contains(&r.name);
            if fed {
                r.stats.deliveries = r.stats.deliveries.saturating_add(1);
            }
            if (standard && r.can_act(cap, cfg)) || fed || (cfg.enabled && cadence) {
                self.reads.push(r.name);
            }
        }
        &self.reads
    }
}

impl PowerRoom {
    /// The power the room holds: in its terminal and power spawn at the last read (the spawn's
    /// counted down since), and in its haulers' stores. Unit: units.
    pub fn held(&self) -> u32 {
        let (terminal, spawn) = self.seen.map_or((0, 0), |s| {
            (
                s.terminal.map_or(0, |t| t.power),
                s.spawn.map_or(0, |sp| sp.power),
            )
        });
        let carried = self
            .haulers
            .iter()
            .fold(0u32, |a, h| a.saturating_add(h.store.other));
        terminal.saturating_add(spawn).saturating_add(carried)
    }

    /// Whether power is on hand again from the last read, with a log event when it changes.
    fn advance(&mut self, cfg: &PowerConfig, events: &mut Vec<PowerEvent>) {
        let ready = cfg.enabled && self.allowed && self.seen.is_some_and(|s| s.spawn.is_some());
        let held = self.held();
        let next = ready && held > 0;
        if next == self.active {
            return;
        }
        if next {
            events.push(PowerEvent::Started {
                room: self.name,
                held,
            });
        } else {
            events.push(PowerEvent::Stopped {
                room: self.name,
                processed: self.processed,
                stop: if ready { Stop::OutOfPower } else { Stop::Off },
            });
        }
        self.active = next;
        self.processed = 0;
    }

    fn why_now(&self, cfg: &PowerConfig) -> Why {
        if !cfg.enabled {
            return Why::Off;
        }
        let Some(s) = self.seen else {
            return Why::Unread;
        };
        if !self.allowed {
            Why::Inactive
        } else if s.spawn.is_none() {
            Why::NoSpawn
        } else if self.active {
            Why::Processing
        } else {
            Why::Idle
        }
    }

    /// The task of an empty hauler with `free` room in a store of `cap` (module docs): withdraw
    /// power from the terminal when the power spawn has room for a whole load (`cap`, at most
    /// `POWER_SPAWN_POWER_CAPACITY`) or for all the terminal holds; `None` with nothing to do.
    ///
    /// Uses: `POWER_SPAWN_POWER_CAPACITY`.
    pub fn task(&self, free: u32, cap: u32, cfg: &PowerConfig) -> Option<Task> {
        if free == 0 || !cfg.enabled || !self.allowed {
            return None;
        }
        let s = self.seen?;
        let sp = s.spawn?;
        let t = s.terminal?;
        if t.power == 0 {
            return None;
        }
        let room = POWER_SPAWN_POWER_CAPACITY.saturating_sub(sp.power);
        let whole = cap.min(POWER_SPAWN_POWER_CAPACITY).min(t.power).max(1);
        if room < whole {
            return None;
        }
        let n = room.min(free).min(t.power);
        (n > 0).then_some(Task::Load(n))
    }

    /// Where a hauler's load of `kind` goes: power to the power spawn while it has room and
    /// `enabled`, anything else (and power the spawn cannot take) to the terminal while it has
    /// room; `None` when neither can take it.
    ///
    /// Uses: `POWER_SPAWN_POWER_CAPACITY`.
    fn delivery(&self, kind: ResourceType, enabled: bool) -> Option<Dest> {
        let s = self.seen?;
        let for_spawn = enabled
            && kind == ResourceType::Power
            && s.spawn
                .is_some_and(|sp| sp.power < POWER_SPAWN_POWER_CAPACITY);
        if for_spawn {
            Some(Dest::Spawn)
        } else if s.terminal.is_some_and(|t| t.free > 0) {
            Some(Dest::Terminal)
        } else {
            None
        }
    }

    /// Whether the power spawn has work for its hauler (module docs): for each hauler, a load it
    /// holds that can be delivered, or, empty, a task for its store; with no hauler yet, a task
    /// for an empty one of `cap`. A load with nowhere to go is no work.
    pub fn has_work(&self, cap: u32, cfg: &PowerConfig) -> bool {
        if self.haulers.is_empty() {
            return self.task(cap.max(CARRY_CAPACITY), cap, cfg).is_some();
        }
        self.haulers.iter().any(|h| {
            if h.store.other > 0 {
                self.delivery(ResourceType::Power, cfg.enabled).is_some()
            } else if h.store.energy > 0 {
                self.delivery(ResourceType::Energy, cfg.enabled).is_some()
            } else {
                self.task(h.store.free_all(), h.store.capacity, cfg)
                    .is_some()
            }
        })
    }

    /// Whether the hauler, out of the spawn, may act on the next tick: it had work at the last
    /// work run, or, while `power.enabled`, the last read leaves it some ([`Self::has_work`]; a
    /// hauler just out of the spawn). An idle one is read on the cadence instead.
    pub fn can_act(&self, cap: u32, cfg: &PowerConfig) -> bool {
        self.haulers.iter().any(|h| !h.spawning)
            && (self.busy || (cfg.enabled && self.has_work(cap, cfg)))
    }

    /// Whether a call goes out this tick ([`Self::process`]): `power.enabled`, a level that allows
    /// the power spawn, no hold, the spawn standing this tick, and a call's power and energy in it
    /// by the local model (V456).
    ///
    /// Uses: `POWER_SPAWN_ENERGY_RATIO`.
    pub fn can_process(&self, now: u32, snap: &Snapshot, cfg: &PowerConfig) -> bool {
        cfg.enabled
            && self.allowed
            && now >= self.held_until
            && self.seen.and_then(|s| s.spawn).is_some_and(|sp| {
                sp.power >= 1
                    && sp.energy >= POWER_SPAWN_ENERGY_RATIO
                    && snap.structures.row_of(sp.handle).is_some()
            })
    }

    /// Orders this tick's call when [`Self::can_process`], and counts its power and energy out of
    /// the local model (V457: 1 power and `POWER_SPAWN_ENERGY_RATIO` energy).
    ///
    /// Uses: `POWER_SPAWN_ENERGY_RATIO`.
    fn process(
        &mut self,
        now: u32,
        snap: &Snapshot,
        cfg: &PowerConfig,
        orders: &mut Vec<ProcessOrder>,
        commit: &mut Commit,
    ) {
        if !self.can_process(now, snap, cfg) {
            return;
        }
        let Some(sp) = self.seen.as_mut().and_then(|s| s.spawn.as_mut()) else {
            return;
        };
        let Some(row) = snap
            .structures
            .row_of(sp.handle)
            .and_then(|r| u32::try_from(r).ok())
        else {
            return;
        };
        orders.push(ProcessOrder {
            room: self.name,
            spawn: sp.handle,
            row,
        });
        commit.intents(1);
        sp.power = sp.power.saturating_sub(1);
        sp.energy = sp.energy.saturating_sub(POWER_SPAWN_ENERGY_RATIO);
        self.last_process = Some(now);
        self.processed = self.processed.saturating_add(1);
        self.stats.processed = self.stats.processed.saturating_add(1);
    }
}

/// A move for `creep` to next to `target`, in the Standard tier; refusals are left to movement
/// (it reports them in its own counters).
fn go(
    snap: &Snapshot,
    movement: &mut Movement,
    creep: CreepHandle,
    target: Position,
    mcfg: &MovementConfig,
    commit: &mut Commit,
) {
    let to = MoveTo {
        target,
        range: NEAR,
        priority: HAULER_MOVE_PRIORITY,
        tier: Tier::Standard,
    };
    let _ = movement.request(snap, creep, to, mcfg, commit);
}
