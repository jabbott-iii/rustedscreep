//! Target selection (ROADMAP P10.2, SPEC §4a, ADR-054): which room near the homes offense attacks
//! next. It ranks the rooms of the atlas ([`crate::expansion::Atlas`]), so it needs no vision of its
//! own, and the sortie's state machine (P10.6) launches at the best one whenever offense is on (the
//! user's "Best-ranked automatically").
//!
//! # Which rooms are targets
//!
//! A room of the atlas is a target only when every check below passes, in this order; the first
//! that fails is its [`Skip`]:
//! - It was read, and the explorer did not find it unreachable on its last try.
//! - Another player holds it: owns its controller, or reserves it past now (V268, V503).
//! - No invader core stands there (an NPC's, not a player's).
//! - Something is left to strike there ([`RoomIntel::strikes`], ADR-054 amendment 2): the last
//!   count of the structures a sortie strikes is not 0. Without this, a room a sortie cleared kept
//!   the value its level allows while its controller decayed, and each launch went back to it to
//!   find nothing (the user's report, 2026-12-09). A room with no count yet (an entry read before
//!   the count existed) is valued by its level, as before.
//! - The atlas has the holder's name ([`RoomIntel::user`]): without it the ally check cannot run.
//! - The holder is not on the ally list ([`Allies::spares`], whatever the letter case).
//! - The room is not in a protected area ([`open_to`]): its status is normal, or novice while a
//!   home is in a novice area too; never respawn or closed (V510 to V515, V584). The engine refuses
//!   no attack for a room's status; only the start areas' walls keep outsiders out, so the bot
//!   leaves a room alone itself where those walls would (SPEC §4a). From inside a novice area the
//!   rooms of that area are open to attack (ADR-054 amendment 1, the user's "Allow same-area
//!   targets"). No read tells which side of an area's inner walls a room is on (V575 to V582): a
//!   room of another quarter ranks too, and a squad an inner wall stops stalls until its life
//!   abort sends it home (the user's "Same status only"). A novice owner's safe mode has no
//!   cooldown (V588), so such rooms rank last while a charge is left.
//! - No safe mode is active there now. Another owner's safe mode turns every attack into a no-op
//!   (V280, V516).
//! - A home funds it: an owned room at `offense.min_level` or above, of the same status (normal,
//!   or novice), within `offense.max_distance` rooms. The nearest such home is its home.
//!
//! The ally list must be trusted before anything is ranked ([`Allies::trusted`]): until it loads,
//! no room is a target.
//!
//! # The score
//!
//! A target's score is its value over its cost, in percent ([`Target::score`]): what a sortie
//! could destroy or deny, against what it would spend to get there and through the defense. Both
//! are in energy. The values come from the constants; the weights with no constant behind them are
//! [`OffenseConfig`] fields, guesses; the combat simulation (P10.5, [`super::sim`]) judges a
//! sortie at the best target but does not change them.
//! - **Value**, another player's room at level L: the build cost (`CONSTRUCTION_COST`) of every
//!   economy structure `CONTROLLER_STRUCTURES` allows at L ([`owned_value`]); the economy structures
//!   are those `.claude/rules/combat.md` lists (spawn, extension, link, storage, terminal,
//!   container, lab, factory, power spawn). A room another player reserves: each source's
//!   container and the energy the source yields in a creep life ([`reserved_value`]).
//! - **Cost**: `offense.base_cost`, plus per tower the unboosted HEAL parts that out-heal one
//!   tower's full damage ([`tower_cost`]), per rampart the WORK parts that dismantle
//!   `offense.rampart_hits` in a creep life ([`rampart_cost`]), `offense.creep_cost` per hostile
//!   creep seen, and `offense.distance_cost` per room from its home.
//!
//! # The order: safe mode ready last, then fewer towers first, then the score
//!
//! A room whose owner could activate safe mode while a sortie is there ([`safe_mode_ready`]) ranks
//! after every room whose owner could not, whatever their scores (the user's "Rank it lower"): an
//! activation would end the sortie's attacks for `SAFE_MODE_DURATION` ticks.
//!
//! Within each group, fewer towers rank first, whatever the score. The score is linear in the
//! towers, but towers are a cliff, not a price: one tower's full damage (`TOWER_POWER_ATTACK`)
//! takes 50 unboosted HEAL parts to heal, a whole `MAX_CREEP_SIZE` body, so a room with many towers
//! can be beyond any sortie a home funds while its value (every structure its level allows) still
//! makes its ratio the highest. The combat-math audit found that by the score alone an RCL8 room
//! with 6 towers and 100 ramparts outranked an RCL4 room with 1 tower. P10.5's combat simulation
//! decides whether a target can be won; this order only puts the likeliest first. Then the score
//! decides, then the distance, then the room's name.
//!
//! # When it ranks again
//!
//! The ranking is rebuilt when the atlas's facts, the homes, the ally list, or the config change,
//! and at least every `offense.score_ticks` (a safe mode, a cooldown, or a reservation that ends
//! changes nothing in the atlas).

use rustedscreep_consts::{
    CREEP_LIFE_TIME, DISMANTLE_POWER, ENERGY_REGEN_TIME, HEAL_POWER, Part, ROOM_SIZE, RoomName,
    SOURCE_ENERGY_CAPACITY, StructureType, TOWER_POWER_ATTACK, rampart_hits_max,
};

use super::allies::{Allies, AllyState};
use crate::config::OffenseConfig;
use crate::defense::safe_mode::least_downgrade;
use crate::expansion::{Atlas, Reserved, RoomIntel, UserId};
use crate::snapshot::{Controller, RoomStatus};
use crate::spawning::room_distance;

/// The economy structures a target's value counts (`.claude/rules/combat.md`).
pub const ECONOMY: [StructureType; 9] = [
    StructureType::Spawn,
    StructureType::Extension,
    StructureType::Link,
    StructureType::Storage,
    StructureType::Terminal,
    StructureType::Container,
    StructureType::Lab,
    StructureType::Factory,
    StructureType::PowerSpawn,
];

/// The targets `rustedscreep.targets()` shows.
pub const SHOWN: usize = 5;

/// A room that may fund a sortie, with its controller's level and its status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetHome {
    pub room: RoomName,
    /// Unit: RCL.
    pub level: u8,
    pub status: RoomStatus,
}

/// What another player holds in a target room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    /// Its controller, at this level.
    Owned { level: u8 },
    /// A reservation of its controller, ending at this tick. Unit: game tick.
    Reserved { until: u32 },
}

/// A ranked target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub room: RoomName,
    /// The home that would fund it: the nearest of the homes' status within reach.
    pub home: RoomName,
    /// Rooms from its home ([`room_distance`]). Unit: rooms.
    pub distance: u32,
    /// The holder, as the atlas names it.
    pub user: UserId,
    pub kind: TargetKind,
    /// Unit: energy.
    pub value: u64,
    /// Unit: energy, at least 1.
    pub cost: u64,
    /// `value × 100 / cost`. Unit: percent.
    pub score: u64,
    /// Its owner could activate safe mode while a sortie is there ([`safe_mode_ready`] by
    /// [`sortie_end`]).
    pub safe_ready: bool,
    /// The tick of the read the ranking used. Unit: game tick.
    pub seen: u32,
    pub towers: u8,
    pub ramparts: u8,
    pub hostiles: u8,
}

/// Why a room of the atlas is not a target (module docs, in the checks' order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// Not read yet.
    Unknown,
    /// The explorer found no route there on its last try.
    Unreachable,
    /// No other player owns or reserves it.
    NotHeld,
    /// An invader core stands there.
    Invader,
    /// Nothing a sortie strikes stands there (ADR-054 amendment 2).
    Empty,
    /// The holder's name was not read.
    Unnamed,
    /// The holder is on the ally list.
    Ally,
    /// A respawn or closed room, or a novice one with no home in a novice area at
    /// `offense.min_level` ([`open_to`], ADR-054 amendment 1).
    Protected,
    /// Its owner's safe mode is active.
    SafeMode,
    /// No home at `offense.min_level` and of its status exists.
    NoHome,
    /// Farther than `offense.max_distance` from every home.
    Far,
}

impl Skip {
    pub const ALL: [Self; 11] = [
        Self::Unknown,
        Self::Unreachable,
        Self::NotHeld,
        Self::Invader,
        Self::Empty,
        Self::Unnamed,
        Self::Ally,
        Self::Protected,
        Self::SafeMode,
        Self::NoHome,
        Self::Far,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Unreachable => "unreachable",
            Self::NotHeld => "not held",
            Self::Invader => "invader",
            Self::Empty => "nothing to strike",
            Self::Unnamed => "unnamed",
            Self::Ally => "ally",
            Self::Protected => "protected",
            Self::SafeMode => "safe mode",
            Self::NoHome => "no home",
            Self::Far => "far",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

/// A change worth a log line, from the last ranking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetEvent {
    /// The last best left the ranking, for this reason (logged once, when it leaves).
    Dropped { room: RoomName, why: Skip },
    /// The best target changed (`None`: no target).
    Best { room: Option<RoomName> },
}

/// The ranking's key: what it was built from.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    atlas: u32,
    allies: u32,
    homes: Vec<TargetHome>,
    cfg: OffenseConfig,
}

/// The targets of one global (module docs).
#[derive(Clone, Debug, Default)]
pub struct Targets {
    list: Vec<Target>,
    skips: [u32; Skip::ALL.len()],
    best: Option<RoomName>,
    key: Option<Key>,
    ranked_at: Option<u32>,
    /// The ally list's state at the last ranking: nothing is ranked unless it is trusted.
    allies: AllyState,
    events: Vec<TargetEvent>,
    ranks: u32,
}

/// The value of another player's room at `level`: the build cost of every economy structure the
/// level allows. Unit: energy.
///
/// Uses: rustedscreep_consts::{CONTROLLER_STRUCTURES, CONSTRUCTION_COST} (through
/// `StructureType::controller_structures` and `construction_cost`).
pub fn owned_value(level: u8) -> u64 {
    ECONOMY
        .iter()
        .map(|t| {
            u64::from(t.controller_structures(u32::from(level)))
                .saturating_mul(u64::from(t.construction_cost().unwrap_or(0)))
        })
        .sum()
}

/// The value of a room another player reserves, with `sources` sources: per source its container's
/// build cost and the energy a reserved source yields in a creep life (a reserved room's sources
/// hold `SOURCE_ENERGY_CAPACITY`, V184). Unit: energy.
///
/// Uses: rustedscreep_consts::{CONSTRUCTION_COST, SOURCE_ENERGY_CAPACITY, CREEP_LIFE_TIME,
/// ENERGY_REGEN_TIME}.
pub fn reserved_value(sources: usize) -> u64 {
    let container = u64::from(StructureType::Container.construction_cost().unwrap_or(0));
    let yield_life = u64::from(SOURCE_ENERGY_CAPACITY).saturating_mul(u64::from(CREEP_LIFE_TIME))
        / u64::from(ENERGY_REGEN_TIME.max(1));
    u64::try_from(sources)
        .unwrap_or(u64::MAX)
        .saturating_mul(container.saturating_add(yield_life))
}

/// One tower's cost: the unboosted HEAL parts, each with a MOVE part, that heal a tower's full
/// damage a tick (`TOWER_POWER_ATTACK` within `TOWER_OPTIMAL_RANGE`, where a breach stands).
/// Unit: energy.
///
/// Uses: rustedscreep_consts::{TOWER_POWER_ATTACK, HEAL_POWER, BODYPART_COST}.
pub fn tower_cost() -> u64 {
    let parts = TOWER_POWER_ATTACK.div_ceil(HEAL_POWER.max(1));
    u64::from(parts).saturating_mul(u64::from(Part::Heal.cost() + Part::Move.cost()))
}

/// One rampart's cost in a room at `level`: the WORK parts, each with a MOVE part, that dismantle
/// `offense.rampart_hits` (at most the level's `RAMPART_HITS_MAX`) within one creep life. Unit:
/// energy.
///
/// Uses: rustedscreep_consts::{RAMPART_HITS_MAX, DISMANTLE_POWER, CREEP_LIFE_TIME, BODYPART_COST}.
pub fn rampart_cost(level: u8, cfg: &OffenseConfig) -> u64 {
    let hits = u64::from(cfg.rampart_hits.min(rampart_hits_max(u32::from(level))));
    let per_part = u64::from(DISMANTLE_POWER).saturating_mul(u64::from(CREEP_LIFE_TIME));
    hits.div_ceil(per_part.max(1))
        .saturating_mul(u64::from(Part::Work.cost() + Part::Move.cost()))
}

/// The last tick a sortie launched at `now` could still be at a target `distance` rooms away: its
/// walk there, about `ROOM_SIZE` ticks a room, and one creep life. Unit: game tick.
///
/// Uses: rustedscreep_consts::{ROOM_SIZE, CREEP_LIFE_TIME}.
pub fn sortie_end(now: u32, distance: u32) -> u32 {
    now.saturating_add(distance.saturating_mul(u32::from(ROOM_SIZE)))
        .saturating_add(CREEP_LIFE_TIME)
}

/// Whether the owner of `e` could activate safe mode by `horizon` (a sortie's last tick there,
/// [`sortie_end`]), as far as the atlas's read shows (V325): charges left, its cooldown and any
/// blocked upgrade over by `horizon`, and its downgrade timer, as read, at or above
/// [`least_downgrade`]. A room with no owner never is.
///
/// - The timer is taken as read, not counted down: an owner who upgrades refills it (V189), so a
///   count from an old read would call the room unable long before it is.
/// - The charges are taken as read. They rise only with a level or a `generateSafeMode`, so an old
///   read of none may be wrong in the direction that ranks the room too early; P10.6 reads the
///   target again before it commits.
/// - A cooldown ending at C counts as over from C, one tick early (the processor applies an
///   activation from C + 1, V338), the cautious side; a blocked upgrade ending at U is exact.
/// - A timer not read counts as above the floor (V325: an undefined timer passes).
pub fn safe_mode_ready(e: &RoomIntel, horizon: u32) -> bool {
    let Controller::Foreign { level } = e.controller else {
        return false;
    };
    if e.safe_charges == 0 || e.safe_blocked_until > horizon {
        return false;
    }
    e.downgrade_at == 0 || e.downgrade_at.saturating_sub(e.seen) >= least_downgrade(level)
}

/// Whether a room of `status` may be attacked from a home of `home` status (module docs, ADR-054
/// amendment 1): a normal room from a normal home, and a novice room from a home in a novice area
/// too (V584, V515: no attack checks a room's status; only the area's walls keep outsiders out).
/// A respawn or closed room never.
pub const fn open_to(status: RoomStatus, home: RoomStatus) -> bool {
    matches!(
        (status, home),
        (RoomStatus::Normal, RoomStatus::Normal) | (RoomStatus::Novice, RoomStatus::Novice)
    )
}

/// Judges one room of the atlas at `now` (module docs): its target, or the first check it fails.
/// `homes` are every owned room; those below `offense.min_level` fund nothing.
pub fn judge(
    e: &RoomIntel,
    atlas: &Atlas,
    homes: &[TargetHome],
    allies: &Allies,
    now: u32,
    cfg: &OffenseConfig,
) -> Result<Target, Skip> {
    if !e.known {
        return Err(Skip::Unknown);
    }
    if e.unreachable {
        return Err(Skip::Unreachable);
    }
    let kind = match (e.controller, e.reserved) {
        (Controller::Foreign { level }, _) => TargetKind::Owned { level },
        (_, Reserved::Other { until }) if until > now => TargetKind::Reserved { until },
        _ => return Err(Skip::NotHeld),
    };
    if e.core.is_some() {
        return Err(Skip::Invader);
    }
    if e.strikes == Some(0) {
        return Err(Skip::Empty);
    }
    let (user, name) = e
        .user
        .and_then(|u| atlas.user_name(u).map(|n| (u, n)))
        .ok_or(Skip::Unnamed)?;
    if allies.spares(name) {
        return Err(Skip::Ally);
    }
    // A start area's room is protected unless a home is in one too; a normal room unreachable
    // from a novice home has no home of its status (below).
    if e.status != RoomStatus::Normal && !homes.iter().any(|h| open_to(e.status, h.status)) {
        return Err(Skip::Protected);
    }
    if now < e.safe_until {
        return Err(Skip::SafeMode);
    }
    let min = cfg.min_level;
    let mut any = false;
    let mut nearest: Option<(u32, RoomName)> = None;
    for h in homes
        .iter()
        .filter(|h| u32::from(h.level) >= min && h.status == e.status)
    {
        any = true;
        let d = room_distance(h.room, e.room);
        let key = (d, h.room.packed_repr());
        if d <= cfg.max_distance && nearest.is_none_or(|(b, r)| key < (b, r.packed_repr())) {
            nearest = Some((d, h.room));
        }
    }
    let (distance, home) = match nearest {
        Some(n) => n,
        None if any => return Err(Skip::Far),
        None => return Err(Skip::NoHome),
    };
    let (value, level) = match kind {
        TargetKind::Owned { level } => (owned_value(level), level),
        TargetKind::Reserved { .. } => (reserved_value(e.source_count()), 0),
    };
    let cost = u64::from(cfg.base_cost)
        .saturating_add(u64::from(e.towers).saturating_mul(tower_cost()))
        .saturating_add(u64::from(e.ramparts).saturating_mul(rampart_cost(level, cfg)))
        .saturating_add(u64::from(e.hostiles).saturating_mul(u64::from(cfg.creep_cost)))
        .saturating_add(u64::from(distance).saturating_mul(u64::from(cfg.distance_cost)))
        .max(1);
    Ok(Target {
        room: e.room,
        home,
        distance,
        user,
        kind,
        value,
        cost,
        score: value.saturating_mul(100) / cost,
        safe_ready: safe_mode_ready(e, sortie_end(now, distance)),
        seen: e.seen,
        towers: e.towers,
        ramparts: e.ramparts,
        hostiles: e.hostiles,
    })
}

/// A target's place in the ranking (module docs): the rooms whose owner could not activate safe
/// mode first, then fewer towers, then by score (highest first), distance, and the room's name.
pub fn rank_key(t: &Target) -> (bool, u8, core::cmp::Reverse<u64>, u32, u16) {
    (
        t.safe_ready,
        t.towers,
        core::cmp::Reverse(t.score),
        t.distance,
        t.room.packed_repr(),
    )
}

impl Targets {
    /// Clears the last tick's events.
    pub fn begin(&mut self) {
        self.events.clear();
    }

    /// The ranking, best first.
    pub fn list(&self) -> &[Target] {
        &self.list
    }

    /// The target a sortie would launch at now.
    pub fn best(&self) -> Option<&Target> {
        self.list.first()
    }

    /// How many rooms each [`Skip`] left out at the last ranking, in [`Skip::ALL`]'s order.
    pub fn skips(&self) -> impl Iterator<Item = (Skip, u32)> + '_ {
        Skip::ALL.into_iter().zip(self.skips.iter().copied())
    }

    pub fn events(&self) -> &[TargetEvent] {
        &self.events
    }

    /// The tick of the last ranking.
    pub const fn ranked_at(&self) -> Option<u32> {
        self.ranked_at
    }

    /// Rankings since the global started.
    pub const fn ranks(&self) -> u32 {
        self.ranks
    }

    /// The ally list's state at the last ranking.
    pub const fn allies(&self) -> AllyState {
        self.allies
    }

    /// Whether a ranking is due at `now`: none yet, its inputs changed, or `offense.score_ticks`
    /// passed since the last while the ally list is trusted (untrusted, nothing is ranked).
    pub fn due(
        &self,
        atlas_revision: u32,
        homes: &[TargetHome],
        allies: &Allies,
        now: u32,
        cfg: &OffenseConfig,
    ) -> bool {
        let same = self.key.as_ref().is_some_and(|k| {
            k.atlas == atlas_revision
                && k.allies == allies.revision()
                && k.homes == homes
                && k.cfg == *cfg
        });
        let fresh = self
            .ranked_at
            .is_some_and(|t| now < t.saturating_add(cfg.score_ticks));
        // Untrusted, nothing is ranked and nothing is counted, so time changes nothing.
        let idle = !allies.trusted() && self.allies == allies.state();
        !(same && (fresh || idle))
    }

    /// Ranks the atlas's rooms at `now` (module docs), and records the events against the last
    /// ranking's best.
    pub fn rank(
        &mut self,
        atlas: &Atlas,
        atlas_revision: u32,
        homes: &[TargetHome],
        allies: &Allies,
        now: u32,
        cfg: &OffenseConfig,
    ) {
        // The key's homes reuse their buffer.
        let mut kept = self.key.take().map(|k| k.homes).unwrap_or_default();
        kept.clear();
        kept.extend_from_slice(homes);
        self.key = Some(Key {
            atlas: atlas_revision,
            allies: allies.revision(),
            homes: kept,
            cfg: *cfg,
        });
        self.ranked_at = Some(now);
        self.ranks = self.ranks.saturating_add(1);
        self.allies = allies.state();
        self.list.clear();
        self.skips = [0; Skip::ALL.len()];
        let mut dropped = None;
        if allies.trusted() {
            for e in atlas.entries() {
                match judge(e, atlas, homes, allies, now, cfg) {
                    // Kept sorted as it grows: the keys are distinct (the room's name ends them), so
                    // the order is total and the same whatever the atlas's order.
                    Ok(t) => {
                        let k = rank_key(&t);
                        let at = self.list.partition_point(|o| rank_key(o) < k);
                        self.list.insert(at, t);
                    }
                    Err(why) => {
                        if let Some(n) = self.skips.get_mut(why.index()) {
                            *n = n.saturating_add(1);
                        }
                        if Some(e.room) == self.best {
                            dropped = Some(why);
                        }
                    }
                }
            }
        }
        let best = self.list.first().map(|t| t.room);
        if best != self.best {
            if let (Some(room), Some(why)) = (self.best, dropped) {
                self.events.push(TargetEvent::Dropped { room, why });
            }
            self.events.push(TargetEvent::Best { room: best });
            self.best = best;
        }
    }
}
