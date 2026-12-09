//! The atlas (ADR-039): what the bot last saw of each room near its homes, kept across global
//! resets so claim scoring (P8.2), offense target selection (P10.2) and the explorer know the rooms
//! without seeing them again.
//!
//! One frame (`persist::frame`, owner [`crate::persist::kind::ATLAS`], schema [`SCHEMA`]) in the
//! segment `PersistConfig::atlas_segment`, written when an entry changes, at most once per
//! `scout.save_ticks`. The payload of schema 3 (ADR-054 amendment 2), little-endian:
//!
//! ```text
//! payload    = count:u16 entry*count users:u16 user*users  (entries in room order, no room twice)
//! entry      = room:u16 seen:u32 flags:u8 status:u8 owner:u8 level:u8 controller:u16
//!              reserve:u8 reserve_end:u32 safe_end:u32 n:u8 source:u16*n
//!              mineral:u8 mineral_at:u16 density:u8 towers:u8 spawns:u8 lairs:u8 core:u8
//!              hostiles:u8 user:u16 ramparts:u8 charges:u8 safe_blocked_end:u32 downgrade:u32
//!              strikes:u8
//! user       = len:u8 byte*len                  (a player's name in UTF-8, 1 to 255 bytes)
//! room       = RoomName::packed_repr (V255)     controller, source, mineral_at = Tile::index,
//! flags      = bit 0 known, bit 1 unreachable                or NO_TILE for none
//! status     = RoomStatus's code                owner = Controller's code, level its level
//! reserve    = Reserved's code                  reserve_end, safe_end, safe_blocked_end,
//! mineral    = Mineral's code, 0 for none         downgrade = a game tick, 0 for none
//! n <= MAX_SOURCES                              core = a level, NO_CORE for none
//! user (in an entry) = an index into the users that follow the entries, NO_USER for none
//! strikes    = a count up to MAX_STRIKES, NO_STRIKES when not read (RoomIntel::strikes)
//! ```
//!
//! Schema 2 (ADR-054) is the same without `strikes`, and schema 1 (ADR-039) also without the users
//! and without the five fields after `hostiles`. Both still load ([`Atlas::decode_schema`]): a
//! schema 2 or 1 entry has no strike count, so offense values it by its level as before until a
//! read counts its structures, and a schema 1 entry has no user name, so offense never targets it
//! until a read names its owner ([`RoomIntel::user`]).
//!
//! An entry with two sources takes 48 bytes ([`entry_len`]), and each player's name its length and
//! one byte more, once for the whole atlas. Of the 441 rooms within 10 of one home, about 318 can
//! have a controller, about 15 KB; all 441 with the most sources an entry keeps would still take
//! under a third of one segment's payload ([`crate::persist::MAX_PAYLOAD`]), and under half with a
//! different 20-byte name for each. A larger atlas leaves out the rooms seen longest ago. Anything
//! else (a short or long payload, an unknown code, a tile off the room, too many sources, rooms out
//! of order, a user index past the users, a name that is empty or not UTF-8) refuses the whole
//! record: the atlas then starts as with none.

use core::cmp::Reverse;

use rustedscreep_consts::{ResourceType, RoomName};

use crate::movement::Tile;
use crate::snapshot::{Controller, INTEL_SOURCES, IntelRead, Reservation, RoomStatus};

/// The payload layout's version (the frame's `schema`): 3 since ADR-054 amendment 2 added the
/// strike counts.
pub const SCHEMA: u16 = 3;

/// The second layout (ADR-054, the players' names), which still loads.
pub const SCHEMA_2: u16 = 2;

/// The first layout (ADR-039), which still loads.
pub const SCHEMA_1: u16 = 1;

/// The most source tiles an entry keeps: [`INTEL_SOURCES`].
pub const MAX_SOURCES: usize = INTEL_SOURCES;

/// A tile's code when the tile is not known.
const NO_TILE: u16 = u16::MAX;

/// The core byte when no invader core stands in the room.
const NO_CORE: u8 = u8::MAX;

/// A user index when the entry names no player.
const NO_USER: u16 = u16::MAX;

/// The strikes byte when the entry has no count ([`RoomIntel::strikes`]).
const NO_STRIKES: u8 = u8::MAX;

/// The largest strike count an entry keeps: a larger count is kept as this. Unit: structures.
pub const MAX_STRIKES: u8 = NO_STRIKES - 1;

/// The flags: the entry holds a read.
const KNOWN: u8 = 1;
/// The flags: the explorer found no route there at `seen`.
const UNREACHABLE: u8 = 2;

/// A player's name in the atlas: an index into its names ([`Atlas::user_name`]). An id is only
/// meaningful for the atlas that gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserId(u16);

impl UserId {
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// The id at `index`, for tests that walk an atlas's names.
    #[cfg(test)]
    pub(crate) const fn for_test(index: u16) -> Self {
        Self(index)
    }
}

/// Who reserves a room's controller, and until which tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reserved {
    #[default]
    None,
    /// The bot's own reservation, ending at this tick. Unit: game tick.
    Mine { until: u32 },
    /// Another user's (a player's or an invader core's), ending at this tick. Unit: game tick.
    Other { until: u32 },
}

impl Reserved {
    const fn code(self) -> (u8, u32) {
        match self {
            Self::None => (0, 0),
            Self::Mine { until } => (1, until),
            Self::Other { until } => (2, until),
        }
    }

    const fn from_code(code: u8, until: u32) -> Option<Self> {
        match code {
            0 => Some(Self::None),
            1 => Some(Self::Mine { until }),
            2 => Some(Self::Other { until }),
            _ => None,
        }
    }
}

/// A room's mineral type: the seven a room can hold (V364), and any other the server may add.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mineral {
    Hydrogen,
    Oxygen,
    Utrium,
    Lemergium,
    Keanium,
    Zynthium,
    Catalyst,
    /// A type this build does not list (a Seasonal server's, for example).
    Other,
}

impl Mineral {
    /// Every type, in code order.
    pub const ALL: [Self; 8] = [
        Self::Hydrogen,
        Self::Oxygen,
        Self::Utrium,
        Self::Lemergium,
        Self::Keanium,
        Self::Zynthium,
        Self::Catalyst,
        Self::Other,
    ];

    /// The type's byte in the record (0 is no mineral). Never change or reuse one.
    pub const fn code(self) -> u8 {
        match self {
            Self::Hydrogen => 1,
            Self::Oxygen => 2,
            Self::Utrium => 3,
            Self::Lemergium => 4,
            Self::Keanium => 5,
            Self::Zynthium => 6,
            Self::Catalyst => 7,
            Self::Other => 8,
        }
    }

    pub fn from_code(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.code() == code)
    }

    /// The type of a mineral the game gives as `resource`.
    pub fn from_resource(resource: ResourceType) -> Self {
        match resource {
            ResourceType::Hydrogen => Self::Hydrogen,
            ResourceType::Oxygen => Self::Oxygen,
            ResourceType::Utrium => Self::Utrium,
            ResourceType::Lemergium => Self::Lemergium,
            ResourceType::Keanium => Self::Keanium,
            ResourceType::Zynthium => Self::Zynthium,
            ResourceType::Catalyst => Self::Catalyst,
            _ => Self::Other,
        }
    }

    /// The type as a resource, `None` for [`Mineral::Other`].
    pub const fn resource(self) -> Option<ResourceType> {
        match self {
            Self::Hydrogen => Some(ResourceType::Hydrogen),
            Self::Oxygen => Some(ResourceType::Oxygen),
            Self::Utrium => Some(ResourceType::Utrium),
            Self::Lemergium => Some(ResourceType::Lemergium),
            Self::Keanium => Some(ResourceType::Keanium),
            Self::Zynthium => Some(ResourceType::Zynthium),
            Self::Catalyst => Some(ResourceType::Catalyst),
            Self::Other => None,
        }
    }

    /// The type's symbol, as the game names it (`other` for [`Mineral::Other`]).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hydrogen => "H",
            Self::Oxygen => "O",
            Self::Utrium => "U",
            Self::Lemergium => "L",
            Self::Keanium => "K",
            Self::Zynthium => "Z",
            Self::Catalyst => "X",
            Self::Other => "other",
        }
    }
}

/// A room's mineral: its type, tile, and `density` (1 to 4, V364).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deposit {
    pub mineral: Mineral,
    pub tile: Tile,
    pub density: u8,
}

/// What the bot last knew of one room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoomIntel {
    pub room: RoomName,
    /// The tick of the last read, or of the explorer's last failed route after it. Unit: game tick.
    pub seen: u32,
    /// The fields below hold a read (from `seen`, or from before the failed route).
    pub known: bool,
    /// The explorer found no route there at `seen`.
    pub unreachable: bool,
    pub status: RoomStatus,
    pub controller: Controller,
    pub controller_tile: Option<Tile>,
    pub reserved: Reserved,
    /// The tick another owner's safe mode ends; 0 for none. Unit: game tick. From the read at
    /// `seen`, or from a sortie's read of the room since ([`Atlas::note_safe_mode`]).
    pub safe_until: u32,
    /// The sources' tiles, the first [`MAX_SOURCES`].
    pub sources: [Option<Tile>; MAX_SOURCES],
    pub mineral: Option<Deposit>,
    /// Structures of other users seen there, by type. Unit: structures.
    pub towers: u8,
    pub spawns: u8,
    /// Source keepers' lairs.
    pub lairs: u8,
    /// An invader core's level, when one stood there.
    pub core: Option<u8>,
    /// Hostile creeps seen there. Unit: creeps.
    pub hostiles: u8,
    /// The name of the controller's owner, or for a room with no owner of its reservation's
    /// holder; `None` when no other player holds it, or the name was not read (a schema 1 entry, a
    /// name the read could not take). Offense never targets a room without it (ADR-054).
    pub user: Option<UserId>,
    /// Ramparts of other users seen there. Unit: structures.
    pub ramparts: u8,
    /// Another owner's safe-mode activations left (`safeModeAvailable`, V522) at `seen`. Unit:
    /// activations.
    pub safe_charges: u8,
    /// The tick until which another owner cannot activate safe mode for its cooldown or a blocked
    /// upgrade (the later end of the two, V325, V337); 0 for none. Unit: game tick.
    pub safe_blocked_until: u32,
    /// The tick another owner's controller downgrades unless it is upgraded, as read at `seen`
    /// (`ticksToDowngrade`, V337); 0 when not read. Unit: game tick.
    pub downgrade_at: u32,
    /// What a sortie could strike there, as last counted (ADR-054 amendment 2): a read's count
    /// ([`IntelRead::strikes`]) or a sortie's whole read of the room since ([`Atlas::note_strikes`]).
    /// `None` when no read since the atlas's schema 3 counted it: offense then values the room by
    /// its level, as before. Unit: structures, at most [`MAX_STRIKES`].
    pub strikes: Option<u8>,
}

impl RoomIntel {
    /// A room the bot knows nothing of yet, as of `now`.
    pub const fn new(room: RoomName, now: u32) -> Self {
        Self {
            room,
            seen: now,
            known: false,
            unreachable: false,
            status: RoomStatus::Normal,
            controller: Controller::Absent,
            controller_tile: None,
            reserved: Reserved::None,
            safe_until: 0,
            sources: [None; MAX_SOURCES],
            mineral: None,
            towers: 0,
            spawns: 0,
            lairs: 0,
            core: None,
            hostiles: 0,
            user: None,
            ramparts: 0,
            safe_charges: 0,
            safe_blocked_until: 0,
            downgrade_at: 0,
            strikes: None,
        }
    }

    /// The record of `read`, a read of `room` (whose controller is `controller`) at `now`; `user`
    /// is the read's player name as this atlas names it ([`Atlas::intern`]).
    pub fn from_read(
        room: RoomName,
        controller: Controller,
        read: &IntelRead,
        user: Option<UserId>,
        now: u32,
    ) -> Self {
        let reserved = match read.reservation {
            Reservation::None => Reserved::None,
            Reservation::Mine { ticks } => Reserved::Mine {
                until: now.saturating_add(ticks),
            },
            Reservation::Other { ticks } => Reserved::Other {
                until: now.saturating_add(ticks),
            },
        };
        let mut sources = [None; MAX_SOURCES];
        for (slot, p) in sources.iter_mut().zip(read.source_positions()) {
            *slot = Some(Tile::of(p));
        }
        let at = |ticks: u32| {
            if ticks > 0 {
                now.saturating_add(ticks)
            } else {
                0
            }
        };
        let safe_until = at(read.safe_mode);
        Self {
            room,
            seen: now,
            known: true,
            unreachable: false,
            status: read.status,
            controller,
            controller_tile: read.controller_at.map(Tile::of),
            reserved,
            safe_until,
            sources,
            mineral: read.mineral.map(|m| Deposit {
                mineral: m.kind.map_or(Mineral::Other, Mineral::from_resource),
                tile: Tile::of(m.at),
                density: m.density,
            }),
            towers: read.towers,
            spawns: read.spawns,
            lairs: read.lairs,
            core: read.core,
            hostiles: read.hostiles,
            user,
            ramparts: read.ramparts,
            safe_charges: read.safe_charges,
            safe_blocked_until: at(read.safe_blocked),
            downgrade_at: at(read.downgrade),
            strikes: Some(read.strikes.min(MAX_STRIKES)),
        }
    }

    /// The sources' tiles.
    pub fn source_tiles(&self) -> impl Iterator<Item = Tile> + '_ {
        self.sources.iter().flatten().copied()
    }

    /// Unit: sources.
    pub fn source_count(&self) -> usize {
        self.sources.iter().flatten().count()
    }

    /// Whether its record is due again at `now`: read (or marked) `refresh` ticks ago or more.
    pub const fn due(&self, now: u32, refresh: u32) -> bool {
        now >= self.seen.saturating_add(refresh)
    }

    /// Whether another player holds the room at `now`: owns its controller, or reserves it until
    /// after `now` (the bot's own reservation aside).
    pub const fn held_by_other(&self, now: u32) -> bool {
        match (self.controller, self.reserved) {
            (Controller::Foreign { .. }, _) => true,
            (_, Reserved::Other { until }) => until > now,
            _ => false,
        }
    }

    /// Whether another owner's towers were seen there: the explorer stays out (one shot kills a
    /// one-MOVE creep, V285).
    pub const fn towered(&self) -> bool {
        self.known && self.towers > 0 && matches!(self.controller, Controller::Foreign { .. })
    }

    /// The same facts as `other`, the read's tick aside: whether a read changed anything worth a
    /// log line (the owner and its name, the reservation's holder, the towers, the room's status).
    pub fn same_holder(&self, other: &Self) -> bool {
        let holder = |r: Reserved| match r {
            Reserved::None => 0,
            Reserved::Mine { .. } => 1,
            Reserved::Other { .. } => 2,
        };
        self.known == other.known
            && self.status == other.status
            && self.controller == other.controller
            && holder(self.reserved) == holder(other.reserved)
            && self.towers == other.towers
            && self.core == other.core
            && self.user == other.user
    }
}

/// Why a payload was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordError {
    /// The payload ends inside an entry, or before its count.
    Short,
    /// Bytes are left after the last entry.
    Long,
    /// A code this build does not know: the field's name and the code.
    Code(&'static str, u8),
    /// A tile index at or past `ROOM_AREA`.
    Tile(u16),
    /// More sources than [`MAX_SOURCES`].
    Sources(u8),
    /// A room not after the one before it.
    Order,
    /// A user index past the record's names.
    User(u16),
    /// A name that is empty or not UTF-8.
    Name,
    /// A schema this build does not read.
    Schema(u16),
}

/// Every room's entry, in room order, and the players' names they give.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Atlas {
    entries: Vec<RoomIntel>,
    /// The names the entries' [`UserId`]s index, each once. A name stays for the global once
    /// interned; a write keeps only the names its entries give.
    users: Vec<String>,
}

impl Atlas {
    pub fn entries(&self) -> &[RoomIntel] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn find(&self, room: RoomName) -> Result<usize, usize> {
        self.entries
            .binary_search_by_key(&room.packed_repr(), |e| e.room.packed_repr())
    }

    pub fn get(&self, room: RoomName) -> Option<&RoomIntel> {
        self.find(room).ok().and_then(|i| self.entries.get(i))
    }

    /// The name `id` stands for, as the game gave it.
    pub fn user_name(&self, id: UserId) -> Option<&str> {
        self.users.get(id.index()).map(String::as_str)
    }

    /// The id of `name` (taken as the game gave it, case included), added when new. `None` for an
    /// empty name, one longer than 255 bytes (a record could not hold it), or a full table.
    pub fn intern(&mut self, name: &str) -> Option<UserId> {
        if name.is_empty() || name.len() > usize::from(u8::MAX) {
            return None;
        }
        if let Some(i) = self.users.iter().position(|u| u == name) {
            return u16::try_from(i).ok().map(UserId);
        }
        let id = u16::try_from(self.users.len())
            .ok()
            .filter(|&i| i != NO_USER)?;
        self.users.push(name.to_owned());
        Some(UserId(id))
    }

    /// Whether `room` is due at `now`: no entry, or one [`RoomIntel::due`] says is.
    pub fn due(&self, room: RoomName, now: u32, refresh: u32) -> bool {
        self.get(room).is_none_or(|e| e.due(now, refresh))
    }

    /// Puts `intel` in place of the room's entry. Returns the entry it replaced.
    pub fn put(&mut self, intel: RoomIntel) -> Option<RoomIntel> {
        match self.find(intel.room) {
            Ok(i) => self
                .entries
                .get_mut(i)
                .map(|e| core::mem::replace(e, intel)),
            Err(i) => {
                self.entries.insert(i, intel);
                None
            }
        }
    }

    /// Marks `room` unreachable at `now`: its read, if any, is kept, and it is due again
    /// `scout.refresh_ticks` later.
    pub fn mark_unreachable(&mut self, room: RoomName, now: u32) {
        let i = match self.find(room) {
            Ok(i) => i,
            Err(i) => {
                self.entries.insert(i, RoomIntel::new(room, now));
                i
            }
        };
        if let Some(e) = self.entries.get_mut(i) {
            e.seen = now;
            e.unreachable = true;
        }
    }

    /// Makes `room`'s entry due at `now` with `refresh` (`scout.refresh_ticks`): its read is
    /// kept, and it was seen `refresh` ticks ago at the latest. Returns whether there is an entry.
    /// Before tick `refresh` the entry cannot be made due this way and stays as it is.
    pub fn expire(&mut self, room: RoomName, now: u32, refresh: u32) -> bool {
        let Ok(i) = self.find(room) else {
            return false;
        };
        if let Some(e) = self.entries.get_mut(i)
            && let Some(old) = now.checked_sub(refresh)
        {
            e.seen = e.seen.min(old);
        }
        true
    }

    /// Puts the strike count a sortie's whole read of `room` gave (ADR-054 amendment 2) in the
    /// room's entry. Only what can be struck was counted, so the entry's other facts and its `seen`
    /// stay. Returns whether the count's class changed: none, 0, or more. That is all the ranking
    /// reads (`offense::targets` leaves out a count of 0), and a siege changes the count with each
    /// fall, so a new count in the same class is kept without asking for a new ranking or a write
    /// (the hot-path review). A room with no entry is left out.
    pub fn note_strikes(&mut self, room: RoomName, strikes: u8) -> bool {
        let Ok(i) = self.find(room) else {
            return false;
        };
        let Some(e) = self.entries.get_mut(i) else {
            return false;
        };
        let class = |n: Option<u8>| n.map(|n| n > 0);
        let n = Some(strikes.min(MAX_STRIKES));
        let changed = class(e.strikes) != class(n);
        e.strikes = n;
        changed
    }

    /// Puts the safe mode a sortie's read of `room` showed at `now` (`ticks` left of its owner's,
    /// 0 for none) in the room's entry (ADR-058, from the live run). Only the controller was read,
    /// so the entry's other facts and its `seen` stay. Returns whether the entry changed: not when
    /// it already holds the same end (each tick's read gives the same end, `ticks` falling by one),
    /// nor when both say none; a room with no entry is left out.
    pub fn note_safe_mode(&mut self, room: RoomName, ticks: u32, now: u32) -> bool {
        let Ok(i) = self.find(room) else {
            return false;
        };
        let Some(e) = self.entries.get_mut(i) else {
            return false;
        };
        let until = if ticks > 0 {
            now.saturating_add(ticks)
        } else {
            0
        };
        let held = if e.safe_until > now { e.safe_until } else { 0 };
        if held == until {
            return false;
        }
        e.safe_until = until;
        true
    }

    /// Puts in `room`'s entry that a sortie's read found no other player holding its controller
    /// (ADR-054 amendment 2, from the combat-math audit): no owner, and no reservation but the
    /// bot's own. Another owner becomes [`Controller::Neutral`] (its level is 0 now) and another's
    /// reservation ends. Without this, the sortie aborts on its read (`Bar::Lost`) while the atlas
    /// still says the room is held, so the ranking sends the next one. Only the controller was
    /// read, so the entry's other facts and its `seen` stay; the next scouting read records the
    /// rest. Returns whether the entry changed; a room with no entry is left out.
    pub fn note_unheld(&mut self, room: RoomName) -> bool {
        let Ok(i) = self.find(room) else {
            return false;
        };
        let Some(e) = self.entries.get_mut(i) else {
            return false;
        };
        let mut changed = false;
        if matches!(e.controller, Controller::Foreign { .. }) {
            e.controller = Controller::Neutral;
            changed = true;
        }
        if matches!(e.reserved, Reserved::Other { .. }) {
            e.reserved = Reserved::None;
            changed = true;
        }
        changed
    }

    /// Keeps only the entries `keep` says to. Returns how many it dropped.
    pub fn retain(&mut self, keep: impl Fn(&RoomIntel) -> bool) -> usize {
        let before = self.entries.len();
        self.entries.retain(keep);
        before.saturating_sub(self.entries.len())
    }

    /// Appends the payload to `out`, at most `max_len` bytes of it: when the whole atlas does not
    /// fit, the entries seen longest ago are left out (the rest stay in room order), each with its
    /// player's name unless a kept entry gives it too. Returns how many it left out.
    pub fn encode(&self, out: &mut Vec<u8>, max_len: usize) -> usize {
        let name_len = |id: Option<UserId>| {
            id.and_then(|u| self.users.get(u.index()))
                .map_or(0, |n| 1 + n.len())
        };
        let mut named = vec![false; self.users.len()];
        let mut total: usize = 4;
        for e in &self.entries {
            total = total.saturating_add(entry_len(e.source_count()));
            if let Some(slot) = e.user.and_then(|u| named.get_mut(u.index()))
                && !*slot
            {
                *slot = true;
                total = total.saturating_add(name_len(e.user));
            }
        }
        let cap = usize::from(u16::MAX);
        let mut keep = vec![true; self.entries.len()];
        let mut left_out = 0;
        if total > max_len || self.entries.len() > cap {
            // The newest first, each kept while it still fits with its name.
            let mut order: Vec<usize> = (0..self.entries.len()).collect();
            order.sort_by_key(|&i| {
                self.entries
                    .get(i)
                    .map_or((Reverse(0), 0), |e| (Reverse(e.seen), e.room.packed_repr()))
            });
            named.iter_mut().for_each(|n| *n = false);
            let mut used = 4usize;
            let mut kept = 0usize;
            for i in order {
                let (len, user) = self.entries.get(i).map_or((usize::MAX, None), |e| {
                    (entry_len(e.source_count()), e.user)
                });
                let new_name = user.and_then(|u| named.get(u.index())).is_some_and(|&n| !n);
                let need = len.saturating_add(if new_name { name_len(user) } else { 0 });
                let fits = used.saturating_add(need) <= max_len && kept < cap;
                if fits {
                    used = used.saturating_add(need);
                    kept += 1;
                    if let Some(slot) = user.and_then(|u| named.get_mut(u.index())) {
                        *slot = true;
                    }
                } else if let Some(k) = keep.get_mut(i) {
                    *k = false;
                    left_out += 1;
                }
            }
        }
        // The kept entries' names, numbered in the order the entries first give them.
        let mut index = vec![NO_USER; self.users.len()];
        let mut names: Vec<&str> = Vec::new();
        for (e, _) in self.entries.iter().zip(&keep).filter(|&(_, &k)| k) {
            if let Some(u) = e.user
                && let Some(slot) = index.get_mut(u.index())
                && *slot == NO_USER
                && let Some(name) = self.users.get(u.index())
            {
                *slot = u16::try_from(names.len()).unwrap_or(NO_USER);
                names.push(name);
            }
        }
        let count = keep.iter().filter(|&&k| k).count();
        let count = u16::try_from(count).unwrap_or(u16::MAX);
        out.extend_from_slice(&count.to_le_bytes());
        for (e, _) in self.entries.iter().zip(&keep).filter(|&(_, &k)| k) {
            let user = e
                .user
                .and_then(|u| index.get(u.index()).copied())
                .unwrap_or(NO_USER);
            write_entry(out, e, user);
        }
        let n = u16::try_from(names.len()).unwrap_or(0);
        out.extend_from_slice(&n.to_le_bytes());
        for name in names.iter().take(usize::from(n)) {
            out.push(u8::try_from(name.len()).unwrap_or(0));
            out.extend_from_slice(name.as_bytes());
        }
        left_out
    }

    /// Parses a payload [`Self::encode`] wrote ([`SCHEMA`]).
    pub fn decode(payload: &[u8]) -> Result<Self, RecordError> {
        Self::decode_schema(payload, SCHEMA)
    }

    /// Parses a payload of `schema`: [`SCHEMA`], [`SCHEMA_2`], whose entries have no strike count,
    /// or [`SCHEMA_1`], whose entries also name no player.
    pub fn decode_schema(payload: &[u8], schema: u16) -> Result<Self, RecordError> {
        let v2 = match schema {
            SCHEMA | SCHEMA_2 => true,
            SCHEMA_1 => false,
            other => return Err(RecordError::Schema(other)),
        };
        let mut r = Reader(payload);
        let count = r.u16()?;
        // A count the payload cannot hold reserves no more than it could.
        let fits = payload.len() / entry_len_v1(0);
        let mut entries: Vec<RoomIntel> = Vec::with_capacity(usize::from(count).min(fits));
        let mut users: Vec<u16> = Vec::new();
        for _ in 0..count {
            let (e, user) = read_entry(&mut r, schema)?;
            if entries
                .last()
                .is_some_and(|p| p.room.packed_repr() >= e.room.packed_repr())
            {
                return Err(RecordError::Order);
            }
            entries.push(e);
            users.push(user);
        }
        let mut names: Vec<String> = Vec::new();
        if v2 {
            let n = r.u16()?;
            for _ in 0..n {
                let len = r.u8()?;
                let bytes = r.bytes(usize::from(len))?;
                let name = core::str::from_utf8(bytes).map_err(|_| RecordError::Name)?;
                if name.is_empty() {
                    return Err(RecordError::Name);
                }
                names.push(name.to_owned());
            }
        }
        if !r.0.is_empty() {
            return Err(RecordError::Long);
        }
        for (e, &u) in entries.iter_mut().zip(&users) {
            e.user = match u {
                NO_USER => None,
                i if usize::from(i) < names.len() => Some(UserId(i)),
                i => return Err(RecordError::User(i)),
            };
        }
        Ok(Self {
            entries,
            users: names,
        })
    }
}

/// An entry's length with `sources` source tiles. Unit: bytes.
pub const fn entry_len(sources: usize) -> usize {
    entry_len_v2(sources) + 1
}

/// A schema 2 entry's length with `sources` source tiles. Unit: bytes.
pub const fn entry_len_v2(sources: usize) -> usize {
    entry_len_v1(sources) + 12
}

/// A schema 1 entry's length with `sources` source tiles. Unit: bytes.
pub const fn entry_len_v1(sources: usize) -> usize {
    31 + 2 * sources
}

const fn status_code(s: RoomStatus) -> u8 {
    match s {
        RoomStatus::Normal => 0,
        RoomStatus::Closed => 1,
        RoomStatus::Novice => 2,
        RoomStatus::Respawn => 3,
    }
}

const fn status_from(code: u8) -> Option<RoomStatus> {
    match code {
        0 => Some(RoomStatus::Normal),
        1 => Some(RoomStatus::Closed),
        2 => Some(RoomStatus::Novice),
        3 => Some(RoomStatus::Respawn),
        _ => None,
    }
}

const fn owner_code(c: Controller) -> (u8, u8) {
    match c {
        Controller::Absent => (0, 0),
        Controller::Neutral => (1, 0),
        Controller::Mine { level } => (2, level),
        Controller::Foreign { level } => (3, level),
    }
}

const fn owner_from(code: u8, level: u8) -> Option<Controller> {
    match code {
        0 => Some(Controller::Absent),
        1 => Some(Controller::Neutral),
        2 => Some(Controller::Mine { level }),
        3 => Some(Controller::Foreign { level }),
        _ => None,
    }
}

/// Writes `e` with `user`, its player's index in the record ([`NO_USER`] for none).
fn write_entry(out: &mut Vec<u8>, e: &RoomIntel, user: u16) {
    out.extend_from_slice(&e.room.packed_repr().to_le_bytes());
    out.extend_from_slice(&e.seen.to_le_bytes());
    let flags = if e.known { KNOWN } else { 0 } | if e.unreachable { UNREACHABLE } else { 0 };
    out.push(flags);
    out.push(status_code(e.status));
    let (owner, level) = owner_code(e.controller);
    out.push(owner);
    out.push(level);
    out.extend_from_slice(&e.controller_tile.map_or(NO_TILE, tile_code).to_le_bytes());
    let (reserve, until) = e.reserved.code();
    out.push(reserve);
    out.extend_from_slice(&until.to_le_bytes());
    out.extend_from_slice(&e.safe_until.to_le_bytes());
    let n = e.source_count();
    out.push(u8::try_from(n).unwrap_or(0));
    for t in e.source_tiles() {
        out.extend_from_slice(&tile_code(t).to_le_bytes());
    }
    match e.mineral {
        Some(d) => {
            out.push(d.mineral.code());
            out.extend_from_slice(&tile_code(d.tile).to_le_bytes());
            out.push(d.density);
        }
        None => {
            out.push(0);
            out.extend_from_slice(&NO_TILE.to_le_bytes());
            out.push(0);
        }
    }
    out.push(e.towers);
    out.push(e.spawns);
    out.push(e.lairs);
    out.push(e.core.unwrap_or(NO_CORE));
    out.push(e.hostiles);
    out.extend_from_slice(&user.to_le_bytes());
    out.push(e.ramparts);
    out.push(e.safe_charges);
    out.extend_from_slice(&e.safe_blocked_until.to_le_bytes());
    out.extend_from_slice(&e.downgrade_at.to_le_bytes());
    out.push(e.strikes.map_or(NO_STRIKES, |n| n.min(MAX_STRIKES)));
}

/// Reads one entry of `schema` ([`SCHEMA`], [`SCHEMA_2`] or [`SCHEMA_1`]), with its user index
/// ([`NO_USER`] for none, and for every schema 1 entry).
fn read_entry(r: &mut Reader<'_>, schema: u16) -> Result<(RoomIntel, u16), RecordError> {
    let v2 = schema != SCHEMA_1;
    let room = RoomName::from_packed(r.u16()?);
    let seen = r.u32()?;
    let flags = r.u8()?;
    if flags & !(KNOWN | UNREACHABLE) != 0 {
        return Err(RecordError::Code("flags", flags));
    }
    let code = r.u8()?;
    let status = status_from(code).ok_or(RecordError::Code("status", code))?;
    let (owner, level) = (r.u8()?, r.u8()?);
    let controller = owner_from(owner, level).ok_or(RecordError::Code("owner", owner))?;
    let controller_tile = maybe_tile(r.u16()?)?;
    let (reserve, until) = (r.u8()?, r.u32()?);
    let reserved =
        Reserved::from_code(reserve, until).ok_or(RecordError::Code("reserve", reserve))?;
    let safe_until = r.u32()?;
    let n = r.u8()?;
    if usize::from(n) > MAX_SOURCES {
        return Err(RecordError::Sources(n));
    }
    let mut sources = [None; MAX_SOURCES];
    for slot in sources.iter_mut().take(usize::from(n)) {
        *slot = Some(tile_from(r.u16()?)?);
    }
    let (kind, at, density) = (r.u8()?, r.u16()?, r.u8()?);
    let mineral = match kind {
        0 => None,
        code => Some(Deposit {
            mineral: Mineral::from_code(code).ok_or(RecordError::Code("mineral", code))?,
            tile: tile_from(at)?,
            density,
        }),
    };
    let towers = r.u8()?;
    let spawns = r.u8()?;
    let lairs = r.u8()?;
    let core = match r.u8()? {
        NO_CORE => None,
        level => Some(level),
    };
    let hostiles = r.u8()?;
    let (user, ramparts, safe_charges, safe_blocked_until, downgrade_at) = if v2 {
        (r.u16()?, r.u8()?, r.u8()?, r.u32()?, r.u32()?)
    } else {
        (NO_USER, 0, 0, 0, 0)
    };
    let strikes = if schema == SCHEMA {
        match r.u8()? {
            NO_STRIKES => None,
            n => Some(n),
        }
    } else {
        None
    };
    let e = RoomIntel {
        room,
        seen,
        known: flags & KNOWN != 0,
        unreachable: flags & UNREACHABLE != 0,
        status,
        controller,
        controller_tile,
        reserved,
        safe_until,
        sources,
        mineral,
        towers,
        spawns,
        lairs,
        core,
        hostiles,
        user: None,
        ramparts,
        safe_charges,
        safe_blocked_until,
        downgrade_at,
        strikes,
    };
    Ok((e, user))
}

fn tile_code(t: Tile) -> u16 {
    u16::try_from(t.index()).unwrap_or(NO_TILE)
}

fn tile_from(code: u16) -> Result<Tile, RecordError> {
    Tile::from_index(usize::from(code)).ok_or(RecordError::Tile(code))
}

fn maybe_tile(code: u16) -> Result<Option<Tile>, RecordError> {
    match code {
        NO_TILE => Ok(None),
        code => tile_from(code).map(Some),
    }
}

/// Reads the payload's little-endian fields front to back.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], RecordError> {
        let (head, rest) = self.0.split_at_checked(N).ok_or(RecordError::Short)?;
        self.0 = rest;
        head.try_into().map_err(|_| RecordError::Short)
    }

    fn u8(&mut self) -> Result<u8, RecordError> {
        Ok(u8::from_le_bytes(self.take::<1>()?))
    }

    fn u16(&mut self) -> Result<u16, RecordError> {
        Ok(u16::from_le_bytes(self.take::<2>()?))
    }

    fn u32(&mut self) -> Result<u32, RecordError> {
        Ok(u32::from_le_bytes(self.take::<4>()?))
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8], RecordError> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(RecordError::Short)?;
        self.0 = rest;
        Ok(head)
    }
}
