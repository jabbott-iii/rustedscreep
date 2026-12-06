//! Tests of the siege breaker's breach (P11.3, ADR-063). Expected ticks and costs come from
//! `DISMANTLE_POWER` (a WORK part's dismantle), the hits constants (`SPAWN_HITS`,
//! `EXTENSION_HITS`, `STORAGE_HITS`, `TOWER_HITS`), `MOVE_COST_PLAIN` and `MOVE_COST_SWAMP`, and
//! `breaker.stuck_ticks`, never bare literals, except the tiles of each scenario.
//!
//! [`World`] plays the engine's side: a strike lands from the breaker's tile at the tick's start and
//! hits the rampart on the struck structure's tile first (V48, V520, V595), a structure at 0 hits is
//! gone, and a step lands unless something blocks the tile (V52, V313). The movement's grid is
//! stale: it is built once and rebuilt only on [`World::rescan`], as the movement's scan is. Each
//! whole read gives every structure a new handle, as the snapshot does to those a read left out.

use rustedscreep_consts::{
    EXTENSION_HITS, MOVE_COST_PLAIN, MOVE_COST_SWAMP, ROOM_AREA, ROOM_SIZE, SPAWN_HITS,
    STORAGE_HITS, StructureType, TOWER_HITS,
};

use super::breaker_breach::*;
use super::breaker_target::{TargetScratch, choose, is_target, search};
use super::breaker_target_tests::{DISMANTLE, Handles, PLAIN, Rng, grid_with, rates, tile};
use super::sortie::Building;
use crate::config::{BREAKER_MMO, BreakerConfig, OFFENSE_MMO};
use crate::movement::{CostGrid, Footprint, TerrainGrid, Tile, structure_footprint};

use StructureType as S;

/// The ticks the breaker at [`DISMANTLE`] takes to break `hits` (`dismantle.js`, `Math.min(power,
/// hits)`, V595).
fn ticks(hits: u32) -> usize {
    hits.div_ceil(DISMANTLE) as usize
}

/// The breaker's room, as the engine and the snapshot see it (module docs). The survival rules'
/// tests (`breaker_survival_tests`) play their sieges in it too.
pub(super) struct World {
    pub(super) raw: Vec<u8>,
    pub(super) terrain: TerrainGrid,
    pub(super) h: Handles,
    pub(super) b: Vec<Building>,
    pub(super) public: Vec<bool>,
    pub(super) roads: Vec<Tile>,
    /// The movement's grid, rebuilt only by [`World::rescan`].
    pub(super) grid: CostGrid,
    pub(super) at: Tile,
    pub(super) fatigue: u32,
    pub(super) dismantle: u32,
    /// Tiles a creep stands on and does not leave.
    pub(super) creeps: Vec<Tile>,
    /// Structures the strikes removed.
    pub(super) removed: Vec<Known>,
    /// Ramparts a power creep's `PWR_FORTIFY` covers: a strike on them does nothing (V519).
    pub(super) fortified: Vec<Tile>,
}

impl World {
    /// A room of `raw` terrain (row-major: 0 plain, 1 wall, 2 swamp) with the breaker at `at`.
    pub(super) fn new(raw: Vec<u8>, at: Tile) -> Self {
        let terrain = TerrainGrid::from_row_major(&raw).expect("length");
        Self {
            raw,
            terrain,
            h: Handles::new(),
            b: Vec::new(),
            public: Vec::new(),
            roads: Vec::new(),
            grid: CostGrid::default(),
            at,
            fatigue: 0,
            dismantle: DISMANTLE,
            creeps: Vec::new(),
            removed: Vec::new(),
            fortified: Vec::new(),
        }
    }

    pub(super) fn open(at: Tile) -> Self {
        Self::new(vec![0; ROOM_AREA], at)
    }

    pub(super) fn set_terrain(&mut self, t: Tile, v: u8) {
        self.raw[usize::from(t.y()) * usize::from(ROOM_SIZE) + usize::from(t.x())] = v;
        self.terrain = TerrainGrid::from_row_major(&self.raw).expect("length");
    }

    pub(super) fn add(&mut self, kind: StructureType, t: Tile, hits: u32) -> Known {
        let b = self.h.building(kind, t, hits);
        self.b.push(b);
        self.public.push(false);
        Known::of(&b)
    }

    pub(super) fn rescan(&mut self) {
        self.grid = grid_with(&self.raw, &self.b, &self.public, &self.roads);
    }

    /// A new handle for every structure, as a whole read gives them.
    pub(super) fn churn(&mut self) {
        for i in 0..self.b.len() {
            let t = self.b[i].tile;
            self.b[i].handle = self.h.handle(t);
        }
    }

    /// The read: every structure when whole, else those `keep` names (each read by id).
    pub(super) fn read(&self, whole: bool, keep: &[Known]) -> Vec<Building> {
        self.b
            .iter()
            .filter(|x| whole || keep.contains(&Known::of(x)))
            .copied()
            .collect()
    }

    pub(super) fn view<'a>(&'a self, read: &'a [Building], whole: bool) -> View<'a> {
        View {
            at: self.at,
            fatigue: self.fatigue,
            dismantle: self.dismantle,
            buildings: read,
            whole,
            grid: &self.grid,
            terrain: Some(&self.terrain),
            profile: rates(),
        }
    }

    /// Whether a creep can stand on `t` now (V52, V313; roads only from the terrain's walls).
    pub(super) fn passable(&self, t: Tile) -> bool {
        let wall = self.raw[usize::from(t.y()) * usize::from(ROOM_SIZE) + usize::from(t.x())] == 1;
        !t.is_edge()
            && (!wall || self.roads.contains(&t))
            && !self.creeps.contains(&t)
            && !self.b.iter().zip(&self.public).any(|(x, &p)| {
                x.tile == t && structure_footprint(x.kind, false, p) == Some(Footprint::Blocked)
            })
    }

    /// Plays the orders: the strike from the tick's start tile, on the rampart over what it names
    /// (V520); then the step. Returns whether the breaker moved.
    pub(super) fn apply(&mut self, o: &Orders) -> bool {
        self.strike(o);
        self.step(o)
    }

    /// Plays the order's strike from the tick's start tile, on the rampart over what it names
    /// (V520); a fortified rampart takes nothing (V519).
    pub(super) fn strike(&mut self, o: &Orders) {
        if let Some(st) = o.dismantle {
            let i = self
                .b
                .iter()
                .position(|x| x.handle == st.handle)
                .expect("the struck structure stands");
            assert!(self.b[i].tile.range(self.at) <= 1, "a strike in reach");
            assert_eq!(Known::of(&self.b[i]), st.known);
            let i = if self.b[i].kind == S::Rampart {
                i
            } else {
                let t = self.b[i].tile;
                self.b
                    .iter()
                    .position(|x| x.kind == S::Rampart && x.tile == t)
                    .unwrap_or(i)
            };
            if self.b[i].kind == S::Rampart && self.fortified.contains(&self.b[i].tile) {
                return;
            }
            let hit = self.dismantle.min(self.b[i].hits);
            self.b[i].hits -= hit;
            if self.b[i].hits == 0 {
                self.removed.push(Known::of(&self.b[i]));
                self.b.remove(i);
                self.public.remove(i);
            }
        }
    }

    /// Plays the order's step. Returns whether the breaker moved.
    pub(super) fn step(&mut self, o: &Orders) -> bool {
        if let Some(t) = o.step {
            assert_eq!(t.range(self.at), 1, "a step is a move");
            assert_eq!(self.fatigue, 0, "no step while tired");
            if self.passable(t) {
                self.at = t;
                return true;
            }
        }
        false
    }
}

/// One tick of the run: a whole read when the breach asks for one or every `read` ticks.
fn play(
    w: &mut World,
    br: &mut Breach,
    s: &mut BreachScratch,
    cfg: &BreakerConfig,
    tick: usize,
    read: usize,
) -> Orders {
    let whole = br.wants_whole() || tick.is_multiple_of(read);
    if whole {
        w.churn();
    }
    let r = w.read(whole, br.keep());
    let o = br.tick(&w.view(&r, whole), cfg, s);
    w.apply(&o);
    o
}

/// Runs until the breach is done or has no way, at most `limit` ticks; the orders of each tick.
fn run(w: &mut World, cfg: &BreakerConfig, read: usize, limit: usize) -> Vec<Orders> {
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    let mut log = Vec::new();
    for tick in 0..limit {
        let o = play(w, &mut br, &mut s, cfg, tick, read);
        log.push(o);
        if matches!(o.state, State::Done | State::NoWay) {
            break;
        }
    }
    log
}

/// A line of strong walls across row `y` (off the edges), but `gaps`.
fn wall_line(w: &mut World, y: u8, gaps: &[u8]) {
    for x in 1..ROOM_SIZE - 1 {
        if !gaps.contains(&x) {
            w.add(S::Wall, tile(x, y), 3_000_000);
        }
    }
}

/// The breaker walks to the gate, breaks its rampart, steps through though the grid still blocks
/// it, then breaks the rampart on the spawn and the spawn, with no idle tick but the one after the
/// target falls; then no target is left.
#[test]
fn it_walks_breaks_through_and_strikes_in_order() {
    let mut w = World::open(tile(25, 40));
    wall_line(&mut w, 20, &[25]);
    let gate_hits = DISMANTLE * 3 + 1;
    let gate = w.add(S::Rampart, tile(25, 20), gate_hits);
    let spawn = w.add(S::Spawn, tile(25, 10), SPAWN_HITS);
    let shield_hits = DISMANTLE * 2;
    let shield = w.add(S::Rampart, tile(25, 10), shield_hits);
    w.rescan();
    let log = run(&mut w, &BREAKER_MMO, 50, 1000);
    // 29 steps: 20 rows to the gate and 9 to the post next to the spawn.
    let steps = 29;
    let strikes = ticks(gate_hits) + ticks(shield_hits) + ticks(SPAWN_HITS);
    // One tick sees the spawn gone, the next plans on a whole read and finds nothing.
    assert_eq!(log.len(), steps + strikes + 2);
    assert_eq!(log.iter().filter(|o| o.step.is_some()).count(), steps);
    let struck: Vec<Known> = log
        .iter()
        .filter_map(|o| o.dismantle)
        .map(|st| {
            assert!(!st.passing);
            st.known
        })
        .collect();
    let mut want = vec![gate; ticks(gate_hits)];
    want.extend(vec![shield; ticks(shield_hits)]);
    want.extend(vec![spawn; ticks(SPAWN_HITS)]);
    assert_eq!(struck, want);
    // Never a strike and a step in one tick here: nothing is in passing.
    assert!(
        log.iter()
            .all(|o| o.dismantle.is_none() || o.step.is_none())
    );
    let fells: Vec<Fell> = log.iter().filter_map(|o| o.fell).collect();
    assert_eq!(
        fells,
        [
            Fell {
                known: gate,
                passing: false,
                target: false
            },
            Fell {
                known: shield,
                passing: false,
                target: false
            },
            Fell {
                known: spawn,
                passing: false,
                target: true
            },
        ]
    );
    assert_eq!(log.last().map(|o| o.state), Some(State::Done));
    // The grid was never scanned again: the step through the gate came from the plan.
    assert!(!w.grid.walkable(tile(25, 20)));
}

/// The extensions next to the spawn's post tie with it by the way, so the spawn, first in the
/// read, is the target and they are passing candidates. At the post the spawn must fall first; on
/// the tick it is seen gone, before the whole read, the breaker strikes the extension that falls
/// soonest in passing, and the whole read keeps that one as the target rather than the other one
/// first in the read. The tower in reach is never struck, nor the extension a rampart shields until
/// that rampart falls.
#[test]
fn around_the_post_it_strikes_in_passing() {
    let mut w = World::open(tile(10, 25));
    let spawn = w.add(S::Spawn, tile(20, 25), SPAWN_HITS);
    let slow_hits = DISMANTLE * 3;
    let slow = w.add(S::Extension, tile(20, 23), slow_hits);
    let quick_hits = DISMANTLE + 1;
    let quick = w.add(S::Extension, tile(20, 24), quick_hits);
    let tower = w.add(S::Tower, tile(18, 23), TOWER_HITS);
    let covered = w.add(S::Extension, tile(18, 25), EXTENSION_HITS);
    let cover_hits = DISMANTLE * 10;
    let cover = w.add(S::Rampart, tile(18, 25), cover_hits);
    w.rescan();
    let log = run(&mut w, &BREAKER_MMO, 50, 1000);
    // Nine steps to the post (19, 24), then the spawn.
    let steps = 9;
    let at_post = steps;
    assert_eq!(
        log[at_post].dismantle.map(|st| (st.known, st.passing)),
        Some((spawn, false))
    );
    let after = at_post + ticks(SPAWN_HITS);
    let struck: Vec<(Known, bool)> = log[after..after + ticks(quick_hits) + ticks(slow_hits)]
        .iter()
        .map(|o| {
            o.dismantle
                .map(|st| (st.known, st.passing))
                .expect("a strike")
        })
        .collect();
    assert_eq!(
        struck,
        [
            (quick, true),
            (quick, false),
            (slow, true),
            (slow, false),
            (slow, false)
        ]
    );
    assert_eq!(log[after].state, State::Waiting);
    assert_eq!(
        log[after].fell.map(|f| (f.known, f.target)),
        Some((spawn, true))
    );
    let all: Vec<Strike> = log.iter().filter_map(|o| o.dismantle).collect();
    assert!(all.iter().all(|st| st.known != tower));
    let first_on_covered = all
        .iter()
        .position(|st| st.known == covered)
        .expect("struck");
    let cover_falls = all
        .iter()
        .rposition(|st| st.known == cover)
        .expect("struck");
    assert!(cover_falls < first_on_covered);
    assert_eq!(
        all.iter().filter(|st| st.known == cover).count(),
        ticks(cover_hits)
    );
    assert!(
        all.iter()
            .filter(|st| st.known == covered)
            .all(|st| !st.passing)
    );
    assert_eq!(log.last().map(|o| o.state), Some(State::Done));
}

/// A corridor to a storage past an extension under a strong rampart: the storage is the target.
/// The rampart goes (another player's work) and a whole read plans again: the extension's way is
/// now cheaper, but not by the margin, so the storage stays the target and the breaker strikes the
/// extension in passing, stepping on each tick it strikes. The tower beside the corridor is never
/// struck.
#[test]
fn the_margin_passes_an_extension_it_strikes_in_passing() {
    let mut raw = vec![0u8; ROOM_AREA];
    for x in 0..ROOM_SIZE {
        for y in [24u8, 26] {
            raw[usize::from(y) * usize::from(ROOM_SIZE) + usize::from(x)] = 1;
        }
    }
    let mut w = World::new(raw, tile(10, 25));
    w.set_terrain(tile(27, 24), 0);
    let ext = w.add(S::Extension, tile(27, 24), EXTENSION_HITS);
    w.add(S::Rampart, tile(27, 24), DISMANTLE * 10);
    w.set_terrain(tile(28, 26), 0);
    let tower = w.add(S::Tower, tile(28, 26), TOWER_HITS);
    let storage = w.add(S::Storage, tile(30, 25), STORAGE_HITS);
    w.rescan();
    let plain = u64::from(PLAIN);
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    let mut log = Vec::new();
    for tick in 0..200 {
        if tick == 5 {
            // From (15, 25): the storage's way is 14 plain steps, the extension's 11.
            assert_eq!(w.at, tile(15, 25));
            assert!(11 * plain * 100 > 14 * plain * u64::from(100 - BREAKER_MMO.retarget_pct));
            let i =
                w.b.iter()
                    .position(|b| b.kind == S::Rampart)
                    .expect("the rampart");
            w.b.remove(i);
            w.public.remove(i);
        }
        let whole = tick == 0 || tick == 5 || br.wants_whole();
        if whole {
            w.churn();
        }
        let r = w.read(whole, br.keep());
        let o = br.tick(&w.view(&r, whole), &BREAKER_MMO, &mut s);
        if tick == 0 {
            assert_eq!(br.aim().map(|a| a.target), Some(storage));
        }
        w.apply(&o);
        log.push(o);
        if o.state == State::Done {
            break;
        }
    }
    let passing: Vec<&Orders> = log
        .iter()
        .filter(|o| o.dismantle.is_some_and(|st| st.passing))
        .collect();
    assert_eq!(passing.len(), ticks(EXTENSION_HITS));
    assert!(
        passing
            .iter()
            .all(|o| o.dismantle.map(|st| st.known) == Some(ext))
    );
    assert!(passing.iter().all(|o| o.step.is_some()));
    let fells: Vec<Fell> = log.iter().filter_map(|o| o.fell).collect();
    assert_eq!(
        fells[0],
        Fell {
            known: ext,
            passing: true,
            target: false
        }
    );
    assert_eq!(
        fells[1],
        Fell {
            known: storage,
            passing: false,
            target: true
        }
    );
    assert!(
        log.iter()
            .filter_map(|o| o.dismantle)
            .all(|st| st.known != tower)
    );
    assert_eq!(log.last().map(|o| o.state), Some(State::Done));
}

/// A partial read holds what the breach named: one of those missing is gone, one it did not name
/// is not.
#[test]
fn a_partial_read_holds_what_it_named() {
    let mut w = World::open(tile(25, 22));
    wall_line(&mut w, 20, &[25]);
    let gate = w.add(S::Rampart, tile(25, 20), DISMANTLE * 3);
    let shield = w.add(S::Rampart, tile(25, 10), DISMANTLE);
    let spawn = w.add(S::Spawn, tile(25, 10), SPAWN_HITS);
    w.rescan();
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    let read = w.read(true, &[]);
    let o = br.tick(&w.view(&read, true), &BREAKER_MMO, &mut s);
    // The gate is at range 2 and in reach of the step's tile.
    assert!(o.step.is_some_and(|t| t.range(tile(25, 20)) == 1));
    assert_eq!(br.keep(), &[gate]);
    assert_eq!(br.falls(), &[gate, shield, spawn]);
    // The step lands; a partial read without the spawn's rampart, which the breach did not name.
    w.apply(&o);
    let read: Vec<Building> = w.read(false, br.keep());
    let o = br.tick(&w.view(&read, false), &BREAKER_MMO, &mut s);
    assert_eq!(br.falls(), &[gate, shield, spawn]);
    assert_eq!(o.dismantle.map(|st| st.known), Some(gate));
    // A partial read without the gate, which the breach named: gone, and it fell to the strike.
    w.apply(&o);
    let o = br.tick(&w.view(&[], false), &BREAKER_MMO, &mut s);
    assert_eq!(o.fell.map(|f| f.known), Some(gate));
    assert_eq!(br.falls(), &[shield, spawn]);
    assert_eq!(o.step, Some(tile(25, 20)));
    assert!(!br.wants_whole());
}

/// A new handle for every structure on a whole read does not lose the target: within the margin
/// the breach keeps it, where a fresh breach takes the cheaper one.
#[test]
fn the_target_survives_new_handles() {
    let from = tile(10, 25);
    let mut w = World::open(from);
    // The spawn's post (19, 25) is 9 plain steps; the extension's (10, 18) 7, behind a rampart of
    // 3 ticks at first.
    let spawn = w.add(S::Spawn, tile(20, 25), SPAWN_HITS);
    let ext = w.add(S::Extension, tile(10, 17), EXTENSION_HITS);
    w.add(S::Rampart, tile(10, 17), DISMANTLE * 3);
    w.rescan();
    let plain = u64::from(PLAIN);
    let (spawn_cost, ext_cost) = (9 * plain, 7 * plain);
    assert!(ext_cost + 3 * plain > spawn_cost);
    assert!(
        ext_cost < spawn_cost
            && ext_cost * 100 > spawn_cost * u64::from(100 - BREAKER_MMO.retarget_pct)
    );
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    let read = w.read(true, &[]);
    br.tick(&w.view(&read, true), &BREAKER_MMO, &mut s);
    assert_eq!(
        br.aim().map(|a| (a.target, a.cost)),
        Some((spawn, spawn_cost))
    );
    // The rampart is gone and every handle new; the breaker did not move.
    w.b.retain(|b| b.kind != S::Rampart);
    w.public.truncate(w.b.len());
    w.churn();
    let read = w.read(true, &[]);
    br.tick(&w.view(&read, true), &BREAKER_MMO, &mut s);
    assert_eq!(br.aim().map(|a| a.target), Some(spawn));
    let mut fresh = Breach::default();
    fresh.tick(&w.view(&read, true), &BREAKER_MMO, &mut s);
    assert_eq!(
        fresh.aim().map(|a| (a.target, a.cost)),
        Some((ext, ext_cost))
    );
}

/// Off its way, the breaker takes no step and asks for a whole read, which plans from where it
/// stands.
#[test]
fn off_its_way_it_waits_for_a_whole_read() {
    let mut w = World::open(tile(25, 40));
    w.add(S::Spawn, tile(25, 10), SPAWN_HITS);
    w.rescan();
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    let read = w.read(true, &[]);
    br.tick(&w.view(&read, true), &BREAKER_MMO, &mut s);
    assert!(!br.wants_whole());
    w.at = tile(30, 40);
    let o = br.tick(&w.view(&[], false), &BREAKER_MMO, &mut s);
    assert_eq!(o.step, None);
    assert_eq!(o.state, State::Working);
    assert!(br.wants_whole());
    let read = w.read(true, &[]);
    let o = br.tick(&w.view(&read, true), &BREAKER_MMO, &mut s);
    assert_eq!(br.aim().map(|a| a.from), Some(tile(30, 40)));
    assert!(o.step.is_some_and(|t| t.range(tile(30, 40)) == 1));
    assert!(!br.wants_whole());
}

/// A creep in the gap: after `breaker.stuck_ticks` failed steps the breaker goes around through the
/// other gap, within `breaker.detour_steps` of the blocked way, and reaches the spawn.
#[test]
fn a_blocked_step_goes_around_after_stuck_ticks() {
    let cfg = BREAKER_MMO;
    let mut w = World::open(tile(24, 30));
    wall_line(&mut w, 20, &[24, 30]);
    w.add(S::Spawn, tile(24, 10), SPAWN_HITS);
    w.creeps.push(tile(24, 20));
    w.rescan();
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    let mut failed = 0;
    let mut done = false;
    for tick in 0..500 {
        let before = w.at;
        let o = play(&mut w, &mut br, &mut s, &cfg, tick, 50);
        if o.step == Some(tile(24, 20)) && w.at == before {
            failed += 1;
        }
        if o.state == State::Done {
            done = true;
            break;
        }
    }
    assert_eq!(failed, cfg.stuck_ticks as usize);
    assert!(done);
    assert!(w.removed.iter().any(|k| k.kind == S::Spawn));
}

/// With no way around the creep within `breaker.detour_steps` (the other way breaks a wall of
/// 3 000 000 hits), the breaker keeps its way and waits: it asks for one whole read after
/// `breaker.stuck_ticks` failed steps and none after the way around is refused, and it steps into
/// the gap on every other tick, so it passes on the tick the creep leaves.
#[test]
fn with_no_way_around_it_waits() {
    let cfg = BREAKER_MMO;
    let gap = tile(24, 20);
    let mut w = World::open(tile(24, 21));
    wall_line(&mut w, 20, &[24]);
    w.add(S::Spawn, tile(24, 10), SPAWN_HITS);
    w.creeps.push(gap);
    w.rescan();
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    let stuck = cfg.stuck_ticks as usize;
    let rounds = 3;
    // Tick 0 plans; then each failed step, with no whole read but those asked for.
    play(&mut w, &mut br, &mut s, &cfg, 0, usize::MAX);
    // The `stuck`-th failed step is seen on the tick after it, which takes no step and asks for
    // the whole read that weighs the way around; after the refusal, every tick steps.
    let mut asked = Vec::new();
    for tick in 1..(stuck + 1) * rounds {
        let o = play(&mut w, &mut br, &mut s, &cfg, tick, usize::MAX);
        assert_eq!(o.state, State::Working);
        assert_eq!(br.way_left().first(), Some(&gap));
        if br.wants_whole() {
            assert_eq!(o.step, None);
            asked.push(tick);
        } else {
            assert_eq!(o.step, Some(gap));
        }
    }
    assert_eq!(asked, [stuck]);
    w.creeps.clear();
    let mut tick = (stuck + 1) * rounds;
    let o = play(&mut w, &mut br, &mut s, &cfg, tick, usize::MAX);
    assert_eq!((o.step, w.at), (Some(gap), gap));
    let mut last = o.state;
    while last != State::Done && tick < 500 {
        tick += 1;
        last = play(&mut w, &mut br, &mut s, &cfg, tick, usize::MAX).state;
    }
    assert_eq!(last, State::Done);
    assert!(w.removed.iter().any(|k| k.kind == S::Spawn));
}

/// After the way around was refused, the caller's own whole reads weigh it again once
/// `breaker.stuck_ticks` more steps failed, with no whole read asked for: a wall beside the gap
/// weakened to one tick of dismantle (another player's work) makes the way around cheap enough,
/// and the next of the caller's whole reads goes around through it.
#[test]
fn a_refused_way_around_is_weighed_again_on_the_callers_reads() {
    let cfg = BREAKER_MMO;
    let stuck = cfg.stuck_ticks as usize;
    let gap = tile(24, 20);
    let mut w = World::open(tile(24, 21));
    wall_line(&mut w, 20, &[24]);
    w.add(S::Spawn, tile(24, 10), SPAWN_HITS);
    w.creeps.push(gap);
    w.rescan();
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    // The plan, `stuck` failed steps, and the whole read they ask for, which refuses the way
    // around.
    for tick in 0..=stuck + 1 {
        play(&mut w, &mut br, &mut s, &cfg, tick, usize::MAX);
    }
    assert!(!br.wants_whole());
    assert_eq!(br.way_left().first(), Some(&gap));
    let weak = tile(25, 20);
    let i = w.b.iter().position(|b| b.tile == weak).expect("a wall");
    w.b[i].hits = DISMANTLE;
    // The caller reads the whole room every `read` ticks.
    let read = 10;
    let mut tick = stuck + 2;
    while !w.removed.iter().any(|k| k.tile == weak) {
        assert!(
            !br.wants_whole(),
            "no whole read asked for after the refusal"
        );
        assert!(
            tick < stuck + 2 + 2 * read,
            "weighed again on the caller's whole read"
        );
        let o = play(&mut w, &mut br, &mut s, &cfg, tick, read);
        assert_eq!(o.state, State::Working);
        tick += 1;
    }
    let mut last = State::Working;
    while last != State::Done && tick < 500 {
        last = play(&mut w, &mut br, &mut s, &cfg, tick, read).state;
        tick += 1;
    }
    assert_eq!(last, State::Done);
    assert!(w.removed.iter().any(|k| k.kind == S::Spawn));
    assert!(w.creeps.contains(&gap) && w.at != gap);
}

/// Walls across row 20 with two gaps, A at x 10 and B at x `b`, a spawn at (10, 10), and the
/// breaker at `at`; a creep holds each of `held`.
fn two_gaps(at: Tile, b: u8, held: &[Tile]) -> World {
    let mut w = World::open(at);
    wall_line(&mut w, 20, &[10, b]);
    w.add(S::Spawn, tile(10, 10), SPAWN_HITS);
    w.creeps.extend_from_slice(held);
    w.rescan();
    w
}

/// The way around a held gap holds on the caller's whole reads (every `offense.read_ticks`, at
/// each offset): the breaker never walks back to the held gap, fails exactly `breaker.stuck_ticks`
/// steps into it, and ends in the way around's steps plus the spawn's ticks. From (10, 21) the way
/// through A is 10 steps and the way around through B (24, 20) is 27 (14 to B, 13 to the post at
/// (11, 11)), within `breaker.detour_steps`; early on the way around, the way through A is the
/// cheaper of the two, so a plan that forgot the way around would walk back.
#[test]
fn a_way_around_holds_on_later_whole_reads() {
    let cfg = BREAKER_MMO;
    let stuck = cfg.stuck_ticks as usize;
    let read = OFFENSE_MMO.read_ticks as usize;
    let a = tile(10, 20);
    let (through, around) = (10, 14 + 13);
    assert!(around - through <= cfg.detour_steps as usize);
    for offset in 0..read {
        let mut w = two_gaps(tile(10, 21), 24, &[a]);
        let mut br = Breach::default();
        let mut s = BreachScratch::default();
        let mut log = Vec::new();
        let mut failed = 0;
        for tick in 0..1000 {
            let before = w.at;
            let o = play(&mut w, &mut br, &mut s, &cfg, tick + offset, read);
            if o.step == Some(a) && w.at == before {
                failed += 1;
            }
            log.push(o);
            if o.state == State::Done {
                break;
            }
        }
        assert_eq!(failed, stuck, "offset {offset}");
        // The failed steps, the tick that closes A (none when the caller's whole read comes on
        // it), the way around, the spawn's ticks, and one or two ticks to see the end (one when
        // the caller's whole read comes on the tick the spawn is seen gone).
        let steps = around;
        assert_eq!(
            log.iter().filter(|o| o.step.is_some()).count(),
            steps + stuck
        );
        let closing = usize::from(!(stuck + offset).is_multiple_of(read));
        let base = steps + stuck + closing + ticks(SPAWN_HITS);
        assert!(
            (base + 1..=base + 2).contains(&log.len()),
            "offset {offset}: {} ticks",
            log.len()
        );
        assert_eq!(log.last().map(|o| o.state), Some(State::Done));
    }
}

/// Both gaps held: the breaker goes around A through B, is held there too, and waits at B (the
/// way around both breaks a wall of 3 000 000 hits, far past `breaker.detour_steps`). It never
/// walks back to A, and asks for at most one whole read for each gap (none when the caller's own
/// whole read comes on the tick a gap is closed).
#[test]
fn two_held_gaps_do_not_alternate() {
    let cfg = BREAKER_MMO;
    let stuck = cfg.stuck_ticks as usize;
    let read = OFFENSE_MMO.read_ticks as usize;
    let (a, b) = (tile(10, 20), tile(24, 20));
    let mut w = two_gaps(tile(10, 21), 24, &[a, b]);
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    let (mut into_a, mut into_b, mut asked) = (0, 0, 0);
    for tick in 0..300 {
        if tick > 0 && br.wants_whole() {
            asked += 1;
        }
        let before = w.at;
        let o = play(&mut w, &mut br, &mut s, &cfg, tick, read);
        assert_eq!(o.state, State::Working);
        if w.at == before {
            into_a += usize::from(o.step == Some(a));
            into_b += usize::from(o.step == Some(b));
        }
    }
    assert_eq!(into_a, stuck);
    assert!(into_b > stuck);
    assert!((1..=2).contains(&asked));
    assert_eq!(w.at.range(b), 1);
    assert!(w.removed.is_empty());
}

/// A way around holds only while it stays within the cap: once a rampart of 3 000 000 hits stands
/// in B (built while the breaker walked around, and in the grid since the movement's scan), the
/// next whole read drops the way around and plans through the held gap A again.
#[test]
fn a_way_around_is_dropped_when_it_grows_dear() {
    let cfg = BREAKER_MMO;
    let stuck = cfg.stuck_ticks as usize;
    let (a, b) = (tile(10, 20), tile(24, 20));
    let mut w = two_gaps(tile(10, 21), 24, &[a]);
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    for tick in 0..=stuck + 1 {
        play(&mut w, &mut br, &mut s, &cfg, tick, usize::MAX);
    }
    assert!(br.way_left().contains(&b));
    w.add(S::Rampart, b, 3_000_000);
    w.rescan();
    let read = w.read(true, &[]);
    br.tick(&w.view(&read, true), &cfg, &mut s);
    // The open way: through A, with nothing to break but the target.
    assert!(br.way_left().contains(&a));
    assert_eq!(br.falls().len(), 1);
    assert_eq!(br.falls().last().map(|k| k.kind), Some(S::Spawn));
}

/// The cap at its edge: a way around that costs exactly `breaker.detour_steps` plain steps more
/// than the open way is taken, and one step more is refused. Through A from (10, 21) is 10 steps;
/// around through B at x 24 is 27, so 17 steps more.
#[test]
fn the_detour_cap_at_its_edge() {
    let a = tile(10, 20);
    let extra = (14 + 13) - 10;
    for (detour_steps, taken) in [(extra, true), (extra - 1, false)] {
        let cfg = BreakerConfig {
            detour_steps,
            ..BREAKER_MMO
        };
        let stuck = cfg.stuck_ticks as usize;
        let mut w = two_gaps(tile(10, 21), 24, &[a]);
        let mut br = Breach::default();
        let mut s = BreachScratch::default();
        // The plan, the failed steps, the tick that closes A, and the whole read that weighs it.
        for tick in 0..=stuck + 1 {
            play(&mut w, &mut br, &mut s, &cfg, tick, usize::MAX);
        }
        let plain = u64::from(MOVE_COST_PLAIN);
        let (cost, first) = (br.aim().map(|x| x.cost), br.way_left().first().copied());
        if taken {
            assert_eq!(cost, Some((14 + 13) * plain));
            assert_ne!(first, Some(a));
        } else {
            assert_eq!(cost, Some(10 * plain));
            assert_eq!(first, Some(a));
        }
    }
}

/// A creep on a public rampart in the gap (walkable, V313): the closed tile has no way through, so
/// the breaker goes around rather than breaking the rampart to step into the creep again.
#[test]
fn a_closed_tile_is_never_broken_through() {
    let cfg = BREAKER_MMO;
    let gap = tile(24, 20);
    let mut w = World::open(tile(24, 21));
    wall_line(&mut w, 20, &[24, 28]);
    let rampart = w.add(S::Rampart, gap, DISMANTLE);
    *w.public.last_mut().expect("the rampart") = true;
    w.add(S::Spawn, tile(24, 10), SPAWN_HITS);
    w.creeps.push(gap);
    w.rescan();
    assert!(w.grid.walkable(gap));
    let log = run(&mut w, &cfg, 50, 500);
    assert!(
        log.iter()
            .all(|o| o.dismantle.is_none_or(|st| st.known != rampart))
    );
    assert_eq!(log.last().map(|o| o.state), Some(State::Done));
    assert!(!w.removed.contains(&rampart));
}

/// A wall built on the way since the grid's scan: the next whole read blocks its tile, so no step
/// fails into it.
#[test]
fn a_new_wall_is_planned_on_the_next_whole_read() {
    let mut w = World::open(tile(25, 40));
    w.add(S::Spawn, tile(25, 10), SPAWN_HITS);
    w.rescan();
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    play(&mut w, &mut br, &mut s, &BREAKER_MMO, 0, 1);
    let next = br.way_left().get(1).copied().expect("a way");
    w.add(S::Wall, next, 3_000_000);
    assert!(w.grid.walkable(next));
    for tick in 1..500 {
        let before = w.at;
        let o = play(&mut w, &mut br, &mut s, &BREAKER_MMO, tick, 1);
        assert!(o.step.is_none_or(|_| w.at != before), "a step failed");
        if o.state == State::Done {
            return;
        }
    }
    panic!("not done");
}

/// When the target falls the breach waits a tick for a whole read, which takes the next target.
#[test]
fn the_next_target_after_one_falls() {
    let mut w = World::open(tile(10, 25));
    let near = w.add(S::Extension, tile(13, 25), EXTENSION_HITS);
    let far = w.add(S::Spawn, tile(30, 25), SPAWN_HITS);
    w.rescan();
    let log = run(&mut w, &BREAKER_MMO, 50, 1000);
    let targets: Vec<Known> = log
        .iter()
        .filter_map(|o| o.fell)
        .filter(|f| f.target)
        .map(|f| f.known)
        .collect();
    assert_eq!(targets, [near, far]);
    let waits = log.iter().filter(|o| o.state == State::Waiting).count();
    assert_eq!(waits, 2);
    assert_eq!(log.last().map(|o| o.state), Some(State::Done));
}

/// A spawn behind a ring of invader cores has no way; with no live WORK part nothing is struck.
#[test]
fn no_way_and_no_dismantle() {
    let mut w = World::open(tile(10, 25));
    w.add(S::Spawn, tile(30, 25), SPAWN_HITS);
    for (_, t) in tile(30, 25).neighbors() {
        w.add(S::InvaderCore, t, 100_000);
    }
    w.rescan();
    let log = run(&mut w, &BREAKER_MMO, 50, 10);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].state, State::NoWay);
    assert_eq!((log[0].dismantle, log[0].step), (None, None));
    let mut w = World::open(tile(10, 25));
    w.add(S::Spawn, tile(30, 25), SPAWN_HITS);
    w.dismantle = 0;
    w.rescan();
    let log = run(&mut w, &BREAKER_MMO, 50, 100);
    assert!(
        log.iter()
            .all(|o| o.dismantle.is_none() && o.state == State::Working)
    );
    assert_eq!(w.at.range(tile(30, 25)), 1);
}

/// Once the gate's rampart falls, a plan prices its tile by the ground (swamp here), though the
/// grid still blocks it; a rampart built there again must fall again.
#[test]
fn an_opened_tile_costs_its_ground_until_built_again() {
    let mut w = World::open(tile(25, 22));
    wall_line(&mut w, 20, &[25]);
    w.set_terrain(tile(25, 20), 2);
    let gate = w.add(S::Rampart, tile(25, 20), DISMANTLE);
    let shield_hits = DISMANTLE * 2;
    w.add(S::Rampart, tile(25, 10), shield_hits);
    w.add(S::Spawn, tile(25, 10), SPAWN_HITS);
    w.rescan();
    let mut br = Breach::default();
    let mut s = BreachScratch::default();
    // Tick 0 steps next to the gate, tick 1 breaks it.
    for tick in 0..2 {
        play(&mut w, &mut br, &mut s, &BREAKER_MMO, tick, usize::MAX);
    }
    assert_eq!(w.at.range(tile(25, 20)), 1);
    assert!(w.removed.contains(&gate));
    assert!(!w.grid.walkable(tile(25, 20)));
    // A whole read sees it gone and plans: the swamp gate, 9 plain steps from it to the post, and
    // the spawn's rampart.
    let read = w.read(true, &[]);
    let fresh = |br: &mut Breach, s: &mut BreachScratch, w: &World, read: &[Building]| {
        br.tick(&w.view(read, true), &BREAKER_MMO, s);
        br.aim().map(|a| a.cost)
    };
    let plain = u64::from(MOVE_COST_PLAIN);
    let want = u64::from(MOVE_COST_SWAMP) + 9 * plain + ticks(shield_hits) as u64 * plain;
    assert_eq!(fresh(&mut br, &mut s, &w, &read), Some(want));
    assert_eq!(br.way_left().first(), Some(&tile(25, 20)));
    // Built again: it must fall again.
    w.add(S::Rampart, tile(25, 20), DISMANTLE);
    let read = w.read(true, &[]);
    fresh(&mut br, &mut s, &w, &read);
    assert_eq!(br.falls().first(), Some(&gate));
}

/// Seeded random rooms played to the end: every strike is in reach and never on what a rampart
/// shields; one in passing is an economy structure; a step is a move, never tired; the breaker
/// never idles while it works; every fall is seen once; and the run ends with no target a way
/// reaches. The same room plays the same twice.
#[test]
fn random_rooms_play_to_the_end() {
    let mut rng = Rng(0xb4ea_c4b1_2026);
    let kinds = [
        S::Wall,
        S::Rampart,
        S::Rampart,
        S::Spawn,
        S::Extension,
        S::Extension,
        S::Container,
        S::Tower,
        S::Storage,
        S::Lab,
        S::Link,
        S::InvaderCore,
    ];
    let (mut passing, mut barriers, mut done, mut no_way) = (0, 0, 0, 0);
    for case in 0..30 {
        let seed = rng.next();
        let build = |seed: u64| -> (World, usize) {
            let mut r = Rng(seed | 1);
            let mut raw = vec![0u8; ROOM_AREA];
            for cell in raw.iter_mut() {
                *cell = match r.below(10) {
                    0 => 1,
                    1 | 2 => 2,
                    _ => 0,
                };
            }
            let at = loop {
                let (x, y) = (r.below(48) as u8 + 1, r.below(48) as u8 + 1);
                if raw[usize::from(y) * usize::from(ROOM_SIZE) + usize::from(x)] != 1 {
                    break tile(x, y);
                }
            };
            let mut w = World::new(raw, at);
            for _ in 0..r.below(60) + 10 {
                let (x, y) = (r.below(48) as u8 + 1, r.below(48) as u8 + 1);
                let t = tile(x, y);
                if t == at || w.raw[usize::from(y) * usize::from(ROOM_SIZE) + usize::from(x)] == 1 {
                    continue;
                }
                let kind = kinds[r.below(kinds.len() as u64) as usize];
                if w.b.iter().any(|b| {
                    b.tile == t && (b.kind == kind || (kind != S::Rampart && b.kind != S::Rampart))
                }) {
                    continue; // one structure of a type a tile, a rampart over at most one other
                }
                let hits = 1 + r.below(u64::from(DISMANTLE) * 20) as u32;
                w.add(kind, t, hits);
                let n = w.public.len();
                w.public[n - 1] = kind == S::Rampart && r.below(4) == 0;
            }
            if r.below(2) == 0 {
                let row = r.below(40) as u8 + 5;
                let gate = r.below(48) as u8 + 1;
                for x in 1..ROOM_SIZE - 1 {
                    let t = tile(x, row);
                    if t == at
                        || w.raw[usize::from(row) * usize::from(ROOM_SIZE) + usize::from(x)] == 1
                        || w.b.iter().any(|b| b.tile == t)
                    {
                        continue;
                    }
                    w.add(
                        S::Wall,
                        t,
                        if x == gate { DISMANTLE * 2 + 1 } else { 60_000 },
                    );
                    if x == gate {
                        w.add(S::Rampart, t, DISMANTLE + 1);
                    }
                }
            }
            w.dismantle = DISMANTLE * (1 + r.below(4) as u32);
            w.rescan();
            let read = [5, 20, 50][r.below(3) as usize];
            (w, read)
        };
        let (mut w, read) = build(seed);
        let mut fatigue = Rng(seed ^ 0x55);
        let rescan: usize = 20;
        let cfg = BREAKER_MMO;
        let mut br = Breach::default();
        let mut s = BreachScratch::default();
        let mut log = Vec::new();
        let mut fells = 0;
        let mut last = State::Waiting;
        for tick in 0..20_000usize {
            if tick.is_multiple_of(rescan) {
                w.rescan();
            }
            w.fatigue = if fatigue.below(5) == 0 { 2 } else { 0 };
            let whole = br.wants_whole() || tick.is_multiple_of(read);
            if whole {
                w.churn();
            }
            let r = w.read(whole, br.keep());
            let falls: Vec<Known> = br.falls().to_vec();
            let o = br.tick(&w.view(&r, whole), &cfg, &mut s);
            if let Some(st) = o.dismantle {
                let b = r
                    .iter()
                    .find(|b| b.handle == st.handle)
                    .expect("struck in the read");
                if st.known.kind != S::Rampart {
                    assert!(
                        !w.b.iter()
                            .any(|x| x.kind == S::Rampart && x.tile == st.known.tile && x.hits > 0),
                        "case {case}: never what a rampart shields"
                    );
                }
                if st.passing {
                    assert!(is_target(b), "case {case}: only economy in passing");
                    assert!(!br.falls().contains(&st.known));
                    passing += 1;
                } else {
                    assert!(br.falls().contains(&st.known) || falls.contains(&st.known));
                    if matches!(st.known.kind, S::Rampart | S::Wall) {
                        barriers += 1;
                    }
                }
            }
            if let Some(t) = o.step {
                assert!(!t.is_edge(), "case {case}");
            }
            if o.state == State::Working && w.fatigue == 0 {
                assert!(
                    o.dismantle.is_some() || o.step.is_some(),
                    "case {case}, tick {tick}: idle while working"
                );
            }
            fells += usize::from(o.fell.is_some());
            let moved_to = o.step;
            let moved = w.apply(&o);
            if let Some(t) = moved_to {
                assert!(moved, "case {case}, tick {tick}: a step to {t:?} failed");
            }
            log.push(o);
            last = o.state;
            if matches!(o.state, State::Done | State::NoWay) {
                break;
            }
        }
        assert_eq!(fells, w.removed.len(), "case {case}: every fall seen once");
        match last {
            State::Done => {
                done += 1;
                assert!(!w.b.iter().any(is_target), "case {case}");
            }
            State::NoWay => {
                no_way += 1;
                w.rescan();
                let mut t = TargetScratch::default();
                search(&w.b, &w.grid, w.at, w.dismantle, PLAIN, &mut t);
                assert_eq!(
                    choose(&w.b, None, &w.grid, cfg.retarget_pct, &t),
                    None,
                    "case {case}"
                );
            }
            other => panic!("case {case}: ended {other:?}"),
        }
        // The same room plays the same.
        let (mut again, _) = build(seed);
        let mut fatigue = Rng(seed ^ 0x55);
        let mut br = Breach::default();
        let mut s = BreachScratch::default();
        for (tick, o) in log.iter().enumerate() {
            if tick.is_multiple_of(rescan) {
                again.rescan();
            }
            again.fatigue = if fatigue.below(5) == 0 { 2 } else { 0 };
            let replay = play(&mut again, &mut br, &mut s, &cfg, tick, read);
            assert_eq!(replay.step, o.step, "case {case}, tick {tick}");
            assert_eq!(
                replay.dismantle.map(|st| st.known),
                o.dismantle.map(|st| st.known)
            );
        }
    }
    assert!(passing > 0, "no strike in passing");
    assert!(barriers > 0, "no barrier broken");
    assert!(done > 15, "only {done} rooms cleared");
    assert_eq!(done + no_way, 30);
}
