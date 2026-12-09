//! Tests of target selection and the ally list (P10.2, ADR-054, `offense::targets`,
//! `offense::allies`). Expected values derive from `CONTROLLER_STRUCTURES` and `CONSTRUCTION_COST`
//! (the values), `TOWER_POWER_ATTACK`, `HEAL_POWER`, `DISMANTLE_POWER`, `RAMPART_HITS_MAX`,
//! `BODYPART_COST`, `CREEP_LIFE_TIME`, `SOURCE_ENERGY_CAPACITY` and `ENERGY_REGEN_TIME` (the costs),
//! `CONTROLLER_DOWNGRADE` and `CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD` (safe mode's readiness),
//! and the offense config.

use rustedscreep_consts::{
    CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD, CREEP_LIFE_TIME, DISMANTLE_POWER, ENERGY_REGEN_TIME,
    HEAL_POWER, OBSERVER_RANGE, Part, ROOM_SIZE, RoomName, SOURCE_ENERGY_CAPACITY, StructureType,
    TOWER_POWER_ATTACK, controller_downgrade, rampart_hits_max,
};

use super::allies::{self, Allies, AllyError, AllyState, MAX_ALLIES, MAX_NAME};
use super::targets::{
    ECONOMY, Skip, TargetEvent, TargetHome, TargetKind, Targets, judge, open_to, owned_value,
    rampart_cost, rank_key, reserved_value, safe_mode_ready, sortie_end, tower_cost,
};
use crate::config::{OFFENSE_MMO, OffenseConfig};
use crate::expansion::{Atlas, MAX_STRIKES, Reserved, RoomIntel};
use crate::movement::Tile;
use crate::signing::RecordLoad;
use crate::snapshot::{Controller, RoomStatus};
use crate::spawning::room_distance;

const NOW: u32 = 1_000_000;
const HOME: &str = "E5N5";

fn room(name: &str) -> RoomName {
    name.parse().expect("room")
}

fn tile(x: u8, y: u8) -> Tile {
    Tile::new(x, y).expect("tile")
}

fn cfg() -> OffenseConfig {
    OFFENSE_MMO
}

fn homes() -> Vec<TargetHome> {
    vec![TargetHome {
        room: room(HOME),
        level: u8::try_from(OFFENSE_MMO.min_level).expect("level"),
        status: RoomStatus::Normal,
    }]
}

/// A trusted ally list holding `names`.
fn allies(names: &[&str]) -> Allies {
    let mut a = Allies::default();
    a.loaded(RecordLoad::Empty).expect("empty");
    for n in names {
        a.add(n).expect("added");
    }
    a
}

/// A room another player, `owner`, owns at `level`, read at `NOW` with two sources, in `atlas`.
fn owned(atlas: &mut Atlas, name: &str, level: u8, owner: &str) -> RoomIntel {
    let mut e = RoomIntel::new(room(name), NOW);
    e.known = true;
    e.controller = Controller::Foreign { level };
    e.controller_tile = Some(tile(25, 25));
    e.sources = [Some(tile(10, 10)), Some(tile(40, 40)), None, None];
    e.user = atlas.intern(owner);
    e
}

fn put(atlas: &mut Atlas, e: RoomIntel) {
    atlas.put(e);
}

// ---- The ally list ----

#[test]
fn allies_match_whatever_the_letter_case() {
    let mut a = allies(&["Alice"]);
    assert_eq!(a.names(), ["alice"]);
    for n in ["alice", "ALICE", "aLiCe"] {
        assert!(a.spares(n), "{n}");
    }
    assert!(!a.spares("alicia"));
    assert_eq!(a.add("ALICE"), Ok(false), "already there");
    assert_eq!(a.remove("Alice"), Ok(true));
    assert!(!a.spares("alice"));
    assert_eq!(a.remove("alice"), Ok(false));
}

#[test]
fn the_ally_list_fails_closed_until_it_loads() {
    // Before the load: untrusted, edits refused (they would be lost when it loads).
    let mut a = Allies::default();
    assert_eq!(a.state(), AllyState::Loading);
    assert!(!a.trusted());
    assert_eq!(a.add("bob"), Err(AllyError::NotLoaded));
    // An empty segment is an empty, trusted list.
    a.loaded(RecordLoad::Empty).expect("empty");
    assert!(a.trusted() && a.names().is_empty());
    // A record that does not parse is lost: untrusted until an edit confirms the list.
    let mut a = Allies::default();
    assert!(a.loaded(RecordLoad::Payload(b"bob\n\x01\n")).is_err());
    assert_eq!(a.state(), AllyState::Lost);
    assert!(!a.trusted() && !a.take_save(), "nothing written while lost");
    assert_eq!(a.clear(), Ok(0));
    assert!(
        a.trusted() && a.take_save(),
        "the confirmed list is written"
    );
    // Another owner's frame counts as lost too.
    let mut a = Allies::default();
    assert!(a.loaded(RecordLoad::Refused).is_err());
    assert_eq!(a.state(), AllyState::Lost);
    // A segment that could not be read: untrusted for the global, and no edit could be kept.
    let mut a = Allies::default();
    assert!(a.loaded(RecordLoad::Unavailable).is_err());
    assert_eq!(a.add("bob"), Err(AllyError::Unavailable));
    assert!(!a.trusted() && !a.take_save());
}

#[test]
fn the_ally_record_round_trips_and_refuses_bad_lines() {
    let mut a = allies(&["Zed", "alice", "Bob"]);
    assert!(a.take_save());
    assert!(!a.take_save(), "written once");
    let mut out = Vec::new();
    a.payload(&mut out);
    assert_eq!(out, b"alice\nbob\nzed\n");
    let mut b = Allies::default();
    b.loaded(RecordLoad::Payload(&out)).expect("loads");
    assert_eq!(b.names(), a.names());
    assert!(!b.is_dirty(), "a load is not an edit");
    assert_eq!(allies::decode(b""), Ok(Vec::new()));
    assert_eq!(
        allies::decode(b"Bob\nbob\n"),
        Ok(vec![String::from("bob")]),
        "lowercased and each once"
    );
    assert_eq!(
        allies::decode(b"a\n\nb\n"),
        Err(allies::RecordError::Line(2))
    );
    assert_eq!(
        allies::decode(&[0xFF, b'\n']),
        Err(allies::RecordError::NotText)
    );
    let many: String = (0..=MAX_ALLIES).map(|i| format!("p{i}\n")).collect();
    assert_eq!(
        allies::decode(many.as_bytes()),
        Err(allies::RecordError::TooMany)
    );
    // Edits refuse what the record could not hold.
    assert_eq!(a.add(""), Err(AllyError::Empty));
    assert_eq!(a.add("a\nb"), Err(AllyError::Control));
    assert_eq!(a.add(&"x".repeat(MAX_NAME + 1)), Err(AllyError::TooLong));
    assert!(a.add(&"x".repeat(MAX_NAME)).is_ok());
    let mut full = allies(&[]);
    for i in 0..MAX_ALLIES {
        full.add(&format!("p{i}")).expect("room");
    }
    assert_eq!(full.add("one more"), Err(AllyError::Full));
}

// ---- The values and costs ----

/// The build cost of every economy structure the level allows, summed by hand for each level.
///
/// Uses: `CONTROLLER_STRUCTURES`, `CONSTRUCTION_COST`.
#[test]
fn an_owned_rooms_value_is_its_levels_economy_structures() {
    let cost = |t: StructureType| u64::from(t.construction_cost().expect("buildable"));
    let mut last = 0;
    for level in 1..=8u8 {
        let l = u32::from(level);
        let want: u64 = [
            StructureType::Spawn,
            StructureType::Extension,
            StructureType::Link,
            StructureType::Storage,
            StructureType::Terminal,
            StructureType::Container,
            StructureType::Lab,
            StructureType::Factory,
            StructureType::PowerSpawn,
        ]
        .iter()
        .map(|&t| u64::from(t.controller_structures(l)) * cost(t))
        .sum();
        assert_eq!(owned_value(level), want, "level {level}");
        assert!(want >= last, "the value never falls with the level");
        last = want;
    }
    // Defensive and other structures are not economy structures.
    for t in [
        StructureType::Tower,
        StructureType::Rampart,
        StructureType::Wall,
        StructureType::Road,
        StructureType::Observer,
        StructureType::Nuker,
        StructureType::Extractor,
        StructureType::Controller,
    ] {
        assert!(!ECONOMY.contains(&t), "{t:?}");
    }
}

/// ADR-054 amendment 2: a count of what a sortie could strike leaves out a room with nothing
/// left, and changes nothing else: with any count but 0, or with none (an entry of the atlas's
/// older layout), the room's value is still every economy structure its level allows.
#[test]
fn a_room_with_nothing_to_strike_is_left_out() {
    let c = cfg();
    let mut atlas = Atlas::default();
    let level = 5;
    let e = owned(&mut atlas, "E6N5", level, "bob");
    assert_eq!(e.strikes, None, "an entry with no count");
    let judged = |strikes| {
        judge(
            &RoomIntel { strikes, ..e },
            &atlas,
            &homes(),
            &allies(&[]),
            NOW,
            &c,
        )
    };
    let before = judged(None).expect("valued by its level");
    assert_eq!(before.value, owned_value(level));
    for n in [1, MAX_STRIKES] {
        assert_eq!(judged(Some(n)).expect("something to strike"), before);
    }
    assert_eq!(judged(Some(0)), Err(Skip::Empty));
    assert_eq!(Skip::Empty.as_str(), "nothing to strike");
}

/// Uses: `CONSTRUCTION_COST`, `SOURCE_ENERGY_CAPACITY`, `CREEP_LIFE_TIME`, `ENERGY_REGEN_TIME`,
/// `TOWER_POWER_ATTACK`, `HEAL_POWER`, `BODYPART_COST`, `DISMANTLE_POWER`, `RAMPART_HITS_MAX`.
#[test]
fn the_costs_come_from_the_constants() {
    let container = u64::from(
        StructureType::Container
            .construction_cost()
            .expect("container"),
    );
    let life = u64::from(SOURCE_ENERGY_CAPACITY) * u64::from(CREEP_LIFE_TIME)
        / u64::from(ENERGY_REGEN_TIME);
    assert_eq!(reserved_value(2), 2 * (container + life));
    assert_eq!(reserved_value(0), 0);
    // A tower: the HEAL parts (each with a MOVE) that heal its full damage a tick.
    let heals = u64::from(TOWER_POWER_ATTACK.div_ceil(HEAL_POWER));
    assert!(heals * u64::from(HEAL_POWER) >= u64::from(TOWER_POWER_ATTACK));
    assert!((heals - 1) * u64::from(HEAL_POWER) < u64::from(TOWER_POWER_ATTACK));
    assert_eq!(
        tower_cost(),
        heals * u64::from(Part::Heal.cost() + Part::Move.cost())
    );
    // A rampart: WORK parts (each with a MOVE) that dismantle the assumed hits in a creep life,
    // the hits never above the level's own cap.
    let c = cfg();
    let per_part = u64::from(DISMANTLE_POWER) * u64::from(CREEP_LIFE_TIME);
    let pair = u64::from(Part::Work.cost() + Part::Move.cost());
    for level in 1..=8u8 {
        let hits = u64::from(c.rampart_hits.min(rampart_hits_max(u32::from(level))));
        assert_eq!(rampart_cost(level, &c), hits.div_ceil(per_part) * pair);
    }
    assert!(
        rampart_cost(2, &c) < rampart_cost(3, &c),
        "level 2's cap is lower"
    );
    assert_eq!(rampart_cost(8, &c), rampart_cost(3, &c), "the assumed hits");
}

/// `offense.base_cost` and `offense.distance_cost` follow their documented derivations.
///
/// Uses: `SOURCE_ENERGY_CAPACITY`, `ENERGY_REGEN_TIME`, `CREEP_LIFE_TIME`, `ROOM_SIZE`.
#[test]
fn the_cost_defaults_follow_their_derivations() {
    let share =
        2 * SOURCE_ENERGY_CAPACITY / ENERGY_REGEN_TIME * CREEP_LIFE_TIME * OFFENSE_MMO.income_pct
            / 100;
    assert_eq!(OFFENSE_MMO.base_cost, share);
    assert_eq!(
        OFFENSE_MMO.distance_cost,
        2 * OFFENSE_MMO.base_cost * u32::from(ROOM_SIZE) / CREEP_LIFE_TIME
    );
    assert_eq!(OFFENSE_MMO.rampart_hits, rampart_hits_max(3));
}

#[test]
fn a_targets_cost_adds_its_defense_and_distance() {
    let c = cfg();
    let mut atlas = Atlas::default();
    let level = 5;
    let mut e = owned(&mut atlas, "E7N5", level, "bob");
    e.towers = 2;
    e.ramparts = 10;
    e.hostiles = 3;
    let t = judge(&e, &atlas, &homes(), &allies(&[]), NOW, &c).expect("a target");
    let distance = room_distance(room(HOME), room("E7N5"));
    let cost = u64::from(c.base_cost)
        + 2 * tower_cost()
        + 10 * rampart_cost(level, &c)
        + 3 * u64::from(c.creep_cost)
        + u64::from(distance) * u64::from(c.distance_cost);
    assert_eq!(t.cost, cost);
    assert_eq!(t.value, owned_value(level));
    assert_eq!(t.score, t.value * 100 / cost);
    assert_eq!((t.home, t.distance), (room(HOME), distance));
    assert_eq!(t.kind, TargetKind::Owned { level });
    // A reserved room is worth its sources, and its cost has no rampart term.
    let mut r = RoomIntel::new(room("E5N7"), NOW);
    r.known = true;
    r.controller = Controller::Neutral;
    r.reserved = Reserved::Other { until: NOW + 100 };
    r.sources = [Some(tile(10, 10)), None, None, None];
    r.user = atlas.intern("bob");
    let t = judge(&r, &atlas, &homes(), &allies(&[]), NOW, &c).expect("a target");
    assert_eq!(t.value, reserved_value(1));
    assert_eq!(t.kind, TargetKind::Reserved { until: NOW + 100 });
    assert!(!t.safe_ready, "a reserved room has no safe mode");
}

// ---- The checks ----

#[test]
fn every_check_skips_in_its_order() {
    let c = cfg();
    let h = homes();
    let friends = allies(&["Alice"]);
    let mut atlas = Atlas::default();
    let base = owned(&mut atlas, "E6N5", 4, "bob");
    let judge_one = |e: &RoomIntel, atlas: &Atlas, homes: &[TargetHome]| {
        judge(e, atlas, homes, &friends, NOW, &c).map(|t| t.room)
    };
    assert_eq!(judge_one(&base, &atlas, &h), Ok(room("E6N5")));
    // Each check before `Empty` comes with a count of 0 too, so each is shown to win over it (the
    // combat-math audit).
    let cases: Vec<(RoomIntel, Skip)> = vec![
        (
            RoomIntel {
                known: false,
                unreachable: true,
                strikes: Some(0),
                ..base
            },
            Skip::Unknown,
        ),
        (
            RoomIntel {
                unreachable: true,
                safe_until: NOW + 1,
                strikes: Some(0),
                ..base
            },
            Skip::Unreachable,
        ),
        (
            RoomIntel {
                controller: Controller::Neutral,
                strikes: Some(0),
                ..base
            },
            Skip::NotHeld,
        ),
        (
            RoomIntel {
                controller: Controller::Mine { level: 4 },
                strikes: Some(0),
                ..base
            },
            Skip::NotHeld,
        ),
        (
            RoomIntel {
                controller: Controller::Neutral,
                reserved: Reserved::Other { until: NOW },
                strikes: Some(0),
                ..base
            },
            Skip::NotHeld,
        ),
        (
            RoomIntel {
                controller: Controller::Neutral,
                reserved: Reserved::Mine { until: NOW + 100 },
                strikes: Some(0),
                ..base
            },
            Skip::NotHeld,
        ),
        (
            RoomIntel {
                core: Some(0),
                strikes: Some(0),
                ..base
            },
            Skip::Invader,
        ),
        // ADR-054 amendment 2: a room a sortie cleared, whose controller still has its level.
        (
            RoomIntel {
                strikes: Some(0),
                user: None,
                ..base
            },
            Skip::Empty,
        ),
        (
            RoomIntel {
                user: None,
                status: RoomStatus::Novice,
                ..base
            },
            Skip::Unnamed,
        ),
        (
            // An id this atlas does not hold (another atlas's) names no one here.
            RoomIntel {
                user: atlas.clone().intern("ALICE"),
                ..base
            },
            Skip::Unnamed,
        ),
        (
            RoomIntel {
                status: RoomStatus::Novice,
                ..base
            },
            Skip::Protected,
        ),
        (
            RoomIntel {
                status: RoomStatus::Respawn,
                ..base
            },
            Skip::Protected,
        ),
        (
            RoomIntel {
                status: RoomStatus::Closed,
                ..base
            },
            Skip::Protected,
        ),
        (
            RoomIntel {
                safe_until: NOW + 1,
                ..base
            },
            Skip::SafeMode,
        ),
    ];
    for (i, (e, why)) in cases.iter().enumerate() {
        assert_eq!(judge_one(e, &atlas, &h), Err(*why), "case {i}");
    }
    // The ally check, with the name in this atlas: whatever the letter case.
    let mut named = atlas.clone();
    let ally = RoomIntel {
        user: named.intern("ALICE"),
        status: RoomStatus::Novice,
        safe_until: NOW + 1,
        ..base
    };
    assert_eq!(judge_one(&ally, &named, &h), Err(Skip::Ally));
    // A safe mode that ended at `NOW` holds no more.
    let ended = RoomIntel {
        safe_until: NOW,
        ..base
    };
    assert!(judge_one(&ended, &atlas, &h).is_ok());
    // Homes: none at `offense.min_level`, or none of the room's status, funds nothing.
    let low = [TargetHome {
        level: h[0].level - 1,
        ..h[0]
    }];
    assert_eq!(judge_one(&base, &atlas, &low), Err(Skip::NoHome));
    let novice = [TargetHome {
        status: RoomStatus::Novice,
        ..h[0]
    }];
    assert_eq!(judge_one(&base, &atlas, &novice), Err(Skip::NoHome));
    // Distance: exactly `offense.max_distance` is in reach, one more is not.
    let reach = i32::try_from(c.max_distance).expect("small");
    let edge = room(HOME).checked_add((reach, 0)).expect("room");
    let past = room(HOME).checked_add((reach + 1, 0)).expect("room");
    let at_edge = RoomIntel { room: edge, ..base };
    let beyond = RoomIntel { room: past, ..base };
    assert!(judge_one(&at_edge, &atlas, &h).is_ok());
    assert_eq!(judge_one(&beyond, &atlas, &h), Err(Skip::Far));
    // The nearest home funds it.
    let near = room("E8N5");
    let two = [h[0], TargetHome { room: near, ..h[0] }];
    let t = judge(&beyond, &atlas, &two, &friends, NOW, &c).expect("in reach of the second");
    assert_eq!(t.home, near);
    assert_eq!(t.distance, room_distance(near, past));
}

/// Uses: `CONTROLLER_DOWNGRADE`, `CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD` (V325).
#[test]
fn safe_mode_readiness_follows_the_activation_checks() {
    let mut atlas = Atlas::default();
    let level = 6;
    let ready = RoomIntel {
        safe_charges: 1,
        ..owned(&mut atlas, "E6N5", level, "bob")
    };
    assert!(
        safe_mode_ready(&ready, NOW),
        "a charge, no cooldown, no timer read"
    );
    assert!(!safe_mode_ready(
        &RoomIntel {
            safe_charges: 0,
            ..ready
        },
        NOW
    ));
    // A cooldown or a blocked upgrade ending at C: ready by a horizon at C or later (one tick
    // early for a cooldown, V338, the cautious side).
    let cooling = RoomIntel {
        safe_blocked_until: NOW + 10,
        ..ready
    };
    assert!(!safe_mode_ready(&cooling, NOW + 9));
    assert!(safe_mode_ready(&cooling, NOW + 10));
    // The downgrade floor: ticks < CONTROLLER_DOWNGRADE[level]/2 - threshold refuses (V325).
    let full = controller_downgrade(level).expect("level");
    let floor = (full - 2 * CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD).div_ceil(2);
    let at = |ticks: u32| RoomIntel {
        downgrade_at: NOW + ticks,
        ..ready
    };
    assert!(safe_mode_ready(&at(floor), NOW));
    assert!(!safe_mode_ready(&at(floor - 1), NOW));
    // Only an owned room has a safe mode.
    let reserved = RoomIntel {
        controller: Controller::Neutral,
        reserved: Reserved::Other { until: NOW + 100 },
        ..ready
    };
    assert!(!safe_mode_ready(&reserved, NOW));
}

/// An owner who upgrades refills the timer (V189), so a read with a full timer stays ready however
/// old it is; the combat-math audit's case at RCL4, one tick past where a count from the read
/// would have fallen below the floor.
///
/// Uses: `CONTROLLER_DOWNGRADE`, `CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD`.
#[test]
fn an_active_owners_downgrade_timer_does_not_lapse_with_age() {
    let mut atlas = Atlas::default();
    let level = 4;
    let full = controller_downgrade(level).expect("level");
    let floor = (full - 2 * CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD).div_ceil(2);
    let e = RoomIntel {
        safe_charges: 1,
        downgrade_at: NOW + full,
        ..owned(&mut atlas, "E6N5", level, "bob")
    };
    assert!(safe_mode_ready(&e, NOW + full - floor + 1));
    assert!(safe_mode_ready(&e, NOW + 10 * full));
}

/// Level 2 has no floor: CONTROLLER_DOWNGRADE[2] / 2 equals the threshold, so any timer passes;
/// level 8's floor follows its own timer.
///
/// Uses: `CONTROLLER_DOWNGRADE`, `CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD`.
#[test]
fn level_two_has_no_downgrade_floor() {
    let two = controller_downgrade(2).expect("level 2");
    assert_eq!(two / 2, CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD);
    assert_eq!(crate::defense::safe_mode::least_downgrade(2), 0);
    let mut atlas = Atlas::default();
    let e = RoomIntel {
        safe_charges: 1,
        downgrade_at: NOW + 1,
        ..owned(&mut atlas, "E6N5", 2, "bob")
    };
    assert!(safe_mode_ready(&e, NOW));
    let eight = controller_downgrade(8).expect("level 8");
    assert_eq!(
        crate::defense::safe_mode::least_downgrade(8),
        (eight - 2 * CONTROLLER_DOWNGRADE_SAFEMODE_THRESHOLD).div_ceil(2)
    );
}

/// A cooldown that ends while a sortie could be there counts: the horizon is the walk there and
/// one creep life.
///
/// Uses: `ROOM_SIZE`, `CREEP_LIFE_TIME`.
#[test]
fn a_cooldown_ending_inside_the_sortie_counts_as_ready() {
    let c = cfg();
    let mut atlas = Atlas::default();
    let room_name = "E6N5";
    let distance = room_distance(room(HOME), room(room_name));
    let end = NOW + distance * u32::from(ROOM_SIZE) + CREEP_LIFE_TIME;
    assert_eq!(sortie_end(NOW, distance), end);
    let base = RoomIntel {
        safe_charges: 1,
        ..owned(&mut atlas, room_name, 6, "bob")
    };
    let judge_ready = |e: &RoomIntel| {
        judge(e, &atlas, &homes(), &allies(&[]), NOW, &c)
            .expect("a target")
            .safe_ready
    };
    for (until, ready) in [(NOW + 1, true), (end, true), (end + 1, false)] {
        let e = RoomIntel {
            safe_blocked_until: until,
            ..base
        };
        assert_eq!(judge_ready(&e), ready, "a cooldown to {until}");
    }
}

// ---- The ranking ----

#[test]
fn ready_rooms_rank_after_every_other_whatever_their_score() {
    let c = cfg();
    let mut atlas = Atlas::default();
    // The richest room could activate safe mode; two poorer ones could not.
    let rich = RoomIntel {
        safe_charges: 3,
        ..owned(&mut atlas, "E6N5", 8, "bob")
    };
    let mid = owned(&mut atlas, "E5N6", 5, "carol");
    let poor = owned(&mut atlas, "E4N5", 3, "dave");
    for e in [rich, mid, poor] {
        put(&mut atlas, e);
    }
    let mut t = Targets::default();
    t.rank(&atlas, 1, &homes(), &allies(&[]), NOW, &c);
    let order: Vec<RoomName> = t.list().iter().map(|t| t.room).collect();
    assert_eq!(order, [room("E5N6"), room("E4N5"), room("E6N5")]);
    assert!(t.list()[0].score > t.list()[1].score);
    assert!(t.list()[2].safe_ready && t.list()[2].score > t.list()[0].score);
}

#[test]
fn the_best_changes_with_a_safe_mode_and_logs_its_drop_once() {
    let c = cfg();
    let h = homes();
    let friends = allies(&[]);
    let mut atlas = Atlas::default();
    let a = owned(&mut atlas, "E6N5", 6, "bob");
    let b = owned(&mut atlas, "E4N5", 4, "carol");
    put(&mut atlas, a);
    put(&mut atlas, b);
    let mut t = Targets::default();
    assert!(t.due(1, &h, &friends, NOW, &c), "never ranked");
    t.rank(&atlas, 1, &h, &friends, NOW, &c);
    assert_eq!(
        t.events(),
        [TargetEvent::Best {
            room: Some(room("E6N5"))
        }]
    );
    assert_eq!(t.best().map(|b| b.room), Some(room("E6N5")));
    // Nothing changed: not due until `offense.score_ticks` passes.
    t.begin();
    assert!(!t.due(1, &h, &friends, NOW + 1, &c));
    assert!(t.due(1, &h, &friends, NOW + c.score_ticks, &c));
    t.rank(&atlas, 1, &h, &friends, NOW + c.score_ticks, &c);
    assert!(t.events().is_empty(), "the same best logs nothing");
    // The best enters safe mode: it is dropped, once, and the next room is the best.
    put(
        &mut atlas,
        RoomIntel {
            safe_until: NOW + 20_000,
            ..a
        },
    );
    t.begin();
    assert!(t.due(2, &h, &friends, NOW + c.score_ticks, &c));
    t.rank(&atlas, 2, &h, &friends, NOW + c.score_ticks, &c);
    assert_eq!(
        t.events(),
        [
            TargetEvent::Dropped {
                room: room("E6N5"),
                why: Skip::SafeMode
            },
            TargetEvent::Best {
                room: Some(room("E4N5"))
            }
        ]
    );
    let skipped: Vec<(Skip, u32)> = t.skips().filter(|&(_, n)| n > 0).collect();
    assert_eq!(skipped, [(Skip::SafeMode, 1)]);
    // The other owner becomes an ally: no target left.
    let mut friends = allies(&["Carol"]);
    friends.add("someone").expect("added");
    t.begin();
    assert!(
        t.due(2, &h, &friends, NOW + c.score_ticks, &c),
        "a new list"
    );
    t.rank(&atlas, 2, &h, &friends, NOW + c.score_ticks, &c);
    assert_eq!(
        t.events(),
        [
            TargetEvent::Dropped {
                room: room("E4N5"),
                why: Skip::Ally
            },
            TargetEvent::Best { room: None }
        ]
    );
    assert!(t.best().is_none());
}

#[test]
fn nothing_is_ranked_until_the_ally_list_is_trusted() {
    let c = cfg();
    let mut atlas = Atlas::default();
    let e = owned(&mut atlas, "E6N5", 6, "bob");
    put(&mut atlas, e);
    let mut loading = Allies::default();
    let mut t = Targets::default();
    t.rank(&atlas, 1, &homes(), &loading, NOW, &c);
    assert!(t.list().is_empty());
    assert_eq!(t.allies(), AllyState::Loading);
    assert!(t.events().is_empty(), "no best before, none now");
    // Untrusted, time changes nothing: no timed rerun.
    assert!(!t.due(1, &homes(), &loading, NOW + 10 * c.score_ticks, &c));
    // Once it loads, the list's revision changes and the ranking is due at once.
    loading.loaded(RecordLoad::Empty).expect("empty");
    assert!(t.due(1, &homes(), &loading, NOW, &c));
    t.rank(&atlas, 1, &homes(), &loading, NOW, &c);
    assert_eq!(t.best().map(|b| b.room), Some(room("E6N5")));
}

/// A seeded run over random atlases: every ranked target passes every check, and the ranking is
/// sorted (ready rooms last, then by score, distance, and name).
#[test]
fn every_ranked_target_passes_the_checks() {
    let c = cfg();
    let h = homes();
    let friends = allies(&["p1", "P3"]);
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let statuses = [
        RoomStatus::Normal,
        RoomStatus::Normal,
        RoomStatus::Novice,
        RoomStatus::Respawn,
        RoomStatus::Closed,
    ];
    // Every check, and the ranking itself, must be exercised by the run.
    let mut ranked = 0usize;
    let mut skips = [0u32; Skip::ALL.len()];
    for _ in 0..50 {
        let mut atlas = Atlas::default();
        for dx in -7i32..=7 {
            for dy in -7i32..=7 {
                let r = room(HOME).checked_add((dx, dy)).expect("room");
                let v = next();
                let mut e = RoomIntel::new(r, NOW - (v % 5000) as u32);
                e.known = v % 11 != 0;
                e.unreachable = v % 13 == 0;
                e.status = statuses[(v >> 8) as usize % statuses.len()];
                e.controller = match (v >> 12) % 4 {
                    0 => Controller::Neutral,
                    1 => Controller::Mine { level: 4 },
                    _ => Controller::Foreign {
                        level: 1 + ((v >> 16) % 8) as u8,
                    },
                };
                e.reserved = match (v >> 20) % 3 {
                    0 => Reserved::None,
                    1 => Reserved::Mine { until: NOW + 100 },
                    _ => Reserved::Other {
                        until: NOW - 50 + ((v >> 24) % 100) as u32,
                    },
                };
                e.core = ((v >> 28) % 9 == 0).then_some(0);
                e.user = match (v >> 32) % 6 {
                    0 => None,
                    k => atlas.intern(&format!("p{k}")),
                };
                e.safe_until = if (v >> 36) % 4 == 0 { NOW + 5 } else { 0 };
                e.safe_charges = ((v >> 40) % 3) as u8;
                e.safe_blocked_until = match (v >> 52) % 3 {
                    0 => 0,
                    1 => NOW + ((v >> 54) % 3000) as u32,
                    _ => NOW + 10_000,
                };
                e.downgrade_at = match (v >> 56) % 3 {
                    0 => 0,
                    _ => e.seen + ((v >> 58) % 200_000) as u32,
                };
                e.towers = ((v >> 44) % 4) as u8;
                e.ramparts = ((v >> 46) % 30) as u8;
                e.hostiles = ((v >> 50) % 5) as u8;
                e.sources = [Some(tile(10, 10)), None, None, None];
                // ADR-054 amendment 2: no count (an older entry), nothing left, or something.
                e.strikes = match (v >> 60) % 4 {
                    0 => None,
                    1 => Some(0),
                    k => Some(k as u8),
                };
                atlas.put(e);
            }
        }
        let mut t = Targets::default();
        t.rank(&atlas, 1, &h, &friends, NOW, &c);
        let skipped: u32 = t.skips().map(|(_, n)| n).sum();
        assert_eq!(skipped as usize + t.list().len(), atlas.len());
        ranked += t.list().len();
        for (i, (_, n)) in t.skips().enumerate() {
            skips[i] += n;
        }
        for target in t.list() {
            let e = atlas.get(target.room).expect("in the atlas");
            let name = atlas.user_name(target.user).expect("named");
            assert!(!friends.spares(name), "{name} is an ally");
            assert_eq!(e.status, RoomStatus::Normal);
            assert!(NOW >= e.safe_until, "no active safe mode");
            assert!(e.known && !e.unreachable && e.core.is_none());
            assert_ne!(e.strikes, Some(0), "something to strike");
            assert!(e.held_by_other(NOW));
            assert!(target.distance <= c.max_distance);
            assert!(target.cost >= 1 && target.score == target.value * 100 / target.cost);
            assert_eq!(
                target.safe_ready,
                safe_mode_ready(e, sortie_end(NOW, target.distance))
            );
        }
        for w in t.list().windows(2) {
            assert!(w[0].safe_ready <= w[1].safe_ready, "ready last");
            assert!(
                w[0].safe_ready != w[1].safe_ready || w[0].towers <= w[1].towers,
                "fewer towers first"
            );
            assert!(rank_key(&w[0]) < rank_key(&w[1]), "sorted");
        }
    }
    assert!(ranked > 0, "some targets");
    for (why, n) in Skip::ALL.iter().zip(skips) {
        // No home is never short with one home at the level and of the normal status.
        assert!(n > 0 || *why == Skip::NoHome, "{why:?} never seen");
    }
}

/// The combat-math audit's case: by the score alone an RCL8 room with every tower its level allows
/// and 100 ramparts outranks an RCL4 room with its one tower; fewer towers rank first.
///
/// Uses: `CONTROLLER_STRUCTURES` (towers by level).
#[test]
fn a_fortress_does_not_outrank_a_weak_room_by_default() {
    let c = cfg();
    let mut atlas = Atlas::default();
    let fortress = RoomIntel {
        towers: u8::try_from(StructureType::Tower.controller_structures(8)).expect("few"),
        ramparts: 100,
        ..owned(&mut atlas, "E6N5", 8, "bob")
    };
    let weak = RoomIntel {
        towers: u8::try_from(StructureType::Tower.controller_structures(4)).expect("few"),
        ramparts: 30,
        ..owned(&mut atlas, "E4N5", 4, "carol")
    };
    let f = judge(&fortress, &atlas, &homes(), &allies(&[]), NOW, &c).expect("a target");
    let w = judge(&weak, &atlas, &homes(), &allies(&[]), NOW, &c).expect("a target");
    assert!(
        f.score > w.score,
        "the score alone would rank the fortress first"
    );
    put(&mut atlas, fortress);
    put(&mut atlas, weak);
    let mut t = Targets::default();
    t.rank(&atlas, 1, &homes(), &allies(&[]), NOW, &c);
    let order: Vec<RoomName> = t.list().iter().map(|t| t.room).collect();
    assert_eq!(order, [room("E4N5"), room("E6N5")]);
}

/// One more tower, rampart, hostile creep, or room of distance raises the cost by exactly its term,
/// and the score never rises.
#[test]
fn the_score_never_rises_with_more_defense_or_distance() {
    let c = cfg();
    let mut atlas = Atlas::default();
    let h = homes();
    let friends = allies(&[]);
    for level in 1..=8u8 {
        let base = owned(&mut atlas, "E6N5", level, "bob");
        let t0 = judge(&base, &atlas, &h, &friends, NOW, &c).expect("a target");
        let more = [
            (RoomIntel { towers: 1, ..base }, tower_cost()),
            (
                RoomIntel {
                    ramparts: 1,
                    ..base
                },
                rampart_cost(level, &c),
            ),
            (
                RoomIntel {
                    hostiles: 1,
                    ..base
                },
                u64::from(c.creep_cost),
            ),
            (
                RoomIntel {
                    room: room("E7N5"),
                    ..base
                },
                u64::from(c.distance_cost),
            ),
        ];
        for (e, term) in more {
            let t1 = judge(&e, &atlas, &h, &friends, NOW, &c).expect("a target");
            assert_eq!(t1.cost, t0.cost + term, "level {level}");
            assert!(t1.score <= t0.score, "level {level}");
        }
    }
}

/// The largest reads and weights the config allows: the cost is the exact sum and the score its
/// ratio, with no overflow.
#[test]
fn the_cost_holds_at_the_largest_reads() {
    let c = OffenseConfig {
        rampart_hits: rampart_hits_max(8),
        base_cost: 1_000_000,
        distance_cost: 100_000,
        creep_cost: 100_000,
        max_distance: OBSERVER_RANGE,
        ..cfg()
    };
    let mut atlas = Atlas::default();
    let far = room(HOME)
        .checked_add((i32::try_from(OBSERVER_RANGE).expect("small"), 0))
        .expect("room");
    let e = RoomIntel {
        room: far,
        towers: u8::MAX,
        ramparts: u8::MAX,
        hostiles: u8::MAX,
        ..owned(&mut atlas, "E6N5", 8, "bob")
    };
    let t = judge(&e, &atlas, &homes(), &allies(&[]), NOW, &c).expect("a target");
    let max = u64::from(u8::MAX);
    let want = 1_000_000
        + max * tower_cost()
        + max * rampart_cost(8, &c)
        + max * 100_000
        + u64::from(OBSERVER_RANGE) * 100_000;
    assert_eq!(t.cost, want);
    assert_eq!(t.score, t.value * 100 / want);
}

#[test]
fn an_allys_reservation_is_spared_and_held_through_its_last_tick() {
    let c = cfg();
    let mut atlas = Atlas::default();
    let mut r = RoomIntel::new(room("E5N6"), NOW);
    r.known = true;
    r.controller = Controller::Neutral;
    r.reserved = Reserved::Other { until: NOW + 1 };
    r.sources = [Some(tile(10, 10)), None, None, None];
    r.user = atlas.intern("Carol");
    // A visible reservation has at least a tick left (controllers/tick.js clears it one tick
    // before its end): one ending at NOW + 1 still holds the room.
    assert!(judge(&r, &atlas, &homes(), &allies(&[]), NOW, &c).is_ok());
    assert_eq!(
        judge(&r, &atlas, &homes(), &allies(&["carol"]), NOW, &c).map(|t| t.room),
        Err(Skip::Ally)
    );
}

#[test]
fn later_checks_keep_their_order() {
    let c = cfg();
    let mut atlas = Atlas::default();
    let base = owned(&mut atlas, "E6N5", 4, "bob");
    let low = vec![TargetHome {
        level: 1,
        ..homes()[0]
    }];
    let cases = [
        (
            RoomIntel {
                status: RoomStatus::Novice,
                safe_until: NOW + 1,
                ..base
            },
            homes(),
            Skip::Protected,
        ),
        (
            RoomIntel {
                safe_until: NOW + 1,
                ..base
            },
            low,
            Skip::SafeMode,
        ),
        (
            RoomIntel {
                controller: Controller::Neutral,
                core: Some(0),
                ..base
            },
            homes(),
            Skip::NotHeld,
        ),
    ];
    for (e, h, why) in cases {
        assert_eq!(
            judge(&e, &atlas, &h, &allies(&[]), NOW, &c).map(|t| t.room),
            Err(why)
        );
    }
}

#[test]
fn an_outranked_best_logs_no_drop() {
    let c = cfg();
    let h = homes();
    let friends = allies(&[]);
    let mut atlas = Atlas::default();
    let a = owned(&mut atlas, "E6N5", 4, "bob");
    put(&mut atlas, a);
    let mut t = Targets::default();
    t.rank(&atlas, 1, &h, &friends, NOW, &c);
    assert_eq!(t.best().map(|b| b.room), Some(room("E6N5")));
    // A richer room appears: the old best is outranked, not dropped.
    let b = owned(&mut atlas, "E4N5", 8, "carol");
    put(&mut atlas, b);
    t.begin();
    t.rank(&atlas, 2, &h, &friends, NOW, &c);
    assert_eq!(
        t.events(),
        [TargetEvent::Best {
            room: Some(room("E4N5"))
        }]
    );
}

#[test]
fn a_ranking_is_due_when_the_homes_or_config_change() {
    let c = cfg();
    let h = homes();
    let friends = allies(&[]);
    let atlas = Atlas::default();
    let mut t = Targets::default();
    t.rank(&atlas, 1, &h, &friends, NOW, &c);
    assert!(!t.due(1, &h, &friends, NOW, &c));
    let other = [TargetHome {
        level: h[0].level + 1,
        ..h[0]
    }];
    assert!(t.due(1, &other, &friends, NOW, &c), "the homes changed");
    let farther = OffenseConfig {
        max_distance: c.max_distance + 1,
        ..c
    };
    assert!(t.due(1, &h, &friends, NOW, &farther), "the config changed");
    assert!(t.due(2, &h, &friends, NOW, &c), "the atlas changed");
}

/// A schema 1 entry names no player, so it is never a target, whatever its other fields.
#[test]
fn a_schema_1_entry_is_never_ranked() {
    let mut atlas = Atlas::default();
    let e = owned(&mut atlas, "E6N5", 4, "bob");
    put(&mut atlas, RoomIntel { user: None, ..e });
    let mut out = Vec::new();
    atlas.encode(&mut out, crate::persist::MAX_PAYLOAD);
    // Schema 1: the entry without ADR-054's 12 bytes, and no names' count.
    let n = e.source_count();
    let mut v1 = out[..2].to_vec();
    v1.extend_from_slice(&out[2..2 + crate::expansion::entry_len_v1(n)]);
    let old = Atlas::decode_schema(&v1, crate::expansion::SCHEMA_1).expect("schema 1");
    let entry = old.get(room("E6N5")).expect("kept");
    assert_eq!(
        judge(entry, &old, &homes(), &allies(&[]), NOW, &cfg()).map(|t| t.room),
        Err(Skip::Unnamed)
    );
}

/// ADR-054 amendment 1 (the user's "Allow same-area targets" and "Same status only"): a novice
/// room is open to attack from a home in a novice area too (V584, V515: no attack checks a room's
/// status), and funded only by such a home; a respawn or closed room never is; a normal room only
/// from a normal home.
#[test]
fn a_novice_room_is_a_target_only_from_a_novice_home() {
    let all = [
        RoomStatus::Normal,
        RoomStatus::Novice,
        RoomStatus::Respawn,
        RoomStatus::Closed,
    ];
    for status in all {
        for home in all {
            let open = (status == RoomStatus::Normal && home == RoomStatus::Normal)
                || (status == RoomStatus::Novice && home == RoomStatus::Novice);
            assert_eq!(open_to(status, home), open, "{status:?} from {home:?}");
        }
    }
    let c = cfg();
    let friends = allies(&[]);
    let mut atlas = Atlas::default();
    let base = owned(&mut atlas, "E6N5", 4, "bob");
    let level = u8::try_from(c.min_level).expect("level");
    let home_of = |name: &str, status: RoomStatus| TargetHome {
        room: room(name),
        level,
        status,
    };
    let judge_one = |e: &RoomIntel, homes: &[TargetHome]| {
        judge(e, &atlas, homes, &friends, NOW, &c).map(|t| (t.room, t.home))
    };
    let novice = RoomIntel {
        status: RoomStatus::Novice,
        ..base
    };
    // From a normal home: protected, as before.
    assert_eq!(judge_one(&novice, &homes()), Err(Skip::Protected));
    // From a novice home: a target, funded by it.
    let inside = [home_of(HOME, RoomStatus::Novice)];
    assert_eq!(judge_one(&novice, &inside), Ok((room("E6N5"), room(HOME))));
    // A normal room from the novice home alone: no home of its status.
    assert_eq!(judge_one(&base, &inside), Err(Skip::NoHome));
    // A respawn or closed room: protected whatever the homes, its own status's included.
    for status in [RoomStatus::Respawn, RoomStatus::Closed] {
        let e = RoomIntel { status, ..base };
        assert_eq!(judge_one(&e, &inside), Err(Skip::Protected), "{status:?}");
        assert_eq!(
            judge_one(&e, &[home_of(HOME, status)]),
            Err(Skip::Protected),
            "{status:?} from its own status"
        );
    }
    // With a normal home nearer and a novice one farther, the novice home funds the novice room,
    // and the normal home the normal one.
    let far = "E8N5";
    assert!(room_distance(room(far), room("E6N5")) <= c.max_distance);
    assert!(room_distance(room(HOME), room("E6N5")) < room_distance(room(far), room("E6N5")));
    let both = [
        home_of(HOME, RoomStatus::Normal),
        home_of(far, RoomStatus::Novice),
    ];
    assert_eq!(judge_one(&novice, &both), Ok((room("E6N5"), room(far))));
    assert_eq!(judge_one(&base, &both), Ok((room("E6N5"), room(HOME))));
    // The ranking: the novice room from the novice home, and not from the normal one.
    let mut ranked_atlas = Atlas::default();
    let e = owned(&mut ranked_atlas, "E6N5", 4, "bob");
    put(
        &mut ranked_atlas,
        RoomIntel {
            status: RoomStatus::Novice,
            ..e
        },
    );
    let mut t = Targets::default();
    t.rank(&ranked_atlas, 1, &inside, &friends, NOW, &c);
    assert_eq!(t.list().first().map(|t| t.room), Some(room("E6N5")));
    t.rank(&ranked_atlas, 2, &homes(), &friends, NOW, &c);
    assert!(t.list().is_empty());
}
