//! The nuker (ROADMAP P10.7, ADR-059): built and filled in each owned room at RCL8 while offense
//! is on, and launched only at a target whose sortie it opens, with a sortie booked for the
//! landing. The user's four choices: "Where it opens a room", "Towers, spawns, value", "Labs make
//! it", "Once offense is on".
//!
//! # What a nuke does (V556 to V570)
//!
//! A nuker holds `NUKER_ENERGY_CAPACITY` (300000) energy and `NUKER_GHODIUM_CAPACITY` (5000)
//! ghodium (G), which only creeps' `transfer` fills. `launchNuke` needs both full and no
//! `cooldown`, and a target within `NUKE_RANGE` (10) rooms on both world axes ([`in_nuke_range`]);
//! it refuses a target in a novice or respawn area and checks nothing else about it. A launch
//! empties both stores and starts `NUKER_COOLDOWN` (100000 ticks); a new nuker starts with that
//! cooldown too. The nuke lands `NUKE_LAND_TIME` (50000) ticks later ([`lands_at`]): every creep in
//! the room dies, whoever owns it; each structure in the 5×5 square around the landing tile takes
//! [`damage_at`] its range, a rampart first (what reaches the structures under it is the damage
//! less the rampart's hits); an active safe mode ends, and the owner cannot activate one for
//! `CONTROLLER_NUKE_BLOCKED_UPGRADE` ticks ([`blocked_until`]).
//!
//! # When a nuke goes out (the user's "Where it opens a room")
//!
//! Every `nukes.launch_ticks` while a nuker is ready, its room's ranked targets in range
//! ([`super::Targets`], ADR-054) are judged, up to [`MAX_JUDGED`] an attempt. A target needs a nuke
//! when its owner could activate safe mode while a sortie is there (`safe_ready`), or when a
//! sortie's plan finds the room beyond any squad the home can send (`NoPlan::Beyond`,
//! `NoPlan::Breach`), or when the atlas's verdict aborts (ADR-056, ADR-057). The first such target
//! gets an observer's look; on the tick its room is visible, the snapshot reads it whole, the aim
//! ([`aim`]) picks the landing, and the sortie is judged again on what the landing leaves
//! ([`Cover::after`]): the towers and ramparts left, no hostile creep, and, when the owner could
//! activate safe mode, a fight capped at the ticks the blocked safe mode leaves
//! ([`covered_ticks`]). Only a sortie that then goes launches the nuke. A target the look refused
//! waits `nukes.retry_ticks`.
//!
//! # Where it lands (the user's "Towers, spawns, value")
//!
//! [`aim`] tries every tile of the room: the landing that destroys the most towers, then spawns,
//! then build cost (`CONSTRUCTION_COST`, the objectives only), then ramparts; the lowest tile on a
//! tie.
//!
//! # The booked sortie
//!
//! Each nuke in flight is a [`Cover`] for the sorties ([`super::sorties::Sorties::set_covers`]):
//! from the landing less a lead ([`booking_lead`]: the members' spawn ticks, the walk and
//! `nukes.lead_ticks`), a sortie launches at the target before any other; until then no other
//! launches there, and none at all from a creep life before the booking ([`reserve_from`]). Its
//! squad holds at the rally until the code sees the landing ([`held_by`]), then goes in.
//!
//! # Filling it
//!
//! - **Energy.** The nuker takes the controller container's overflow after the power spawn
//!   ([`merge_overflows`], `economy::Hauling::set_overflows`, ADR-049): at RCL8 the energy the
//!   capped upgraders cannot spend.
//! - **Ghodium (the user's "Labs make it").** A room with a nuker asks its labs for the ghodium the
//!   nuker lacks ([`Nukes::ghodium_goals`], `economy::Labs::set_ghodium_goals`), a target after
//!   every boost compound, and a ghodium hauler ([`Role::NukeHauler`], name code `q`, priority
//!   [`PRIORITY_NUKE_HAULER`]) carries it from the terminal, with an amount within the nuker's free
//!   room (V560).
//! - **Building it (the user's "Once offense is on").** A room wants a nuker ([`Nukes::wants_nuker`],
//!   `planner::build::Gates::with_nuker`) once one stands there, or while offense is on in a room
//!   at RCL8 with an own terminal.
//!
//! # After a reset
//!
//! Nothing is persisted. A nuker read with a cooldown above `NUKER_COOLDOWN - NUKE_LAND_TIME` has a
//! nuke in flight, landing at a tick the cooldown gives exactly ([`in_flight`]). Its target is
//! found by observer looks: each rebuilt sortie's target first, then the ranked targets in range,
//! one a tick, reading `FIND_NUKES` there for the nuke launched from the nuker's room. Until it is
//! found no sortie launches, and no squad crosses into its target. Once every candidate was looked
//! at, the search ends.
//!
//! One tick, as rustedscreep-wasm drives it:
//! 1. [`Nukes::begin`] after the snapshot: the rooms, their reads, their haulers, and the flights
//!    (rebuilt from a cooldown, landed, or ended).
//! 2. The Critical `nukes` job runs [`Nukes::plan_room`] per room, before the hauling job and the
//!    spawn plan: whether the room wants a nuker, the overflow, the ghodium goal and the hauler's
//!    request. [`Nukes::covers`] goes to the sorties, [`Nukes::ghodium_goals`] to the labs.
//! 3. The Standard `nukes work` job runs [`Nukes::work_room`] per room: the hauler's work.
//! 4. The Optional `nukes launch` job runs [`Nukes::launch`]: a look's result, the aim and the
//!    order ([`Nukes::orders`], which the act step issues as `launchNuke`), or the next look.
//! 5. [`Nukes::reads`], [`Nukes::looks`], [`Nukes::room_reads`] and [`Nukes::nuke_reads`]: what the
//!    next tick reads and where the observers look.

use rustedscreep_consts::{
    CARRY_CAPACITY, CONTROLLER_NUKE_BLOCKED_UPGRADE, CREEP_LIFE_TIME, CREEP_SPAWN_TIME,
    INTENT_CPU_COST, MAX_CREEP_SIZE, NUKE_DAMAGE_RANGE_0, NUKE_DAMAGE_RANGE_2, NUKE_LAND_TIME,
    NUKE_RANGE, NUKER_COOLDOWN, NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY, Position, ROOM_AREA,
    ROOM_SIZE, ResourceType, RoomName, StructureType,
};

use super::OffenseBudget;
use super::PRIORITY_OFFENSE;
use super::allies::Allies;
use super::boosts::{NoPlan, SquadPlan};
use super::formation::MAX_MEMBERS;
use super::sortie::Building;
use super::sorties::{NoLaunch, Sorties, room_buildings};
use super::targets::{ECONOMY, Target, Targets};
use crate::config::{MovementConfig, NukesConfig, OffenseConfig};
use crate::economy::{Labs, lab_hauler_body as hauler_body};
use crate::expansion::{Atlas, in_observer_range};
use crate::intents::{CreepIntent, IntentBuffer, Outcome, Target as IntentTarget};
use crate::movement::{MoveTo, Movement, Tile};
use crate::scheduler::{Commit, Fault, Tier};
use crate::snapshot::{
    Controller, CreepHandle, CreepStore, NukerRead, RoomStatus, Snapshot, StructureHandle,
};
use crate::spawning::{BodySpec, EnergyBudget, Role, SpawnRequest, Spawner, room_distance};

/// The spawn priority of a ghodium hauler: offense's ([`PRIORITY_OFFENSE`]), below every economy
/// and defense role.
pub const PRIORITY_NUKE_HAULER: u8 = PRIORITY_OFFENSE;

/// The most ranked targets an attempt judges (a plan and a verdict each).
pub const MAX_JUDGED: usize = 4;

/// The ticks a look waits for its room's read before it counts as failed: the look goes out with
/// the observers' Optional job, and the room shows on the next tick's snapshot.
const LOOK_TICKS: u32 = 3;

/// The looks a lost nuke's candidate gets with no read before the search passes it by (it stays
/// held: only a read clears a room).
const MAX_MISSES: u8 = 3;

#[cfg(test)]
pub(crate) const MAX_MISSES_FOR_TESTS: u32 = MAX_MISSES as u32;

/// How hard the ghodium hauler's moves push past other creeps: as the power hauler's.
const HAULER_MOVE_PRIORITY: u8 = 2;

/// Withdrawing and transferring reach 1 tile (`isNearTo`, V399, V400).
const NEAR: u8 = 1;

/// Whether a nuker in `from` reaches `to` (V557): `NUKE_RANGE` rooms or fewer on both world axes,
/// with no wrap, the observer's square too.
///
/// Uses: rustedscreep_consts::NUKE_RANGE.
pub fn in_nuke_range(from: RoomName, to: RoomName) -> bool {
    room_distance(from, to) <= NUKE_RANGE
}

/// The first tick whose code sees a nuke launched on tick `launch` landed (V564): it lands in the
/// processing of tick `launch + NUKE_LAND_TIME - 1`.
///
/// Uses: rustedscreep_consts::NUKE_LAND_TIME.
pub const fn lands_at(launch: u32) -> u32 {
    launch.saturating_add(NUKE_LAND_TIME)
}

/// The last tick the owner of a room where a nuke landed (seen from tick `lands`) cannot activate
/// safe mode (V568, V325): the landing sets `upgradeBlocked` to its processing tick
/// (`lands - 1`) plus `CONTROLLER_NUKE_BLOCKED_UPGRADE`, and a call is refused while that is ahead
/// of `Game.time`.
///
/// Uses: rustedscreep_consts::CONTROLLER_NUKE_BLOCKED_UPGRADE.
pub const fn blocked_until(lands: u32) -> u32 {
    lands
        .saturating_add(CONTROLLER_NUKE_BLOCKED_UPGRADE)
        .saturating_sub(2)
}

/// The ticks from the go at the rally until a whole squad fights in the target room (the
/// combat-math audit's M3): the steps from the rally to the edge (`offense.rally_steps`) and from
/// anywhere within `offense.rally_range` of it, one tick a member to cross (they cross one by one,
/// V555), and as many to form. Unit: ticks.
pub fn entry_ticks(ocfg: &OffenseConfig) -> u32 {
    let members = u32::try_from(MAX_MEMBERS).unwrap_or(u32::MAX);
    ocfg.rally_steps
        .saturating_add(ocfg.rally_range)
        .saturating_add(members.saturating_mul(2))
}

/// The ticks a squad that reaches its rally at `arrive` fights inside the blocked safe mode of a
/// landing seen from `lands` (the reviews): from the later of the two plus [`entry_ticks`] to
/// [`blocked_until`]; 0 when it would cross after it.
pub fn window_left(lands: u32, arrive: u32, ocfg: &OffenseConfig) -> u32 {
    let enter = arrive.max(lands).saturating_add(entry_ticks(ocfg));
    blocked_until(lands).saturating_add(1).saturating_sub(enter)
}

/// The ticks a squad at its rally on time fights inside the blocked safe mode
/// ([`window_left`] with no delay).
///
/// Uses: rustedscreep_consts::CONTROLLER_NUKE_BLOCKED_UPGRADE ([`blocked_until`]).
pub fn covered_ticks(ocfg: &OffenseConfig) -> u32 {
    window_left(0, 0, ocfg)
}

/// What a landing destroyed of each economy type, in `offense::targets::ECONOMY`'s order: the
/// sortie judged after it does not count them as its own payoff (the combat-math audit's M4).
pub type Destroyed = [u8; ECONOMY.len()];

/// A judgment of a sortie after a landing (the reviews): the fight capped at `cap` ticks when the
/// owner could activate safe mode, the members' `wait` at the rally off their life at the post,
/// and what the landing destroyed out of the objectives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Nuked {
    pub cap: Option<u32>,
    pub wait: u32,
    pub destroyed: Destroyed,
}

/// Takes `destroyed` out of `objectives`' counts, dropping an objective left with none.
pub fn remove_destroyed(objectives: &mut Vec<super::sim::Objective>, destroyed: &Destroyed) {
    for (kind, &n) in ECONOMY.iter().zip(destroyed) {
        if n == 0 {
            continue;
        }
        if let Some(o) = objectives.iter_mut().find(|o| o.kind == *kind) {
            o.count = o.count.saturating_sub(u32::from(n));
        }
    }
    objectives.retain(|o| o.count > 0);
}

/// The landing of the nuke a nuker launched last, from its `cooldown` read on tick `now` (V558,
/// V559): the launch set the cooldown to `NUKER_COOLDOWN` and the nuke's landing to
/// `NUKE_LAND_TIME` after it, so a nuke is in flight while the cooldown is above their gap, and it
/// lands at `now + cooldown - (NUKER_COOLDOWN - NUKE_LAND_TIME)`. `None` when none is in flight (a
/// cooldown at or below the gap is also what a new nuker's first cooldown looks like once it
/// passes it, so a new nuker's first half shows a nuke that does not exist: [`Nukes::begin`] looks
/// for it like any other and gives up).
///
/// Uses: rustedscreep_consts::{NUKER_COOLDOWN, NUKE_LAND_TIME}.
pub const fn in_flight(now: u32, cooldown: u32) -> Option<u32> {
    let gap = NUKER_COOLDOWN.saturating_sub(NUKE_LAND_TIME);
    if cooldown > gap {
        Some(now.saturating_add(cooldown - gap))
    } else {
        None
    }
}

/// The damage a landing deals to a tile `range` tiles from it (V566): `NUKE_DAMAGE[0]` on its own
/// tile, `NUKE_DAMAGE[2]` at ranges 1 and 2, nothing beyond. Unit: hit points.
///
/// Uses: rustedscreep_consts::{NUKE_DAMAGE_RANGE_0, NUKE_DAMAGE_RANGE_2}.
pub const fn damage_at(range: u8) -> u32 {
    match range {
        0 => NUKE_DAMAGE_RANGE_0,
        1 | 2 => NUKE_DAMAGE_RANGE_2,
        _ => 0,
    }
}

/// The farthest tile a landing damages. Unit: tiles.
pub const REACH: u8 = 2;

/// What one landing destroys, compared in the user's order ("Towers, spawns, value"): towers,
/// then spawns, then build cost, then ramparts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hit {
    pub towers: u32,
    pub spawns: u32,
    /// The build cost (`CONSTRUCTION_COST`) of the objectives destroyed. Unit: energy.
    pub value: u64,
    pub ramparts: u32,
}

impl Hit {
    fn add(&mut self, o: Self) {
        self.towers = self.towers.saturating_add(o.towers);
        self.spawns = self.spawns.saturating_add(o.spawns);
        self.value = self.value.saturating_add(o.value);
        self.ramparts = self.ramparts.saturating_add(o.ramparts);
    }

    /// Whether it destroys anything.
    pub fn any(&self) -> bool {
        *self != Self::default()
    }
}

/// A landing: its tile and what it destroys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Aim {
    pub tile: Tile,
    pub hit: Hit,
}

/// What `damage` destroys on one tile among `on_tile` (indexes into `buildings`, V566): a rampart
/// first, falling when its hits are at most the damage; then every other structure, falling when
/// its hits are at most the damage less the rampart's hits.
fn tile_hit(buildings: &[Building], on_tile: &[usize], damage: u32) -> Hit {
    let mut hit = Hit::default();
    let rampart = on_tile
        .iter()
        .filter_map(|&i| buildings.get(i))
        .find(|b| b.kind == StructureType::Rampart);
    let rest = match rampart {
        Some(r) => {
            if r.hits <= damage {
                hit.ramparts = 1;
            }
            damage.saturating_sub(r.hits)
        }
        None => damage,
    };
    if rest == 0 {
        return hit;
    }
    for b in on_tile
        .iter()
        .filter_map(|&i| buildings.get(i))
        .filter(|b| b.kind != StructureType::Rampart && b.hits <= rest)
    {
        match b.kind {
            StructureType::Tower => hit.towers = hit.towers.saturating_add(1),
            StructureType::Spawn => hit.spawns = hit.spawns.saturating_add(1),
            _ => {}
        }
        if b.objective() {
            hit.value = hit.value.saturating_add(b.value());
        }
    }
    hit
}

/// The scratch [`aim`] reuses.
#[derive(Default)]
pub struct AimScratch {
    order: Vec<usize>,
    sums: Vec<Hit>,
}

/// The landing in a room of `buildings` that destroys the most (module docs, the user's "Towers,
/// spawns, value"): every tile tried, the most towers, then spawns, then build cost, then
/// ramparts, the lowest tile on a tie; `None` when no landing destroys anything.
///
/// Each tile with a structure adds what it loses to the 25 landings within [`REACH`] of it, so the
/// work is 25 a structure, not 25 a tile.
///
/// Uses: rustedscreep_consts::{NUKE_DAMAGE_RANGE_0, NUKE_DAMAGE_RANGE_2} ([`damage_at`]),
/// `CONSTRUCTION_COST` ([`Building::value`]).
pub fn aim(buildings: &[Building], scratch: &mut AimScratch) -> Option<Aim> {
    let AimScratch { order, sums } = scratch;
    order.clear();
    order.extend(0..buildings.len());
    order.sort_by_key(|&i| buildings.get(i).map_or(usize::MAX, |b| b.tile.index()));
    sums.clear();
    sums.resize(ROOM_AREA, Hit::default());
    let mut start = 0;
    while let Some(&first) = order.get(start) {
        let Some(tile) = buildings.get(first).map(|b| b.tile) else {
            break;
        };
        let end = order
            .iter()
            .skip(start)
            .position(|&i| buildings.get(i).map(|b| b.tile) != Some(tile))
            .map_or(order.len(), |n| start + n);
        let on_tile = order.get(start..end).unwrap_or(&[]);
        let center = tile_hit(buildings, on_tile, damage_at(0));
        let ring = tile_hit(buildings, on_tile, damage_at(1));
        let (x, y) = (i32::from(tile.x()), i32::from(tile.y()));
        let reach = i32::from(REACH);
        for dx in -reach..=reach {
            for dy in -reach..=reach {
                let (Ok(cx), Ok(cy)) = (u8::try_from(x + dx), u8::try_from(y + dy)) else {
                    continue;
                };
                let Some(c) = Tile::new(cx, cy) else {
                    continue;
                };
                if let Some(sum) = sums.get_mut(c.index()) {
                    sum.add(if dx == 0 && dy == 0 { center } else { ring });
                }
            }
        }
        start = end;
    }
    let mut best: Option<Aim> = None;
    for (index, &hit) in sums.iter().enumerate() {
        if !hit.any() || best.is_some_and(|b| hit <= b.hit) {
            continue;
        }
        if let Some(tile) = Tile::from_index(index) {
            best = Some(Aim { tile, hit });
        }
    }
    best
}

/// Lands a nuke on `tile` among `buildings` (V566): removes what falls and takes the damage off
/// what stands. Returns what fell.
///
/// Uses: rustedscreep_consts::{NUKE_DAMAGE_RANGE_0, NUKE_DAMAGE_RANGE_2} ([`damage_at`]).
pub fn land(buildings: &mut Vec<Building>, tile: Tile) -> Hit {
    land_counting(buildings, tile, &mut Destroyed::default())
}

/// [`land`], also counting what fell of each economy type into `destroyed`.
pub fn land_counting(buildings: &mut Vec<Building>, tile: Tile, destroyed: &mut Destroyed) -> Hit {
    let mut hit = Hit::default();
    // The rest a rampart leaves on each tile it stands on, before any building changes.
    let mut rests: Vec<(Tile, u32)> = Vec::new();
    for b in buildings.iter() {
        let range = b.tile.range(tile);
        if range > REACH {
            continue;
        }
        if b.kind == StructureType::Rampart {
            rests.push((b.tile, damage_at(range).saturating_sub(b.hits)));
        }
    }
    buildings.retain_mut(|b| {
        let range = b.tile.range(tile);
        if range > REACH {
            return true;
        }
        let damage = if b.kind == StructureType::Rampart {
            damage_at(range)
        } else {
            rests
                .iter()
                .find(|(t, _)| *t == b.tile)
                .map_or(damage_at(range), |&(_, rest)| rest)
        };
        if damage == 0 {
            return true;
        }
        if b.hits > damage {
            b.hits -= damage;
            return true;
        }
        match b.kind {
            StructureType::Tower => hit.towers = hit.towers.saturating_add(1),
            StructureType::Spawn => hit.spawns = hit.spawns.saturating_add(1),
            StructureType::Rampart => hit.ramparts = hit.ramparts.saturating_add(1),
            _ => {}
        }
        if b.objective() {
            hit.value = hit.value.saturating_add(b.value());
        }
        if let Some(n) = ECONOMY
            .iter()
            .position(|k| *k == b.kind)
            .and_then(|i| destroyed.get_mut(i))
        {
            *n = n.saturating_add(1);
        }
        false
    });
    hit
}

/// The ticks before a landing a sortie booked for it launches (module docs): its members' spawn
/// ticks one after another (`CREEP_SPAWN_TIME` a part), its walk (`ROOM_SIZE` ticks a room), and
/// `nukes.lead_ticks`. Unit: ticks.
///
/// Uses: rustedscreep_consts::{CREEP_SPAWN_TIME, ROOM_SIZE}.
pub fn booking_lead(plan: &SquadPlan, distance: u32, cfg: &NukesConfig) -> u32 {
    let len = |b: &crate::spawning::Body| u32::try_from(b.len()).unwrap_or(u32::MAX);
    let parts = len(&plan.attacker)
        .saturating_mul(plan.shape.attackers())
        .saturating_add(len(&plan.healer).saturating_mul(plan.shape.healers()));
    parts
        .saturating_mul(CREEP_SPAWN_TIME)
        .saturating_add(distance.saturating_mul(u32::from(ROOM_SIZE)))
        .saturating_add(cfg.lead_ticks)
}

/// The first tick no other sortie launches before a booking for a nuke landing at `lands`
/// (module docs): the longest lead any squad could need ([`max_lead`]) and the longest a sortie
/// lives (its stage, its boost and a creep life) before it, so the one slot
/// (`offense.max_sorties`) is free when the booking is due.
///
/// Uses: rustedscreep_consts::{CREEP_LIFE_TIME, CREEP_SPAWN_TIME, MAX_CREEP_SIZE, ROOM_SIZE}.
pub fn reserve_from(lands: u32, ocfg: &OffenseConfig, ncfg: &NukesConfig) -> u32 {
    // A regular sortie lives at most its stage, its boost and a creep life (the audit's M1).
    let life = CREEP_LIFE_TIME
        .saturating_add(ocfg.stage_ticks)
        .saturating_add(ocfg.boost_ticks);
    lands.saturating_sub(max_lead(ocfg, ncfg).saturating_add(life))
}

/// The longest lead any booked sortie could need ([`booking_lead`] for [`MAX_MEMBERS`] members of
/// `MAX_CREEP_SIZE` parts, `offense.max_distance` rooms away): before the landing less this, no
/// booking is judged. Unit: ticks.
///
/// Uses: rustedscreep_consts::{CREEP_SPAWN_TIME, MAX_CREEP_SIZE, ROOM_SIZE}.
pub fn max_lead(ocfg: &OffenseConfig, ncfg: &NukesConfig) -> u32 {
    let members = u32::try_from(MAX_MEMBERS).unwrap_or(u32::MAX);
    members
        .saturating_mul(MAX_CREEP_SIZE)
        .saturating_mul(CREEP_SPAWN_TIME)
        .saturating_add(ocfg.max_distance.saturating_mul(u32::from(ROOM_SIZE)))
        .saturating_add(ncfg.lead_ticks)
}

/// One nuke in flight as the sorties see it (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cover {
    /// The nuker's room.
    pub home: RoomName,
    /// Where it lands; `None` while a reset's search has not found it.
    pub target: Option<RoomName>,
    /// The first tick whose code sees it landed ([`lands_at`]).
    pub lands: u32,
    /// What its landing leaves of the target's towers and ramparts (from the read it was aimed
    /// on). Unit: structures.
    pub towers_left: u8,
    pub ramparts_left: u8,
    /// The owner could activate safe mode while a sortie is there: the booked sortie's fight is
    /// judged within [`covered_ticks`].
    pub capped: bool,
    /// Its target is lost and still looked for: no sortie launches meanwhile.
    pub searching: bool,
    /// What its landing destroyed of each economy type (by the read it was aimed or refreshed on).
    pub destroyed: Destroyed,
}

impl Cover {
    /// Whether it may land in `room` (module docs): its target; or, lost, any room in range of its
    /// home that no read has cleared (`cleared`, [`Nukes::cleared`]).
    pub fn may_land(&self, room: RoomName, cleared: &[RoomName]) -> bool {
        match self.target {
            Some(t) => t == room,
            None => in_nuke_range(self.home, room) && !cleared.contains(&room),
        }
    }

    /// How a sortie at its target `t` is judged after the landing, reaching its rally at `arrive`
    /// with `wait` ticks spent there (the reviews): the fight capped at the blocked safe mode
    /// left when the owner could activate one (as the cover was aimed, or as the ranking reads it
    /// now, the audit's M2).
    pub fn nuked(&self, t: &Target, arrive: u32, wait: u32, ocfg: &OffenseConfig) -> Nuked {
        Nuked {
            cap: (self.capped || t.safe_ready).then(|| window_left(self.lands, arrive, ocfg)),
            wait,
            destroyed: self.destroyed,
        }
    }

    /// The last tick a sortie booked for it still launches: the end of the blocked safe mode when
    /// the owner could activate one ([`blocked_until`]), else a creep life after the landing.
    ///
    /// Uses: rustedscreep_consts::CREEP_LIFE_TIME.
    pub const fn last_entry(&self) -> u32 {
        if self.capped {
            blocked_until(self.lands)
        } else {
            self.lands.saturating_add(CREEP_LIFE_TIME)
        }
    }

    /// The target `t` as the landing leaves it (module docs): the towers and ramparts left, no
    /// hostile creep (every creep in the room dies, V565), and its owner's safe mode no longer
    /// ranking it last (the fight is capped instead).
    pub fn after(&self, t: &Target) -> Target {
        Target {
            towers: self.towers_left,
            ramparts: self.ramparts_left,
            hostiles: 0,
            safe_ready: false,
            ..*t
        }
    }
}

/// Whether a squad bound for `target` holds outside it at `now` (module docs): a nuke lands there
/// later, or a lost nuke might ([`Cover::may_land`]).
pub fn held_by(covers: &[Cover], cleared: &[RoomName], target: RoomName, now: u32) -> bool {
    covers
        .iter()
        .any(|c| now < c.lands && c.may_land(target, cleared))
}

/// Merges the power spawns' overflows with the nukers' (module docs): one a room, the power spawn
/// first (ADR-049's power processing is the account's lasting progress; a nuke is spent), the
/// nuker where the power spawn takes nothing.
pub fn merge_overflows(
    power: &[(RoomName, StructureHandle, Position, u32)],
    nukers: &[(RoomName, StructureHandle, Position, u32)],
    out: &mut Vec<(RoomName, StructureHandle, Position, u32)>,
) {
    out.clear();
    out.extend(power.iter().copied().filter(|o| o.3 > 0));
    for &o in nukers.iter().filter(|o| o.3 > 0) {
        if !out.iter().any(|p| p.0 == o.0) {
            out.push(o);
        }
    }
}

/// One ghodium hauler this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Member {
    pub handle: CreepHandle,
    pub serial: u64,
    pub row: usize,
    pub at: Position,
    pub spawning: bool,
    /// Its store: [`CreepStore::other`] is the ghodium it holds, the only thing it takes.
    pub store: CreepStore,
}

/// One room's counters for the console.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NukerStats {
    pub reads: u32,
    /// Reads asked for by a source hauler's transfer into the nuker.
    pub deliveries: u32,
    pub requests: u32,
    pub withdraws: u32,
    pub transfers: u32,
    pub launches: u32,
    pub refused: u32,
}

/// One room the module tracks: an own nuker, or an own terminal at a level that allows a nuker,
/// or a ghodium hauler's home.
#[derive(Clone, Debug)]
pub struct NukerRoom {
    pub name: RoomName,
    /// Whether this tick read the room.
    pub read: bool,
    /// The last read.
    pub seen: Option<NukerRead>,
    pub seen_time: u32,
    /// An own nuker stands (the structures table).
    pub standing: bool,
    /// An own terminal stands.
    pub terminal: bool,
    /// The room's level allows a nuker (`CONTROLLER_STRUCTURES`, RCL8 only, V562).
    pub allowed: bool,
    /// Whether the room wants a nuker built ([`Nukes::wants_nuker`]).
    pub wants: bool,
    /// The room's energy capacity at the last plan. Unit: energy.
    pub capacity: u32,
    pub haulers: Vec<Member>,
    /// Whether the hauler had work at the last work run.
    pub busy: bool,
    /// No launch until this tick (after a refused one).
    pub held_until: u32,
    /// Whether the nuker takes the haulers' spare energy this tick.
    pub overflow: bool,
    /// The nuker was built in this global (it appeared in a room tracked before): its first
    /// cooldown (`NUKER_COOLDOWN` from its build, V559) is no nuke in flight.
    pub fresh: bool,
    had_nuker: bool,
    first_seen: u32,
    seen_tick: u32,
    pub stats: NukerStats,
}

/// Where a ghodium hauler takes its load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dest {
    Nuker(u32),
    Terminal,
}

impl NukerRoom {
    /// The nuker at the last read.
    pub fn nuker(&self) -> Option<crate::snapshot::NukerState> {
        self.seen.and_then(|s| s.nuker)
    }

    /// The tick its cooldown ends, from the last read.
    pub fn ready_at(&self) -> Option<u32> {
        self.nuker()
            .map(|n| self.seen_time.saturating_add(n.cooldown))
    }

    /// Whether it may launch at `now`: its level allows it, both stores full and no cooldown at the
    /// last read, and no refused launch holds it (V556).
    ///
    /// Uses: rustedscreep_consts::{NUKER_ENERGY_CAPACITY, NUKER_GHODIUM_CAPACITY}.
    pub fn ready(&self, now: u32) -> bool {
        self.allowed
            && now >= self.held_until
            && self.nuker().is_some_and(|n| {
                n.energy >= NUKER_ENERGY_CAPACITY && n.ghodium >= NUKER_GHODIUM_CAPACITY
            })
            && self.ready_at().is_some_and(|t| now >= t)
    }

    /// The ghodium the nuker lacks, less what its haulers carry. Unit: units.
    ///
    /// Uses: rustedscreep_consts::NUKER_GHODIUM_CAPACITY.
    pub fn ghodium_missing(&self) -> u32 {
        let carried = self
            .haulers
            .iter()
            .fold(0u32, |sum, m| sum.saturating_add(m.store.other));
        self.nuker().map_or(0, |n| {
            NUKER_GHODIUM_CAPACITY
                .saturating_sub(n.ghodium)
                .saturating_sub(carried)
        })
    }

    fn terminal_ghodium(&self) -> u32 {
        self.seen.and_then(|s| s.terminal).map_or(0, |t| t.ghodium)
    }

    /// Whether the hauler has a load to carry: the nuker lacks ghodium and the terminal holds a
    /// load of it or all the nuker lacks.
    pub fn has_work(&self, cap: u32) -> bool {
        let missing = self.ghodium_missing();
        let held = self.terminal_ghodium();
        missing > 0 && held > 0 && held >= missing.min(cap.max(1))
    }

    /// Whether a hauler out of its spawn has something to do: a load to carry, or a load held.
    fn can_act(&self, cap: u32) -> bool {
        self.haulers.iter().any(|m| !m.spawning)
            && (self.has_work(cap)
                || self
                    .haulers
                    .iter()
                    .any(|m| m.store.other > 0 || m.store.energy > 0))
    }

    /// Where a hauler's ghodium goes: the nuker, with the least of the load and its free room
    /// (V560: an amount above it is refused), else back to the terminal.
    ///
    /// Uses: rustedscreep_consts::NUKER_GHODIUM_CAPACITY.
    fn delivery(&self, held: u32) -> Dest {
        let free = self
            .nuker()
            .map_or(0, |n| NUKER_GHODIUM_CAPACITY.saturating_sub(n.ghodium));
        if free > 0 && held > 0 {
            Dest::Nuker(held.min(free))
        } else {
            Dest::Terminal
        }
    }
}

/// One nuke the module knows in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flight {
    /// The nuker's room.
    pub home: RoomName,
    /// Where it lands; `None` until a reset's search finds it.
    pub target: Option<RoomName>,
    pub tile: Option<Tile>,
    /// The first tick whose code sees it landed.
    pub lands: u32,
    /// What it destroys, and leaves of the towers and ramparts, by the read it was aimed on.
    pub hit: Hit,
    pub towers_left: u8,
    pub ramparts_left: u8,
    pub capped: bool,
    /// The search for a lost target ended with every candidate looked at.
    pub gave_up: bool,
    /// The landing was logged.
    pub landed: bool,
    /// What it destroys of each economy type, by the read it was aimed or refreshed on.
    pub destroyed: Destroyed,
    /// Its target was looked at again before the booking (the audit's M5).
    pub refreshed: bool,
}

impl Flight {
    fn cover(&self) -> Cover {
        Cover {
            home: self.home,
            target: self.target,
            lands: self.lands,
            towers_left: self.towers_left,
            ramparts_left: self.ramparts_left,
            capped: self.capped,
            searching: self.target.is_none() && !self.gave_up,
            destroyed: self.destroyed,
        }
    }
}

/// What an observer look is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LookKind {
    /// The aim of a launch.
    Aim,
    /// A lost nuke's target, after a reset.
    Find,
    /// A flight's target again before its booking: what the landing will leave now (the audit's
    /// M5).
    Refresh,
}

/// One observer look the module waits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub kind: LookKind,
    /// The nuker's room.
    pub home: RoomName,
    pub room: RoomName,
    /// The tick it was asked.
    pub asked: u32,
}

/// One `launchNuke` for the act step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaunchOrder {
    pub home: RoomName,
    pub nuker: StructureHandle,
    pub target: RoomName,
    pub tile: Tile,
    pub hit: Hit,
    pub towers_left: u8,
    pub ramparts_left: u8,
    pub capped: bool,
    pub destroyed: Destroyed,
}

/// Why a target got no nuke, for the console and the log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NoNuke {
    /// `offense.enabled` or `nukes.enabled` is off.
    Off,
    /// No nuker is ready.
    NotReady,
    /// No ranked target in range needs a nuke (each goes without one, or none is ranked).
    NoTarget,
    /// No look came back (no observer in range, or the room was not visible).
    NoLook(RoomName),
    /// A nuke already flies there.
    InFlight(RoomName),
    /// No landing destroys anything there.
    NoHit(RoomName),
    /// The target dropped from the ranking.
    Unranked(RoomName),
    /// The read shows no player holding the room.
    Unheld(RoomName),
    /// The read shows an ally holding it, or the ally list is not trusted.
    Spared(RoomName),
    /// No own observer reaches it, so no look could aim.
    Unseen(RoomName),
    /// The act step's `launchNuke` was refused there.
    Refused(RoomName),
    /// A sortie is out at it (the landing would kill its squad).
    Busy(RoomName),
    /// The sortie would not go even after the landing.
    Closed(RoomName, NoLaunch),
}

/// What the module did, for the log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NukeEvent {
    /// A launch the game side took but the nuker's next read shows did not happen (V558: the
    /// processor drops what it refuses): the flight is dropped.
    NotLaunched { home: RoomName, target: RoomName },
    /// A flight's target looked at again before its booking: the towers it leaves now.
    Refreshed {
        home: RoomName,
        target: RoomName,
        towers_left: u8,
    },
    Launched {
        home: RoomName,
        target: RoomName,
        tile: Tile,
        lands: u32,
        hit: Hit,
        towers_left: u8,
        capped: bool,
    },
    /// The act step's `launchNuke` was not OK.
    Refused {
        home: RoomName,
        target: RoomName,
        outcome: Outcome,
    },
    /// A look refused a target.
    Passed { home: RoomName, why: NoNuke },
    /// After a reset: a nuke in flight whose target is not known yet.
    Lost { home: RoomName, lands: u32 },
    /// Its target found.
    Found {
        home: RoomName,
        target: RoomName,
        lands: u32,
    },
    /// Every candidate looked at, none found.
    GaveUp { home: RoomName, lands: u32 },
    Landed {
        home: RoomName,
        target: Option<RoomName>,
        lands: u32,
    },
}

/// The nuke module's state for one global (module docs).
#[derive(Default)]
pub struct Nukes {
    time: u32,
    rooms: Vec<NukerRoom>,
    flights: Vec<Flight>,
    covers: Vec<Cover>,
    look: Option<Look>,
    /// A lost flight's candidates looked at.
    tried: Vec<RoomName>,
    /// Targets refused, and until when.
    refused: Vec<(RoomName, u32)>,
    next_attempt: u32,
    events: Vec<NukeEvent>,
    orders: Vec<LaunchOrder>,
    looks: Vec<RoomName>,
    reads: Vec<RoomName>,
    room_reads: Vec<RoomName>,
    nuke_reads: Vec<RoomName>,
    /// Rooms a read showed no lost nuke in, and the misses of a lost nuke's candidates.
    cleared: Vec<RoomName>,
    misses: Vec<(RoomName, u8)>,
    overflows: Vec<(RoomName, StructureHandle, Position, u32)>,
    wanted: Vec<RoomName>,
    goals: Vec<(RoomName, u32)>,
    pub last_refusal: Option<NoNuke>,
    buildings: Vec<Building>,
    scratch: AimScratch,
}

impl Nukes {
    /// Starts the tick (module docs, step 1).
    pub fn begin(&mut self, snap: &Snapshot) {
        self.time = snap.tick.time;
        self.events.clear();
        self.orders.clear();
        self.overflows.clear();
        self.goals.clear();
        let now = self.time;
        let st = &snap.structures;
        let rooms = &snap.rooms;
        let allows = |name: RoomName| {
            rooms
                .row_of(name)
                .and_then(|r| rooms.controllers().get(r))
                .is_some_and(|c| match *c {
                    Controller::Mine { level } => {
                        StructureType::Nuker.controller_structures(u32::from(level)) > 0
                    }
                    _ => false,
                })
        };
        for room in &mut self.rooms {
            room.standing = false;
            room.terminal = false;
        }
        for (&kind, pos) in st.kinds().iter().zip(st.positions()) {
            let name = pos.room_name();
            match kind {
                StructureType::Nuker => {
                    let i = self.track(name, now);
                    if let Some(r) = self.rooms.get_mut(i) {
                        r.standing = true;
                    }
                }
                StructureType::Terminal if allows(name) => {
                    let i = self.track(name, now);
                    if let Some(r) = self.rooms.get_mut(i) {
                        r.terminal = true;
                    }
                }
                _ => {}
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
            let Some(id) = id.filter(|id| id.role == Role::NukeHauler && mine) else {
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
        self.rooms.retain(|r| r.seen_tick == now);
        for room in &mut self.rooms {
            room.haulers.sort_by_key(|m| m.serial);
            room.allowed = allows(room.name);
            if let Some(read) = snap.nukers.get(room.name) {
                room.read = true;
                room.seen = Some(*read);
                room.seen_time = now;
                room.stats.reads = room.stats.reads.saturating_add(1);
            }
            if !room.standing
                && let Some(s) = room.seen.as_mut()
            {
                s.nuker = None;
            }
            // A nuker that appears in a room tracked before was built in this global.
            if room.standing && !room.had_nuker && room.first_seen < now {
                room.fresh = true;
            }
            room.had_nuker = room.standing;
            if !room.standing
                || room
                    .nuker()
                    .is_some_and(|n| room.read && in_flight(now, n.cooldown).is_none())
            {
                room.fresh = false;
            }
        }
        // A nuke in flight that the module does not know: a reset's (module docs). A nuker built
        // in this global shows its first cooldown, not a nuke.
        for room in &self.rooms {
            let Some(n) = room.nuker().filter(|_| room.read && !room.fresh) else {
                continue;
            };
            let Some(lands) = in_flight(now, n.cooldown) else {
                continue;
            };
            let known = self
                .flights
                .iter()
                .any(|f| f.home == room.name && f.lands.abs_diff(lands) <= 1);
            if !known {
                self.flights.push(Flight {
                    home: room.name,
                    target: None,
                    tile: None,
                    lands,
                    hit: Hit::default(),
                    towers_left: 0,
                    ramparts_left: 0,
                    capped: false,
                    gave_up: false,
                    landed: false,
                    destroyed: Destroyed::default(),
                    refreshed: false,
                });
                self.events.push(NukeEvent::Lost {
                    home: room.name,
                    lands,
                });
            }
        }
        // A launch the game side took but the processor dropped (V558): the nuker's next read
        // shows no nuke in flight (the audit's L5).
        let rooms = &self.rooms;
        let events = &mut self.events;
        self.flights.retain(|f| {
            let gone = f.target.is_some()
                && now < f.lands
                && rooms.iter().any(|r| {
                    r.name == f.home
                        && r.read
                        && r.nuker()
                            .is_some_and(|n| in_flight(now, n.cooldown).is_none())
                });
            if gone && let Some(target) = f.target {
                events.push(NukeEvent::NotLaunched {
                    home: f.home,
                    target,
                });
            }
            !gone
        });
        for f in &mut self.flights {
            if !f.landed && now >= f.lands {
                f.landed = true;
                self.events.push(NukeEvent::Landed {
                    home: f.home,
                    target: f.target,
                    lands: f.lands,
                });
            }
        }
        self.flights
            .retain(|f| now <= f.cover().last_entry().max(f.lands));
        self.refused.retain(|&(_, until)| until > now);
        if !self.flights.iter().any(|f| f.target.is_none()) {
            self.cleared.clear();
            self.misses.clear();
            self.tried.clear();
        }
        self.covers.clear();
        // A lost nuke stays a cover until its landing, searching or not: it holds the rooms no
        // read has cleared.
        self.covers.extend(
            self.flights
                .iter()
                .filter(|f| now <= f.cover().last_entry())
                .map(Flight::cover),
        );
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
                    NukerRoom {
                        name: room,
                        read: false,
                        seen: None,
                        seen_time: 0,
                        standing: false,
                        terminal: false,
                        allowed: false,
                        wants: false,
                        capacity: 0,
                        haulers: Vec::new(),
                        busy: false,
                        held_until: 0,
                        overflow: false,
                        fresh: false,
                        had_nuker: false,
                        first_seen: now,
                        seen_tick: now,
                        stats: NukerStats::default(),
                    },
                );
                i
            }
        }
    }

    /// The rooms, by name.
    pub fn rooms(&self) -> &[NukerRoom] {
        &self.rooms
    }

    /// The nukes in flight the module knows.
    pub fn flights(&self) -> &[Flight] {
        &self.flights
    }

    /// Adds a flight as a launch would (tests).
    #[cfg(test)]
    pub(crate) fn push_flight(&mut self, f: Flight) {
        self.flights.push(f);
    }

    /// The look the module waits on.
    pub fn look(&self) -> Option<Look> {
        self.look
    }

    /// The jobs' units: one a room.
    pub fn units(&self) -> u32 {
        u32::try_from(self.rooms.len()).unwrap_or(u32::MAX)
    }

    pub fn events(&self) -> &[NukeEvent] {
        &self.events
    }

    /// This tick's launches, for the act step.
    pub fn orders(&self) -> &[LaunchOrder] {
        &self.orders
    }

    /// This tick's nukes in flight, for the sorties ([`Sorties::set_covers`]).
    pub fn covers(&self) -> &[Cover] {
        &self.covers
    }

    /// The rooms a read showed no lost nuke in (module docs), for the sorties with the covers.
    pub fn cleared(&self) -> &[RoomName] {
        &self.cleared
    }

    /// The nukers that take the energy the controller container has no room for this tick, from
    /// the plan runs: room, nuker, its place, and how much more it takes ([`merge_overflows`]).
    pub fn overflows(&self) -> &[(RoomName, StructureHandle, Position, u32)] {
        &self.overflows
    }

    /// Each room's ghodium goal, the ghodium its nuker lacks, from the plan runs, for
    /// `economy::Labs::set_ghodium_goals`.
    pub fn ghodium_goals(&self) -> &[(RoomName, u32)] {
        &self.goals
    }

    /// The rooms that want a nuker built (module docs), sorted by packed name, from the last plan
    /// runs: `economy::placement::Placement::set_nuker_rooms` takes them.
    pub fn wants_nuker(&mut self) -> &[RoomName] {
        self.wanted.clear();
        self.wanted
            .extend(self.rooms.iter().filter(|r| r.wants).map(|r| r.name));
        &self.wanted
    }

    /// The Critical half of unit `unit`'s tick (module docs, step 2): whether the room wants a
    /// nuker; the overflow and the hauler's request while `standard` (the Standard tier runs this
    /// tick); the ghodium goal.
    ///
    /// Uses: rustedscreep_consts::{CARRY_CAPACITY, NUKER_ENERGY_CAPACITY}.
    pub fn plan_room(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        spawner: &mut Spawner,
        ocfg: &OffenseConfig,
        ncfg: &NukesConfig,
        standard: bool,
    ) -> Result<(), Fault> {
        let ri = usize::try_from(unit).map_err(|_| Fault::new("unit out of range", unit))?;
        let Self {
            rooms,
            overflows,
            goals,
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
        // The user's "Once offense is on": a nuker that stands stays wanted.
        r.wants = r.standing || (ocfg.enabled && r.allowed && r.terminal);
        r.overflow = false;
        if let Some(n) = r.nuker() {
            goals.push((name, r.ghodium_missing()));
            if standard && r.allowed && snap.structures.row_of(n.handle).is_some() {
                let want = NUKER_ENERGY_CAPACITY.saturating_sub(n.energy);
                if want > 0 {
                    r.overflow = true;
                    overflows.push((name, n.handle, n.at, want));
                }
            }
        }
        let cap = ncfg.hauler_carry.saturating_mul(CARRY_CAPACITY);
        if standard
            && r.has_work(cap)
            && r.haulers.is_empty()
            && let Some(body) = hauler_body(r.capacity, ncfg.hauler_carry)
            && spawner
                .request(SpawnRequest {
                    home: name,
                    role: Role::NukeHauler,
                    remote: None,
                    body: BodySpec::Exact(body),
                    budget: EnergyBudget::Capacity,
                    priority: PRIORITY_NUKE_HAULER,
                })
                .is_some()
        {
            r.stats.requests = r.stats.requests.saturating_add(1);
        }
        Ok(())
    }

    /// Whether the Standard work has a room to work: one read this tick with a hauler out of the
    /// spawn.
    pub fn has_work(&self) -> bool {
        self.rooms
            .iter()
            .any(|r| r.read && r.haulers.iter().any(|m| !m.spawning))
    }

    /// The Standard half of unit `unit`'s tick (module docs, step 3): in a room read this tick,
    /// the oldest hauler's move, withdraw or transfer.
    ///
    /// Uses: rustedscreep_consts::CARRY_CAPACITY.
    #[allow(clippy::too_many_arguments)]
    pub fn work_room(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        ncfg: &NukesConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), Fault> {
        let ri = usize::try_from(unit).map_err(|_| Fault::new("unit out of range", unit))?;
        let r = self
            .rooms
            .get_mut(ri)
            .ok_or(Fault::new("no room for the unit", unit))?;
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
        if store.energy > 0 || store.other > 0 {
            // Energy never belongs to it: back to the terminal; ghodium to the nuker.
            let (kind, dest) = if store.other > 0 {
                (ResourceType::Ghodium, r.delivery(store.other))
            } else {
                (ResourceType::Energy, Dest::Terminal)
            };
            let (target, at, amount) = match (dest, seen.nuker, seen.terminal) {
                (Dest::Nuker(n), Some(k), _) => (k.handle, k.at, Some(n)),
                (_, _, Some(t)) => (t.handle, t.at, None),
                _ => {
                    r.busy = false;
                    return Ok(());
                }
            };
            r.busy = true;
            if !near(at) {
                go(snap, movement, h.handle, at, mcfg, commit);
                return Ok(());
            }
            if buffer
                .push(
                    snap,
                    h.handle,
                    CreepIntent::Transfer {
                        target: IntentTarget::Structure(target),
                        resource: kind,
                        amount,
                    },
                    commit,
                )
                .is_ok()
            {
                r.stats.transfers = r.stats.transfers.saturating_add(1);
            }
            return Ok(());
        }
        let cap = ncfg.hauler_carry.saturating_mul(CARRY_CAPACITY);
        r.busy = r.has_work(cap);
        let Some(t) = seen.terminal.filter(|_| r.busy) else {
            return Ok(());
        };
        let load = store.free_all().min(r.ghodium_missing()).min(t.ghodium);
        if load == 0 {
            r.busy = false;
            return Ok(());
        }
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
                    resource: ResourceType::Ghodium,
                    amount: Some(load),
                },
                commit,
            )
            .is_ok()
        {
            r.stats.withdraws = r.stats.withdraws.saturating_add(1);
        }
        Ok(())
    }

    /// Whether the launch step has work this tick: a look waits, a lost nuke is looked for, a
    /// refresh is due, or an attempt is due with a nuker ready (no step runs otherwise).
    pub fn wants_launch_step(&self, ocfg: &OffenseConfig, ncfg: &NukesConfig) -> bool {
        let from = max_lead(ocfg, ncfg).saturating_add(LOOK_TICKS.saturating_mul(3));
        self.look.is_some()
            || self
                .flights
                .iter()
                .any(|f| f.target.is_none() && !f.gave_up)
            || (self.time >= self.next_attempt && self.rooms.iter().any(|r| r.ready(self.time)))
            || self.flights.iter().any(|f| {
                f.target.is_some()
                    && !f.refreshed
                    && self.time < f.lands
                    && self.time.saturating_add(from) >= f.lands
            })
    }

    /// The Optional launch step (module docs, step 4; one heavy unit, inside the offense CPU
    /// share): a look's result, else a lost nuke's next look, else, every `nukes.launch_ticks`
    /// while a nuker is ready, the first ranked target that needs a nuke gets a look.
    #[allow(clippy::too_many_arguments)]
    pub fn launch(
        &mut self,
        snap: &Snapshot,
        sorties: &mut Sorties,
        targets: &Targets,
        atlas: &Atlas,
        labs: &Labs,
        budget: &OffenseBudget,
        allies: &Allies,
        ocfg: &OffenseConfig,
        ncfg: &NukesConfig,
        commit: &mut Commit,
    ) {
        let now = self.time;
        self.looks.clear();
        self.room_reads.clear();
        self.nuke_reads.clear();
        if let Some(look) = self.look {
            // An aim needs the room whole and its nukes; a search only its nukes.
            let seen = match look.kind {
                LookKind::Aim => whole_read(snap, look.room) && snap.nukes.read(look.room),
                LookKind::Refresh => whole_read(snap, look.room),
                LookKind::Find => snap.nukes.read(look.room),
            };
            let expired = now > look.asked.saturating_add(LOOK_TICKS);
            if seen || expired {
                self.look = None;
                match look.kind {
                    LookKind::Aim => {
                        commit.heavy();
                        self.resolve_aim(
                            look, seen, snap, sorties, targets, atlas, labs, budget, allies, ocfg,
                            ncfg, commit,
                        );
                    }
                    LookKind::Find => self.resolve_find(look, seen, snap, targets),
                    LookKind::Refresh => self.resolve_refresh(look, seen, snap),
                }
            } else {
                self.ask(look);
                return;
            }
        }
        if self.look.is_some() {
            return;
        }
        if self.find_next(sorties, targets) {
            return;
        }
        if self.refresh_next(snap, ocfg, ncfg) {
            return;
        }
        if now < self.next_attempt {
            return;
        }
        self.next_attempt = now.saturating_add(ncfg.launch_ticks.max(1));
        if !ocfg.enabled || !ncfg.enabled || !allies.trusted() {
            self.last_refusal = Some(NoNuke::Off);
            return;
        }
        let Some(home) = self
            .rooms
            .iter()
            .find(|r| r.ready(now) && !self.flights.iter().any(|f| f.home == r.name))
            .map(|r| r.name)
        else {
            self.last_refusal = Some(NoNuke::NotReady);
            return;
        };
        let mut judged = 0usize;
        for t in targets.list() {
            if judged >= MAX_JUDGED {
                break;
            }
            // The engine refuses a launch at a novice or respawn room (V556, V591), which a novice
            // home's targets are (ADR-054 amendment 1).
            if !in_nuke_range(home, t.room)
                || !atlas
                    .get(t.room)
                    .is_some_and(|e| e.status == RoomStatus::Normal)
                || self.refused.iter().any(|&(r, _)| r == t.room)
                || self.flights.iter().any(|f| f.target == Some(t.room))
                || sorties.list().iter().any(|s| s.target == t.room)
            {
                continue;
            }
            // A look needs an own active observer in range (no JS call: the structures table).
            if !observer_reaches(snap, t.room) {
                self.refused
                    .push((t.room, now.saturating_add(ncfg.retry_ticks.max(1))));
                self.last_refusal = Some(NoNuke::Unseen(t.room));
                continue;
            }
            if judged == 0 {
                commit.heavy();
            }
            judged += 1;
            let allowance = budget.home(t.home).map_or(0, |h| h.allowance());
            let needs = t.safe_ready
                || matches!(
                    sorties.plan_and_judge(t, snap, atlas, labs, allowance, None, ocfg),
                    Err(NoLaunch::Plan(_, NoPlan::Beyond | NoPlan::Breach) | NoLaunch::Verdict(..))
                );
            if !needs {
                // It goes without a nuke (or fails on the home's own limits): not judged again
                // before the retry.
                self.refused
                    .push((t.room, now.saturating_add(ncfg.retry_ticks.max(1))));
                continue;
            }
            let look = Look {
                kind: LookKind::Aim,
                home,
                room: t.room,
                asked: now,
            };
            self.look = Some(look);
            self.ask(look);
            self.last_refusal = None;
            return;
        }
        if judged > 0 || self.last_refusal.is_none() {
            self.last_refusal = Some(NoNuke::NoTarget);
        }
    }

    /// Asks the observers and the next snapshot for `look`'s room: whole with its nukes for an
    /// aim, its nukes alone for a search (the hot-path review).
    fn ask(&mut self, look: Look) {
        self.looks.push(look.room);
        self.nuke_reads.push(look.room);
        if look.kind != LookKind::Find {
            self.room_reads.push(look.room);
        }
    }

    /// Refuses `room` for `nukes.retry_ticks` and logs why.
    fn refuse(&mut self, home: RoomName, room: RoomName, why: NoNuke, ncfg: &NukesConfig) {
        self.refused
            .push((room, self.time.saturating_add(ncfg.retry_ticks.max(1))));
        self.last_refusal = Some(why);
        self.events.push(NukeEvent::Passed { home, why });
    }

    /// The aim's look came back, or did not (`seen`): aims, judges the sortie on what the landing
    /// leaves, and orders the launch when it goes (module docs).
    #[allow(clippy::too_many_arguments)]
    fn resolve_aim(
        &mut self,
        look: Look,
        seen: bool,
        snap: &Snapshot,
        sorties: &mut Sorties,
        targets: &Targets,
        atlas: &Atlas,
        labs: &Labs,
        budget: &OffenseBudget,
        allies: &Allies,
        ocfg: &OffenseConfig,
        ncfg: &NukesConfig,
        commit: &mut Commit,
    ) {
        let (home, room) = (look.home, look.room);
        if !seen {
            self.refuse(home, room, NoNuke::NoLook(room), ncfg);
            return;
        }
        // The switches and the room's holder again, on the read, before an act that cannot be
        // undone (combat.md: the ally list before every intent; the hot-path review).
        if !ocfg.enabled || !ncfg.enabled {
            self.last_refusal = Some(NoNuke::Off);
            return;
        }
        let holder = snap
            .rooms
            .row_of(room)
            .and_then(|row| snap.rooms.sortie_reads().get(row))
            .filter(|r| r.read)
            .and_then(|r| r.holder)
            .and_then(|u| snap.rooms.user_name(u));
        match holder {
            None => {
                self.refuse(home, room, NoNuke::Unheld(room), ncfg);
                return;
            }
            Some(name) if !allies.trusted() || allies.spares(name) => {
                self.refuse(home, room, NoNuke::Spared(room), ncfg);
                return;
            }
            Some(_) => {}
        }
        if snap.nukes.nukes().iter().any(|n| n.at.room_name() == room) {
            self.refuse(home, room, NoNuke::InFlight(room), ncfg);
            return;
        }
        // A sortie launched during the look would be held for the whole flight (the audit's L1).
        if sorties.list().iter().any(|s| s.target == room) {
            self.refuse(home, room, NoNuke::Busy(room), ncfg);
            return;
        }
        let Some(nuker) = self
            .rooms
            .iter()
            .find(|r| r.name == home && r.ready(self.time))
            .and_then(NukerRoom::nuker)
        else {
            self.last_refusal = Some(NoNuke::NotReady);
            return;
        };
        let Some(t) = targets.list().iter().find(|t| t.room == room).copied() else {
            self.refuse(home, room, NoNuke::Unranked(room), ncfg);
            return;
        };
        room_buildings(snap, room, &mut self.buildings);
        let Some(a) = aim(&self.buildings, &mut self.scratch) else {
            self.refuse(home, room, NoNuke::NoHit(room), ncfg);
            return;
        };
        let mut destroyed = Destroyed::default();
        land_counting(&mut self.buildings, a.tile, &mut destroyed);
        let lands = lands_at(self.time);
        let cover = Cover {
            home,
            target: Some(room),
            lands,
            towers_left: count(&self.buildings, StructureType::Tower),
            ramparts_left: count(&self.buildings, StructureType::Rampart),
            capped: t.safe_ready,
            searching: false,
            destroyed,
        };
        let after = cover.after(&t);
        let allowance = budget.home(t.home).map_or(0, |h| h.allowance());
        // Judged as its booked sortie will be: at the rally on time, after the planned wait.
        let nuked = cover.nuked(&t, lands, ncfg.lead_ticks, ocfg);
        match sorties.plan_and_judge(&after, snap, atlas, labs, allowance, Some(nuked), ocfg) {
            Ok(_) => {
                self.orders.push(LaunchOrder {
                    home,
                    nuker: nuker.handle,
                    target: room,
                    tile: a.tile,
                    hit: a.hit,
                    towers_left: cover.towers_left,
                    ramparts_left: cover.ramparts_left,
                    capped: cover.capped,
                    destroyed,
                });
                // The call is billed (V561).
                commit.add(INTENT_CPU_COST);
            }
            Err(r) => self.refuse(home, room, NoNuke::Closed(room, r), ncfg),
        }
    }

    /// A lost nuke's look came back (`seen`), or did not (module docs): a nuke there from a lost
    /// flight's home with its landing tick marks that flight found; a read with none clears the
    /// room; no read counts a miss, and a room missed [`MAX_MISSES`] times is passed by, still held.
    fn resolve_find(&mut self, look: Look, seen: bool, snap: &Snapshot, targets: &Targets) {
        let now = self.time;
        if !seen {
            match self.misses.iter_mut().find(|(r, _)| *r == look.room) {
                Some(m) => m.1 = m.1.saturating_add(1),
                None => self.misses.push((look.room, 1)),
            }
            if self
                .misses
                .iter()
                .any(|&(r, n)| r == look.room && n >= MAX_MISSES)
            {
                self.tried.push(look.room);
            }
            return;
        }
        let mut found = false;
        for n in snap
            .nukes
            .nukes()
            .iter()
            .filter(|n| n.at.room_name() == look.room)
        {
            let lands = now.saturating_add(n.time_to_land);
            let Some(f) = self.flights.iter_mut().find(|f| {
                f.target.is_none() && f.home == n.launch_room && f.lands.abs_diff(lands) <= 1
            }) else {
                continue;
            };
            let tile = Tile::of(n.at);
            // What the landing leaves: from the read when it was whole, else the atlas's counts
            // before it (the cautious side).
            let mut destroyed = Destroyed::default();
            let (towers_left, ramparts_left) = if whole_read(snap, look.room) {
                room_buildings(snap, look.room, &mut self.buildings);
                land_counting(&mut self.buildings, tile, &mut destroyed);
                (
                    count(&self.buildings, StructureType::Tower),
                    count(&self.buildings, StructureType::Rampart),
                )
            } else {
                targets
                    .list()
                    .iter()
                    .find(|t| t.room == look.room)
                    .map_or((u8::MAX, u8::MAX), |t| (t.towers, t.ramparts))
            };
            f.target = Some(look.room);
            f.tile = Some(tile);
            f.towers_left = towers_left;
            f.ramparts_left = ramparts_left;
            f.destroyed = destroyed;
            f.capped = targets
                .list()
                .iter()
                .find(|t| t.room == look.room)
                .is_none_or(|t| t.safe_ready);
            self.events.push(NukeEvent::Found {
                home: f.home,
                target: look.room,
                lands: f.lands,
            });
            found = true;
        }
        if !found && !self.cleared.contains(&look.room) {
            self.cleared.push(look.room);
        }
        self.tried.push(look.room);
    }

    /// The next look for a lost nuke (module docs): a sortie's target first, then the ranked
    /// targets in range of its home, nearest first; a room cleared, or passed by after its misses,
    /// is not looked at again. Returns whether a look went out or a lost nuke still waits for
    /// candidates.
    fn find_next(&mut self, sorties: &Sorties, targets: &Targets) -> bool {
        let Some(i) = self
            .flights
            .iter()
            .position(|f| f.target.is_none() && !f.gave_up)
        else {
            return false;
        };
        let Some(home) = self.flights.get(i).map(|f| f.home) else {
            return false;
        };
        let (tried, cleared) = (&self.tried, &self.cleared);
        let fresh =
            |r: RoomName| in_nuke_range(home, r) && !tried.contains(&r) && !cleared.contains(&r);
        let next = sorties
            .list()
            .iter()
            .map(|s| s.target)
            .find(|&r| fresh(r))
            .or_else(|| {
                targets
                    .list()
                    .iter()
                    .map(|t| t.room)
                    .filter(|&r| fresh(r))
                    .min_by_key(|&r| (room_distance(home, r), r.packed_repr()))
            });
        if let Some(room) = next {
            let look = Look {
                kind: LookKind::Find,
                home,
                room,
                asked: self.time,
            };
            self.look = Some(look);
            self.ask(look);
            return true;
        }
        if targets.list().is_empty() {
            // Nothing ranked yet (the ally list not loaded after a reset): wait.
            return true;
        }
        // Every candidate looked at: the search ends; the rooms no read cleared stay held.
        if let Some(f) = self.flights.get_mut(i) {
            f.gave_up = true;
            self.events.push(NukeEvent::GaveUp {
                home: f.home,
                lands: f.lands,
            });
        }
        false
    }

    /// The next flight whose target is looked at again (the audit's M5): a few looks before its
    /// booking is first judged ([`max_lead`]), once. With no own observer in reach it keeps the
    /// read it was aimed on. Returns whether a look went out.
    fn refresh_next(&mut self, snap: &Snapshot, ocfg: &OffenseConfig, ncfg: &NukesConfig) -> bool {
        let now = self.time;
        let from = max_lead(ocfg, ncfg).saturating_add(LOOK_TICKS.saturating_mul(3));
        let Some(i) = self.flights.iter().position(|f| {
            f.target.is_some()
                && !f.refreshed
                && now < f.lands
                && now.saturating_add(from) >= f.lands
        }) else {
            return false;
        };
        let Some(f) = self.flights.get_mut(i) else {
            return false;
        };
        let Some(room) = f.target else {
            return false;
        };
        if !observer_reaches(snap, room) {
            f.refreshed = true;
            return false;
        }
        let look = Look {
            kind: LookKind::Refresh,
            home: f.home,
            room,
            asked: now,
        };
        self.look = Some(look);
        self.ask(look);
        true
    }

    /// A refresh's look came back (`seen`), or did not: the landing played again on the fresh
    /// read gives the cover's figures; with no read the flight keeps its own.
    fn resolve_refresh(&mut self, look: Look, seen: bool, snap: &Snapshot) {
        let Some(i) = self
            .flights
            .iter()
            .position(|f| f.target == Some(look.room) && !f.refreshed)
        else {
            return;
        };
        if seen && let Some(tile) = self.flights.get(i).and_then(|f| f.tile) {
            room_buildings(snap, look.room, &mut self.buildings);
            let mut destroyed = Destroyed::default();
            land_counting(&mut self.buildings, tile, &mut destroyed);
            let towers_left = count(&self.buildings, StructureType::Tower);
            let ramparts_left = count(&self.buildings, StructureType::Rampart);
            if let Some(f) = self.flights.get_mut(i) {
                f.towers_left = towers_left;
                f.ramparts_left = ramparts_left;
                f.destroyed = destroyed;
                self.events.push(NukeEvent::Refreshed {
                    home: f.home,
                    target: look.room,
                    towers_left,
                });
            }
        }
        if let Some(f) = self.flights.get_mut(i) {
            f.refreshed = true;
        }
    }

    /// Records the act step's result for order `index` ([`Self::orders`]): an OK launch is a
    /// flight; any other holds the nuker for `nukes.read_ticks` and its target for
    /// `nukes.retry_ticks`. Returns the event for the log, which the act step writes at once (the
    /// tick's log lines are written before the act step).
    pub fn launched(
        &mut self,
        index: usize,
        outcome: Outcome,
        ncfg: &NukesConfig,
    ) -> Option<NukeEvent> {
        let o = self.orders.get(index).copied()?;
        let now = self.time;
        let r = self.rooms.iter_mut().find(|r| r.name == o.home)?;
        if outcome != Outcome::Ok {
            r.stats.refused = r.stats.refused.saturating_add(1);
            r.held_until = now.saturating_add(ncfg.read_ticks.max(1));
            // The target too, so a lasting refusal does not cost a look and a judge each attempt
            // (the hot-path review).
            self.refused
                .push((o.target, now.saturating_add(ncfg.retry_ticks.max(1))));
            self.last_refusal = Some(NoNuke::Refused(o.target));
            let e = NukeEvent::Refused {
                home: o.home,
                target: o.target,
                outcome,
            };
            self.events.push(e);
            return Some(e);
        }
        r.stats.launches = r.stats.launches.saturating_add(1);
        r.fresh = false;
        // The launch empties the nuker and starts its cooldown (V558): the next read shows it.
        r.held_until = now.saturating_add(ncfg.read_ticks.max(1));
        let lands = lands_at(now);
        self.flights.push(Flight {
            home: o.home,
            target: Some(o.target),
            tile: Some(o.tile),
            lands,
            hit: o.hit,
            towers_left: o.towers_left,
            ramparts_left: o.ramparts_left,
            capped: o.capped,
            gave_up: false,
            landed: false,
            destroyed: o.destroyed,
            refreshed: false,
        });
        let e = NukeEvent::Launched {
            home: o.home,
            target: o.target,
            tile: o.tile,
            lands,
            hit: o.hit,
            towers_left: o.towers_left,
            capped: o.capped,
        };
        self.events.push(e);
        Some(e)
    }

    /// The rooms the next tick's snapshot reads for their nuker (module docs), sorted by packed
    /// name, among those where a nuker stands or a ghodium hauler lives: while `standard`, those
    /// whose hauler is out of the spawn with work; those in
    /// `delivered` (a source hauler's transfer into the nuker went out this tick); those whose
    /// `nukes.read_ticks` read is due; and a room whose launch went out this tick.
    pub fn reads(
        &mut self,
        ncfg: &NukesConfig,
        standard: bool,
        delivered: &[RoomName],
    ) -> &[RoomName] {
        let next = self.time.saturating_add(1);
        self.reads.clear();
        let cap = ncfg.hauler_carry.saturating_mul(CARRY_CAPACITY);
        for r in &mut self.rooms {
            // A room with no nuker and no hauler has nothing to read: whether it wants a nuker
            // comes from the structures alone.
            if !r.standing && r.haulers.is_empty() {
                continue;
            }
            let cadence =
                r.seen.is_none() || next >= r.seen_time.saturating_add(ncfg.read_ticks.max(1));
            let fed = delivered.contains(&r.name);
            if fed {
                r.stats.deliveries = r.stats.deliveries.saturating_add(1);
            }
            let launched = self.orders.iter().any(|o| o.home == r.name);
            if (standard && r.can_act(cap)) || fed || cadence || launched {
                self.reads.push(r.name);
            }
        }
        &self.reads
    }

    /// The rooms the observers look at this tick ahead of their own (`Scouting::set_priority`).
    pub fn looks(&self) -> &[RoomName] {
        &self.looks
    }

    /// The rooms the next snapshot reads whole, as a sortie's target room (`push_sortie`): an aim's
    /// look only.
    pub fn room_reads(&self) -> &[RoomName] {
        &self.room_reads
    }

    /// The rooms the next snapshot reads for their nukes (`FIND_NUKES`): every looked room.
    pub fn nuke_reads(&self) -> &[RoomName] {
        &self.nuke_reads
    }
}

/// Whether the snapshot read `room` whole this tick, as a sortie's target room.
fn whole_read(snap: &Snapshot, room: RoomName) -> bool {
    snap.rooms
        .row_of(room)
        .and_then(|row| snap.rooms.sortie_reads().get(row))
        .is_some_and(|r| r.read && r.whole)
}

/// Whether an own observer at a level that allows one (`CONTROLLER_STRUCTURES`) reaches `room`
/// (`expansion::in_observer_range`): a look there can come back.
fn observer_reaches(snap: &Snapshot, room: RoomName) -> bool {
    let rooms = &snap.rooms;
    snap.structures
        .kinds()
        .iter()
        .zip(snap.structures.positions())
        .any(|(&kind, p)| {
            kind == StructureType::Observer
                && in_observer_range(p.room_name(), room)
                && rooms
                    .row_of(p.room_name())
                    .and_then(|r| rooms.controllers().get(r))
                    .is_some_and(|c| match *c {
                        Controller::Mine { level } => {
                            StructureType::Observer.controller_structures(u32::from(level)) > 0
                        }
                        _ => false,
                    })
        })
}

/// How many of `buildings` are of `kind`, at most `u8::MAX`.
fn count(buildings: &[Building], kind: StructureType) -> u8 {
    u8::try_from(buildings.iter().filter(|b| b.kind == kind).count()).unwrap_or(u8::MAX)
}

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
