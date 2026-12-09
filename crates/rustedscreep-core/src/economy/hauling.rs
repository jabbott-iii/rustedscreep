//! Haulers (ROADMAP P3.3, ADR-025): creeps of CARRY and MOVE parts that carry a mined source's
//! energy from its mining tile to the room's spawns and extensions, then to the controller
//! container, so the opening's workers stop walking between the sources and the controller.
//!
//! A source gets haulers once its miner is paid for (`economy::mining`'s plan gives it a body), no
//! link carries its energy ([`MineSource::linked`]), and the room's controller container stands
//! (a container at [`MinePlan::controller_container`]). Their body and count come from the source's
//! yield and the longer of its two trips, the mining plan's way from the spawn and this plan's way
//! to the container, with each load handed over at most the level's extension capacity a tick
//! ([`hauler_plan`], with `hauling.margin_pct` to spare and at most `hauling.max_per_source`).
//!
//! One tick, as rustedscreep-wasm drives it:
//! 1. [`Hauling::begin`] after the snapshot: the owned rooms (the jobs' units, by name) and each
//!    room's haulers (own creeps whose name says `hauler` and that room, by id).
//! 2. The Critical `hauling` job runs [`Hauling::plan_room`] per room, after `mining` and before
//!    `opening` and the spawn job: the room's plan (built again when movement's grid version, the
//!    room's capacity, the container's place, the mining plan's sources or the sizing's two values
//!    change), each hauler's source, one spawn request per source short of haulers while its miner
//!    is next to it, every hauler's mode and task, and the Critical tasks' intents and moves: taking
//!    at the mining tile, waiting there, and filling.
//! 3. The Standard `hauling work` job runs [`Hauling::work_room`] per room with a hauler to store
//!    this tick ([`Hauling::work_count`]): the transfers into the controller container (hauling,
//!    which CLAUDE.md puts in Standard).
//!
//! A hauler gathers until its store is full and delivers until it is empty. Gathering, it takes the
//! pile on its source's mining tile first (piles decay, V193), else a whole load from the container
//! there, else waits next to the tile; one whose source has no miner next to it delivers what it
//! holds. While the room's spawn queue waits for energy (P5.3, `Spawner::waits_for_energy`) it
//! does not wait: what it holds goes to the spawns at once while they have room, and, while they
//! have more room than the haulers hold, an empty one takes a whole load from a mining tile no
//! hauler takes from (a pile before a container), the nearest, else from the controller container;
//! a load from the controller container is never stored back there (it waits for the spawns' room). Delivering, it fills the spawns and extensions with room (nearest first, reserved per
//! tick; last tick's fillers first), else, once they are full, the towers with at least
//! `hauling.tower_refill_min` room (P7.2), else the terminal while the room's factory wants energy
//! (P9.3, ADR-046's "the haulers fill the terminal": [`Hauling::set_banks`], up to
//! `factory.energy_keep`; the same banks carry a send's or a deal's fee, ADR-047 and ADR-048
//! amendment 2), else the controller container while it has room, else, with a load the
//! controller container gave for no one, the power spawn while it processes and the container
//! stands with no room for the load (P9.6, ADR-049's "only the energy the upgraders cannot
//! spend": [`Hauling::set_overflows`], a Standard task with the amount claimed, kept while the
//! power spawn takes the load). Its intent goes out on the tick it starts next to the target; its
//! task is chosen again next tick.
//!
//! Strays come first (ADR-067, the user's request to clean up dropped energy before it decays). A
//! stray is energy lying in the room off its mining plan's tiles: a pile, which loses
//! `ceil(amount / ENERGY_DECAY)` a tick (V193), or a tombstone or ruin, which loses nothing until
//! it vanishes and leaves its store as a pile on its tile (V194, V195). A gathering hauler takes
//! the stray it went for last tick while that still holds energy; else the nearest pile, then the
//! nearest tombstone or ruin, that still holds `hauling.stray_min` on its arrival (or what its store
//! needs, if less); and only then its mining tile's load. While the room's spawn queue waits for
//! energy (P5.3), a hauler that holds some delivers first, and an empty one takes only a stray that
//! fills its store, as P5.3 asks of the other stores. No stray is listed while an armed hostile
//! stands in the room, nor for `hauling.stray_wait_ticks` after one was last seen (a tombstone of a
//! hostile the towers killed often lies outside the rampart line, and a hostile that steps over the
//! edge and back would otherwise turn the haulers every tick).
//!
//! The opening reads [`Hauling::view`]: the sources whose haulers work this tick (its workers take
//! that energy at the controller container, sized with no walk, as at a linked source), whether a
//! hauler works in the room (its workers then fill nothing), and the energy the haulers took this
//! tick (so no worker takes it too).
//!
//! Remote haulers (P6.2, ADR-029's "home sinks") join a room's haulers as guests while they are in
//! their home room with energy ([`super::is_guest`]): they deliver as the room's own haulers do
//! (the spawns and extensions, then the controller container), have no source, are not counted in
//! the room's haulers or its requests, and leave when empty, when `economy::Remotes` sends them
//! back.
//!
//! Haulers keep their source and mode between ticks in the heap; after a global reset they get a
//! source again (the most wanted one relative to its haulers) and a mode from their store. Nothing
//! is read from or written to `Memory`.

use rustedscreep_consts::{
    CARRY_CAPACITY, CONTAINER_CAPACITY, ENERGY_DECAY, Part, Position, ResourceType, RoomName,
    StructureType, extension_energy_capacity,
};

use super::mining::{MinePlan, MineSource, Mined};
use super::sizing::{Trip, hauler_plan, walk_ticks_max};
use crate::config::{HaulingConfig, MovementConfig, SpawnConfig};
use crate::intents::{CreepIntent, IntentBuffer, Target};
use crate::movement::{Dial, FlowField, Goal, MoveError, MoveTo, Movement, Tile, UNREACHED};
use crate::scheduler::{Commit, Fault, Tier};
use crate::snapshot::{
    Controller, CreepHandle, ObjectHandle, ObjectKind, Snapshot, StructureHandle,
};
use crate::spawning::{Body, BodySpec, EnergyBudget, Role, SpawnRequest, Spawner, is_due, lead};

/// The spawn priority of a hauler request: below a miner's (`PRIORITY_MINER`, whose source a hauler
/// would wait at), above the opening's normal worker requests (`PRIORITY_NORMAL`), below a room
/// short of workers or recovering (`PRIORITY_LOW`, `PRIORITY_RECOVERY`).
pub const PRIORITY_HAULER: u8 = 115;

/// Taking, filling and transferring reach 1 tile (`isNearTo`, V108, V190, V191, V192).
const NEAR: u8 = 1;

/// Targets movement found no way to that a room remembers at once.
const UNREACHABLE_MAX: usize = 16;

/// What a hauler does this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HaulTask {
    /// `pickup` of the pile on its source's mining tile, or `withdraw` from the container there;
    /// or a stray's `pickup` (a pile) or `withdraw` (a tombstone or ruin), ADR-067.
    Take(ObjectHandle),
    /// Next to its source's mining tile while too little energy lies there for a whole load.
    Wait(Position),
    /// `transfer` to a spawn or an extension, a tower (P7.2), or the factory's terminal (P9.3).
    Fill(StructureHandle),
    /// `transfer` to the controller container.
    Store(ObjectHandle),
    /// Nothing to do: it makes way.
    Idle,
    /// `transfer` to the power spawn of energy the controller container has no room for (P9.6,
    /// ADR-049, [`Hauling::set_overflows`]): the power spawn, and the amount claimed (at most what
    /// the power on hand can use; the rest of the load stays in the hauler).
    Overflow(StructureHandle, u32),
}

impl HaulTask {
    /// The tier of the job that runs it: what keeps the spawns filled is Critical (as the opening's
    /// taking and filling), the controller's share is hauling, Standard.
    pub const fn tier(self) -> Tier {
        match self {
            Self::Take(_) | Self::Wait(_) | Self::Fill(_) | Self::Idle => Tier::Critical,
            Self::Store(_) | Self::Overflow(..) => Tier::Standard,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Take(_) => "take",
            Self::Wait(_) => "wait",
            Self::Fill(_) => "fill",
            Self::Store(_) => "store",
            Self::Idle => "idle",
            Self::Overflow(..) => "overflow",
        }
    }

    /// Every kind, in a fixed order (the order of [`HaulStats::tasks`]).
    pub const KINDS: [&'static str; 6] = ["take", "wait", "fill", "store", "idle", "overflow"];

    const fn kind_index(self) -> usize {
        match self {
            Self::Take(_) => 0,
            Self::Wait(_) => 1,
            Self::Fill(_) => 2,
            Self::Store(_) => 3,
            Self::Idle => 4,
            Self::Overflow(..) => 5,
        }
    }

    /// How hard its moves push past other creeps (`MoveTo::priority`): above the opening's workers
    /// that wait or take at the container (2), below a miner (4).
    const fn move_priority(self) -> u8 {
        match self {
            Self::Fill(_) | Self::Store(_) | Self::Overflow(..) => 3,
            Self::Take(_) | Self::Wait(_) => 2,
            Self::Idle => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Gather,
    Deliver,
}

/// One source in a room's hauling plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HaulSource {
    pub source: Position,
    /// Its mining tile, where its miner stands and its haulers take.
    pub tile: Position,
    /// The trip its haulers are sized for: the longer, in tiles and in cost, of the mining plan's
    /// way from the spawn and the way from next to the tile to next to the controller container.
    pub trip: Trip,
    /// Its haulers' body at the room's capacity ([`hauler_plan`]), `None` when none fits.
    pub body: Option<Body>,
    /// Haulers it gets: [`hauler_plan`]'s count, at most `hauling.max_per_source`. Unit: creeps.
    pub want: u32,
}

/// One source of the mining plan as a hauling plan was built from it (part of its key).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HaulInput {
    pub source: Position,
    pub tile: Option<Position>,
    /// The mining plan's way from the spawn to the tile.
    pub trip: Option<Trip>,
    /// A link carries its energy ([`MineSource::linked`]).
    pub linked: bool,
    /// Its miner is paid for (the mining plan has a body for it).
    pub paid: bool,
}

impl HaulInput {
    fn of(s: &MineSource) -> Self {
        Self {
            source: s.source,
            tile: s.tile,
            trip: s.trip,
            linked: s.linked,
            paid: s.body.is_some(),
        }
    }
}

/// A room's hauling plan: built again when its key changes (module docs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HaulPlan {
    pub version: u32,
    pub capacity: u32,
    /// The most one transfer puts into a fill: the level's `EXTENSION_ENERGY_CAPACITY`.
    pub unload: u32,
    /// The controller container the plan was built for.
    pub container: Position,
    pub margin_pct: u32,
    pub max_per_source: u32,
    /// The mining plan's sources it was built from.
    pub inputs: Vec<HaulInput>,
    pub sources: Vec<HaulSource>,
}

/// One room's counters for the console, from its last run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HaulStats {
    pub time: u32,
    /// Haulers of the room, spawning ones included, and of them the ones out of the spawn.
    pub haulers: u32,
    pub working: u32,
    /// Remote haulers delivering in the room this tick (P6.2, not in `haulers`).
    pub guests: u32,
    /// Haulers the plan wants, over its sources.
    pub want: u32,
    /// Hauler requests made this tick.
    pub requested: u32,
    /// Haulers due for replacement (P5.2): they work on, but their source counts them no more.
    pub due: u32,
    /// Haulers per task, in [`HaulTask::KINDS`] order.
    pub tasks: [u32; HaulTask::KINDS.len()],
    /// Sources whose haulers work this tick ([`HaulView::hauled`]).
    pub hauled: u32,
    /// The controller container stands.
    pub container: bool,
    /// Strays this tick (ADR-067): loose energy off the mining tiles, in piles, tombstones and
    /// ruins, while no armed hostile stands in the room; their energy; and the haulers sent to
    /// them. Unit: objects, energy, creeps.
    pub strays: u32,
    pub stray_energy: u32,
    pub on_strays: u32,
}

/// What the opening reads of a room's haulers this tick ([`Hauling::view`]). The default (no
/// hauler, nothing hauled) is what a room with no hauling run this tick gets.
#[derive(Clone, Copy, Debug, Default)]
pub struct HaulView<'a> {
    /// The controller container's place, where the hauled sources' energy goes.
    pub container: Option<Position>,
    /// Mined sources whose haulers work this tick: the opening's workers take their energy at the
    /// container instead of the mining tile.
    pub hauled: &'a [Position],
    /// A hauler of the room out of the spawn hauls a source mined this tick (`hauled` is not
    /// empty): the spawns and extensions are its to fill.
    pub fills: bool,
    /// Energy the haulers take this tick, per object: no worker should take it too. Unit: energy.
    pub taken: &'a [(ObjectHandle, u32)],
    /// Room the haulers fill this tick, per spawn or extension, and whether a hauler's transfer
    /// into it goes out this tick (one is next to it): a worker that fills too (in a recovery, or
    /// while no source is hauled) leaves the room claimed to them, and the whole structure while a
    /// transfer goes out (a worker's transfer, with no amount, would fill all it finds and leave
    /// the hauler's, processed after it, billed for nothing; P3.4). Unit: energy.
    pub filled: &'a [(StructureHandle, u32, bool)],
}

impl HaulView<'_> {
    /// `mined` as the opening should see it: a hauled source's energy goes to the controller
    /// container ([`Mined::link`]) unless a link carries it already.
    pub fn redirect(&self, m: Mined) -> Mined {
        match (m.link, self.container) {
            (None, Some(c)) if self.hauled.contains(&m.source) => Mined { link: Some(c), ..m },
            _ => m,
        }
    }
}

struct HaulRoom {
    name: RoomName,
    row: Option<usize>,
    plan: Option<HaulPlan>,
    /// Members of [`Hauling::members`] that belong to it this tick.
    members: (usize, usize),
    /// This tick's view (cleared in [`Hauling::begin`], so a room whose run faulted shows none).
    container: Option<Position>,
    hauled: Vec<Position>,
    fills: bool,
    taken: Vec<(ObjectHandle, u32)>,
    filled: Vec<(StructureHandle, u32, bool)>,
    /// Targets movement found no way to, each skipped until the tick given
    /// (`movement.route_retry_ticks` later). At most [`UNREACHABLE_MAX`], oldest dropped first.
    unreachable: Vec<(Position, u32)>,
    /// The last tick an armed hostile was seen in the room while strays lay there (ADR-067): no
    /// stray is listed until `hauling.stray_wait_ticks` after it.
    armed_at: Option<u32>,
    stats: HaulStats,
}

/// One hauler of this tick, in the order the jobs walk them: by room, then by id.
#[derive(Clone, Copy, Debug)]
struct Member {
    room: usize,
    key: u128,
    row: usize,
    handle: CreepHandle,
    /// A remote hauler delivering in its home room (P6.2): no source, always delivering.
    guest: bool,
}

/// A hauler's state between ticks, in the slot of its handle.
#[derive(Clone, Copy, Debug)]
struct Hauler {
    handle: CreepHandle,
    mode: Mode,
    /// The source it hauls for (by position: sources never move).
    source: Option<Position>,
    task: HaulTask,
    /// What it holds came from the controller container for a waiting spawn queue (P5.3): it is
    /// never stored back there, so a take and a store never cancel out. Cleared once it is empty.
    from_store: bool,
}

/// Hauling's state for one global.
#[derive(Default)]
pub struct Hauling {
    time: u32,
    rooms: Vec<HaulRoom>,
    members: Vec<Member>,
    /// Indexed by creep handle slot.
    haulers: Vec<Option<Hauler>>,
    field: FlowField,
    dial: Dial,
    /// Scratch, kept for its capacity: the room's spawns and extensions with room (handle, place,
    /// room left to reserve), its sources (place, capacity), the piles and containers on its plan's
    /// mining tiles (handle, place, kind, energy left to reserve), the controller container (handle,
    /// place, room left to reserve), each plan source's haulers this tick, and the delivering
    /// haulers (member index, range to the nearest fill, last tick's task).
    fills: Vec<(StructureHandle, Position, u32)>,
    /// Whether this tick's `fills` are the towers (P7.2: the spawns and extensions are full) or
    /// the factory's terminal (P9.3: the towers are full too), which the spawn queue's refill
    /// (P5.3) does not count.
    tower_fills: bool,
    /// The terminals that take the haulers' energy this tick (P9.3, ADR-046, [`Self::set_banks`]):
    /// room, terminal, its place, and how much more it takes. Sorted by packed room name.
    banks: Vec<(RoomName, StructureHandle, Position, u32)>,
    /// The power spawns that take the energy the controller container has no room for this tick
    /// (P9.6, ADR-049, [`Self::set_overflows`]): room, power spawn, its place, and how much more
    /// it takes. Sorted by packed room name.
    overflows: Vec<(RoomName, StructureHandle, Position, u32)>,
    /// The room being run's power spawn from [`Self::overflows`] (handle, place, room left to
    /// reserve), scratch.
    overflow: Option<(StructureHandle, Position, u32)>,
    sources: Vec<(Position, u32)>,
    loose: Vec<(ObjectHandle, Position, ObjectKind, u32)>,
    /// The room's strays (ADR-067): piles off its mining plan's tiles, tombstones and ruins with
    /// energy (handle, place, kind, energy left to reserve). Scratch, kept for its capacity.
    strays: Vec<(ObjectHandle, Position, ObjectKind, u32)>,
    container: Option<(ObjectHandle, Position, u32)>,
    loads: Vec<u32>,
    delivering: Vec<(usize, u8, HaulTask)>,
    /// The plan's sources of the room being run (source, want, mining tile), their replacement
    /// leads ([`hauler_lead`], P5.2), its unreachable targets, and the hauled sources being
    /// gathered (swapped into the room's view).
    wants: Vec<(Position, u32, Position)>,
    leads: Vec<u32>,
    blocked: Vec<Position>,
    hauled: Vec<Position>,
    /// The rooms (by index) with a Standard task this tick: the `hauling work` job's units.
    work_rooms: Vec<usize>,
}

impl Hauling {
    /// Starts a tick: the owned rooms, by name, and their haulers, by room and id.
    pub fn begin(&mut self, snap: &Snapshot) {
        self.time = snap.tick.time;
        let rooms = &snap.rooms;
        for state in &mut self.rooms {
            state.row = None;
        }
        for row in rooms.owned() {
            let Some(&name) = rooms.names().get(row) else {
                continue;
            };
            match self
                .rooms
                .binary_search_by_key(&name.packed_repr(), |r| r.name.packed_repr())
            {
                Ok(i) => {
                    if let Some(r) = self.rooms.get_mut(i) {
                        r.row = Some(row);
                    }
                }
                Err(i) => self.rooms.insert(
                    i,
                    HaulRoom {
                        name,
                        row: Some(row),
                        plan: None,
                        members: (0, 0),
                        container: None,
                        hauled: Vec::new(),
                        fills: false,
                        taken: Vec::new(),
                        filled: Vec::new(),
                        unreachable: Vec::new(),
                        armed_at: None,
                        stats: HaulStats::default(),
                    },
                ),
            }
        }
        self.rooms.retain(|r| r.row.is_some());
        self.work_rooms.clear();
        for r in &mut self.rooms {
            // Until the room's run this tick, nothing is hauled.
            r.container = None;
            r.hauled.clear();
            r.fills = false;
            r.taken.clear();
            r.filled.clear();
        }
        self.members.clear();
        let creeps = &snap.creeps;
        for (row, identity) in creeps.identities().iter().enumerate() {
            let Some(id) =
                identity.filter(|id| matches!(id.role, Role::Hauler | Role::RemoteHauler))
            else {
                continue;
            };
            if !creeps.my().get(row).copied().unwrap_or(false) {
                continue;
            }
            let guest = id.role == Role::RemoteHauler;
            if guest && !super::is_guest(snap, row) {
                continue;
            }
            let Ok(room) = self
                .rooms
                .binary_search_by_key(&id.home.packed_repr(), |r| r.name.packed_repr())
            else {
                continue;
            };
            let Some(&handle) = creeps.handles().get(row) else {
                continue;
            };
            let key = creeps.key_of(handle).map_or(u128::MAX, |k| k.0);
            // A sorted insert, by room then id: no sort instantiation for a few creeps.
            let at = self
                .members
                .partition_point(|m| (m.room, m.key) < (room, key));
            self.members.insert(
                at,
                Member {
                    room,
                    key,
                    row,
                    handle,
                    guest,
                },
            );
        }
        let mut start = 0;
        for (i, state) in self.rooms.iter_mut().enumerate() {
            let end = start
                + self
                    .members
                    .get(start..)
                    .map_or(0, |rest| rest.iter().take_while(|m| m.room == i).count());
            state.members = (start, end);
            start = end;
        }
    }

    pub fn room_count(&self) -> u32 {
        u32::try_from(self.rooms.len()).unwrap_or(u32::MAX)
    }

    /// The rooms whose run this tick gave a hauler a Standard task: the units of
    /// [`Hauling::work_room`].
    pub fn work_count(&self) -> u32 {
        u32::try_from(self.work_rooms.len()).unwrap_or(u32::MAX)
    }

    /// The name of room `unit`.
    pub fn room_name(&self, unit: u32) -> Option<RoomName> {
        self.rooms.get(usize::try_from(unit).ok()?).map(|r| r.name)
    }

    fn room(&self, room: RoomName) -> Option<&HaulRoom> {
        self.rooms
            .binary_search_by_key(&room.packed_repr(), |r| r.name.packed_repr())
            .ok()
            .and_then(|i| self.rooms.get(i))
    }

    /// Sets the terminals the haulers deliver energy to this tick once a room's spawns,
    /// extensions and towers are full (P9.3, ADR-046's "the haulers fill the terminal",
    /// `economy::Factories::banks`; P9.4, ADR-047, a send's fee, `economy::Terminals::banks`):
    /// room, terminal, its place, and how much more energy it takes (the transfers carry no
    /// amount, so the last load may pass it). A room named twice keeps the larger amount. Call
    /// before the `hauling` job; none set, no hauler delivers to a terminal.
    pub fn set_banks(&mut self, banks: &[(RoomName, StructureHandle, Position, u32)]) {
        self.banks.clear();
        self.banks.extend(banks.iter().copied().filter(|b| b.3 > 0));
        self.banks
            .sort_unstable_by_key(|b| (b.0.packed_repr(), core::cmp::Reverse(b.3)));
        self.banks.dedup_by_key(|b| b.0.packed_repr());
    }

    /// Sets the power spawns the haulers deliver energy to this tick once the controller container
    /// has no room for a hauler's load (P9.6, ADR-049, the user's choice: only the energy the
    /// upgraders cannot spend; `economy::Powers::overflows`): room, power spawn, its place, and
    /// how much more energy it takes. Such a delivery is a Standard task ([`HaulTask::Overflow`]),
    /// and a load the controller container gave is never taken there. A room named twice keeps
    /// the larger amount. Call before the `hauling` job; none set, no hauler delivers to a power
    /// spawn.
    pub fn set_overflows(&mut self, overflows: &[(RoomName, StructureHandle, Position, u32)]) {
        self.overflows.clear();
        self.overflows
            .extend(overflows.iter().copied().filter(|o| o.3 > 0));
        self.overflows
            .sort_unstable_by_key(|o| (o.0.packed_repr(), core::cmp::Reverse(o.3)));
        self.overflows.dedup_by_key(|o| o.0.packed_repr());
    }

    /// The banks [`Self::set_banks`] kept, for the tests.
    #[cfg(test)]
    pub(crate) fn banks(&self) -> &[(RoomName, StructureHandle, Position, u32)] {
        &self.banks
    }

    /// What the opening reads of `room`'s haulers this tick ([`HaulView`]); nothing before the
    /// room's run, or when it faulted.
    pub fn view(&self, room: RoomName) -> HaulView<'_> {
        self.room(room)
            .map_or_else(HaulView::default, |r| HaulView {
                container: r.container,
                hauled: &r.hauled,
                fills: r.fills,
                taken: &r.taken,
                filled: &r.filled,
            })
    }

    /// `room`'s plan, from its last run (P3.4's upgraders count its haulers).
    pub fn plan(&self, room: RoomName) -> Option<&HaulPlan> {
        self.room(room).and_then(|r| r.plan.as_ref())
    }

    /// `room`'s counters, from its last run.
    pub fn stats(&self, room: RoomName) -> Option<&HaulStats> {
        self.room(room).map(|r| &r.stats)
    }

    /// Each room's plan and counters, by name.
    pub fn room_states(&self) -> impl Iterator<Item = (RoomName, Option<&HaulPlan>, &HaulStats)> {
        self.rooms
            .iter()
            .map(|r| (r.name, r.plan.as_ref(), &r.stats))
    }

    /// The task hauler `handle` was given this tick, if it is one of the room's haulers.
    pub fn task(&self, handle: CreepHandle) -> Option<HaulTask> {
        self.hauler(handle).map(|h| h.task)
    }

    /// The Critical half of room `unit`'s tick (module docs, step 2). `mine` is the room's mining
    /// plan (`Mining::plan`) and `mined` its sources whose miner is next to them this tick
    /// (`Mining::mined`); `cap`, the most energy the opening's watchdog saw the room hold while it
    /// never filled (`Watchdog::cap`), holds back a hauler that costs more.
    #[allow(clippy::too_many_arguments)]
    pub fn plan_room(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        movement: &mut Movement,
        spawner: &mut Spawner,
        buffer: &mut IntentBuffer,
        cfg: &HaulingConfig,
        mcfg: &MovementConfig,
        scfg: &SpawnConfig,
        mine: Option<&MinePlan>,
        mined: &[Mined],
        cap: Option<u32>,
        commit: &mut Commit,
    ) -> Result<(), Fault> {
        let ri = usize::try_from(unit).map_err(|_| Fault::new("unit out of range", unit))?;
        let (name, row, members) = {
            let r = self
                .rooms
                .get(ri)
                .ok_or(Fault::new("no room for the unit", unit))?;
            (r.name, r.row, r.members)
        };
        let row = row.ok_or(Fault::new("room not in this tick", unit))?;
        let now = self.time;
        // No hauler and nothing at the controller container's tile: nothing to plan or move, so no
        // scan of the room's objects (most rooms below `hauling.container_level`).
        if members.0 == members.1 && !mine.is_some_and(|m| m.controller_store) {
            if let Some(r) = self.rooms.get_mut(ri) {
                r.plan = None;
                r.stats = HaulStats {
                    time: now,
                    ..HaulStats::default()
                };
            }
            return Ok(());
        }
        self.gather(snap, name, mine, mined, cfg.tower_refill_min);
        // ADR-067: no strays while an armed hostile stands in the room, nor for
        // `hauling.stray_wait_ticks` after one was last seen there (module docs).
        if !self.strays.is_empty() {
            let armed = armed_hostile_in(snap, name);
            let hold = self.rooms.get_mut(ri).is_some_and(|r| {
                if armed {
                    r.armed_at = Some(now);
                }
                armed
                    || r.armed_at
                        .is_some_and(|t| now < t.saturating_add(cfg.stray_wait_ticks))
            });
            if hold {
                self.strays.clear();
            }
        }
        self.ensure_plan(ri, snap, row, movement, cfg, mcfg, mine, commit);
        self.wants.clear();
        self.leads.clear();
        self.blocked.clear();
        if let Some(r) = self.rooms.get_mut(ri) {
            r.unreachable.retain(|&(_, until)| now < until);
            self.blocked.extend(r.unreachable.iter().map(|u| u.0));
            if let Some(p) = &r.plan {
                self.wants
                    .extend(p.sources.iter().map(|s| (s.source, s.want, s.tile)));
                self.leads
                    .extend(p.sources.iter().map(|s| hauler_lead(s, p, scfg)));
            }
        }
        let due = self.assign_sources(snap, members);

        // Who is there, and the requests: one per source short of haulers while its miner is next
        // to it (its haulers would only wait otherwise); a due hauler leaves its source short
        // (P5.2).
        let mut stats = HaulStats {
            time: now,
            due,
            container: self.container.is_some(),
            strays: u32::try_from(self.strays.len()).unwrap_or(u32::MAX),
            stray_energy: self.strays.iter().fold(0u32, |a, s| a.saturating_add(s.3)),
            ..HaulStats::default()
        };
        for m in self.members.get(members.0..members.1).unwrap_or(&[]) {
            if m.guest {
                stats.guests = stats.guests.saturating_add(1);
                continue;
            }
            stats.haulers = stats.haulers.saturating_add(1);
            if !snap.creeps.spawning().get(m.row).copied().unwrap_or(true) {
                stats.working = stats.working.saturating_add(1);
            }
        }
        if let Some(plan) = self.rooms.get(ri).and_then(|r| r.plan.as_ref()) {
            for (j, s) in plan.sources.iter().enumerate() {
                stats.want = stats.want.saturating_add(s.want);
                let have = self.loads.get(j).copied().unwrap_or(0);
                if cfg.enabled
                    && have < s.want
                    && mined.iter().any(|m| m.source == s.source)
                    && let Some(body) = s.body
                    && cap.is_none_or(|c| body.cost() <= c)
                {
                    let asked = spawner.request(SpawnRequest {
                        home: name,
                        role: Role::Hauler,
                        remote: None,
                        body: BodySpec::Exact(body),
                        budget: EnergyBudget::Capacity,
                        priority: PRIORITY_HAULER,
                    });
                    if asked.is_some() {
                        stats.requested = stats.requested.saturating_add(1);
                    }
                }
            }
        }

        // P5.3: while the room's spawn queue waits for energy, haulers bring it from other stores.
        let refill = spawner.waits_for_energy(name);
        self.assign_tasks(ri, snap, members, mined, refill, cfg.stray_min);
        let mut standard = false;
        for i in members.0..members.1 {
            let Some(task) = self.task_of(i, snap) else {
                continue;
            };
            if let Some(t) = stats.tasks.get_mut(task.kind_index()) {
                *t = t.saturating_add(1);
            }
            if let HaulTask::Take(o) = task
                && self.strays.iter().any(|s| s.0 == o)
            {
                stats.on_strays = stats.on_strays.saturating_add(1);
            }
            if task.tier() == Tier::Critical {
                self.act(ri, i, task, snap, movement, buffer, mcfg, commit);
            } else if let Some(m) = self.members.get(i) {
                // The Standard job moves it later in the tick, if the tier runs at all.
                movement.give_way(snap, m.handle, None);
                standard = true;
            }
        }
        if standard && !self.work_rooms.contains(&ri) {
            self.work_rooms.push(ri);
        }

        // The view for the opening: the sources one of whose haulers is out of the spawn.
        let container = self.container.map(|c| c.1);
        let mut hauled = std::mem::take(&mut self.hauled);
        hauled.clear();
        for i in members.0..members.1 {
            let Some(m) = self.members.get(i) else {
                continue;
            };
            if snap.creeps.spawning().get(m.row).copied().unwrap_or(true) {
                continue;
            }
            if let Some(src) = self.hauler(m.handle).and_then(|h| h.source)
                && !hauled.contains(&src)
                && mined.iter().any(|x| x.source == src)
            {
                hauled.push(src);
            }
        }
        if let Some(r) = self.rooms.get_mut(ri) {
            stats.hauled = u32::try_from(hauled.len()).unwrap_or(u32::MAX);
            // Only a hauler whose source is planned and mined this tick can fill: one waiting at a
            // source whose miner is gone, or with no source to haul, leaves the filling to the
            // workers.
            r.container = container.filter(|_| !hauled.is_empty());
            r.fills = !hauled.is_empty();
            std::mem::swap(&mut r.hauled, &mut hauled);
            r.stats = stats;
        }
        self.hauled = hauled;
        Ok(())
    }

    /// The Standard half of the tick for unit `unit` of [`Hauling::work_count`]: that room's
    /// transfers into the controller container.
    pub fn work_room(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), Fault> {
        let ri = usize::try_from(unit)
            .ok()
            .and_then(|u| self.work_rooms.get(u).copied())
            .ok_or(Fault::new("unit out of range", unit))?;
        let members = self
            .rooms
            .get(ri)
            .ok_or(Fault::new("no room for the unit", unit))?
            .members;
        for i in members.0..members.1 {
            if let Some(task) = self.task_of(i, snap)
                && task.tier() == Tier::Standard
            {
                self.act(ri, i, task, snap, movement, buffer, mcfg, commit);
            }
        }
        Ok(())
    }

    fn hauler(&self, handle: CreepHandle) -> Option<&Hauler> {
        let slot = usize::try_from(handle.slot()).ok()?;
        self.haulers
            .get(slot)?
            .as_ref()
            .filter(|h| h.handle == handle)
    }

    /// The state of the hauler in `members[i]`, created when its slot holds another creep or none:
    /// one with energy delivers, an empty one gathers.
    fn hauler_mut(&mut self, i: usize, snap: &Snapshot) -> Option<&mut Hauler> {
        let m = *self.members.get(i)?;
        let slot = usize::try_from(m.handle.slot()).ok()?;
        if self.haulers.len() <= slot {
            self.haulers.resize(slot + 1, None);
        }
        let cell = self.haulers.get_mut(slot)?;
        if cell.is_none_or(|h| h.handle != m.handle) {
            let energy = snap.creeps.stores().get(m.row).map_or(0, |s| s.energy);
            *cell = Some(Hauler {
                handle: m.handle,
                mode: if energy > 0 {
                    Mode::Deliver
                } else {
                    Mode::Gather
                },
                source: None,
                task: HaulTask::Idle,
                from_store: false,
            });
        }
        cell.as_mut()
    }

    /// The task of `members[i]` this tick, or `None` while it is spawning.
    fn task_of(&self, i: usize, snap: &Snapshot) -> Option<HaulTask> {
        let m = self.members.get(i)?;
        if snap.creeps.spawning().get(m.row).copied().unwrap_or(true) {
            return None;
        }
        self.hauler(m.handle).map(|h| h.task)
    }

    /// Reads room `name`'s spawns and extensions with room, its sources, the piles and containers
    /// on its mining plan's tiles, its strays (ADR-067; a pile where one of `mined`'s miners stands
    /// is its overflow, not a stray) and its controller container into the scratch lists.
    fn gather(
        &mut self,
        snap: &Snapshot,
        name: RoomName,
        mine: Option<&MinePlan>,
        mined: &[Mined],
        tower_refill_min: u32,
    ) {
        self.fills.clear();
        self.sources.clear();
        self.loose.clear();
        self.strays.clear();
        self.container = None;
        let st = &snap.structures;
        for (((&h, &kind), &pos), &free) in st
            .handles()
            .iter()
            .zip(st.kinds())
            .zip(st.positions())
            .zip(st.free_energy())
        {
            if pos.room_name() == name
                && matches!(kind, StructureType::Spawn | StructureType::Extension)
                && free > 0
            {
                self.fills.push((h, pos, free));
            }
        }
        // P7.2: the towers, once every spawn and extension is full (spawning first), each with at
        // least `hauling.tower_refill_min` room.
        self.tower_fills = false;
        if self.fills.is_empty() {
            push_towers(&mut self.fills, snap, name, tower_refill_min);
            self.tower_fills = !self.fills.is_empty();
        }
        // P9.3: the factory's terminal, once the towers are full too.
        if self.fills.is_empty()
            && let Ok(i) = self
                .banks
                .binary_search_by_key(&name.packed_repr(), |b| b.0.packed_repr())
            && let Some(&(_, h, pos, want)) = self.banks.get(i)
        {
            self.fills.push((h, pos, want));
            self.tower_fills = true;
        }
        // P9.6: the power spawn, after the controller container.
        self.overflow = self
            .overflows
            .binary_search_by_key(&name.packed_repr(), |o| o.0.packed_repr())
            .ok()
            .and_then(|i| self.overflows.get(i))
            .map(|&(_, h, pos, want)| (h, pos, want));
        let tile_of =
            |p: Position| mine.is_some_and(|m| m.sources.iter().any(|s| s.tile == Some(p)));
        let container_at = mine.and_then(|m| m.controller_container);
        let ob = &snap.objects;
        for ((((&h, &kind), &pos), &amount), &total) in ob
            .handles()
            .iter()
            .zip(ob.kinds())
            .zip(ob.positions())
            .zip(ob.amounts())
            .zip(ob.totals())
        {
            if pos.room_name() != name {
                continue;
            }
            match kind {
                ObjectKind::Source => self.sources.push((pos, total)),
                ObjectKind::Container if Some(pos) == container_at => {
                    self.container = Some((h, pos, CONTAINER_CAPACITY.saturating_sub(amount)));
                }
                ObjectKind::Container | ObjectKind::Energy if tile_of(pos) && amount > 0 => {
                    self.loose.push((h, pos, kind, amount));
                }
                // A pile on a mining tile is the tile's load (above), and one where a miner stands
                // off the plan's tile its overflow, left to P3.3's whole-load rule; a tombstone or
                // ruin there is a stray as anywhere else.
                ObjectKind::Energy if mined.iter().any(|m| m.tile == pos) => {}
                ObjectKind::Energy | ObjectKind::Tombstone | ObjectKind::Ruin if amount > 0 => {
                    self.strays.push((h, pos, kind, amount));
                }
                _ => {}
            }
        }
    }

    /// Builds room `ri`'s plan when its key changed (module docs), or drops it while the room has
    /// no mining plan or no controller container. Without a grid yet the room keeps its last plan.
    #[allow(clippy::too_many_arguments)]
    fn ensure_plan(
        &mut self,
        ri: usize,
        snap: &Snapshot,
        row: usize,
        movement: &mut Movement,
        cfg: &HaulingConfig,
        mcfg: &MovementConfig,
        mine: Option<&MinePlan>,
        commit: &mut Commit,
    ) {
        let Some(r) = self.rooms.get_mut(ri) else {
            return;
        };
        let name = r.name;
        let (Some(mine), Some((_, container, _))) = (mine, self.container) else {
            r.plan = None;
            return;
        };
        let capacity = snap.rooms.energy().get(row).map_or(0, |e| e.capacity);
        let level = match snap.rooms.controllers().get(row) {
            Some(&Controller::Mine { level }) => level,
            _ => 0,
        };
        let unload = extension_energy_capacity(u32::from(level));
        let Some((grid, version)) = movement.room_grid(name, mcfg, commit) else {
            return;
        };
        let same_inputs = |p: &HaulPlan| {
            p.inputs.len() == mine.sources.len()
                && p.inputs
                    .iter()
                    .zip(&mine.sources)
                    .all(|(a, s)| *a == HaulInput::of(s))
        };
        if r.plan.as_ref().is_some_and(|p| {
            p.version == version
                && p.capacity == capacity
                && p.unload == unload
                && p.container == container
                && p.margin_pct == cfg.margin_pct
                && p.max_per_source == cfg.max_per_source
                && same_inputs(p)
        }) {
            return;
        }
        commit.heavy();
        let goal = Goal {
            tile: Tile::of(container),
            range: NEAR,
        };
        let reached = self.field.compute(grid, goal, &mut self.dial) > 0;
        let mut sources = Vec::with_capacity(mine.sources.len());
        for s in &mine.sources {
            let (Some(tile), false, true) = (s.tile, s.linked, s.body.is_some()) else {
                continue;
            };
            let at = Tile::of(tile);
            // It stands next to the mining tile (the miner stands on it) and next to the container.
            let cost = at
                .neighbors()
                .filter(|&(_, t)| grid.walkable(t))
                .map(|(_, t)| self.field.distance(t))
                .filter(|&d| d != UNREACHED)
                .min();
            let (true, Some(cost)) = (reached, cost) else {
                continue;
            };
            let to_container = Trip {
                tiles: u32::from(at.range(goal.tile)).saturating_sub(2 * u32::from(NEAR)),
                cost: u32::from(cost),
            };
            let trip = s.trip.map_or(to_container, |t| Trip {
                tiles: t.tiles.max(to_container.tiles),
                cost: t.cost.max(to_container.cost),
            });
            let capacity_of = self
                .sources
                .iter()
                .find(|x| x.0 == s.source)
                .map_or(0, |x| x.1);
            let planned = hauler_plan(capacity_of, trip, capacity, cfg.margin_pct, unload);
            sources.push(HaulSource {
                source: s.source,
                tile,
                trip,
                body: planned.map(|p| p.0),
                want: planned.map_or(0, |p| p.1.min(cfg.max_per_source)),
            });
        }
        if let Some(r) = self.rooms.get_mut(ri) {
            r.plan = Some(HaulPlan {
                version,
                capacity,
                unload,
                container,
                margin_pct: cfg.margin_pct,
                max_per_source: cfg.max_per_source,
                inputs: mine.sources.iter().map(HaulInput::of).collect(),
                sources,
            });
        }
    }

    /// Each hauler's source for this tick: one kept from the last tick while its source is in the
    /// plan with haulers wanted, else the most wanted source relative to its haulers (`self.wants`).
    /// `self.loads` holds each plan source's haulers (spawning ones included) that are not due
    /// for replacement (P5.2): a due hauler keeps its source and works, but its source asks for and
    /// draws its successor. Returns how many are due.
    fn assign_sources(&mut self, snap: &Snapshot, members: (usize, usize)) -> u32 {
        self.loads.clear();
        self.loads.resize(self.wants.len(), 0);
        let now = self.time;
        let kept_at = |h: Option<&Hauler>, wants: &[(Position, u32, Position)]| {
            h.and_then(|h| h.source)
                .and_then(|p| wants.iter().position(|w| w.0 == p && w.1 > 0))
        };
        let due_at = |leads: &[u32], j: usize, row: usize| {
            is_due(
                snap.creeps.ticks_to_live(row, now),
                leads.get(j).copied().unwrap_or(0),
            )
        };
        let mut due = 0u32;
        for i in members.0..members.1 {
            let Some(m) = self.members.get(i).copied().filter(|m| !m.guest) else {
                continue;
            };
            let Some(j) = kept_at(self.hauler(m.handle), &self.wants) else {
                continue;
            };
            if due_at(&self.leads, j, m.row) {
                due = due.saturating_add(1);
            } else if let Some(l) = self.loads.get_mut(j) {
                *l += 1;
            }
        }
        for i in members.0..members.1 {
            let Some(m) = self.members.get(i).copied().filter(|m| !m.guest) else {
                continue;
            };
            if kept_at(self.hauler(m.handle), &self.wants).is_some() {
                continue;
            }
            // load / want, compared without division; the first on a tie.
            let loads = &self.loads;
            let pick = self
                .wants
                .iter()
                .enumerate()
                .filter(|(_, w)| w.1 > 0)
                .min_by_key(|&(j, w)| {
                    let load = loads.get(j).copied().unwrap_or(0);
                    (u64::from(load) * 1000 / u64::from(w.1.max(1)), j)
                })
                .map(|(j, w)| (j, w.0));
            if let Some((j, _)) = pick {
                if due_at(&self.leads, j, m.row) {
                    due = due.saturating_add(1);
                } else if let Some(l) = self.loads.get_mut(j) {
                    *l += 1;
                }
            }
            if let Some(h) = self.hauler_mut(i, snap) {
                h.source = pick.map(|p| p.1);
            }
        }
        due
    }

    /// Every hauler's mode and task for this tick (module docs).
    fn assign_tasks(
        &mut self,
        ri: usize,
        snap: &Snapshot,
        members: (usize, usize),
        mined: &[Mined],
        refill: bool,
        stray_min: u32,
    ) {
        let blocked = std::mem::take(&mut self.blocked);
        let mut delivering = std::mem::take(&mut self.delivering);
        delivering.clear();
        // P5.3: the room the spawns and extensions have left, and of it what the haulers' loads do
        // not cover yet: a hauler is sent to another store only while some is left, each for its
        // free room.
        // The towers' room is not the spawns' (P7.2): no hauler is sent to a store for it.
        let fill_room = if self.tower_fills {
            0
        } else {
            self.fills
                .iter()
                .filter(|f| !blocked.contains(&f.1))
                .fold(0u32, |a, f| a.saturating_add(f.2))
        };
        let held = self
            .members
            .get(members.0..members.1)
            .unwrap_or(&[])
            .iter()
            .filter(|m| !snap.creeps.spawning().get(m.row).copied().unwrap_or(true))
            .filter_map(|m| snap.creeps.stores().get(m.row))
            .fold(0u32, |a, s| a.saturating_add(s.energy));
        let mut need = if refill {
            fill_room.saturating_sub(held)
        } else {
            0
        };
        for i in members.0..members.1 {
            let Some(m) = self.members.get(i).copied() else {
                continue;
            };
            if snap.creeps.spawning().get(m.row).copied().unwrap_or(true) {
                continue;
            }
            let store = snap.creeps.stores().get(m.row).copied().unwrap_or_default();
            let Some(&at) = snap.creeps.positions().get(m.row) else {
                continue;
            };
            let Some(h) = self.hauler_mut(i, snap).copied() else {
                continue;
            };
            let mut mode = h.mode;
            if store.capacity == 0 {
                self.set_task(i, snap, mode, HaulTask::Idle);
                continue;
            }
            if store.energy == 0 {
                mode = Mode::Gather;
                if let Some(hm) = self.hauler_mut(i, snap) {
                    hm.from_store = false;
                }
            } else if store.free() == 0 || m.guest {
                // A guest only delivers (P6.2).
                mode = Mode::Deliver;
            }
            if mode == Mode::Gather {
                let free = store.free();
                // ADR-067: a stray first, unless the spawn queue waits for the energy it holds
                // (P5.3) or it is a guest (P6.2: it only delivers). While the queue waits, an
                // empty one takes only a stray that fills it, as P5.3 asks of the other stores.
                let delivers_first = refill && store.energy > 0 && fill_room > 0;
                let least = if refill { free } else { stray_min };
                if !m.guest
                    && !delivers_first
                    && let Some(k) = pick_stray(&self.strays, h.task, at, free, least, &blocked)
                    && let Some(s) = self.strays.get_mut(k)
                {
                    let (o, left) = (s.0, s.3);
                    s.3 = left.saturating_sub(free);
                    need = need.saturating_sub(free.min(left));
                    self.claim(ri, o, free);
                    self.set_task(i, snap, Mode::Gather, HaulTask::Take(o));
                    continue;
                }
                let tile = h
                    .source
                    .and_then(|src| self.wants.iter().find(|w| w.0 == src).map(|w| w.2));
                let mined_now = h
                    .source
                    .is_some_and(|src| mined.iter().any(|x| x.source == src));
                let task = tile.filter(|t| !blocked.contains(t)).and_then(|tile| {
                    // A whole load in one take: the pile first (it decays, V193), else the
                    // container; else the pile when the container makes up the rest next tick.
                    // Behind a full container the miner's overflow makes a small pile every tick,
                    // so taking any pile would be a billed pickup a tick and never empty it.
                    let at_tile = |kind: ObjectKind| {
                        self.loose
                            .iter()
                            .position(|l| l.1 == tile && l.2 == kind && l.3 > 0)
                    };
                    let left =
                        |k: Option<usize>| k.and_then(|k| self.loose.get(k)).map_or(0, |l| l.3);
                    let (pile, container) =
                        (at_tile(ObjectKind::Energy), at_tile(ObjectKind::Container));
                    let (p, c) = (left(pile), left(container));
                    let pick = if p >= free {
                        pile
                    } else if c >= free {
                        container
                    } else if p > 0 && p.saturating_add(c) >= free {
                        pile
                    } else {
                        None
                    };
                    match pick {
                        Some(k) => {
                            let l = self.loose.get_mut(k)?;
                            l.3 = l.3.saturating_sub(free);
                            Some(HaulTask::Take(l.0))
                        }
                        // P5.3: the room's spawn queue waits for energy. What it holds goes to the
                        // spawns now while they have room; an empty one, while the haulers' loads
                        // leave some of that room, takes a whole load from a store no hauler of
                        // its own takes from (a linked source's mining tile; a pile before a
                        // container), the nearest, else from the controller container, rather
                        // than wait.
                        None if refill && store.energy > 0 && fill_room > 0 => None,
                        None if need > 0 && store.energy == 0 => {
                            let load = free.max(1);
                            let wants = &self.wants;
                            let hauled = |p: Position| wants.iter().any(|w| w.2 == p && w.1 > 0);
                            let other = self
                                .loose
                                .iter()
                                .enumerate()
                                .filter(|(_, l)| {
                                    l.1 != tile
                                        && !hauled(l.1)
                                        && l.3 >= load
                                        && !blocked.contains(&l.1)
                                })
                                .min_by_key(|(_, l)| {
                                    let pile = l.2 == ObjectKind::Energy;
                                    (range(at, l.1), !pile, l.1.x().u8(), l.1.y().u8())
                                })
                                .map(|(k, _)| k);
                            if let Some(l) = other.and_then(|k| self.loose.get_mut(k)) {
                                l.3 = l.3.saturating_sub(free);
                                need = need.saturating_sub(free);
                                Some(HaulTask::Take(l.0))
                            } else if let Some((h, pos, room)) = self.container
                                && CONTAINER_CAPACITY.saturating_sub(room) >= load
                                && !blocked.contains(&pos)
                            {
                                self.container = Some((h, pos, room.saturating_add(free)));
                                need = need.saturating_sub(free);
                                Some(HaulTask::Take(h))
                            } else {
                                Some(HaulTask::Wait(tile))
                            }
                        }
                        None if store.energy > 0 && !mined_now => None,
                        None => Some(HaulTask::Wait(tile)),
                    }
                });
                match task {
                    Some(t) => {
                        if let HaulTask::Take(o) = t {
                            self.claim(ri, o, free);
                            // A load from the controller container is never stored back (P5.3).
                            if self.container.is_some_and(|c| c.0 == o)
                                && let Some(hm) = self.hauler_mut(i, snap)
                            {
                                hm.from_store = true;
                            }
                        }
                        self.set_task(i, snap, Mode::Gather, t);
                        continue;
                    }
                    None if store.energy > 0 => mode = Mode::Deliver,
                    None => {
                        self.set_task(i, snap, Mode::Gather, HaulTask::Idle);
                        continue;
                    }
                }
            }
            let nearest = self
                .fills
                .iter()
                .filter(|f| !blocked.contains(&f.1))
                .map(|f| range(at, f.1))
                .min()
                .unwrap_or(u8::MAX);
            if let Some(hm) = self.hauler_mut(i, snap) {
                hm.mode = mode;
            }
            // Last tick's fillers first, then the nearest to a fill, then by id: a sorted insert.
            let key = |&(k, near, prev): &(usize, u8, HaulTask)| {
                (!matches!(prev, HaulTask::Fill(_)), near, k)
            };
            let entry = (i, nearest, h.task);
            let pos = delivering.partition_point(|e| key(e) < key(&entry));
            delivering.insert(pos, entry);
        }
        for &(i, _, prev) in &delivering {
            let Some(m) = self.members.get(i).copied() else {
                continue;
            };
            let energy = snap.creeps.stores().get(m.row).map_or(0, |s| s.energy);
            let Some(&at) = snap.creeps.positions().get(m.row) else {
                continue;
            };
            let open = |f: &(StructureHandle, Position, u32)| f.2 > 0 && !blocked.contains(&f.1);
            let keep = match prev {
                HaulTask::Fill(h) => self.fills.iter().position(|f| f.0 == h && open(f)),
                _ => None,
            };
            let pick = keep.or_else(|| {
                self.fills
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| open(f))
                    .min_by_key(|(j, f)| (range(at, f.1), *j))
                    .map(|(j, _)| j)
            });
            let from_store = self.hauler(m.handle).is_some_and(|h| h.from_store);
            let task = match pick.and_then(|j| self.fills.get_mut(j)) {
                Some(f) => {
                    let claim = energy.min(f.2);
                    f.2 = f.2.saturating_sub(energy);
                    let h = f.0;
                    let now = range(at, f.1) <= NEAR;
                    if let Some(r) = self.rooms.get_mut(ri) {
                        match r.filled.iter_mut().find(|x| x.0 == h) {
                            Some(x) => {
                                x.1 = x.1.saturating_add(claim);
                                x.2 |= now;
                            }
                            None => r.filled.push((h, claim, now)),
                        }
                    }
                    HaulTask::Fill(h)
                }
                // The container only with room for its load or a CARRY part's worth: no walk to move
                // a few energy (a billed transfer).
                // A load the controller container gave for the spawns waits for their room instead.
                None if from_store => HaulTask::Idle,
                None => {
                    let floor = energy.clamp(1, CARRY_CAPACITY);
                    let open = |o: &(StructureHandle, Position, u32)| {
                        o.2 >= floor && !blocked.contains(&o.1)
                    };
                    // P9.6: a hauler bound for the power spawn keeps going while it still takes
                    // the load (the hot-path review, 2026-11-28: the container's room grows by the
                    // upgraders' draw a tick, which turned it back and forth), so the container's
                    // next room goes to another hauler.
                    let bound = matches!(prev, HaulTask::Overflow(h, _)
                        if self.overflow.as_ref().is_some_and(|o| o.0 == h && open(o)));
                    match self.container.as_mut() {
                        Some(c) if !blocked.contains(&c.1) => {
                            if !bound && c.2 >= floor {
                                c.2 = c.2.saturating_sub(energy);
                                HaulTask::Store(c.0)
                            } else {
                                // P9.6: what the standing controller container has no room for, to
                                // the power spawn, with the same floor; never with no container to
                                // measure it (the review: a siege's or a decay's loss would empty
                                // the haulers' loads there).
                                match self.overflow.as_mut() {
                                    Some(o) if open(o) => {
                                        // Exactly the claim, so a load beyond what the power on
                                        // hand can use stays in the hauler (the review).
                                        let claim = energy.min(o.2);
                                        o.2 = o.2.saturating_sub(claim);
                                        let h = o.0;
                                        let now = range(at, o.1) <= NEAR;
                                        if let Some(r) = self.rooms.get_mut(ri) {
                                            match r.filled.iter_mut().find(|x| x.0 == h) {
                                                Some(x) => {
                                                    x.1 = x.1.saturating_add(claim);
                                                    x.2 |= now;
                                                }
                                                None => r.filled.push((h, claim, now)),
                                            }
                                        }
                                        HaulTask::Overflow(h, claim)
                                    }
                                    _ => HaulTask::Idle,
                                }
                            }
                        }
                        _ => HaulTask::Idle,
                    }
                }
            };
            self.set_task(i, snap, Mode::Deliver, task);
        }
        self.delivering = delivering;
        self.blocked = blocked;
    }

    /// Records that a hauler of room `ri` takes up to `free` energy from `object` this tick.
    fn claim(&mut self, ri: usize, object: ObjectHandle, free: u32) {
        if let Some(r) = self.rooms.get_mut(ri) {
            match r.taken.iter_mut().find(|t| t.0 == object) {
                Some(t) => t.1 = t.1.saturating_add(free),
                None => r.taken.push((object, free)),
            }
        }
    }

    fn set_task(&mut self, i: usize, snap: &Snapshot, mode: Mode, task: HaulTask) {
        if let Some(h) = self.hauler_mut(i, snap) {
            h.mode = mode;
            h.task = task;
        }
    }

    /// Pushes `members[i]`'s intent when it is next to its task's target, and asks movement to take
    /// it there or hold it there. A target movement finds no way to goes on room `ri`'s unreachable
    /// list and the hauler's task is dropped.
    #[allow(clippy::too_many_arguments)]
    fn act(
        &mut self,
        ri: usize,
        i: usize,
        task: HaulTask,
        snap: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) {
        let Some(m) = self.members.get(i).copied() else {
            return;
        };
        let Some(&at) = snap.creeps.positions().get(m.row) else {
            return;
        };
        let object = |h: ObjectHandle| {
            let row = snap.objects.row_of(h)?;
            Some((
                *snap.objects.positions().get(row)?,
                *snap.objects.kinds().get(row)?,
            ))
        };
        let structure = |h: StructureHandle| {
            let row = snap.structures.row_of(h)?;
            snap.structures.positions().get(row).copied()
        };
        let energy = ResourceType::Energy;
        let plan = match task {
            HaulTask::Take(h) => object(h).map(|(pos, kind)| {
                let intent = if kind == ObjectKind::Energy {
                    CreepIntent::Pickup { target: h }
                } else {
                    CreepIntent::WithdrawObject {
                        target: h,
                        resource: energy,
                        amount: None,
                    }
                };
                (pos, Some(intent))
            }),
            HaulTask::Fill(h) => structure(h).map(|pos| {
                let intent = CreepIntent::Transfer {
                    target: Target::Structure(h),
                    resource: energy,
                    amount: None,
                };
                (pos, Some(intent))
            }),
            // The claim as the amount (P9.6): the spawn takes no more than the power can use.
            HaulTask::Overflow(h, claim) => structure(h).map(|pos| {
                let intent = CreepIntent::Transfer {
                    target: Target::Structure(h),
                    resource: energy,
                    amount: Some(claim),
                };
                (pos, Some(intent))
            }),
            HaulTask::Store(h) => object(h).map(|(pos, _)| {
                let intent = CreepIntent::Transfer {
                    target: Target::Object(h),
                    resource: energy,
                    amount: None,
                };
                (pos, Some(intent))
            }),
            HaulTask::Wait(tile) => Some((tile, None)),
            HaulTask::Idle => None,
        };
        let Some((target, intent)) = plan else {
            movement.give_way(snap, m.handle, None);
            return;
        };
        if range(at, target) <= NEAR
            && let Some(intent) = intent
        {
            // A refusal is counted by the buffer; the snapshot rules most of them out.
            let _ = buffer.push(snap, m.handle, intent, commit);
        }
        let to = MoveTo {
            target,
            range: NEAR,
            priority: task.move_priority(),
            tier: task.tier(),
        };
        if movement.request(snap, m.handle, to, mcfg, commit) == Err(MoveError::NoPath) {
            let until = self.time.saturating_add(mcfg.route_retry_ticks);
            if let Some(r) = self.rooms.get_mut(ri) {
                if r.unreachable.len() >= UNREACHABLE_MAX {
                    r.unreachable.remove(0);
                }
                r.unreachable.push((target, until));
            }
            if let Some(h) = self.hauler_mut(i, snap) {
                h.task = HaulTask::Idle;
            }
        }
    }
}

/// The towers of room `name` with at least `min` room for energy, as fills (P7.2), from the
/// snapshot's towers (their room is read only where a fill or a fight can use it).
pub(super) fn push_towers(
    fills: &mut Vec<(StructureHandle, Position, u32)>,
    snap: &Snapshot,
    name: RoomName,
    min: u32,
) {
    let st = &snap.structures;
    for (&row, &h) in snap.towers.rows().iter().zip(snap.towers.handles()) {
        let Ok(row) = usize::try_from(row) else {
            continue;
        };
        let (Some(&pos), Some(&free)) = (st.positions().get(row), st.free_energy().get(row)) else {
            continue;
        };
        if pos.room_name() == name && free >= min.max(1) {
            fills.push((h, pos, free));
        }
    }
}

/// The stray a gathering hauler at `at` with `free` room takes (ADR-067, module docs): the one its
/// last task took while it still has energy left to reserve, else the nearest pile, then the
/// nearest tombstone or ruin, whose energy on its arrival ([`left_on_arrival`]) is at least
/// `stray_min`, or `free` if less. Targets in `blocked` (this tick's unreachable list) are skipped.
/// Returns its index in `strays`.
pub(super) fn pick_stray(
    strays: &[(ObjectHandle, Position, ObjectKind, u32)],
    last: HaulTask,
    at: Position,
    free: u32,
    stray_min: u32,
    blocked: &[Position],
) -> Option<usize> {
    if let HaulTask::Take(o) = last
        && let Some(k) = strays
            .iter()
            .position(|s| s.0 == o && s.3 > 0 && !blocked.contains(&s.1))
    {
        return Some(k);
    }
    let enough = stray_min.min(free).max(1);
    strays
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            !blocked.contains(&s.1) && left_on_arrival(s.2, s.3, range(at, s.1)) >= enough
        })
        .min_by_key(|(_, s)| {
            (
                s.2 != ObjectKind::Energy,
                range(at, s.1),
                s.1.x().u8(),
                s.1.y().u8(),
            )
        })
        .map(|(k, _)| k)
}

/// The least energy a stray of `kind` holding `amount` still holds when a hauler `range` tiles from
/// it can take it: a pile loses `ceil(amount / ENERGY_DECAY)` a tick (V193), no more as it shrinks,
/// over the `range - 1` steps to a tile next to it (a take reaches 1 tile and sees the amount
/// before that tick's decay, V202 inferred); a tombstone or ruin loses nothing before it vanishes
/// (V194, V195), and then its store is a pile on the same tile.
///
/// Uses: `ENERGY_DECAY`.
pub(super) fn left_on_arrival(kind: ObjectKind, amount: u32, range: u8) -> u32 {
    if kind != ObjectKind::Energy {
        return amount;
    }
    let steps = u32::from(range.saturating_sub(NEAR));
    amount.saturating_sub(steps.saturating_mul(amount.div_ceil(ENERGY_DECAY)))
}

/// Whether a hostile creep that can hurt the bot's creeps stands in room `name` (ADR-067): one
/// with an ATTACK or RANGED_ATTACK part, or whose body is not read yet (P7.1 reads every hostile's
/// body in an owned room on its first tick there). Parts count whatever their hits, so a damaged
/// attacker still counts.
fn armed_hostile_in(snap: &Snapshot, name: RoomName) -> bool {
    let creeps = &snap.creeps;
    creeps.assessed().iter().any(|&row| {
        let Ok(row) = usize::try_from(row) else {
            return false;
        };
        creeps
            .positions()
            .get(row)
            .is_some_and(|p| p.room_name() == name)
            && creeps.body(row).is_none_or(|b| {
                b.parts()
                    .iter()
                    .any(|p| matches!(p.part, Part::Attack | Part::RangedAttack))
            })
    })
}

/// Chebyshev range, or `u8::MAX` between rooms.
fn range(a: Position, b: Position) -> u8 {
    if a.room_name() != b.room_name() {
        return u8::MAX;
    }
    a.x()
        .u8()
        .abs_diff(b.x().u8())
        .max(a.y().u8().abs_diff(b.y().u8()))
}

/// The lead of a replacement for a hauler of `s` (P5.2, [`lead`]): its body's spawn time, its
/// walk out to the mining tile (the mining plan's way from the spawn, [`HaulInput::trip`], else
/// the plan's trip; it walks out empty, and an empty CARRY part makes no fatigue, V54, so it walks
/// a tile a tick and [`walk_ticks_max`] bounds that by the way's cost, up to twice its tiles on
/// plain) and the margin; 0 without a body (no hauler is requested).
///
/// Uses: [`lead`], [`walk_ticks_max`].
pub(super) fn hauler_lead(s: &HaulSource, plan: &HaulPlan, scfg: &SpawnConfig) -> u32 {
    let Some(body) = s.body else {
        return 0;
    };
    let trip = plan
        .inputs
        .iter()
        .find(|i| i.source == s.source)
        .and_then(|i| i.trip)
        .unwrap_or(s.trip);
    let moves = u32::try_from(body.count(Part::Move)).unwrap_or(u32::MAX);
    let walk = walk_ticks_max(trip, 0, moves).unwrap_or(trip.tiles);
    lead(scfg, &body, walk)
}
