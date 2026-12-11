//! Tests of a squad's strike across a tick with no read of its target room (the P12 hot-path
//! review's medium). The snapshot keeps its handles from tick to tick, as the wasm glue's does: a
//! structure missing from one pass loses its handle and comes back under a new one
//! (`snapshot::intern`). A duo rebuilt from its names strikes another player's spawn, both
//! members stand outside the room for a tick, and the strike must go on without a fall, a
//! destroyed count, or a second `Strikes` line; the real fall is logged once. Expected damage
//! comes from `ATTACK_POWER` and the spawn's hits from `SPAWN_HITS`.

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    ATTACK_POWER, CREEP_LIFE_TIME, Part, Position, ROOM_AREA, RoomCoordinate, RoomName, SPAWN_HITS,
    StructureType,
};

use super::allies::Allies;
use super::budget::OffenseBudget;
use super::sortie::Phase;
use super::sorties::{SortieEvent, Sorties};
use super::targets::{TargetHome, Targets};
use crate::config::{
    BREAKER_MMO, Config, MMO, MOVEMENT_MMO, OFFENSE_MMO, OffenseConfig, SCOUT_MMO, SPAWN_MMO,
};
use crate::economy::Labs;
use crate::expansion::{Atlas, RoomIntel};
use crate::intents::{ActLog, CreepIntent, IntentBuffer, Outcome};
use crate::movement::{Footprint, Movement, Tile};
use crate::scheduler::Commit;
use crate::signing::RecordLoad;
use crate::snapshot::{
    BodyPartRead, BodyRead, Controller, CreepRow, ObjectKey, ObjectKind, ObjectRow, ObjectStatic,
    RoomStatus, Snapshot, SortieRead, TickContext,
};
use crate::spawning::{Identity, Role, Spawner};

const HOME: &str = "E2N2";
const TARGET: &str = "E3N2";
/// The target's spawn, with no rampart on it and no tower in the room.
const SPAWN: (u8, u8) = (25, 25);
const SPAWN_KEY: u128 = 500;
const ATTACKER_KEY: u128 = 900;
const HEALER_KEY: u128 = 901;
const LEVEL: u8 = 8;
/// The attacker's ATTACK parts.
const ATTACKS: usize = 3;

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

fn parts(runs: &[(Part, usize)]) -> Vec<BodyPartRead> {
    runs.iter()
        .flat_map(|&(part, n)| std::iter::repeat_n(BodyPartRead { part, boost: None }, n))
        .collect()
}

/// The duo next to the spawn, the spawn's hits, and the snapshot kept between ticks.
struct World {
    time: u32,
    atlas: Atlas,
    allies: Allies,
    targets: Targets,
    budget: OffenseBudget,
    sorties: Sorties,
    movement: Movement,
    buffer: IntentBuffer,
    labs: Labs,
    config: Config,
    snap: Snapshot,
    /// The attacker's and the healer's positions; the engine model does not move them.
    members: [Position; 2],
    attacker: Vec<BodyPartRead>,
    healer: Vec<BodyPartRead>,
    /// The spawn's hits, while it stands.
    spawn: Option<u32>,
    /// What the last tick's `Sorties::reads` asked of the target room: whole, and the ids.
    read: Option<(bool, Vec<ObjectKey>)>,
    /// Each tick's events, with the tick.
    events: Vec<(u32, SortieEvent)>,
    /// The ticks the attacker's `attack` hit the spawn.
    attacks: Vec<u32>,
}

impl World {
    fn new(time: u32) -> Self {
        let target = room(TARGET);
        let mut atlas = Atlas::default();
        let mut e = RoomIntel::new(target, time);
        e.known = true;
        e.controller = Controller::Foreign { level: 5 };
        e.controller_tile = Tile::new(10, 10);
        e.sources = [Tile::new(40, 40), None, None, None];
        e.user = atlas.intern("bob");
        e.towers = 0;
        atlas.put(e);
        let mut allies = Allies::default();
        allies.loaded(RecordLoad::Empty).expect("empty");
        let config = Config {
            offense: OffenseConfig {
                enabled: true,
                ..OFFENSE_MMO
            },
            ..MMO.config
        };
        let mut targets = Targets::default();
        let homes = [TargetHome {
            room: room(HOME),
            level: LEVEL,
            status: RoomStatus::Normal,
        }];
        targets.rank(&atlas, 1, &homes, &allies, time, &config.offense);
        Self {
            time,
            atlas,
            allies,
            targets,
            budget: OffenseBudget::default(),
            sorties: Sorties::default(),
            movement: Movement::default(),
            buffer: IntentBuffer::default(),
            labs: Labs::default(),
            config,
            snap: Snapshot::default(),
            members: [pos(target, 25, 24), pos(target, 25, 23)],
            attacker: parts(&[(Part::Attack, ATTACKS), (Part::Move, ATTACKS)]),
            healer: parts(&[(Part::Heal, 2), (Part::Move, 2)]),
            spawn: Some(SPAWN_HITS),
            read: None,
            events: Vec::new(),
            attacks: Vec::new(),
        }
    }

    /// This tick's pass over the kept snapshot: the home, the target room only while a member
    /// stands in it and as the last tick's reads asked (on a read that is not whole, only what it
    /// named by id), and the duo.
    fn fill(&self, snap: &mut Snapshot) {
        let home = room(HOME);
        let target = room(TARGET);
        snap.begin(TickContext::from_raw(self.time, 20, 500.0, 10_000));
        snap.rooms.push(home, Controller::Mine { level: LEVEL });
        let inside = self.members.iter().any(|p| p.room_name() == target);
        if inside && let Some((whole, ids)) = &self.read {
            let row = snap.rooms.push(target, Controller::Foreign { level: 5 });
            let holder = snap.rooms.intern_user(String::from("bob"));
            snap.rooms.set_sortie(
                row,
                SortieRead {
                    read: true,
                    whole: *whole,
                    holder,
                    safe_mode: 0,
                    power_creeps: false,
                },
            );
            let named = *whole || ids.contains(&ObjectKey(SPAWN_KEY));
            if let Some(hits) = self.spawn.filter(|_| named) {
                snap.objects
                    .push(
                        ObjectKey(SPAWN_KEY),
                        || {
                            Ok(ObjectStatic {
                                kind: ObjectKind::Hostile(StructureType::Spawn),
                                pos: pos(target, SPAWN.0, SPAWN.1),
                            })
                        },
                        ObjectRow {
                            amount: 0,
                            total: SPAWN_HITS,
                            hits,
                        },
                    )
                    .expect("spawn");
            }
        }
        for (k, (key, role, body)) in [
            (ATTACKER_KEY, Role::Attacker, &self.attacker),
            (HEALER_KEY, Role::Healer, &self.healer),
        ]
        .into_iter()
        .enumerate()
        {
            let identity = Identity {
                role,
                home,
                remote: Some(target),
                serial: u64::try_from(k).expect("small") + 1,
            };
            let row = CreepRow {
                pos: self.members[k],
                my: true,
                spawning: false,
                fatigue: 0,
            };
            snap.creeps
                .push_named(ObjectKey(key), row, || Some(identity))
                .expect("member");
            let r = snap.creeps.len() - 1;
            snap.creeps.set_body(r, BodyRead::of(body).expect("body"));
            let whole = u32::try_from(body.len()).expect("small") * BODYPART_HITS;
            snap.creeps.set_own_hits(r, whole, whole);
            snap.creeps.set_death(r, self.time + CREEP_LIFE_TIME);
        }
        snap.finish();
    }

    /// One tick: the pass, the movement's reads (plains, the spawn's tile blocked while it
    /// stands), the sorties' plan, work, judgment and reads, then the engine: each `attack` on the
    /// spawn takes `ATTACK_POWER` a part; the members stay where they are.
    fn tick(&mut self) {
        let mut snap = std::mem::take(&mut self.snap);
        self.fill(&mut snap);
        let ocfg = self.config.offense;
        let mcfg = MOVEMENT_MMO;
        let target = room(TARGET);
        self.budget.begin(&snap, None, &ocfg);
        self.sorties.begin(&snap, &ocfg);
        self.movement.begin(&snap, &mcfg);
        let blocked: Vec<(Tile, Footprint)> = self
            .spawn
            .map(|_| {
                (
                    Tile::new(SPAWN.0, SPAWN.1).expect("tile"),
                    Footprint::Blocked,
                )
            })
            .into_iter()
            .collect();
        let mut rooms = Vec::new();
        self.movement.first_reads(&mcfg, &mut rooms);
        for &r in &rooms {
            assert!(self.movement.set_terrain(r, &[0u8; ROOM_AREA]));
            self.movement.set_statics(r, []);
            let objects = if r == target {
                blocked.clone()
            } else {
                Vec::new()
            };
            self.movement.set_objects(r, objects);
        }
        self.movement.rescans(&mcfg, &mut rooms);
        for &r in &rooms {
            let objects = if r == target {
                blocked.clone()
            } else {
                Vec::new()
            };
            self.movement.set_objects(r, objects);
        }
        let mut spawner = Spawner::default();
        spawner.begin(&snap, &SPAWN_MMO);
        self.sorties.plan(
            &snap,
            &mut self.budget,
            &self.atlas,
            &self.allies,
            &self.labs,
            &mut spawner,
            true,
            true,
            &ocfg,
        );
        self.buffer.begin(&snap);
        let mut commit = Commit::default();
        for unit in 0..self.sorties.units() {
            self.sorties
                .work(
                    unit,
                    &snap,
                    &mut self.movement,
                    &mut self.buffer,
                    &self.labs,
                    true,
                    true,
                    &self.config,
                    &mcfg,
                    &mut commit,
                )
                .expect("work");
        }
        for unit in 0..self.sorties.units() {
            self.sorties
                .judge(
                    unit,
                    &snap,
                    &self.atlas,
                    &self.targets,
                    &mut self.movement,
                    &ocfg,
                    &BREAKER_MMO,
                    &SCOUT_MMO,
                    &mcfg,
                    &mut commit,
                )
                .expect("judge");
        }
        self.events
            .extend(self.sorties.events().iter().map(|e| (self.time, *e)));
        let reads = self.sorties.reads(&ocfg).to_vec();
        self.read = reads.iter().find(|r| r.0 == target).map(|&(_, whole)| {
            let ids = self
                .sorties
                .read_ids()
                .iter()
                .filter(|(r, _)| *r == target)
                .map(|&(_, k)| k)
                .collect();
            (whole, ids)
        });
        // The engine.
        let mut issued = Vec::new();
        let mut act = ActLog::default();
        self.buffer.issue(&mut act, |issue| {
            issued.push(issue.intent);
            Some(Outcome::Ok)
        });
        for intent in issued {
            match intent {
                CreepIntent::Attack { target } => {
                    assert_eq!(
                        snap.objects.key_of(target),
                        Some(ObjectKey(SPAWN_KEY)),
                        "an attack on this tick's handle of the spawn"
                    );
                    let hits = self.spawn.expect("an attack hits the standing spawn");
                    let damage = ATTACK_POWER * u32::try_from(ATTACKS).expect("small");
                    self.spawn = hits.checked_sub(damage).filter(|&h| h > 0);
                    self.attacks.push(self.time);
                }
                CreepIntent::Heal { .. }
                | CreepIntent::RangedHeal { .. }
                | CreepIntent::Move { .. }
                | CreepIntent::MoveToward { .. } => {}
                other => panic!("a duo orders only attack, heal and moves: {other:?}"),
            }
        }
        self.snap = snap;
        self.time += 1;
    }

    fn strikes(&self) -> usize {
        self.events
            .iter()
            .filter(|(_, e)| matches!(e, SortieEvent::Strikes { .. }))
            .count()
    }

    fn falls(&self) -> Vec<u32> {
        self.events
            .iter()
            .filter(|(_, e)| matches!(e, SortieEvent::Fell { .. }))
            .map(|&(t, _)| t)
            .collect()
    }
}

/// Both members stand outside the target room for one tick, so it is not read: the spawn's handle
/// lapses and the spawn comes back under a new one. The strike follows it by its id: the next
/// read that is not whole names the spawn, the squad strikes on with no `Fell` and no second
/// `Strikes` line, nothing counts as destroyed, and the real fall is logged once, on the tick
/// after the last attack, with the spawn's tile and kind.
#[test]
fn a_strike_survives_a_tick_with_no_read() {
    let target = room(TARGET);
    let home = room(HOME);
    let mut w = World::new(3_000_000);
    // Rebuilt from the names, read whole, judged, striking.
    while w.attacks.len() < 2 {
        assert!(w.time < 3_000_000 + 20, "no strike: {:?}", w.events);
        w.tick();
    }
    assert_eq!(w.strikes(), 1, "{:?}", w.events);
    assert!(w.events.iter().any(|(_, e)| matches!(
        e,
        SortieEvent::Strikes { kind: StructureType::Spawn, at, breaker: false, .. }
            if *at == Tile::new(SPAWN.0, SPAWN.1).expect("tile")
    )));
    let handle = w
        .sorties
        .list()
        .first()
        .and_then(|s| s.strike)
        .map(|(h, _)| h);
    // The gap: both members one room over for a tick.
    let back = w.members;
    w.members = [pos(home, 48, 24), pos(home, 48, 23)];
    w.tick();
    w.members = back;
    let attacks = w.attacks.len();
    // The tick back in the room is not read either (nothing was asked); the one after reads the
    // spawn by id, under a new handle.
    w.tick();
    let (whole, ids) = w.read.clone().expect("a read asked");
    assert!(!whole, "a partial read");
    assert_eq!(ids, vec![ObjectKey(SPAWN_KEY)], "the struck spawn by id");
    w.tick();
    let s = w.sorties.list().first().expect("the sortie");
    let now = s.strike.map(|(h, _)| h);
    assert!(
        now.is_some() && now != handle,
        "the strike under the new handle"
    );
    // Still fighting (Clear: with no barrier, the spawn is struck as an objective).
    assert_eq!(s.phase, Phase::Clear);
    assert_eq!(s.record.destroyed, 0, "a lapsed handle is no fall");
    assert!(w.falls().is_empty(), "{:?}", w.events);
    assert_eq!(w.strikes(), 1, "no second line for the same spawn");
    // The squad strikes on until the spawn falls.
    while w.spawn.is_some() {
        assert!(w.time < 3_000_000 + 400, "the spawn did not fall");
        w.tick();
    }
    assert!(
        w.attacks.len() > attacks,
        "the strikes went on after the gap"
    );
    let last = *w.attacks.last().expect("attacks");
    w.tick();
    assert_eq!(w.falls(), vec![last + 1], "{:?}", w.events);
    assert!(w.events.iter().any(|(_, e)| matches!(
        e,
        SortieEvent::Fell { kind: StructureType::Spawn, at, .. }
            if *at == Tile::new(SPAWN.0, SPAWN.1).expect("tile")
    )));
    let s = w.sorties.list().first().expect("the sortie");
    assert_eq!(s.record.destroyed, 1);
    assert_eq!(w.strikes(), 1);
    // Every attack took `ATTACK_POWER` a part: the spawn's hits in whole strikes.
    let per = ATTACK_POWER * u32::try_from(ATTACKS).expect("small");
    assert_eq!(
        u32::try_from(w.attacks.len()).expect("small"),
        SPAWN_HITS.div_ceil(per)
    );
    let _ = target;
}
