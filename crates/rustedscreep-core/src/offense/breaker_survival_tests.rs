//! Tests of the siege breaker's survival rules (P11.4, ADR-064). Expected figures come from the
//! constants and the configuration, never bare literals, except the tiles of each scenario, the
//! seeds, and the part counts of the bodies played: a tower's fire and repair by range through
//! [`crate::defense::tower_amount`] (`TOWER_POWER_ATTACK`, `TOWER_POWER_REPAIR`, V239, V533), the
//! fatigue rules (`MOVE_POWER`, `MOVE_COST_PLAIN`), `DISMANTLE_POWER`, `BODYPART_HITS`,
//! `RANGED_ATTACK_POWER`, and the hits constants.
//!
//! [`Siege`] plays the engine's side on the breach tests' [`World`]. Each tick, after the breach
//! orders and the survival rules judge:
//! 1. Each tower fires at the breaker or repairs a structure, up to its maximum (V534). Every
//!    repair lands on the same side of the breaker's strike, before or after it, since the server
//!    runs one player's intents at a time (V179). A repair of a structure the strike destroyed does
//!    nothing.
//! 2. The step lands unless something blocks the tile, and sets the fatigue a step onto its ground
//!    adds (V54); a step onto an edge tile adds none.
//! 3. The MOVE parts with hits take `MOVE_POWER` each off the fatigue, times their boost (V55,
//!    V284).
//! 4. Last, the fire lands, at the range of the tile the breaker stood on at the tick's start
//!    (V278), through `damage_taken`: the front parts take it first and a boosted TOUGH part saves
//!    its share, rounded once (V283, V287).
//!
//! The reads are whole only when the breach asks for one; every other read holds
//! [`super::breaker_survival::to_read`]. A plan is sized for one way, and a whole read in the
//! middle of the approach may plan another way of the same cost under other fire.

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    CREEP_LIFE_TIME, DISMANTLE_POWER, EXTENSION_HITS, MOVE_COST_PLAIN, MOVE_POWER, Part,
    RANGED_ATTACK_POWER, ROOM_SIZE, ResourceType, SPAWN_ENERGY_CAPACITY, SPAWN_HITS, StructureType,
    TOWER_CAPACITY, TOWER_FALLOFF_RANGE, TOWER_HITS, TOWER_POWER_ATTACK, TOWER_POWER_REPAIR,
    extension_energy_capacity,
};

use super::boosts::{Breach as Hits, Stock, compounds_for, multiplier, tough_ratio};
use super::breaker::{
    BreakerBoosts, BreakerInput, BreakerPlan, Exposed, Ground, Route, TowerFire,
    dismantle_multiplier, plan,
};
use super::breaker_breach::{Breach, BreachScratch, Known, Orders, State, View};
use super::breaker_breach_tests::World;
use super::breaker_survival::*;
use super::breaker_target_tests::{Rng, tile};
use super::sortie::Building;
use crate::config::{Config, MMO};
use crate::defense::{damage_taken, tower_amount};
use crate::movement::Tile;
use crate::snapshot::{BodyPartRead, LAB_RESOURCES};

use ResourceType as R;
use StructureType as S;

/// The MMO profile's configuration.
fn config() -> Config {
    MMO.config
}

/// No boost on any part.
const BARE: BreakerBoosts = BreakerBoosts {
    tough: None,
    work: None,
    moves: None,
};

/// A tower's fire at range `TOWER_FALLOFF_RANGE` or beyond, the least any tower in the room fires
/// (V239).
fn far_fire() -> u32 {
    tower_amount(TOWER_POWER_ATTACK, u32::from(TOWER_FALLOFF_RANGE))
}

/// The breaker's body as the engine keeps it: TOUGH first, then WORK, MOVE last (ADR-061).
#[derive(Clone, Debug)]
struct Hull {
    parts: Vec<BodyPartRead>,
    tough: u32,
    work: u32,
    moves: u32,
    hits: u32,
    fatigue: u32,
    ttl: u32,
    /// The TOUGH boost's damage ratio in hundredths, 100 unboosted.
    ratio: u32,
    /// The MOVE boost's `fatigue` multiplier, 1 unboosted.
    mult: u32,
    /// One WORK part's dismantle a tick, its boost included.
    per_work: u32,
}

impl Hull {
    fn new(tough: u32, work: u32, moves: u32, boosts: BreakerBoosts) -> Self {
        let mut parts = Vec::new();
        for (part, n) in [
            (Part::Tough, tough),
            (Part::Work, work),
            (Part::Move, moves),
        ] {
            let boost = boosts.of(part);
            parts.extend((0..n).map(|_| BodyPartRead { part, boost }));
        }
        Self {
            parts,
            tough,
            work,
            moves,
            hits: (tough + work + moves) * BODYPART_HITS,
            fatigue: 0,
            ttl: CREEP_LIFE_TIME,
            ratio: boosts
                .tough
                .map_or(100, |c| tough_ratio(c).expect("a TOUGH boost")),
            mult: boosts
                .moves
                .map_or(1, |c| multiplier(Part::Move, c).expect("a MOVE boost")),
            per_work: DISMANTLE_POWER
                * boosts
                    .work
                    .map_or(1, |c| dismantle_multiplier(c).expect("a dismantle boost")),
        }
    }

    fn of(p: &BreakerPlan) -> Self {
        let n = |part| u32::try_from(p.body.count(part)).expect("small");
        Self::new(n(Part::Tough), n(Part::Work), n(Part::Move), p.boosts)
    }

    /// The hits of the part at `index`: the hits fill the parts from the back (V283).
    fn part_hits(&self, index: usize) -> u32 {
        let behind = u32::try_from(self.parts.len() - 1 - index).expect("small") * BODYPART_HITS;
        self.hits.saturating_sub(behind).min(BODYPART_HITS)
    }

    /// Its parts of type `part` with hits.
    fn live(&self, part: Part) -> u32 {
        let n = (0..self.parts.len())
            .filter(|&i| self.parts[i].part == part && self.part_hits(i) > 0)
            .count();
        u32::try_from(n).expect("small")
    }

    fn me(&self) -> Breaker {
        Breaker {
            hits: self.hits,
            parts: self.tough + self.work + self.moves,
            tough: self.tough,
            ratio: self.ratio,
            weight: self.tough + self.work,
            moves: self.live(Part::Move),
            fatigue_mult: self.mult,
            ticks_to_live: self.ttl,
        }
    }

    fn dismantle(&self) -> u32 {
        self.live(Part::Work) * self.per_work
    }

    /// Its WORK and MOVE parts hold all their hits: the fire took at most the TOUGH parts' hits.
    fn work_whole(&self) -> bool {
        self.hits >= (self.work + self.moves) * BODYPART_HITS
    }

    fn take(&mut self, damage: u32) {
        self.hits -= damage_taken(&self.parts, self.hits, damage).min(self.hits);
    }

    /// The fatigue the MOVE parts with hits take off at the tick's end (V55, V284).
    fn rest(&mut self) {
        let removes = MOVE_POWER * self.live(Part::Move) * self.mult;
        self.fatigue = self.fatigue.saturating_sub(removes);
    }
}

/// The ground of `t` as the engine sees it for a step's fatigue (V54).
fn ground(w: &World, t: Tile) -> Ground {
    let raw = w.raw[usize::from(t.y()) * usize::from(ROOM_SIZE) + usize::from(t.x())];
    if w.roads.contains(&t) {
        Ground::Road
    } else if raw == 2 {
        Ground::Swamp
    } else {
        Ground::Plain
    }
}

fn towers(w: &World) -> Vec<Tile> {
    w.b.iter()
        .filter(|b| b.kind == S::Tower)
        .map(|b| b.tile)
        .collect()
}

/// Every tower's fire on `t` a tick (V239).
fn fire_on(towers: &[Tile], t: Tile) -> u32 {
    towers
        .iter()
        .map(|w| tower_amount(TOWER_POWER_ATTACK, u32::from(w.range(t))))
        .sum()
}

/// What a tower does on a tick.
#[derive(Clone, Copy, Debug)]
enum Act {
    Fire,
    Repair(Known),
}

/// The defender: what each tower does each tick, within what a breaker plan covers (each tower
/// fires at the breaker or repairs what must fall, ADR-061).
enum Defender {
    /// Every tower fires.
    Fire,
    /// Every tower repairs what the breaker strikes, in the slower order (ADR-057 amendment 1):
    /// after the strike while the strike alone leaves it standing, before it otherwise. With no
    /// strike, the first structure that must fall and has room for a repair; with none, they fire.
    Repair,
    /// Every tower fires until the breaker's first strike on what must fall, then as
    /// [`Defender::Repair`].
    FireThenRepair,
    /// Each tower fires or repairs anything that must fall, at random, and the repairs land before
    /// or after the strike at random.
    Random(Rng),
}

impl Defender {
    /// Fills `acts` (one a tower) and returns whether the repairs land before the strike.
    fn pick(
        &mut self,
        b: &[Building],
        falls: &[Known],
        strike: Option<Known>,
        dismantle: u32,
        started: bool,
        acts: &mut [Act],
    ) -> bool {
        let hits = |k: Known| k.find(b).map(|x| (x.hits, x.hits_max));
        let slower = |acts: &mut [Act]| {
            let at = strike.or_else(|| {
                falls
                    .iter()
                    .copied()
                    .find(|&k| hits(k).is_some_and(|(h, m)| h < m))
            });
            for a in acts.iter_mut() {
                *a = at.map_or(Act::Fire, Act::Repair);
            }
            strike.and_then(hits).is_some_and(|(h, _)| dismantle >= h)
        };
        match self {
            Self::Fire => {
                acts.fill(Act::Fire);
                false
            }
            Self::Repair => slower(acts),
            Self::FireThenRepair if !started => {
                acts.fill(Act::Fire);
                false
            }
            Self::FireThenRepair => slower(acts),
            Self::Random(rng) => {
                for a in acts.iter_mut() {
                    *a = if falls.is_empty() || rng.below(2) == 0 {
                        Act::Fire
                    } else {
                        Act::Repair(falls[rng.below(falls.len() as u64) as usize])
                    };
                }
                rng.below(2) == 0
            }
        }
    }
}

/// One tick of a siege.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Turn {
    orders: Orders,
    judgment: Judgment,
    /// The breaker's WORK parts were whole at the tick's start.
    whole: bool,
}

/// A siege (module docs): the room, the breach and the survival rules, and the breaker's body.
struct Siege {
    w: World,
    br: Breach,
    s: BreachScratch,
    sv: Survival,
    hull: Hull,
    cfg: Config,
    now: u32,
    /// The breaker has struck what must fall.
    started: bool,
}

impl Siege {
    fn new(w: World, hull: Hull) -> Self {
        Self {
            w,
            br: Breach::default(),
            s: BreachScratch::default(),
            sv: Survival::default(),
            hull,
            cfg: config(),
            now: 0,
            started: false,
        }
    }

    fn tick(&mut self, d: &mut Defender, creep_fire: u32) -> Turn {
        self.tick_with(d, creep_fire, |_, _, _, _, _, _| {})
    }

    /// A tick, with `inspect` called on the read, the breach, its orders, the survival rules, the
    /// breaker and the tick before they judge.
    fn tick_with(
        &mut self,
        d: &mut Defender,
        creep_fire: u32,
        mut inspect: impl FnMut(&View<'_>, &Breach, &Orders, &Survival, &Breaker, u32),
    ) -> Turn {
        let whole = self.br.wants_whole();
        if whole {
            self.w.churn();
        }
        self.w.fatigue = self.hull.fatigue;
        self.w.dismantle = self.hull.dismantle();
        let at_start = self.hull.work_whole();
        let keep: Vec<Known> = to_read(&self.br).collect();
        let r = self.w.read(whole, &keep);
        let v = self.w.view(&r, whole);
        let orders = self.br.tick(&v, &self.cfg.breaker, &mut self.s);
        inspect(&v, &self.br, &orders, &self.sv, &self.hull.me(), self.now);
        let judgment = self
            .sv
            .judge(&v, &self.hull.me(), &self.br, &orders, self.now, &self.cfg);
        self.play(d, &orders, creep_fire);
        Turn {
            orders,
            judgment,
            whole: at_start,
        }
    }

    /// A tick the rules miss (a cut budget, no read): the breach and the rules do not run, so the
    /// breaker orders nothing, and the towers play as `d` picks.
    fn skip(&mut self, d: &mut Defender) {
        self.play(d, &Orders::default(), 0);
    }

    /// The engine's side of the tick (module docs).
    fn play(&mut self, d: &mut Defender, o: &Orders, creep_fire: u32) {
        let from = self.w.at;
        let towers = towers(&self.w);
        let strike = o.dismantle.map(|st| st.known);
        if strike.is_some_and(|k| self.br.falls().contains(&k)) {
            self.started = true;
        }
        let mut acts = vec![Act::Fire; towers.len()];
        let early = d.pick(
            &self.w.b,
            self.br.falls(),
            strike,
            self.w.dismantle,
            self.started,
            &mut acts,
        );
        if early {
            self.repair(&towers, &acts);
        }
        self.w.strike(o);
        if !early {
            self.repair(&towers, &acts);
        }
        if self.w.step(o) {
            self.hull.fatigue =
                (self.hull.tough + self.hull.work) * ground(&self.w, self.w.at).cost();
        }
        self.hull.rest();
        let fire: u32 = towers
            .iter()
            .zip(&acts)
            .filter(|(_, a)| matches!(a, Act::Fire))
            .map(|(w, _)| tower_amount(TOWER_POWER_ATTACK, u32::from(w.range(from))))
            .sum();
        self.hull.take(fire + creep_fire);
        self.hull.ttl -= 1;
        self.now += 1;
    }

    fn repair(&mut self, towers: &[Tile], acts: &[Act]) {
        for (w, a) in towers.iter().zip(acts) {
            if let Act::Repair(k) = *a
                && let Some(b) = self.w.b.iter_mut().find(|b| Known::of(b) == k)
            {
                let r = tower_amount(TOWER_POWER_REPAIR, u32::from(w.range(b.tile)));
                b.hits = (b.hits + r).min(b.hits_max.max(b.hits));
            }
        }
    }

    /// Walks the breaker out along [`Survival::way_out`] under every tower's fire, as P11.5 will,
    /// until it steps onto the edge tile and leaves the room at the tick's end (V151). Returns
    /// whether its WORK parts were whole when it left.
    fn walk_out(&mut self) -> bool {
        let way: Vec<Tile> = self.sv.way_out().expect("a known way out").collect();
        let towers = towers(&self.w);
        let mut next = 0;
        while next < way.len() {
            let from = self.w.at;
            if self.hull.fatigue == 0 {
                let t = way[next];
                assert_eq!(t.range(from), 1, "the way out is a walk");
                self.w.at = t;
                next += 1;
                self.hull.fatigue = if t.is_edge() {
                    0
                } else {
                    (self.hull.tough + self.hull.work) * ground(&self.w, t).cost()
                };
            }
            self.hull.rest();
            self.hull.take(fire_on(&towers, from));
            assert!(self.hull.hits > 0, "the breaker died on the way out");
        }
        assert!(self.w.at.is_edge());
        self.hull.work_whole()
    }
}

/// `n` of every lab resource.
fn full(n: u32) -> Stock {
    [n; LAB_RESOURCES.len()]
}

/// A home's energy capacity at `level`: its spawns' and its extensions' (`CONTROLLER_STRUCTURES`,
/// `SPAWN_ENERGY_CAPACITY`, `EXTENSION_ENERGY_CAPACITY`).
fn capacity(level: u32) -> u32 {
    S::Spawn.controller_structures(level) * SPAWN_ENERGY_CAPACITY
        + S::Extension.controller_structures(level) * extension_energy_capacity(level)
}

/// Adds a tower holding `TOWER_CAPACITY` energy at `t`.
fn tower(w: &mut World, t: Tile) {
    w.add(S::Tower, t, TOWER_HITS);
    w.b.last_mut().expect("added").energy = TOWER_CAPACITY;
}

/// Sets the most hits of the structure added last.
fn cap_last(w: &mut World, hits_max: u32) {
    w.b.last_mut().expect("added").hits_max = hits_max;
}

/// The plan for the breaker that enters `w` at its tile (an edge tile), sized as P11.5 would
/// from what the breach plans on a whole read: the approach is the step onto the edge tile and
/// the way to the post, each under every tower's fire on its tile; each tower fires its most on
/// the tiles the breaker strikes from and repairs its most on what must fall (the survival rules'
/// own reading, module docs of `breaker_survival`). `None` when no plan holds.
fn plan_for(w: &World, cfg: &Config) -> Option<BreakerPlan> {
    let mut probe = Breach::default();
    let mut s = BreachScratch::default();
    let r = w.read(true, &[]);
    probe.tick(&w.view(&r, true), &cfg.breaker, &mut s);
    let way = probe.way_left().to_vec();
    let falls = probe.falls().to_vec();
    assert!(!way.is_empty() && !falls.is_empty(), "a way to a target");
    let towers = towers(w);
    let mut posts = Vec::new();
    struck_from(w.at, &way, &falls, &mut posts);
    let approach: Vec<Exposed> = std::iter::once(w.at)
        .chain(way.iter().copied())
        .map(|t| Exposed {
            ground: ground(w, t),
            fire: fire_on(&towers, t),
        })
        .collect();
    let mut route = Route::default();
    for e in &approach {
        match e.ground {
            Ground::Road => route.road += 1,
            Ground::Plain => route.plain += 1,
            Ground::Swamp => route.swamp += 1,
        }
    }
    let fires: Vec<TowerFire> = towers
        .iter()
        .map(|w| TowerFire {
            fire: posts
                .iter()
                .map(|&p| tower_amount(TOWER_POWER_ATTACK, u32::from(w.range(p))))
                .max()
                .unwrap_or(0),
            repair: falls
                .iter()
                .map(|k| tower_amount(TOWER_POWER_REPAIR, u32::from(w.range(k.tile))))
                .max()
                .unwrap_or(0),
        })
        .collect();
    let objective: Vec<Hits> = falls
        .iter()
        .map(|k| {
            let b = k.find(&r).expect("read");
            Hits {
                hits: b.hits,
                hits_max: b.hits_max,
            }
        })
        .collect();
    let stock = full(1_000_000);
    let input = BreakerInput {
        towers: &fires,
        approach: &approach,
        route,
        objective: &objective,
        capacity: capacity(8),
        labs: 3,
        stock: &stock,
        max_energy: u64::MAX,
    };
    plan(&input, &cfg.offense, &cfg.breaker).ok()
}

/// The hits of what must fall in `w`, in order, as [`plan_for`] counts them.
fn objective_hits(w: &World, cfg: &Config) -> Vec<u32> {
    let mut probe = Breach::default();
    let mut s = BreachScratch::default();
    let r = w.read(true, &[]);
    probe.tick(&w.view(&r, true), &cfg.breaker, &mut s);
    probe
        .falls()
        .iter()
        .map(|k| k.find(&r).expect("read").hits)
        .collect()
}

/// A random siege: the breaker enters at the bottom edge; a spawn stands behind a rampart (full,
/// or with room for repairs), sometimes behind a line of walls with a rampart for a gate, and one
/// to three towers stand beyond the line.
fn random_world(rng: &mut Rng) -> World {
    let mut w = World::open(tile(10 + rng.below(30) as u8, 49));
    let line = rng.below(2) == 0;
    let gate_y = 41 + rng.below(4) as u8;
    let (tx, ty) = (8 + rng.below(34) as u8, 28 + rng.below(12) as u8);
    if line {
        let gx = 5 + rng.below(40) as u8;
        for x in 1..ROOM_SIZE - 1 {
            if x != gx {
                w.add(S::Wall, tile(x, gate_y), 3_000_000);
            }
        }
        let hits = 2_000 + rng.below(20_000) as u32;
        w.add(S::Rampart, tile(gx, gate_y), hits);
        if rng.below(2) == 0 {
            cap_last(&mut w, hits * 2);
        }
    }
    w.add(S::Spawn, tile(tx, ty), SPAWN_HITS);
    let hits = 2_000 + rng.below(30_000) as u32;
    w.add(S::Rampart, tile(tx, ty), hits);
    if rng.below(3) != 0 {
        cap_last(&mut w, hits * 2);
    }
    let n = 1 + rng.below(2);
    let mut placed = 0;
    while placed < n {
        let t = tile(
            2 + rng.below(46) as u8,
            2 + rng.below(gate_y as u64 - 4) as u8,
        );
        if t.range(tile(tx, ty)) > 1 && !w.b.iter().any(|b| b.tile == t) {
            tower(&mut w, t);
            placed += 1;
        }
    }
    w.rescan();
    w
}

/// Plays a siege until the target falls; what went wrong otherwise: a verdict to leave, a WORK
/// part damaged before the fall, the breach out of ways, or the breaker's life spent.
fn besiege(w: World, p: &BreakerPlan, d: &mut Defender) -> Result<u32, String> {
    let mut siege = Siege::new(w, Hull::of(p));
    while siege.hull.ttl > 0 {
        let now = siege.now;
        let turn = siege.tick(d, 0);
        if turn.orders.fell.is_some_and(|f| f.target) {
            return Ok(now);
        }
        if !turn.whole {
            return Err(format!("tick {now}: a WORK part damaged before the fall"));
        }
        if let Verdict::Leave(why) = turn.judgment.verdict {
            return Err(format!("tick {now}: left, {why:?}, {:?}", turn.judgment));
        }
        if matches!(turn.orders.state, State::Done | State::NoWay) {
            return Err(format!("tick {now}: {:?}", turn.orders.state));
        }
    }
    Err("its life ended first".to_string())
}

/// A breaker planned for its target never leaves before the target falls (module docs of
/// `breaker_survival`, "The fight from now"), whatever the towers do within what the plan covers:
/// all fire; all repair what it strikes in the slower order; fire on the approach and repair at
/// the post; or each tower's choice and the repairs' order at random. Its WORK parts stay whole
/// until the fall.
#[test]
fn a_planned_breaker_stays_until_its_target_falls() {
    let cfg = config();
    let mut rng = Rng(0x5eed_5a5e_0001);
    let mut planned = 0;
    for case in 0..160 {
        let seed = rng.next();
        let w = random_world(&mut Rng(seed));
        let Some(p) = plan_for(&w, &cfg) else {
            continue;
        };
        planned += 1;
        let mut defenders = vec![Defender::Fire, Defender::Repair, Defender::FireThenRepair];
        for k in 0..3 {
            defenders.push(Defender::Random(Rng(0xd1ce_0000 + case * 8 + k)));
        }
        for mut d in defenders {
            let fell = besiege(random_world(&mut Rng(seed)), &p, &mut d);
            assert!(fell.is_ok(), "case {case}: {fell:?} for {p:?}");
        }
    }
    assert!(planned >= 40, "only {planned} of 160 cases planned");
}

/// The P11 gate's native siege, reported (P11.6, ADR-066): each planned siege of the cases above,
/// against each defender, ends with a [`super::telemetry::Report`] that puts the body solver's
/// predictions (ETK, its latest bound, and survival) next to the play, and the report survives the
/// record's payload. In the play, the strikes to the fall lie between the solver's ETK (what must
/// fall with no repair) and its latest bound (`etk_latest`, module docs of `breaker`: the most
/// ticks at the post what must fall can take, whatever the towers do), and the play ends at the
/// fall; with every tower firing (no repair) the report is exact: the strikes are the ETK, each
/// takes `dismantle` off gross and `Math.min(power, hits)` as read (`dismantle.js`, V537), so the
/// hits taken off are what must fall, and every structure but the target is a barrier; and the
/// breaker's hits and TOUGH hits never rise.
#[test]
fn a_siege_reports_its_plan_next_to_the_play() {
    use super::telemetry::{End, Fight, Planned, Report, Telemetry, decode};
    let cfg = config();
    let mut rng = Rng(0x5eed_5a5e_0001);
    let mut reported = 0;
    for case in 0..160 {
        let seed = rng.next();
        let w = random_world(&mut Rng(seed));
        let Some(p) = plan_for(&w, &cfg) else {
            continue;
        };
        let must_fall = objective_hits(&w, &cfg);
        let etk: u32 = must_fall.iter().map(|h| h.div_ceil(p.dismantle)).sum();
        assert_eq!(
            p.etk, etk,
            "case {case}: ETK is what must fall at no repair"
        );
        let mut defenders = vec![Defender::Fire, Defender::Repair, Defender::FireThenRepair];
        for k in 0..3 {
            defenders.push(Defender::Random(Rng(0xd1ce_0000 + case * 8 + k)));
        }
        for mut d in defenders {
            let fire_only = matches!(d, Defender::Fire);
            let mut siege = Siege::new(random_world(&mut Rng(seed)), Hull::of(&p));
            let mut fight: Option<Fight> = None;
            let mut fell = false;
            while siege.hull.ttl > 0 && !fell {
                let turn = siege.tick_with(&mut d, 0, |v, br, o, _, me, now| {
                    let strike = o.dismantle.map(|st| {
                        let target = br.aim().is_some_and(|a| a.target == st.known);
                        (st.known, target, v.dismantle)
                    });
                    let tough = me.tough_left();
                    fight
                        .get_or_insert_with(|| Fight::begin(now, me.hits, tough))
                        .tick(now, me.hits, tough, o.fell, v.buildings, strike);
                });
                fell = turn.orders.fell.is_some_and(|f| f.target);
            }
            assert!(fell, "case {case}: the target falls (the test above)");
            let f = fight.expect("it fought");
            let report = Report {
                home: "W1N1".parse().expect("room"),
                target: "W2N1".parse().expect("room"),
                launched: 0,
                ended: siege.now,
                end: End::Cleared,
                died: false,
                spend: None,
                plan: Some(Planned::of(&p)),
                fight: Some(f),
                kills: 1,
                value: S::Spawn.construction_cost().expect("cost"),
            };
            let mut t = Telemetry::default();
            t.no_record();
            t.add(report);
            let mut bytes = Vec::new();
            t.payload(&mut bytes);
            assert_eq!(decode(&bytes), Ok(vec![report]));
            let (_, strikes) = f.first_kill.expect("the first kill counted");
            assert!(
                (p.etk..=p.etk_latest).contains(&strikes),
                "case {case}: {strikes} strikes outside {}..={} ({p:?})",
                p.etk,
                p.etk_latest
            );
            assert_eq!(f.strikes, strikes, "case {case}: the play ends at the fall");
            assert!(f.taken_off <= f.dealt, "case {case}: {f:?}");
            if fire_only {
                assert_eq!(strikes, p.etk, "case {case}: no repair: {f:?}");
                assert_eq!(f.dealt, strikes * p.dismantle, "case {case}: {f:?}");
                assert_eq!(f.taken_off, must_fall.iter().sum::<u32>(), "case {case}");
                let barriers = u32::try_from(must_fall.len() - 1).expect("few");
                assert_eq!(f.barriers, barriers, "case {case}: {f:?}");
            }
            assert!(f.tough <= f.tough_in && f.hits <= f.hits_in, "{f:?}");
            reported += 1;
        }
    }
    assert!(reported >= 6 * 40, "only {reported} sieges reported");
}

/// A siege in an open room: the breaker enters at (25, 49) with `hull`; `build` adds the rest.
fn siege(hull: Hull, build: impl FnOnce(&mut World)) -> Siege {
    let mut w = World::open(tile(25, 49));
    build(&mut w);
    w.rescan();
    Siege::new(w, hull)
}

/// Its TOUGH parts' hits are its hits past what the other parts hold whole (V283), at most the
/// TOUGH parts' own.
#[test]
fn tough_left_is_the_hits_past_the_other_parts() {
    let hull = Hull::new(10, 15, 25, BARE);
    let me = |hits| Breaker { hits, ..hull.me() };
    let others = (15 + 25) * BODYPART_HITS;
    assert_eq!(me(hull.hits).tough_left(), 10 * BODYPART_HITS);
    assert_eq!(me(others + 37).tough_left(), 37);
    assert_eq!(me(others).tough_left(), 0);
    assert_eq!(me(others - 1).tough_left(), 0);
    let bare = Hull::new(0, 10, 10, BARE);
    assert_eq!(bare.me().tough_left(), 0);
}

/// The TOUGH options: none, then each compound that boosts TOUGH.
fn toughs() -> Vec<Option<ResourceType>> {
    std::iter::once(None)
        .chain(compounds_for(Part::Tough).map(Some))
        .collect()
}

/// The least fire that costs the hits a creep lost ([`least_fire`]) is never more than the fire
/// the engine took them for (V287, through `damage_taken`), from whole and from worn TOUGH parts,
/// within the TOUGH parts and past them. Unboosted, it is the loss itself.
#[test]
fn least_fire_never_exceeds_the_fire_that_cost_the_hits() {
    for tough in toughs() {
        let boosts = BreakerBoosts { tough, ..BARE };
        let hull = Hull::new(4, 3, 3, boosts);
        let others = 6 * BODYPART_HITS;
        for wear in [0, 37, 150, 399] {
            let hits = hull.hits - wear;
            let left = hits - others;
            for fire in 0..=(4 * BODYPART_HITS * 100 / hull.ratio + 3 * BODYPART_HITS) {
                let lost = damage_taken(&hull.parts, hits, fire).min(hits);
                let least = least_fire(lost, left, hull.ratio);
                assert!(
                    least <= u64::from(fire),
                    "{tough:?} with {left} TOUGH hits: {least} for {lost} lost to {fire}"
                );
                if tough.is_none() {
                    assert_eq!(least, u64::from(lost));
                }
            }
        }
    }
}

/// With no WORK part with hits it leaves: nothing to dismantle with.
#[test]
fn a_breaker_with_no_work_part_leaves() {
    let mut hull = Hull::new(2, 2, 4, BARE);
    hull.hits = 4 * BODYPART_HITS;
    let mut s = siege(hull, |w| {
        w.add(S::Spawn, tile(25, 40), SPAWN_HITS);
    });
    let turn = s.tick(&mut Defender::Fire, 0);
    assert_eq!(turn.judgment.verdict, Verdict::Leave(Why::NoWork));
}

/// Once its TOUGH parts' hits are spent it leaves, with its WORK parts whole; with one hit left it
/// stays. A body with no TOUGH part never leaves for that.
#[test]
fn a_breaker_whose_tough_parts_are_spent_leaves() {
    let spawn = |w: &mut World| {
        w.add(S::Spawn, tile(25, 40), SPAWN_HITS);
    };
    for (left, verdict) in [(0, Verdict::Leave(Why::ToughGone)), (1, Verdict::Stay)] {
        let mut hull = Hull::new(2, 2, 4, BARE);
        hull.hits = 6 * BODYPART_HITS + left;
        let mut s = siege(hull, spawn);
        let turn = s.tick(&mut Defender::Fire, 0);
        assert_eq!(turn.judgment.verdict, verdict, "{left} TOUGH hits left");
        assert_eq!(turn.judgment.tough, left);
    }
    let mut s = siege(Hull::new(0, 2, 4, BARE), spawn);
    let turn = s.tick(&mut Defender::Fire, 0);
    assert_eq!(turn.judgment.tough, 0);
    assert_eq!(turn.judgment.verdict, Verdict::Stay);
}

/// A tower in a room with no other structure but the target: the breaker enters at (25, 49) and
/// meets one tower beyond `TOWER_FALLOFF_RANGE` of the tiles it walks.
fn far_tower(w: &mut World) {
    tower(w, tile(25, 10));
}

/// The fire seen (module docs of `breaker_survival`): creep fire the towers cannot land shows on
/// the next tick as what the loss needs beyond every tower's fire with the margin, and is gone
/// the tick after it stops.
#[test]
fn the_fire_seen_is_what_the_towers_cannot_land() {
    let cfg = config();
    let mut s = siege(Hull::new(20, 10, 30, BARE), |w| {
        w.add(S::Spawn, tile(25, 30), SPAWN_HITS);
        far_tower(w);
    });
    let creep = 10 * RANGED_ATTACK_POWER;
    let margined = (far_fire() * cfg.offense.fire_margin_pct).div_ceil(100);
    assert!(far_fire() + creep > margined, "the creep fire shows");
    assert_eq!(s.tick(&mut Defender::Fire, creep).judgment.extra, 0);
    assert_eq!(
        s.tick(&mut Defender::Fire, 0).judgment.extra,
        far_fire() + creep - margined
    );
    assert_eq!(s.tick(&mut Defender::Fire, 0).judgment.extra, 0);
}

/// Plays `s` ignoring the verdicts until the target falls or its life ends; whether its WORK parts
/// were hit before the fall, and each tick's turn.
fn stay_on(s: &mut Siege, d: &mut Defender, creep_fire: u32) -> (bool, Vec<Turn>) {
    let mut turns = Vec::new();
    while s.hull.ttl > 0 && s.hull.hits > 0 {
        let turn = s.tick(d, creep_fire);
        turns.push(turn);
        if turn.orders.fell.is_some_and(|f| f.target) {
            return (false, turns);
        }
        if !turn.whole {
            return (true, turns);
        }
    }
    (true, turns)
}

/// The world of [`unseen_creep_fire_makes_it_leave_with_tough_hits_left`]: a spawn behind a
/// rampart with room for repairs, and two towers.
fn guarded(w: &mut World) {
    w.add(S::Spawn, tile(25, 40), SPAWN_HITS);
    w.add(S::Rampart, tile(25, 40), 10_000);
    cap_last(w, 20_000);
    tower(w, tile(45, 25));
    tower(w, tile(5, 25));
}

/// Creep fire the plan never counted, from the first tick: with the least that would hit a WORK
/// part of a breaker that stays, the rules see it and leave on survival while TOUGH hits remain.
#[test]
fn unseen_creep_fire_makes_it_leave_with_tough_hits_left() {
    let cfg = config();
    let mut w = World::open(tile(25, 49));
    guarded(&mut w);
    w.rescan();
    let p = plan_for(&w, &cfg).expect("a plan");
    let world = || {
        let mut w = World::open(tile(25, 49));
        guarded(&mut w);
        w.rescan();
        w
    };
    let k = (1..=60)
        .find(|&k| {
            let mut s = Siege::new(world(), Hull::of(&p));
            stay_on(&mut s, &mut Defender::Fire, k * RANGED_ATTACK_POWER).0
        })
        .expect("enough creep fire reaches a WORK part");
    let mut s = Siege::new(world(), Hull::of(&p));
    let (_, turns) = stay_on(&mut s, &mut Defender::Fire, k * RANGED_ATTACK_POWER);
    let leave = turns
        .iter()
        .find(|t| t.judgment.verdict != Verdict::Stay)
        .expect("it leaves");
    assert_eq!(leave.judgment.verdict, Verdict::Leave(Why::Survival));
    assert!(leave.whole && leave.judgment.tough > 0, "{leave:?}");
    assert!(leave.judgment.extra > 0, "{leave:?}");
}

/// Strikes on a rampart a power creep's `PWR_FORTIFY` covers take nothing off (V519): the breaker
/// leaves on the tick its strikes have stalled for `breaker.payoff_ticks`, and not before. On a
/// rampart that takes its strikes, it never leaves before the target falls.
#[test]
fn a_fortified_rampart_stalls_its_strikes() {
    let cfg = config();
    let build = |w: &mut World| {
        w.add(S::Spawn, tile(25, 40), SPAWN_HITS);
        w.add(S::Rampart, tile(25, 40), 50_000);
    };
    let rampart = Known {
        tile: tile(25, 40),
        kind: S::Rampart,
    };
    let mut s = siege(Hull::new(5, 10, 15, BARE), |w| {
        build(w);
        w.fortified.push(tile(25, 40));
    });
    let mut first = None;
    let left = loop {
        let now = s.now;
        let turn = s.tick(&mut Defender::Fire, 0);
        if first.is_none() && turn.orders.dismantle.is_some_and(|st| st.known == rampart) {
            first = Some(now);
        }
        if turn.judgment.verdict != Verdict::Stay {
            break (now, turn.judgment.verdict);
        }
        assert!(now < 200, "it never left");
    };
    let first = first.expect("it struck the rampart");
    assert_eq!(
        left,
        (
            first + cfg.breaker.payoff_ticks,
            Verdict::Leave(Why::Stalled)
        )
    );
    let mut s = siege(Hull::new(5, 10, 15, BARE), build);
    let fell = besiege_hull(&mut s, &mut Defender::Fire);
    assert!(fell.is_ok(), "{fell:?}");
}

/// [`besiege`] for a siege already built.
fn besiege_hull(s: &mut Siege, d: &mut Defender) -> Result<u32, String> {
    while s.hull.ttl > 0 {
        let now = s.now;
        let turn = s.tick(d, 0);
        if turn.orders.fell.is_some_and(|f| f.target) {
            return Ok(now);
        }
        if let Verdict::Leave(why) = turn.judgment.verdict {
            return Err(format!("tick {now}: left, {why:?}, {:?}", turn.judgment));
        }
    }
    Err("its life ended first".to_string())
}

/// Every tower's repair at least matches its dismantle: nothing bounds the fall, so it leaves on
/// its first tick.
#[test]
fn a_breaker_the_towers_outrepair_leaves() {
    let repair = tower_amount(TOWER_POWER_REPAIR, u32::from(TOWER_FALLOFF_RANGE));
    assert!(
        DISMANTLE_POWER < repair,
        "one WORK part's dismantle is below the repair"
    );
    let mut s = siege(Hull::new(20, 1, 21, BARE), |w| {
        w.add(S::Spawn, tile(25, 44), SPAWN_HITS);
        w.add(S::Rampart, tile(25, 44), 100_000);
        cap_last(w, 200_000);
        far_tower(w);
    });
    let turn = s.tick(&mut Defender::Fire, 0);
    assert_eq!(turn.judgment.verdict, Verdict::Leave(Why::Outrepaired));
}

/// It leaves when the target cannot fall within its life: it stays with exactly the ticks the
/// rules give the fall, and leaves with one fewer. Those ticks are at least the strikes the spawn
/// takes.
#[test]
fn too_little_life_makes_it_leave() {
    let build = |w: &mut World| {
        w.add(S::Spawn, tile(25, 44), SPAWN_HITS);
    };
    let mut s = siege(Hull::new(1, 1, 2, BARE), build);
    let first = s.tick(&mut Defender::Fire, 0).judgment;
    assert_eq!(first.verdict, Verdict::Stay);
    let to = first.to_objective.expect("weighed");
    assert!(to >= SPAWN_HITS.div_ceil(DISMANTLE_POWER), "{first:?}");
    for (ttl, verdict) in [(to, Verdict::Stay), (to - 1, Verdict::Leave(Why::Life))] {
        let mut hull = Hull::new(1, 1, 2, BARE);
        hull.ttl = ttl;
        let mut s = siege(hull, build);
        assert_eq!(s.tick(&mut Defender::Fire, 0).judgment.verdict, verdict);
    }
}

/// The trail of tiles `tiles`, one a tick, as the survival rules walk it.
fn trail(tiles: &[Tile]) -> Survival {
    let cfg = config();
    let mut w = World::open(tiles[0]);
    w.rescan();
    let hull = Hull::new(1, 1, 1, BARE);
    let br = Breach::default();
    let mut sv = Survival::default();
    for (now, &t) in tiles.iter().enumerate() {
        w.at = t;
        let v = w.view(&[], false);
        sv.judge(&v, &hull.me(), &br, &Orders::default(), now as u32, &cfg);
    }
    sv
}

fn way_out(sv: &Survival) -> Option<Vec<Tile>> {
    sv.way_out().map(|w| w.collect())
}

/// The way out runs back along the trail to the edge tile it entered by, loops cut and the tile it
/// stands on left out; it is unknown when the trail began off an edge or skipped a tile.
#[test]
fn the_way_out_follows_the_trail() {
    let (a, b, c, d, e, f) = (
        tile(25, 49),
        tile(25, 48),
        tile(25, 47),
        tile(26, 46),
        tile(26, 47),
        tile(24, 46),
    );
    assert_eq!(way_out(&trail(&[a])), Some(vec![]));
    assert_eq!(way_out(&trail(&[a, b, b, b])), Some(vec![a]));
    assert_eq!(way_out(&trail(&[a, b, c, d, e])), Some(vec![d, c, b, a]));
    // Back on c: the loop through d and e is cut.
    assert_eq!(way_out(&trail(&[a, b, c, d, e, c])), Some(vec![b, a]));
    assert_eq!(way_out(&trail(&[a, b, c, d, e, c, f])), Some(vec![c, b, a]));
    assert_eq!(way_out(&trail(&[b, c])), None);
    assert_eq!(way_out(&trail(&[a, b, d])), None);
    assert_eq!(way_out(&trail(&[a, b, d, c, b])), None);
}

/// The reserve after a kill is the walk out under every tower's fire, with the margin, plus
/// `breaker.no_regrets_pct` of it: the ticks its fatigue holds it on its tile and the tick it
/// leaves, then each step's ticks back to the tile before the edge (V54, V55). With the reserve
/// above its TOUGH hits it leaves; the way out runs back to the edge tile it entered by.
#[test]
fn the_reserve_is_the_walk_out_under_fire() {
    let cfg = config();
    let (tough, work, moves) = (20, 10, 15);
    let mut s = siege(Hull::new(tough, work, moves, BARE), |w| {
        w.add(S::Extension, tile(25, 44), EXTENSION_HITS);
        far_tower(w);
    });
    let tower_at = tile(25, 10);
    let (fatigue, j) = loop {
        let fatigue = s.hull.fatigue;
        let turn = s.tick(&mut Defender::Fire, 0);
        if turn.orders.fell.is_some_and(|f| f.target) {
            break (fatigue, turn.judgment);
        }
        assert_eq!(turn.judgment.reserve, None, "no reserve before the kill");
        assert!(s.now < 100, "the extension fell");
    };
    let way = way_out(&s.sv).expect("a known way out");
    assert_eq!(way.len(), 4, "the shortest walk back from next to (25, 44)");
    assert_eq!(*way.last().expect("a way"), tile(25, 49));
    for &t in std::iter::once(&s.w.at).chain(&way) {
        assert!(
            t.range(tower_at) >= TOWER_FALLOFF_RANGE,
            "{t:?} in the tower's least fire"
        );
    }
    // Unboosted, the TOUGH parts lose the fire whole.
    let per = (far_fire() * cfg.offense.fire_margin_pct).div_ceil(100);
    let removes = MOVE_POWER * moves;
    let step = ((tough + work) * MOVE_COST_PLAIN).div_ceil(removes).max(1);
    let lead = fatigue.div_ceil(removes) + 1;
    let steps = u32::try_from(way.len() - 1).expect("small");
    // With no plan after the fall, it waits one tick here for the next whole read.
    let waiting = 1;
    let loss = (waiting + lead + steps * step) * per;
    let reserve = (loss * (100 + cfg.breaker.no_regrets_pct)).div_ceil(100);
    assert_eq!(j.reserve, Some(reserve));
    let expected = if j.tough < reserve {
        Verdict::Leave(Why::NoRegrets)
    } else {
        Verdict::Stay
    };
    assert_eq!(j.verdict, expected);
}

/// The world of [`after_a_kill_it_starts_the_next_target_only_with_the_reserve`]: an extension
/// near the edge, a spawn beyond it, one tower beyond `TOWER_FALLOFF_RANGE` of both.
fn two_targets(w: &mut World) {
    w.add(S::Extension, tile(25, 47), EXTENSION_HITS);
    w.add(S::Spawn, tile(25, 43), SPAWN_HITS);
    far_tower(w);
}

/// After its first kill, a breaker starts the next target only with the reserve held back (the
/// user's "Reserve after the kill"): across TOUGH counts, some leave on no regrets after the first
/// kill, and some with more TOUGH destroy the second target too, then walk out along the way out
/// under every tower's fire with their WORK parts whole. Every count that leaves after the first
/// kill (on no regrets, or on survival when the next fight alone is too much) is below every count
/// that destroys both.
#[test]
fn after_a_kill_it_starts_the_next_target_only_with_the_reserve() {
    let boosts = BreakerBoosts {
        tough: Some(R::CatalyzedGhodiumAlkalide),
        work: Some(R::CatalyzedZynthiumAcid),
        moves: None,
    };
    // With no margin and no share above the walk out, the reserve has no slack to hide a tick it
    // leaves out (the kill tick, a tick waiting for the next plan).
    let mut exact = config();
    exact.offense.fire_margin_pct = 100;
    exact.breaker.no_regrets_pct = 0;
    for cfg in [config(), exact] {
        let (margin, pct) = (cfg.offense.fire_margin_pct, cfg.breaker.no_regrets_pct);
        let mut no_regrets = Vec::new();
        let mut stopped = Vec::new();
        let mut both = Vec::new();
        for tough in 1..=15 {
            let mut s = siege(Hull::new(tough, 10, tough + 10, boosts), two_targets);
            s.cfg = cfg;
            let mut left = None;
            while s.hull.ttl > 0 {
                let turn = s.tick(&mut Defender::Fire, 0);
                assert!(
                    turn.whole,
                    "{margin}%, {pct}%, {tough} TOUGH: a WORK part hit while it stayed"
                );
                if let Verdict::Leave(why) = turn.judgment.verdict {
                    left = Some((why, s.sv.kills()));
                    break;
                }
                if turn.orders.state == State::Done {
                    break;
                }
            }
            match left {
                Some((Why::NoRegrets, 1)) => {
                    no_regrets.push(tough);
                    stopped.push(tough);
                }
                // The next fight alone is past its TOUGH hits: rule 4 before the reserve.
                Some((Why::Survival, 1)) => stopped.push(tough),
                Some((Why::Survival, 0)) => {}
                _ if s.sv.kills() == 2 => {
                    assert!(
                        s.walk_out(),
                        "{margin}%, {pct}%, {tough} TOUGH: a WORK part hit on the way out"
                    );
                    both.push(tough);
                }
                other => panic!(
                    "{margin}%, {pct}%, {tough} TOUGH: {other:?} after {} kills",
                    s.sv.kills()
                ),
            }
        }
        assert!(
            !no_regrets.is_empty(),
            "{margin}%, {pct}%: none left on no regrets"
        );
        assert!(
            !both.is_empty(),
            "{margin}%, {pct}%: none destroyed both targets"
        );
        assert!(
            stopped.iter().max() < both.iter().min(),
            "{margin}%, {pct}%: {stopped:?} {both:?}"
        );
    }
}

/// What each tick judges, from the same state: a breaker with more hits or more life never leaves
/// where it stays; and a read that lacks what must fall out of reach (its hits then taken as
/// repaired by every tower since the last read) never stays where the read that holds it leaves.
/// Played in random sieges with random creep fire, so both verdicts come up.
#[test]
fn more_hits_life_or_a_fresh_read_never_turn_a_stay_into_a_leave() {
    let cfg = config();
    let mut rng = Rng(0x5eed_5a5e_0002);
    let (mut stays, mut leaves) = (0, 0);
    for case in 0..80u64 {
        let seed = rng.next();
        let w = random_world(&mut Rng(seed));
        let Some(p) = plan_for(&w, &cfg) else {
            continue;
        };
        let mut s = Siege::new(random_world(&mut Rng(seed)), Hull::of(&p));
        let mut d = Defender::Random(Rng(0xd1ce_1000 + case));
        let creep = rng.below(4) as u32 * 5 * RANGED_ATTACK_POWER;
        for _ in 0..300 {
            if s.hull.ttl == 0 {
                break;
            }
            let turn = s.tick_with(&mut d, creep, |v, br, o, sv, me, now| {
                let judge =
                    |v: &View<'_>, me: &Breaker| sv.clone().judge(v, me, br, o, now, &cfg).verdict;
                let base = judge(v, me);
                let max = me.parts * BODYPART_HITS;
                for more in [
                    Breaker {
                        hits: (me.hits + 1).min(max),
                        ..*me
                    },
                    Breaker {
                        hits: (me.hits + 3 * BODYPART_HITS).min(max),
                        ..*me
                    },
                    Breaker {
                        ticks_to_live: me.ticks_to_live + 1,
                        ..*me
                    },
                ] {
                    if base == Verdict::Stay {
                        assert_eq!(judge(v, &more), Verdict::Stay, "{more:?} against {me:?}");
                    }
                }
                if !v.whole {
                    let stale: Vec<Building> = v
                        .buildings
                        .iter()
                        .filter(|b| br.keep().contains(&Known::of(b)))
                        .copied()
                        .collect();
                    let sv_stale = judge(
                        &View {
                            buildings: &stale,
                            ..*v
                        },
                        me,
                    );
                    if base != Verdict::Stay {
                        assert_ne!(sv_stale, Verdict::Stay, "a stale read stays");
                    }
                }
            });
            match turn.judgment.verdict {
                Verdict::Stay => stays += 1,
                Verdict::Leave(_) => leaves += 1,
            }
            if turn.orders.fell.is_some_and(|f| f.target) || s.hull.hits == 0 {
                break;
            }
        }
    }
    assert!(
        stays > 100 && leaves > 100,
        "{stays} stays and {leaves} leaves"
    );
}

/// The same siege judges the same, tick for tick.
#[test]
fn the_same_siege_judges_the_same() {
    let cfg = config();
    let mut rng = Rng(0x5eed_5a5e_0003);
    let mut played = 0;
    while played < 3 {
        let seed = rng.next();
        let Some(p) = plan_for(&random_world(&mut Rng(seed)), &cfg) else {
            continue;
        };
        let run = || {
            let mut s = Siege::new(random_world(&mut Rng(seed)), Hull::of(&p));
            let mut d = Defender::Random(Rng(seed ^ 0xd1ce));
            (0..200)
                .map(|_| s.tick(&mut d, RANGED_ATTACK_POWER))
                .collect::<Vec<Turn>>()
        };
        assert_eq!(run(), run());
        played += 1;
    }
}

/// The read the rules need holds what must fall, then what else the breach names, each once.
#[test]
fn the_read_holds_what_must_fall() {
    let mut s = siege(Hull::new(5, 10, 15, BARE), |w| {
        for x in 1..ROOM_SIZE - 1 {
            if x != 25 {
                w.add(S::Wall, tile(x, 44), 3_000_000);
            }
        }
        w.add(S::Rampart, tile(25, 44), 10_000);
        w.add(S::Spawn, tile(25, 38), SPAWN_HITS);
        w.add(S::Rampart, tile(25, 38), 10_000);
    });
    for _ in 0..6 {
        s.tick(&mut Defender::Fire, 0);
        let read: Vec<Known> = to_read(&s.br).collect();
        let falls = s.br.falls();
        assert_eq!(falls.len(), 3);
        assert_eq!(&read[..falls.len()], falls);
        for k in s.br.keep() {
            assert_eq!(read.iter().filter(|r| *r == k).count(), 1, "{k:?} once");
        }
    }
}

/// A tick the rules miss shows no fire seen on the next: the hits lost over two ticks of the
/// towers' fire are not one tick's.
#[test]
fn a_missed_tick_is_not_fire_seen() {
    let boosts = BreakerBoosts {
        tough: Some(R::CatalyzedGhodiumAlkalide),
        ..BARE
    };
    let mut s = siege(Hull::new(20, 10, 20, boosts), |w| {
        w.add(S::Spawn, tile(25, 45), SPAWN_HITS);
        far_tower(w);
    });
    let margined = (far_fire() * config().offense.fire_margin_pct).div_ceil(100);
    assert!(
        2 * far_fire() > margined,
        "two ticks' fire would pass for unseen fire"
    );
    assert_eq!(
        s.tick(&mut Defender::Fire, 0).judgment.verdict,
        Verdict::Stay
    );
    s.skip(&mut Defender::Fire);
    let j = s.tick(&mut Defender::Fire, 0).judgment;
    assert_eq!((j.extra, j.verdict), (0, Verdict::Stay));
}

/// A tower the read shows dry counts as armed, since its owner can refill it at any tick: the
/// rules judge it as they judge the same tower full.
#[test]
fn a_dry_tower_counts_as_armed() {
    let spawn = |w: &mut World| {
        w.add(S::Spawn, tile(25, 40), SPAWN_HITS);
    };
    let mut dry = siege(Hull::new(20, 10, 30, BARE), |w| {
        spawn(w);
        w.add(S::Tower, tile(25, 10), TOWER_HITS);
    });
    let mut full = siege(Hull::new(20, 10, 30, BARE), |w| {
        spawn(w);
        far_tower(w);
    });
    let energy = |s: &Siege| s.w.b.iter().find(|b| b.kind == S::Tower).map(|b| b.energy);
    assert_eq!(energy(&dry), Some(0));
    assert_eq!(energy(&full), Some(TOWER_CAPACITY));
    let d = dry.tick(&mut Defender::Repair, 0).judgment;
    let f = full.tick(&mut Defender::Repair, 0).judgment;
    assert_ne!(d.survival, u32::MAX, "the dry tower's fire counts");
    assert_eq!(d, f);
}

/// Ticks the rules miss do not count toward a stall: the towers' repairs over them met no strike,
/// so the next strike measures from its own read. A breaker whose dismantle just beats the
/// margined repair of one tower keeps taking hits off after a gap long enough that passing the old
/// low would take more than `breaker.payoff_ticks` strikes.
#[test]
fn missed_ticks_do_not_stall() {
    let cfg = config();
    let repair = tower_amount(TOWER_POWER_REPAIR, u32::from(TOWER_FALLOFF_RANGE));
    let margined = (repair * cfg.offense.fire_margin_pct).div_ceil(100);
    let work = margined / DISMANTLE_POWER + 1;
    let net = work * DISMANTLE_POWER - repair;
    // The hits the gap's repairs add take at least `payoff_ticks + 2` strikes to take off.
    let gap = (cfg.breaker.payoff_ticks + 2) * net / repair + 1;
    let boosts = BreakerBoosts {
        tough: Some(R::CatalyzedGhodiumAlkalide),
        ..BARE
    };
    let rampart = 2_000;
    let mut s = siege(Hull::new(15, work, 15 + work, boosts), |w| {
        w.add(S::Extension, tile(25, 46), EXTENSION_HITS);
        w.add(S::Rampart, tile(25, 46), rampart);
        cap_last(w, 50 * rampart);
        far_tower(w);
    });
    let mut strikes = 0;
    while strikes < 3 {
        let t = s.tick(&mut Defender::Repair, 0);
        assert_eq!(t.judgment.verdict, Verdict::Stay, "{:?}", t.judgment);
        if t.orders.dismantle.is_some_and(|st| !st.passing) {
            strikes += 1;
        }
        assert!(s.now < 50, "it reached the rampart");
    }
    for _ in 0..gap {
        s.skip(&mut Defender::Repair);
    }
    for _ in 0..2 * cfg.breaker.payoff_ticks {
        let t = s.tick(&mut Defender::Repair, 0);
        assert_eq!(t.judgment.verdict, Verdict::Stay, "{:?}", t.judgment);
        assert!(t.orders.dismantle.is_some_and(|st| !st.passing));
    }
}

/// After a kill, a next target with a structure no read has held cannot be weighed, so it does not
/// start: the breaker leaves on no regrets, where the same tick with that structure read stays.
#[test]
fn after_a_kill_an_unread_next_target_does_not_start() {
    let boosts = BreakerBoosts {
        tough: Some(R::CatalyzedGhodiumAlkalide),
        work: Some(R::CatalyzedZynthiumAcid),
        moves: None,
    };
    let mut s = siege(Hull::new(20, 10, 20, boosts), two_targets);
    loop {
        let turn = s.tick(&mut Defender::Fire, 0);
        if turn.orders.fell.is_some_and(|f| f.target) {
            break;
        }
        assert!(s.now < 200, "the extension fell");
    }
    assert!(s.br.wants_whole(), "the next tick plans the next target");
    s.w.fatigue = s.hull.fatigue;
    s.w.dismantle = s.hull.dismantle();
    let r = s.w.read(true, &[]);
    let orders = s.br.tick(&s.w.view(&r, true), &s.cfg.breaker, &mut s.s);
    let aim = s.br.aim().expect("a next target");
    assert_eq!(aim.target.kind, S::Spawn);
    let unread: Vec<Building> = r
        .iter()
        .filter(|b| !s.br.falls().contains(&Known::of(b)))
        .copied()
        .collect();
    let me = s.hull.me();
    let mut twin = s.sv.clone();
    let read = twin.judge(&s.w.view(&r, true), &me, &s.br, &orders, s.now, &s.cfg);
    assert_eq!(read.verdict, Verdict::Stay, "{read:?}");
    let j =
        s.sv.judge(&s.w.view(&unread, true), &me, &s.br, &orders, s.now, &s.cfg);
    assert_eq!(j.verdict, Verdict::Leave(Why::NoRegrets), "{j:?}");
}

/// Only strikes on what must fall count toward a stall: strikes in passing on a structure that
/// takes nothing off (as one the towers out-repair) never make the breaker leave, while the same
/// strikes on what must fall do after `breaker.payoff_ticks`.
#[test]
fn strikes_in_passing_never_stall() {
    use super::breaker_breach::Strike;
    let cfg = config();
    let mut w = World::open(tile(25, 49));
    let k = w.add(S::Extension, tile(25, 48), EXTENSION_HITS);
    w.rescan();
    let hull = Hull::new(5, 10, 15, BARE);
    let br = Breach::default();
    for passing in [true, false] {
        let mut sv = Survival::default();
        let mut stalled = None;
        for now in 0..cfg.breaker.payoff_ticks * 3 {
            let read = w.read(true, &[]);
            let v = w.view(&read, false);
            let orders = Orders {
                dismantle: Some(Strike {
                    handle: w.b[0].handle,
                    known: k,
                    passing,
                }),
                ..Orders::default()
            };
            let j = sv.judge(&v, &hull.me(), &br, &orders, now, &cfg);
            if j.verdict != Verdict::Stay && stalled.is_none() {
                stalled = Some((now, j.verdict));
            }
        }
        let expected =
            (!passing).then_some((cfg.breaker.payoff_ticks, Verdict::Leave(Why::Stalled)));
        assert_eq!(stalled, expected, "in passing: {passing}");
    }
}

/// P11.5 (ADR-065): the breaker as the snapshot reads it ([`Breaker::of_body`]). Damage takes the
/// front parts first (V283), so with 50 hits gone the first part has 50 left; a part acts only
/// with hits (V286), but every part except MOVE still weighs (V284). The damage ratio is that of the
/// least boosted TOUGH part with hits, the MOVE boost that of the least boosted MOVE part with
/// hits, and the dismantle each WORK part with hits at its own boost (V316, V537).
#[test]
fn a_body_read_counts_its_live_parts_at_their_worst() {
    let part = |part, boost| BodyPartRead { part, boost };
    let body = [
        part(Part::Tough, Some(R::CatalyzedGhodiumAlkalide)),
        part(Part::Tough, Some(R::GhodiumOxide)),
        part(Part::Work, Some(R::CatalyzedZynthiumAcid)),
        part(Part::Work, None),
        part(Part::Move, Some(R::CatalyzedZynthiumAlkalide)),
        part(Part::Move, Some(R::ZynthiumOxide)),
    ];
    let whole = 6 * BODYPART_HITS;
    let hits = whole - BODYPART_HITS / 2;
    let (b, dismantle) = Breaker::of_body(&body, hits, 1_000);
    assert_eq!(b.hits, hits);
    assert_eq!((b.parts, b.tough, b.weight, b.moves), (6, 2, 4, 2));
    assert_eq!(b.ticks_to_live, 1_000);
    // Both TOUGH parts have hits (the first 50): the worse ratio, GO's, counts.
    assert_eq!(b.ratio, tough_ratio(R::GhodiumOxide).expect("ratio"));
    assert_eq!(
        b.fatigue_mult,
        multiplier(Part::Move, R::ZynthiumOxide).expect("MOVE boost")
    );
    assert_eq!(
        dismantle,
        DISMANTLE_POWER * dismantle_multiplier(R::CatalyzedZynthiumAcid).expect("WORK boost")
            + DISMANTLE_POWER
    );
    assert_eq!(b.tough_left(), hits - 4 * BODYPART_HITS);

    // Whole, the best TOUGH part has hits but the worst ratio counts.
    let (b, _) = Breaker::of_body(&body, whole, 1_000);
    assert_eq!(b.ratio, tough_ratio(R::GhodiumOxide).expect("ratio"));
    // Only the two MOVE parts with hits: nothing to dismantle with, no TOUGH hits, the weight
    // unchanged.
    let (b, dismantle) = Breaker::of_body(&body, 2 * BODYPART_HITS, 1_000);
    assert_eq!(dismantle, 0);
    assert_eq!((b.weight, b.moves, b.tough_left()), (4, 2, 0));
    assert_eq!(
        b.ratio, 100,
        "no TOUGH part with hits reduces anything (V279)"
    );
    // An unboosted body: every multiplier 1.
    let plain = [part(Part::Work, None), part(Part::Move, None)];
    let (b, dismantle) = Breaker::of_body(&plain, 2 * BODYPART_HITS, 1_000);
    assert_eq!(
        (b.fatigue_mult, b.ratio, dismantle),
        (1, 100, DISMANTLE_POWER)
    );
}

/// P11.5 (ADR-065, the combat-math audit): a dead part's boost does not count. With the first
/// TOUGH part (GO, the worse ratio) out of hits, the live XGHO2 part's ratio counts and its whole
/// hits are the TOUGH hits left; with both alive the worse, GO's, counts (V283, V286).
#[test]
fn a_body_read_leaves_out_a_dead_parts_boost() {
    let part = |part, boost| BodyPartRead { part, boost };
    let body = [
        part(Part::Tough, Some(R::GhodiumOxide)),
        part(Part::Tough, Some(R::CatalyzedGhodiumAlkalide)),
        part(Part::Work, Some(R::CatalyzedZynthiumAcid)),
        part(Part::Move, Some(R::CatalyzedZynthiumAlkalide)),
    ];
    assert!(
        tough_ratio(R::GhodiumOxide).expect("ratio")
            > tough_ratio(R::CatalyzedGhodiumAlkalide).expect("ratio"),
        "GO is the worse TOUGH boost"
    );
    let (b, _) = Breaker::of_body(&body, 3 * BODYPART_HITS, 1_000);
    assert_eq!(
        b.ratio,
        tough_ratio(R::CatalyzedGhodiumAlkalide).expect("ratio")
    );
    assert_eq!(b.tough_left(), BODYPART_HITS);
    let (b, _) = Breaker::of_body(&body, 4 * BODYPART_HITS, 1_000);
    assert_eq!(b.ratio, tough_ratio(R::GhodiumOxide).expect("ratio"));
    assert_eq!(b.tough_left(), 2 * BODYPART_HITS);
}
