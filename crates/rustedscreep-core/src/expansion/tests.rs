//! Tests of scouting (P8.1, ADR-039, `expansion`). Expected values derive from the constants
//! (`OBSERVER_RANGE`, `CONTROLLER_STRUCTURES` for the observer, `CREEP_LIFE_TIME`), the
//! persistence frame's `MAX_PAYLOAD`, and the scouting config.

use std::cell::RefCell;
use std::rc::Rc;

use rustedscreep_consts::{
    CONTAINER_HITS, CREEP_LIFE_TIME, EXTENSION_HITS, OBSERVER_RANGE, Part, Position, ROOM_AREA,
    ROOM_SIZE, ResourceType, RoomCoordinate, RoomName, SAFE_MODE_DURATION, StructureType,
};

use super::*;
use crate::config::{MOVEMENT_MMO, SCOUT_MMO, SPAWN_MMO, ScoutConfig};
use crate::intents::{CreepIntent, IntentBuffer};
use crate::movement::{Movement, RouteOutcome, RouteQuery, RouteRooms, RouteSearch, Tile};
use crate::persist::MAX_PAYLOAD;
use crate::scheduler::Commit;
use crate::signing::RecordLoad;
use crate::snapshot::{
    Controller, CreepRow, IntelRead, MineralRead, ObjectKey, ObjectKind, ObjectRow, ObjectStatic,
    Reservation, RoomEnergy, RoomStatus, Snapshot, SortieRead, StructureStatic, TickContext,
};
use crate::spawning::{Body, BodySpec, Identity, Role, Spawner};

fn room(name: &str) -> RoomName {
    name.parse().expect("room")
}

fn tile(x: u8, y: u8) -> Tile {
    Tile::new(x, y).expect("tile")
}

fn pos(r: RoomName, x: u8, y: u8) -> Position {
    Position::new(
        RoomCoordinate::new(x).expect("x"),
        RoomCoordinate::new(y).expect("y"),
        r,
    )
}

/// The tests' config: rooms one around the home, so a test can name every one.
fn cfg() -> ScoutConfig {
    ScoutConfig {
        max_distance: 1,
        ..SCOUT_MMO
    }
}

// ---- The atlas and its record ----

#[test]
fn the_default_reach_is_the_observer_range() {
    assert_eq!(SCOUT_MMO.max_distance, OBSERVER_RANGE);
}

#[test]
fn minerals_round_trip_their_codes() {
    for m in Mineral::ALL {
        assert_eq!(Mineral::from_code(m.code()), Some(m));
        assert_ne!(m.code(), 0, "0 is no mineral");
        if let Some(r) = m.resource() {
            assert_eq!(Mineral::from_resource(r), m);
        }
    }
    assert_eq!(Mineral::from_code(0), None);
    assert_eq!(Mineral::from_code(9), None);
    assert_eq!(Mineral::from_resource(ResourceType::Energy), Mineral::Other);
    assert_eq!(Mineral::Catalyst.as_str(), "X");
}

/// One sample entry: the room, its controller, its reservation, its source count, its mineral,
/// its towers, and its invader core.
type Case = (
    &'static str,
    Controller,
    Reserved,
    usize,
    Option<Mineral>,
    u8,
    Option<u8>,
);

fn sample_atlas() -> Atlas {
    let mut a = Atlas::default();
    let cases: [Case; 6] = [
        (
            "E1N1",
            Controller::Neutral,
            Reserved::None,
            2,
            Some(Mineral::Hydrogen),
            0,
            None,
        ),
        (
            "E1N2",
            Controller::Foreign { level: 8 },
            Reserved::None,
            1,
            Some(Mineral::Catalyst),
            6,
            None,
        ),
        (
            "E2N1",
            Controller::Neutral,
            Reserved::Other { until: 9000 },
            2,
            None,
            0,
            Some(0),
        ),
        (
            "E2N3",
            Controller::Absent,
            Reserved::None,
            MAX_SOURCES,
            Some(Mineral::Other),
            0,
            Some(5),
        ),
        (
            "E3N3",
            Controller::Neutral,
            Reserved::Mine { until: 7000 },
            0,
            None,
            0,
            None,
        ),
        (
            "E3N1",
            Controller::Mine { level: 3 },
            Reserved::None,
            2,
            Some(Mineral::Utrium),
            1,
            None,
        ),
    ];
    for (i, &(name, controller, reserved, sources, mineral, towers, core)) in
        cases.iter().enumerate()
    {
        let mut e = RoomIntel::new(room(name), 100 + i as u32);
        e.known = i != 4;
        e.unreachable = i % 2 == 1;
        e.status = [
            RoomStatus::Normal,
            RoomStatus::Closed,
            RoomStatus::Novice,
            RoomStatus::Respawn,
        ][i % 4];
        e.controller = controller;
        e.controller_tile = (i != 3).then(|| tile(10 + i as u8, 20));
        e.reserved = reserved;
        e.safe_until = if towers > 0 { 5000 + i as u32 } else { 0 };
        for (s, slot) in e.sources.iter_mut().take(sources).enumerate() {
            *slot = Some(tile(5 + s as u8, 40));
        }
        e.mineral = mineral.map(|m| Deposit {
            mineral: m,
            tile: tile(45, 1 + i as u8),
            density: 1 + (i % 4) as u8,
        });
        e.towers = towers;
        e.spawns = towers / 2;
        e.lairs = if core.is_some() { 4 } else { 0 };
        e.core = core;
        e.hostiles = i as u8;
        // ADR-054's fields: the rooms another player holds named, two of them by one player.
        if e.held_by_other(0) {
            e.user = a.intern(["alice", "Bob"][i % 2]);
        }
        e.ramparts = (3 * i) as u8;
        e.safe_charges = (i % 3) as u8;
        e.safe_blocked_until = if i % 2 == 0 { 7000 + i as u32 } else { 0 };
        e.downgrade_at = 80_000 + i as u32;
        // ADR-054 amendment 2: no count, nothing left, and the largest count kept.
        e.strikes = [None, Some(0), Some(MAX_STRIKES)][i % 3];
        assert!(a.put(e).is_none());
    }
    a
}

#[test]
fn the_record_round_trips() {
    let a = sample_atlas();
    let mut out = Vec::new();
    assert_eq!(a.encode(&mut out, MAX_PAYLOAD), 0);
    // The entries' count, the entries, the names' count, and each name with its length.
    let names: usize = (0..)
        .map_while(|i| a.user_name(UserId::for_test(i)))
        .map(|n| 1 + n.len())
        .sum();
    let want: usize = 2
        + a.entries()
            .iter()
            .map(|e| entry_len(e.source_count()))
            .sum::<usize>()
        + 2
        + names;
    assert_eq!(out.len(), want);
    assert_eq!(Atlas::decode(&out), Ok(a.clone()));
    // Entries stay in room order.
    let packed: Vec<u16> = a.entries().iter().map(|e| e.room.packed_repr()).collect();
    let mut sorted = packed.clone();
    sorted.sort_unstable();
    assert_eq!(packed, sorted);
    assert_eq!(Atlas::decode(&[0, 0, 0, 0]), Ok(Atlas::default()));
}

#[test]
fn the_record_refuses_bad_payloads() {
    let a = sample_atlas();
    let mut good = Vec::new();
    a.encode(&mut good, MAX_PAYLOAD);
    assert_eq!(
        Atlas::decode(&good[..good.len() - 1]),
        Err(RecordError::Short)
    );
    assert_eq!(Atlas::decode(&[]), Err(RecordError::Short));
    let mut long = good.clone();
    long.push(0);
    assert_eq!(Atlas::decode(&long), Err(RecordError::Long));
    // The first entry's fields after the count (2): room 2, seen 4, flags, status, owner, level,
    // controller 2, reserve, reserve_end 4, safe_end 4, n, sources, mineral, ...
    let flags = 2 + 2 + 4;
    let status = flags + 1;
    let owner = status + 1;
    let controller = owner + 2;
    let reserve = controller + 2;
    let n = reserve + 1 + 4 + 4;
    let set = |at: usize, v: u8| {
        let mut b = good.clone();
        b[at] = v;
        Atlas::decode(&b)
    };
    assert_eq!(set(flags, 4), Err(RecordError::Code("flags", 4)));
    assert_eq!(set(status, 4), Err(RecordError::Code("status", 4)));
    assert_eq!(set(owner, 4), Err(RecordError::Code("owner", 4)));
    assert_eq!(set(reserve, 3), Err(RecordError::Code("reserve", 3)));
    let too_many = u8::try_from(MAX_SOURCES + 1).expect("small");
    assert_eq!(set(n, too_many), Err(RecordError::Sources(too_many)));
    let mut off = good.clone();
    let past = u16::try_from(ROOM_AREA).expect("area");
    off[controller..controller + 2].copy_from_slice(&past.to_le_bytes());
    assert_eq!(Atlas::decode(&off), Err(RecordError::Tile(past)));
    // The mineral byte of the first entry.
    let mineral = n + 1 + 2 * a.entries()[0].source_count();
    assert_eq!(set(mineral, 9), Err(RecordError::Code("mineral", 9)));
    // Two entries swapped are out of order.
    let len = entry_len(a.entries()[0].source_count());
    let mut swapped = good.clone();
    let (first, second) = (
        2..2 + len,
        2 + len..2 + len + entry_len(a.entries()[1].source_count()),
    );
    let mut b = good[second.clone()].to_vec();
    b.extend_from_slice(&good[first.clone()]);
    swapped[first.start..second.end].copy_from_slice(&b);
    assert_eq!(Atlas::decode(&swapped), Err(RecordError::Order));
}

#[test]
fn the_record_refuses_bad_names_and_user_indexes() {
    let a = sample_atlas();
    let mut good = Vec::new();
    a.encode(&mut good, MAX_PAYLOAD);
    // The last byte is the last name's last letter: not UTF-8 there refuses the record.
    let mut bad = good.clone();
    *bad.last_mut().expect("a name") = 0xFF;
    assert_eq!(Atlas::decode(&bad), Err(RecordError::Name));
    // An entry that names no player; an index past the two names refuses the record.
    let i = a
        .entries()
        .iter()
        .position(|e| e.user.is_none())
        .expect("an unnamed entry");
    let user = 2
        + a.entries()[..i]
            .iter()
            .map(|e| entry_len(e.source_count()))
            .sum::<usize>()
        + entry_len_v1(a.entries()[i].source_count());
    let mut bad = good.clone();
    bad[user..user + 2].copy_from_slice(&5u16.to_le_bytes());
    assert_eq!(Atlas::decode(&bad), Err(RecordError::User(5)));
    // An empty name refuses it too: the names' table rebuilt with one empty name.
    let names_at = good.len()
        - 2
        - (0..)
            .map_while(|i| a.user_name(UserId::for_test(i)))
            .map(|n| 1 + n.len())
            .sum::<usize>();
    let mut bad = good[..names_at].to_vec();
    bad.extend_from_slice(&2u16.to_le_bytes());
    bad.extend_from_slice(&[5, b'a', b'l', b'i', b'c', b'e', 0]);
    assert_eq!(Atlas::decode(&bad), Err(RecordError::Name));
    // A schema this build does not know.
    assert_eq!(
        Atlas::decode_schema(&good, SCHEMA + 1),
        Err(RecordError::Schema(SCHEMA + 1))
    );
}

/// `out`, an encoding of `a` (which names no player), in schema 1: each entry without ADR-054's
/// 12 bytes, and no names' count.
fn to_schema_1(a: &Atlas, out: &[u8]) -> Vec<u8> {
    let mut v1 = out[..2].to_vec();
    let mut at = 2;
    for e in a.entries() {
        let n = e.source_count();
        v1.extend_from_slice(&out[at..at + entry_len_v1(n)]);
        at += entry_len(n);
    }
    assert_eq!(&out[at..], &[0, 0], "no names");
    v1
}

/// The sample atlas as schema 1 kept it: no names and none of ADR-054's fields.
fn sample_v1() -> Atlas {
    let mut a = Atlas::default();
    for &e in sample_atlas().entries() {
        a.put(RoomIntel {
            user: None,
            ramparts: 0,
            safe_charges: 0,
            safe_blocked_until: 0,
            downgrade_at: 0,
            strikes: None,
            ..e
        });
    }
    a
}

/// `out`, an encoding of `a`, in schema 2: each entry without ADR-054 amendment 2's strike count.
fn to_schema_2(a: &Atlas, out: &[u8]) -> Vec<u8> {
    let mut v2 = out[..2].to_vec();
    let mut at = 2;
    for e in a.entries() {
        let n = e.source_count();
        v2.extend_from_slice(&out[at..at + entry_len_v2(n)]);
        at += entry_len(n);
    }
    v2.extend_from_slice(&out[at..]);
    v2
}

/// ADR-054 amendment 2: a schema 2 record loads with no strike counts, and is written again in
/// schema 3; a count past [`MAX_STRIKES`] is kept as it.
#[test]
fn a_schema_2_record_loads_without_strike_counts() {
    let sample = sample_atlas();
    let mut want = Atlas::default();
    for &e in sample.entries() {
        let user = e
            .user
            .and_then(|u| sample.user_name(u))
            .and_then(|n| want.intern(n));
        want.put(RoomIntel {
            strikes: None,
            user,
            ..e
        });
    }
    let mut v3 = Vec::new();
    want.encode(&mut v3, MAX_PAYLOAD);
    let v2 = to_schema_2(&want, &v3);
    assert_eq!(v2.len() + want.len(), v3.len(), "one byte an entry");
    assert_eq!(Atlas::decode_schema(&v2, SCHEMA_2), Ok(want.clone()));
    assert!(Atlas::decode(&v2).is_err(), "read as schema 3, it is short");
    let mut s = Scouting::default();
    assert_eq!(s.loaded_schema(RecordLoad::Payload(&v2), SCHEMA_2), Ok(()));
    assert_eq!(s.atlas(), &want);
    assert!(s.is_dirty(), "written again in the new layout");

    let r = sample_atlas().entries().first().expect("an entry").room;
    let mut a = want;
    assert!(a.note_strikes(r, u8::MAX));
    assert_eq!(a.get(r).expect("kept").strikes, Some(MAX_STRIKES));
    assert!(
        !a.note_strikes(r, MAX_STRIKES),
        "the same count changes nothing"
    );
    assert!(
        !a.note_strikes(r, 1),
        "a new count of the same class is no change"
    );
    assert_eq!(a.get(r).expect("kept").strikes, Some(1), "but it is kept");
    assert!(a.note_strikes(r, 0));
    assert!(!a.note_strikes(room("W9S9"), 0), "no entry");
}

#[test]
fn a_schema_1_record_loads_without_names() {
    let want = sample_v1();
    let mut v2 = Vec::new();
    want.encode(&mut v2, MAX_PAYLOAD);
    let v1 = to_schema_1(&want, &v2);
    assert_eq!(
        v1.len(),
        2 + want
            .entries()
            .iter()
            .map(|e| entry_len_v1(e.source_count()))
            .sum::<usize>()
    );
    assert_eq!(Atlas::decode_schema(&v1, SCHEMA_1), Ok(want.clone()));
    // Read as schema 2, the same bytes are short.
    assert!(Atlas::decode(&v1).is_err());
    // Loaded, it is written again in schema 2.
    let mut s = Scouting::default();
    assert_eq!(s.loaded_schema(RecordLoad::Payload(&v1), SCHEMA_1), Ok(()));
    assert_eq!(s.atlas(), &want);
    assert!(s.is_dirty(), "written again in the new layout");
}

#[test]
fn a_loaded_record_makes_the_unnamed_held_rooms_due_once() {
    let mut w = World::new();
    let now = w.time;
    let refresh = w.cfg.refresh_ticks;
    let mut a = Atlas::default();
    // Seen recently: an owned room and a reserved one with no name, a named one, a neutral one.
    let fresh = now - 10;
    let mut owned = RoomIntel::new(room("E1N1"), fresh);
    owned.known = true;
    owned.controller = Controller::Foreign { level: 3 };
    let mut reserved = RoomIntel::new(room("E3N3"), fresh);
    reserved.known = true;
    reserved.controller = Controller::Neutral;
    reserved.reserved = Reserved::Other { until: now + 4000 };
    let mut named = owned;
    named.room = room("E1N3");
    named.user = a.intern("carol");
    named.strikes = Some(4);
    // ADR-054 amendment 2: named, but with no strike count (a schema 2 entry): not made due.
    let mut uncounted = named;
    uncounted.room = room("E2N3");
    uncounted.strikes = None;
    let mut neutral = RoomIntel::new(room("E3N1"), fresh);
    neutral.known = true;
    neutral.controller = Controller::Neutral;
    for e in [owned, reserved, named, uncounted, neutral] {
        a.put(e);
    }
    let mut out = Vec::new();
    a.encode(&mut out, MAX_PAYLOAD);
    w.scouting = Scouting::default();
    w.scouting
        .loaded_schema(RecordLoad::Payload(&out), SCHEMA)
        .expect("loads");
    for r in ["E1N1", "E3N3", "E1N3", "E2N3", "E3N1"] {
        assert!(!w.scouting.atlas().due(room(r), now, refresh), "{r} fresh");
    }
    w.tick();
    let due = |w: &World, r: &str| w.scouting.atlas().due(room(r), w.time, refresh);
    assert!(due(&w, "E1N1") && due(&w, "E3N3"), "unnamed and held");
    assert!(
        !due(&w, "E1N3") && !due(&w, "E2N3") && !due(&w, "E3N1"),
        "named (with a strike count or none: its `seen` is its downgrade read's tick), or held by none"
    );
    // Once only: a room made due and seen again unnamed stays as read.
    let seen_at = w.scouting.atlas().get(room("E1N1")).expect("kept").seen;
    w.time += 1;
    w.tick();
    assert_eq!(
        w.scouting.atlas().get(room("E1N1")).expect("kept").seen,
        seen_at
    );
}

#[test]
fn a_read_names_its_holder_in_the_atlas() {
    let mut w = World::new();
    w.users = vec!["zed", "Alice"];
    let r = room("E1N1");
    let mut read = IntelRead {
        read: true,
        controller_at: Some(pos(r, 20, 20)),
        user: Some(1),
        ramparts: 7,
        safe_charges: 2,
        safe_blocked: 300,
        downgrade: 9000,
        ..IntelRead::default()
    };
    read.add_source(pos(r, 5, 5));
    w.seen.push(Seen {
        name: r,
        controller: Controller::Foreign { level: 5 },
        read: Some(read),
    });
    w.tick();
    let atlas = w.scouting.atlas();
    let e = atlas.get(r).expect("read");
    let now = e.seen;
    assert_eq!(e.user.and_then(|u| atlas.user_name(u)), Some("Alice"));
    assert_eq!((e.ramparts, e.safe_charges), (7, 2));
    assert_eq!(e.safe_blocked_until, now + 300);
    assert_eq!(e.downgrade_at, now + 9000);
    // The same name from another read is the same id.
    let mut a = atlas.clone();
    assert_eq!(a.intern("Alice"), e.user);
    assert_ne!(
        a.intern("alice"),
        e.user,
        "the atlas keeps the game's spelling"
    );
    assert_eq!(a.intern(""), None);
    assert_eq!(
        a.intern(&"x".repeat(256)),
        None,
        "a record holds at most 255 bytes"
    );
}

/// Every room within `OBSERVER_RANGE` of one home, each with the most sources an entry keeps,
/// fits under a third of one segment's payload, and under half with a different 20-byte player's
/// name for every room (each name its length and one byte more, ADR-054).
///
/// Uses: `OBSERVER_RANGE`, `MAX_PAYLOAD`, `entry_len`, `MAX_SOURCES`.
#[test]
fn one_home_of_rooms_fits_a_third_of_a_segment() {
    let side = 2 * OBSERVER_RANGE as usize + 1;
    let rooms = side * side;
    let len = 4 + rooms * entry_len(MAX_SOURCES);
    assert!(len < MAX_PAYLOAD / 3, "{len} of {MAX_PAYLOAD}");
    let named = len + rooms * (1 + 20);
    assert!(named < MAX_PAYLOAD / 2, "{named} of {MAX_PAYLOAD}");
    // An atlas of those rooms, each with its own name, encodes in full at that length.
    let mut a = Atlas::default();
    let home = room("E10N10");
    for dx in -(OBSERVER_RANGE as i32)..=OBSERVER_RANGE as i32 {
        for dy in -(OBSERVER_RANGE as i32)..=OBSERVER_RANGE as i32 {
            let r = home.checked_add((dx, dy)).expect("room");
            let mut e = RoomIntel::new(r, 1);
            e.known = true;
            e.controller = Controller::Foreign { level: 8 };
            for (i, slot) in e.sources.iter_mut().enumerate() {
                *slot = Some(tile(5 + i as u8, 5));
            }
            e.user = a.intern(&format!("player{:014}", r.packed_repr()));
            a.put(e);
        }
    }
    let mut out = Vec::new();
    assert_eq!(a.encode(&mut out, MAX_PAYLOAD), 0);
    assert_eq!(out.len(), named);
    assert_eq!(Atlas::decode(&out), Ok(a));
}

#[test]
fn an_atlas_over_its_cap_keeps_the_newest_rooms() {
    let a = sample_atlas();
    // Room for the two newest entries only (E3N1 at 105 and E3N3 at 104).
    let newest: Vec<&RoomIntel> = {
        let mut v: Vec<&RoomIntel> = a.entries().iter().collect();
        v.sort_by_key(|e| core::cmp::Reverse(e.seen));
        v.into_iter().take(2).collect()
    };
    let cap = 4
        + newest
            .iter()
            .map(|e| entry_len(e.source_count()))
            .sum::<usize>()
        + newest
            .iter()
            .filter_map(|e| e.user.and_then(|u| a.user_name(u)))
            .map(|n| 1 + n.len())
            .sum::<usize>();
    let mut out = Vec::new();
    assert_eq!(a.encode(&mut out, cap), a.len() - 2);
    assert!(out.len() <= cap);
    let kept = Atlas::decode(&out).expect("decodes");
    let mut rooms: Vec<RoomName> = kept.entries().iter().map(|e| e.room).collect();
    let mut want: Vec<RoomName> = newest.iter().map(|e| e.room).collect();
    want.sort_by_key(|r| r.packed_repr());
    rooms.sort_by_key(|r| r.packed_repr());
    assert_eq!(rooms, want);
}

#[test]
fn a_read_becomes_an_entry() {
    let r = room("E1N1");
    let now = 5000;
    let mut read = IntelRead {
        read: true,
        status: RoomStatus::Novice,
        controller_at: Some(pos(r, 12, 30)),
        reservation: Reservation::Other { ticks: 400 },
        safe_mode: 0,
        mineral: Some(MineralRead {
            kind: Some(ResourceType::Keanium),
            at: pos(r, 40, 8),
            density: 3,
        }),
        towers: 2,
        spawns: 1,
        lairs: 0,
        core: Some(1),
        hostiles: 3,
        ..IntelRead::default()
    };
    read.add_source(pos(r, 3, 3));
    read.add_source(pos(r, 44, 44));
    let e = RoomIntel::from_read(r, Controller::Foreign { level: 4 }, &read, None, now);
    assert!(e.known && !e.unreachable);
    assert_eq!(e.seen, now);
    assert_eq!(e.status, RoomStatus::Novice);
    assert_eq!(e.controller_tile, Some(tile(12, 30)));
    assert_eq!(e.reserved, Reserved::Other { until: now + 400 });
    assert_eq!(e.safe_until, 0);
    assert_eq!(
        e.source_tiles().collect::<Vec<_>>(),
        [tile(3, 3), tile(44, 44)]
    );
    assert_eq!(
        e.mineral,
        Some(Deposit {
            mineral: Mineral::Keanium,
            tile: tile(40, 8),
            density: 3
        })
    );
    assert_eq!((e.towers, e.spawns, e.core, e.hostiles), (2, 1, Some(1), 3));
    assert!(e.towered(), "another owner's towers");
    // Another owner's safe mode ends at its ticks from now.
    read.safe_mode = 1234;
    let e = RoomIntel::from_read(r, Controller::Foreign { level: 4 }, &read, None, now);
    assert_eq!(e.safe_until, now + 1234);
    // Towers in a room nobody owns (an invader core's) do not count as towered for the explorer.
    let e = RoomIntel::from_read(r, Controller::Neutral, &read, None, now);
    assert!(!e.towered());
}

#[test]
fn due_follows_the_refresh() {
    let c = cfg();
    let mut a = Atlas::default();
    let r = room("E1N1");
    assert!(a.due(r, 0, c.refresh_ticks), "no entry is due");
    let mut e = RoomIntel::new(r, 1000);
    e.known = true;
    a.put(e);
    assert!(!a.due(r, 1000 + c.refresh_ticks - 1, c.refresh_ticks));
    assert!(a.due(r, 1000 + c.refresh_ticks, c.refresh_ticks));
    // Marking it unreachable keeps the read and restarts the wait.
    a.mark_unreachable(r, 2000);
    let e = a.get(r).expect("entry");
    assert!(e.known && e.unreachable);
    assert_eq!(e.seen, 2000);
    assert!(!a.due(r, 2000 + c.refresh_ticks - 1, c.refresh_ticks));
    // An unreachable mark on a room never read makes an entry with no read.
    a.mark_unreachable(room("E2N1"), 2000);
    let e = a.get(room("E2N1")).expect("entry");
    assert!(!e.known && e.unreachable);
}

#[test]
fn the_observer_range_is_a_square_with_no_wrap() {
    let from = room("E13N13");
    let r = OBSERVER_RANGE as i32;
    for (dx, dy, inside) in [
        (r, r, true),
        (-r, r, true),
        (r + 1, 0, false),
        (0, -r - 1, false),
    ] {
        let to = from.checked_add((dx, dy)).expect("room");
        assert_eq!(in_observer_range(from, to), inside, "{dx}, {dy}");
    }
}

// ---- The world ----

/// A route search over open plains in a straight line, with rooms in `fail` refused, those in
/// `incomplete` out of ops, and every query recorded with the rooms it was told to avoid. With `long`, every found path is that many
/// steps.
#[derive(Default)]
struct Router {
    fail: Vec<RoomName>,
    /// Rooms a search runs out of ops for.
    incomplete: Vec<RoomName>,
    long: Option<usize>,
    queries: Vec<(RouteQuery, Vec<RoomName>)>,
}

struct Shared(Rc<RefCell<Router>>);

impl RouteSearch for Shared {
    fn search(
        &mut self,
        q: &RouteQuery,
        rooms: &RouteRooms<'_>,
        path: &mut Vec<Position>,
    ) -> RouteOutcome {
        path.clear();
        let mut r = self.0.borrow_mut();
        r.queries.push((*q, rooms.closed_rooms().collect()));
        if r.fail.contains(&q.to.room_name()) {
            return RouteOutcome::Failed;
        }
        if r.incomplete.contains(&q.to.room_name()) {
            return RouteOutcome::Incomplete;
        }
        let near = |p: Position| {
            let (a, b) = (p.world_coords(), q.to.world_coords());
            (a.0 - b.0).abs().max((a.1 - b.1).abs()) <= i32::from(q.range)
        };
        let last = ROOM_SIZE - 1;
        let mut cur = q.from;
        while !near(cur) {
            let (wx, wy) = cur.world_coords();
            let (gx, gy) = q.to.world_coords();
            let (mut dx, mut dy) = ((gx - wx).signum(), (gy - wy).signum());
            let (x, y) = (cur.x().u8(), cur.y().u8());
            if x == 0 || x == last {
                let across = (x == 0 && dx == -1) || (x == last && dx == 1);
                if across {
                    dy = 0;
                } else if dx == 0 {
                    dx = if x == 0 { 1 } else { -1 };
                }
            } else if y == 0 || y == last {
                let across = (y == 0 && dy == -1) || (y == last && dy == 1);
                if across {
                    dx = 0;
                } else if dy == 0 {
                    dy = if y == 0 { 1 } else { -1 };
                }
            }
            let next = Position::checked_from_world_coords(wx + dx, wy + dy).expect("world");
            if rooms.closed(next.room_name()) {
                path.clear();
                return RouteOutcome::Incomplete;
            }
            path.push(next);
            cur = next;
        }
        if let Some(n) = r.long {
            while path.len() < n {
                path.push(cur);
            }
        }
        RouteOutcome::Found
    }
}

#[derive(Clone, Copy)]
struct Creep {
    key: u128,
    serial: u64,
    home: RoomName,
    at: Position,
    death: u32,
    spawning: bool,
}

/// A visible room other than the homes, and what the snapshot read in it for the atlas.
#[derive(Clone, Copy)]
struct Seen {
    name: RoomName,
    controller: Controller,
    read: Option<IntelRead>,
}

const HOME_SPAWN: (u8, u8) = (25, 25);

struct World {
    time: u32,
    homes: Vec<(RoomName, u8)>,
    explorers: Vec<Creep>,
    seen: Vec<Seen>,
    /// Own observers, by room.
    observers: Vec<RoomName>,
    /// Owned rooms that are no home (no spawn), with their level.
    claimed: Vec<(RoomName, u8)>,
    /// The players' names the snapshot's reads index ([`IntelRead::user`]), in index order.
    users: Vec<&'static str>,
    /// Rooms a sortie's member stands in this tick, another player's, and what it read there.
    sorties: Vec<(RoomName, SortieRead)>,
    /// Structures in those rooms this tick: kind, place and hits (ADR-054 amendment 2).
    structures: Vec<(ObjectKind, Position, u32)>,
    snap: Snapshot,
    movement: Movement,
    spawner: Spawner,
    buffer: IntentBuffer,
    scouting: Scouting,
    router: Rc<RefCell<Router>>,
    cfg: ScoutConfig,
}

impl World {
    fn new() -> Self {
        let router = Rc::new(RefCell::new(Router::default()));
        let mut movement = Movement::default();
        movement.set_router(Box::new(Shared(Rc::clone(&router))));
        let mut scouting = Scouting::default();
        scouting.loaded(RecordLoad::Empty).expect("no record");
        Self {
            time: 100_000,
            homes: vec![(room("E2N2"), 5)],
            explorers: Vec::new(),
            seen: Vec::new(),
            observers: Vec::new(),
            claimed: Vec::new(),
            users: Vec::new(),
            sorties: Vec::new(),
            structures: Vec::new(),
            snap: Snapshot::default(),
            movement,
            spawner: Spawner::default(),
            buffer: IntentBuffer::default(),
            scouting,
            router,
            cfg: cfg(),
        }
    }

    fn home(&self) -> RoomName {
        self.homes[0].0
    }

    fn add_explorer(&mut self, at: Position) -> u128 {
        let key = 500 + self.explorers.len() as u128;
        let home = self.home();
        self.explorers.push(Creep {
            key,
            serial: key as u64,
            home,
            at,
            death: self.time + CREEP_LIFE_TIME,
            spawning: false,
        });
        key
    }

    /// Makes `room` visible this tick with a read of its sources and a neutral controller.
    fn see(&mut self, name: RoomName) {
        let mut read = IntelRead {
            read: true,
            controller_at: Some(pos(name, 20, 20)),
            ..IntelRead::default()
        };
        read.add_source(pos(name, 5, 5));
        read.add_source(pos(name, 40, 40));
        self.seen.push(Seen {
            name,
            controller: Controller::Neutral,
            read: Some(read),
        });
    }

    /// Every room within reach of the homes read at `seen`.
    fn all_read(&mut self, seen: u32) {
        let reach = self.cfg.max_distance as i32;
        for (home, _) in self.homes.clone() {
            for dx in -reach..=reach {
                for dy in -reach..=reach {
                    let r = home.checked_add((dx, dy)).expect("room");
                    if crate::economy::is_remote_room(r) && !self.homes.iter().any(|h| h.0 == r) {
                        let mut e = RoomIntel::new(r, seen);
                        e.known = true;
                        self.scouting.atlas.put(e);
                    }
                }
            }
        }
    }

    fn take_snapshot(&mut self) {
        self.snap
            .begin(TickContext::from_raw(self.time, 20, 500.0, 10_000));
        for (row, c) in self.explorers.iter().enumerate() {
            let r = CreepRow {
                pos: c.at,
                my: true,
                spawning: c.spawning,
                fatigue: 0,
            };
            let id = Identity {
                role: Role::Explorer,
                home: c.home,
                remote: None,
                serial: c.serial,
            };
            self.snap
                .creeps
                .push_named(ObjectKey(c.key), r, || Some(id))
                .expect("creep");
            self.snap.creeps.set_death(row, c.death);
        }
        for (i, &(home, level)) in self.homes.iter().enumerate() {
            let row = self.snap.rooms.push(home, Controller::Mine { level });
            self.snap.rooms.set_energy(
                row,
                RoomEnergy {
                    available: 300,
                    capacity: 300,
                },
            );
            let spawn = pos(home, HOME_SPAWN.0, HOME_SPAWN.1);
            let h = self
                .snap
                .structures
                .push(ObjectKey(1 + i as u128), || {
                    Ok(StructureStatic {
                        kind: StructureType::Spawn,
                        pos: spawn,
                    })
                })
                .expect("spawn");
            self.snap.spawns.push(h, 0, false);
        }
        for &(r, level) in &self.claimed {
            self.snap.rooms.push(r, Controller::Mine { level });
        }
        for (i, &r) in self.observers.iter().enumerate() {
            self.snap
                .structures
                .push(ObjectKey(100 + i as u128), || {
                    Ok(StructureStatic {
                        kind: StructureType::Observer,
                        pos: pos(r, 30, 30),
                    })
                })
                .expect("observer");
        }
        for s in self.seen.clone() {
            for u in &self.users {
                self.snap.rooms.intern_user((*u).to_owned());
            }
            let row = self.snap.rooms.push(s.name, s.controller);
            if let Some(read) = s.read {
                self.snap.rooms.set_intel(row, read);
            }
        }
        for &(r, read) in &self.sorties {
            let row = self.snap.rooms.push(r, Controller::Foreign { level: 5 });
            self.snap.rooms.set_sortie(row, read);
        }
        // Keyed by tile: an object's kind is kept with its key, so a key stands for one structure.
        for &(kind, pos, hits) in &self.structures {
            let tile = u128::from(pos.x().u8()) * 50 + u128::from(pos.y().u8());
            self.snap
                .objects
                .push(
                    ObjectKey(9_000 + tile),
                    || Ok(ObjectStatic { kind, pos }),
                    ObjectRow {
                        amount: 0,
                        total: hits,
                        hits,
                    },
                )
                .expect("structure");
        }
        self.snap.finish();
    }

    fn begin(&mut self) {
        self.take_snapshot();
        let mcfg = MOVEMENT_MMO;
        self.movement.begin(&self.snap, &mcfg);
        let mut rooms = Vec::new();
        self.movement.first_reads(&mcfg, &mut rooms);
        let mut again = Vec::new();
        self.movement.rescans(&mcfg, &mut again);
        rooms.extend(again);
        let plain = vec![0u8; ROOM_AREA];
        for &r in &rooms {
            assert!(self.movement.set_terrain(r, &plain));
            self.movement.set_objects(r, []);
        }
        self.buffer.begin(&self.snap);
        self.spawner.begin(&self.snap, &SPAWN_MMO);
        self.scouting.begin(&self.snap, &self.cfg);
    }

    fn work(&mut self) {
        let mut commit = Commit::default();
        self.scouting.request(&mut self.spawner, &self.cfg, true);
        self.scouting
            .work(
                &self.snap,
                &mut self.movement,
                &mut self.buffer,
                &self.cfg,
                &MOVEMENT_MMO,
                &mut commit,
            )
            .expect("work");
        self.scouting.observe(&self.snap, &self.cfg, &mut commit);
        self.buffer.resolve();
    }

    fn tick(&mut self) {
        self.begin();
        self.work();
        self.seen.clear();
        self.sorties.clear();
        self.structures.clear();
        self.time += 1;
    }

    fn requests(&self) -> Vec<(Role, RoomName, Body, u8)> {
        (0..self.spawner.stats().requests)
            .filter_map(|i| self.spawner.request_at(i))
            .map(|r| {
                let BodySpec::Exact(b) = r.body else {
                    panic!("the explorer's body is exact");
                };
                (r.role, r.home, b, r.priority)
            })
            .collect()
    }

    fn intents(&self) -> Vec<CreepIntent> {
        self.buffer
            .planned()
            .filter(|i| !matches!(i.intent, CreepIntent::Move { .. }))
            .map(|i| i.intent)
            .collect()
    }

    fn moves(&self) -> usize {
        self.buffer
            .planned()
            .filter(|i| matches!(i.intent, CreepIntent::Move { .. }))
            .count()
    }

    fn trip(&self) -> Option<RoomName> {
        self.scouting
            .explorer()
            .and_then(|e| e.trip)
            .map(|t| t.room)
    }
}

// ---- The explorer ----

#[test]
fn a_due_room_requests_one_explorer_of_one_move_part() {
    let mut w = World::new();
    w.tick();
    let body = Body::new(&[Part::Move]).expect("body");
    assert_eq!(
        w.requests(),
        [(Role::Explorer, w.home(), body, PRIORITY_EXPLORER)]
    );
    // Not on a tick the Optional tier does not run.
    w.begin();
    w.scouting.request(&mut w.spawner, &w.cfg, false);
    assert!(w.requests().is_empty());
}

#[test]
fn nothing_is_requested_before_the_record_loads_while_disabled_or_below_the_level() {
    let mut w = World::new();
    w.scouting = Scouting::default();
    w.tick();
    assert!(w.requests().is_empty(), "the record has not loaded");
    assert!(w.scouting.wants_record(&w.cfg));
    let mut w = World::new();
    w.cfg.enabled = false;
    w.tick();
    assert!(w.requests().is_empty(), "disabled");
    assert!(!w.scouting.wants_record(&w.cfg));
    let mut w = World::new();
    w.homes[0].1 = u8::try_from(w.cfg.min_level).expect("level") - 1;
    w.tick();
    assert!(w.requests().is_empty(), "below scout.min_level");
    assert!(w.scouting.homes().is_empty());
}

#[test]
fn nothing_due_requests_nothing_until_the_earliest_refresh() {
    let mut w = World::new();
    w.all_read(w.time);
    let first = w.time;
    w.tick();
    assert!(w.requests().is_empty());
    let (due, next) = w.scouting.due_count(&w.cfg);
    assert_eq!((due, next), (0, first + w.cfg.refresh_ticks));
    w.time = first + w.cfg.refresh_ticks;
    w.tick();
    assert_eq!(w.requests().len(), 1, "every room is due again");
}

#[test]
fn the_explorer_walks_to_the_nearest_due_room_and_moves_on_once_it_is_read() {
    let mut w = World::new();
    w.all_read(w.time);
    // Two rooms due: E3N2 and E1N1.
    let refresh = w.cfg.refresh_ticks;
    for r in ["E3N2", "E1N1"] {
        w.scouting.atlas.put(RoomIntel {
            known: true,
            ..RoomIntel::new(room(r), w.time - refresh)
        });
    }
    let home = w.home();
    w.add_explorer(pos(home, 49, 25));
    w.tick();
    // E3N2 is one room east of the explorer on the east edge.
    assert_eq!(w.trip(), Some(room("E3N2")));
    assert!(w.moves() > 0 || w.scouting.explorer().is_some());
    // It arrives: the room is visible and read.
    w.explorers[0].at = pos(room("E3N2"), 0, 25);
    w.see(room("E3N2"));
    w.tick();
    let e = w.scouting.atlas().get(room("E3N2")).expect("entry");
    assert!(e.known && e.seen == w.time - 1);
    assert_eq!(e.source_count(), 2);
    assert_eq!(w.trip(), Some(room("E1N1")), "the next due room");
    assert!(
        w.scouting.events().iter().any(|ev| matches!(
            ev,
            ScoutEvent::Read {
                first: false,
                changed: false,
                ..
            }
        )) || w.scouting.stats().reads == 1
    );
    assert_eq!(w.scouting.stats().reads, 1);
}

#[test]
fn with_nothing_left_the_explorer_ends() {
    let mut w = World::new();
    w.all_read(w.time);
    let home = w.home();
    w.add_explorer(pos(home, 25, 25));
    w.tick();
    assert_eq!(w.intents(), [CreepIntent::Suicide]);
    assert!(w.scouting.explorer().is_some_and(|e| e.ending));
    // Gone after the suicide: no death counted.
    w.explorers.clear();
    w.tick();
    assert_eq!(w.scouting.stats().deaths, 0);
}

#[test]
fn an_explorer_lost_early_counts_a_death() {
    let mut w = World::new();
    let home = w.home();
    w.add_explorer(pos(room("E3N2"), 10, 10));
    w.tick();
    w.explorers.clear();
    w.tick();
    assert_eq!(w.scouting.stats().deaths, 1);
    assert!(
        w.scouting
            .events()
            .contains(&ScoutEvent::Died { room: room("E3N2") })
    );
    let _ = home;
}

#[test]
fn a_room_with_no_route_is_marked_unreachable_and_waits() {
    let mut w = World::new();
    w.all_read(w.time);
    let refresh = w.cfg.refresh_ticks;
    w.scouting.atlas.put(RoomIntel {
        known: true,
        ..RoomIntel::new(room("E3N2"), w.time - refresh)
    });
    w.router.borrow_mut().fail.push(room("E3N2"));
    let home = w.home();
    w.add_explorer(pos(home, 25, 25));
    w.tick();
    let e = w.scouting.atlas().get(room("E3N2")).expect("entry");
    assert!(e.unreachable && e.known);
    assert_eq!(e.seen, w.time - 1);
    assert!(
        w.scouting
            .events()
            .contains(&ScoutEvent::Unreachable { room: room("E3N2") })
    );
    // Nothing else is due, so the explorer ends next tick.
    w.tick();
    assert_eq!(w.intents(), [CreepIntent::Suicide]);
}

#[test]
fn a_route_longer_than_a_life_from_a_home_is_unreachable_and_elsewhere_passed_over() {
    let mut w = World::new();
    w.all_read(w.time);
    let refresh = w.cfg.refresh_ticks;
    for r in ["E3N2", "E1N1"] {
        w.scouting.atlas.put(RoomIntel {
            known: true,
            ..RoomIntel::new(room(r), w.time - refresh)
        });
    }
    w.router.borrow_mut().long = Some(CREEP_LIFE_TIME as usize);
    // On the home's east edge, E3N2 is the nearer.
    let home = w.home();
    w.add_explorer(pos(home, 49, 25));
    w.tick();
    assert!(
        w.scouting
            .atlas()
            .get(room("E3N2"))
            .is_some_and(|e| e.unreachable),
        "from the home room no life would do"
    );
    // Out of the home room, a too-long route passes the room over and ends the explorer, so a
    // fresh one starts from the home (no search a tick for each far room in turn).
    w.explorers[0].at = pos(room("E2N1"), 25, 25);
    w.tick();
    let e = w.scouting.atlas().get(room("E1N1")).expect("entry");
    assert!(!e.unreachable);
    assert!(w.scouting.skip.contains(&room("E1N1")));
    assert_eq!(w.intents(), [CreepIntent::Suicide]);
}

#[test]
fn a_search_out_of_ops_marks_from_a_home_only() {
    let refresh = cfg().refresh_ticks;
    for (start, marked) in [
        (pos(room("E2N2"), 49, 25), true),
        (pos(room("E2N1"), 49, 25), false),
    ] {
        let mut w = World::new();
        w.all_read(w.time);
        w.scouting.atlas.put(RoomIntel {
            known: true,
            ..RoomIntel::new(room("E3N2"), w.time - refresh)
        });
        w.router.borrow_mut().incomplete.push(room("E3N2"));
        w.add_explorer(start);
        w.tick();
        let e = w.scouting.atlas().get(room("E3N2")).expect("entry");
        assert_eq!(e.unreachable, marked, "from {start:?}");
    }
}

#[test]
fn owned_rooms_that_are_no_home_are_never_due() {
    let mut w = World::new();
    w.all_read(w.time);
    // E3N2 is claimed at level 1 with no spawn: owned, no home, and never read by the snapshot.
    w.scouting.atlas.retain(|e| e.room != room("E3N2"));
    w.claimed.push((room("E3N2"), 1));
    let home = w.home();
    w.add_explorer(pos(home, 49, 25));
    w.tick();
    assert_eq!(w.trip(), None);
    assert_eq!(w.intents(), [CreepIntent::Suicide], "nothing left to take");
    assert_eq!(w.scouting.due_count(&w.cfg).0, 0);
    // An explorer on a trip there drops it once the room is claimed.
    let mut w = World::new();
    w.all_read(w.time);
    w.scouting.atlas.retain(|e| e.room != room("E3N2"));
    w.add_explorer(pos(home, 49, 25));
    w.tick();
    assert_eq!(w.trip(), Some(room("E3N2")));
    w.claimed.push((room("E3N2"), 1));
    w.tick();
    assert_ne!(w.trip(), Some(room("E3N2")));
}

#[test]
fn explorers_keep_out_of_a_room_one_died_in() {
    let mut w = World::new();
    w.all_read(w.time);
    let refresh = w.cfg.refresh_ticks;
    for r in ["E3N2", "E1N1"] {
        w.scouting.atlas.put(RoomIntel {
            known: true,
            ..RoomIntel::new(room(r), w.time - refresh)
        });
    }
    let home = w.home();
    w.add_explorer(pos(room("E3N2"), 10, 10));
    w.tick();
    // It dies there.
    w.explorers.clear();
    w.tick();
    assert_eq!(w.scouting.stats().deaths, 1);
    // The next one goes to E1N1, and its route keeps out of E3N2.
    w.add_explorer(pos(home, 49, 25));
    w.tick();
    assert_eq!(w.trip(), Some(room("E1N1")));
    let avoided = w
        .router
        .borrow()
        .queries
        .last()
        .map(|(_, a)| a.clone())
        .expect("a search");
    assert!(avoided.contains(&room("E3N2")), "{avoided:?}");
    // After scout.refresh_ticks it is a target again.
    w.time += refresh;
    w.tick();
    assert!(w.scouting.deaths.is_empty());
}

#[test]
fn towered_rooms_are_never_targets_and_routes_avoid_them() {
    let mut w = World::new();
    w.all_read(w.time);
    let refresh = w.cfg.refresh_ticks;
    // E3N2 shows another owner's towers and is due; E1N1 is due and plain.
    w.scouting.atlas.put(RoomIntel {
        known: true,
        controller: Controller::Foreign { level: 4 },
        towers: 1,
        ..RoomIntel::new(room("E3N2"), w.time - refresh)
    });
    w.scouting.atlas.put(RoomIntel {
        known: true,
        ..RoomIntel::new(room("E1N1"), w.time - refresh)
    });
    let home = w.home();
    w.add_explorer(pos(home, 25, 25));
    w.tick();
    assert_eq!(w.trip(), Some(room("E1N1")));
    let (due, _) = w.scouting.due_count(&w.cfg);
    assert_eq!(due, 2, "the console counts both");
    let queries = &w.router.borrow().queries;
    let (_, avoided) = queries.last().expect("a search");
    assert!(avoided.contains(&room("E3N2")), "{avoided:?}");
}

#[test]
fn the_explorer_steps_back_out_of_a_towered_room() {
    let mut w = World::new();
    w.all_read(w.time);
    let refresh = w.cfg.refresh_ticks;
    w.scouting.atlas.put(RoomIntel {
        known: true,
        ..RoomIntel::new(room("E1N1"), w.time - refresh)
    });
    // It arrives on the west edge of E3N2 and the read shows another owner's towers.
    w.add_explorer(pos(room("E3N2"), 0, 25));
    w.seen.push(Seen {
        name: room("E3N2"),
        controller: Controller::Foreign { level: 3 },
        read: Some(IntelRead {
            read: true,
            towers: 1,
            ..IntelRead::default()
        }),
    });
    w.tick();
    assert_eq!(w.moves(), 0, "it stands on the edge");
    assert!(w.scouting.events().contains(&ScoutEvent::Retreated {
        room: room("E3N2"),
        towers: 1
    }));
    assert_eq!(w.scouting.stats().retreats, 1);
}

#[test]
fn only_one_explorer_lives() {
    let mut w = World::new();
    let home = w.home();
    w.add_explorer(pos(home, 20, 20));
    w.add_explorer(pos(home, 21, 21));
    w.tick();
    let ends = w
        .intents()
        .iter()
        .filter(|i| matches!(i, CreepIntent::Suicide))
        .count();
    assert_eq!(ends, 1, "the second ends");
    assert!(w.requests().is_empty(), "one is alive");
}

#[test]
fn wants_read_needs_a_due_room_in_reach() {
    let mut w = World::new();
    w.tick();
    let now = w.time;
    let c = w.cfg;
    assert!(w.scouting.wants_read(room("E3N3"), now, &c));
    assert!(
        !w.scouting.wants_read(room("E4N2"), now, &c),
        "out of reach"
    );
    w.scouting.atlas.put(RoomIntel {
        known: true,
        ..RoomIntel::new(room("E3N3"), now)
    });
    assert!(!w.scouting.wants_read(room("E3N3"), now, &c), "fresh");
    assert!(
        w.scouting
            .wants_read(room("E3N3"), now + c.refresh_ticks, &c)
    );
    // A highway room never has a controller: never read.
    let mut far = w.cfg;
    far.max_distance = 3;
    assert!(!w.scouting.wants_read(room("E0N2"), now, &far));
    let mut off = c;
    off.enabled = false;
    assert!(!w.scouting.wants_read(room("E1N1"), now, &off));
    let unloaded = Scouting::default();
    assert!(!unloaded.wants_read(room("E1N1"), now, &c));
}

#[test]
fn the_revision_moves_on_a_new_fact_and_not_on_a_refresh() {
    // Claim scoring (P8.2) ranks again on every revision: a refresh that finds the same facts is
    // saved (its tick moved) but raises none.
    let mut w = World::new();
    w.tick();
    let start = w.scouting.revision();
    w.see(room("E1N1"));
    w.tick();
    let first = w.scouting.revision();
    assert_ne!(first, start, "a first read");
    assert!(w.scouting.take_save(&w.cfg));
    w.time += w.cfg.refresh_ticks;
    w.see(room("E1N1"));
    w.tick();
    assert_eq!(w.scouting.revision(), first, "the same facts again");
    assert!(w.scouting.is_dirty(), "the new tick is saved");
}

/// ADR-054 amendment 2, the user's report (2026-12-09): a sortie that cleared its target found
/// nothing there, but the ranking kept the room's level's value and launched at it again. A whole
/// read now puts what a sortie could strike in the atlas: the room's objectives (not its ramparts,
/// walls, roads or controller, and only with hits read); a read that is not whole counts nothing.
#[test]
fn a_sorties_whole_read_counts_what_is_left_to_strike() {
    let mut w = World::new();
    let r = room("E3N2");
    let seen = w.time - 9_000;
    let mut e = RoomIntel::new(r, seen);
    e.known = true;
    e.controller = Controller::Foreign { level: 5 };
    w.scouting.atlas.put(e);
    w.tick();
    let whole = SortieRead {
        read: true,
        whole: true,
        holder: Some(0),
        ..SortieRead::default()
    };
    let at = |x, y| pos(r, x, y);
    let standing = |w: &mut World| {
        w.structures = vec![
            (
                ObjectKind::Hostile(StructureType::Extension),
                at(20, 20),
                EXTENSION_HITS,
            ),
            (ObjectKind::Container, at(21, 20), CONTAINER_HITS),
            (ObjectKind::Hostile(StructureType::Rampart), at(22, 20), 1),
            (
                ObjectKind::Hostile(StructureType::Controller),
                at(23, 20),
                1,
            ),
            (ObjectKind::Wall, at(24, 20), 1),
        ];
    };
    let strikes = |w: &World| w.scouting.atlas().get(r).expect("entry").strikes;
    // Partly read: the count stays unknown.
    standing(&mut w);
    w.sorties.push((
        r,
        SortieRead {
            whole: false,
            ..whole
        },
    ));
    w.tick();
    assert_eq!(strikes(&w), None, "not a whole read");
    // Whole: the extension and the container. Of the kinds the combat-math audit named, the
    // keeper's lair and the invader core have no build cost (`construction_cost` is none), and
    // the spawn's hits were not read, so none of them counts.
    let start = w.scouting.revision();
    standing(&mut w);
    for (kind, x) in [
        (StructureType::KeeperLair, 24),
        (StructureType::InvaderCore, 25),
    ] {
        assert_eq!(kind.construction_cost(), None);
        w.structures.push((ObjectKind::Hostile(kind), at(x, 21), 1));
    }
    w.structures
        .push((ObjectKind::Hostile(StructureType::Spawn), at(26, 21), 0));
    w.sorties.push((r, whole));
    w.tick();
    assert_eq!(strikes(&w), Some(2));
    assert_ne!(w.scouting.revision(), start, "the ranking is due again");
    assert_eq!(
        w.scouting.atlas().get(r).expect("entry").seen,
        seen,
        "only what can be struck was counted"
    );
    // Cleared: only the barriers and the controller are left.
    w.structures = vec![
        (ObjectKind::Hostile(StructureType::Rampart), at(22, 20), 1),
        (
            ObjectKind::Hostile(StructureType::Controller),
            at(23, 20),
            1,
        ),
    ];
    w.sorties.push((r, whole));
    w.tick();
    assert_eq!(strikes(&w), Some(0));
    // A read with no holder (the controller lost, as E8N57's downgrading one will be) counts
    // nothing, but marks the room not held, so the ranking leaves it out (`NotHeld`) rather than
    // sending sorties that abort on their read (the combat-math audit).
    standing(&mut w);
    let start = w.scouting.revision();
    w.sorties.push((
        r,
        SortieRead {
            holder: None,
            ..whole
        },
    ));
    w.tick();
    assert_eq!(strikes(&w), Some(0));
    let e = *w.scouting.atlas().get(r).expect("entry");
    assert_eq!(e.controller, Controller::Neutral);
    assert!(!e.held_by_other(w.time));
    assert_eq!(e.seen, seen, "only the controller was read");
    assert_ne!(w.scouting.revision(), start, "the ranking is due again");
    // Already not held: nothing changes.
    let start = w.scouting.revision();
    w.sorties.push((
        r,
        SortieRead {
            holder: None,
            ..whole
        },
    ));
    w.tick();
    assert_eq!(w.scouting.revision(), start);
}

/// The combat-math audit: a sortie's read with no holder ends another's reservation too, and
/// leaves a room with no entry out.
#[test]
fn a_reservation_a_sortie_finds_ended_is_dropped() {
    let mut a = Atlas::default();
    let r = room("E3N2");
    let mut e = RoomIntel::new(r, 1);
    e.known = true;
    e.controller = Controller::Neutral;
    e.reserved = Reserved::Other { until: 5_000 };
    a.put(e);
    assert!(a.note_unheld(r));
    let e = a.get(r).expect("kept");
    assert_eq!(e.reserved, Reserved::None);
    assert!(!e.held_by_other(1));
    assert!(!a.note_unheld(r), "nothing left to drop");
    assert!(!a.note_unheld(room("W9S9")), "no entry");
}

#[test]
fn a_sorties_read_of_safe_mode_is_kept_in_the_atlas_until_it_ends() {
    // ADR-058, from the live run: a sortie aborted on its target owner's safe mode, but the atlas,
    // read before the safe mode began, kept the room first in the ranking.
    let mut w = World::new();
    let r = room("E3N2");
    let seen = w.time - 9_000;
    let mut e = RoomIntel::new(r, seen);
    e.known = true;
    e.controller = Controller::Foreign { level: 5 };
    w.scouting.atlas.put(e);
    w.tick();
    let start = w.scouting.revision();
    let ticks = SAFE_MODE_DURATION - 100;
    let read = SortieRead {
        read: true,
        holder: Some(0),
        safe_mode: ticks,
        ..SortieRead::default()
    };
    let now = w.time;
    w.sorties.push((r, read));
    w.tick();
    let e = *w.scouting.atlas().get(r).expect("entry");
    assert_eq!(e.safe_until, now + ticks, "the safe mode's end");
    assert_eq!(e.seen, seen, "only the controller was read");
    let first = w.scouting.revision();
    assert_ne!(first, start, "the ranking is due again");
    assert!(w.scouting.is_dirty(), "saved");
    // The next tick's read gives the same end, a tick less left: nothing changes.
    w.sorties.push((
        r,
        SortieRead {
            safe_mode: ticks - 1,
            ..read
        },
    ));
    w.tick();
    assert_eq!(
        w.scouting.atlas().get(r).expect("entry").safe_until,
        now + ticks
    );
    assert_eq!(w.scouting.revision(), first, "the same end");
    // A read with no holder (the controller lost, or its owner could not be read, V503) says
    // nothing of the safe mode; it marks the room not held (ADR-054 amendment 2), put back here
    // for the rest of the test.
    w.sorties.push((
        r,
        SortieRead {
            holder: None,
            safe_mode: 0,
            ..read
        },
    ));
    w.tick();
    let e = *w.scouting.atlas().get(r).expect("entry");
    assert_eq!(e.safe_until, now + ticks);
    assert_eq!(e.controller, Controller::Neutral, "no holder read");
    w.scouting.atlas.put(RoomIntel {
        controller: Controller::Foreign { level: 5 },
        ..e
    });
    let first = w.scouting.revision();
    // A read with no safe mode before its end (a nuke's landing ends one, V332) ends it in the
    // atlas.
    w.sorties.push((
        r,
        SortieRead {
            safe_mode: 0,
            ..read
        },
    ));
    w.tick();
    assert_eq!(w.scouting.atlas().get(r).expect("entry").safe_until, 0);
    let ended = w.scouting.revision();
    assert_ne!(ended, first, "no safe mode now");
    // A safe mode read to its natural end: on its end tick the getter reads none, and the atlas
    // already counts it over, so nothing changes.
    let short = 2;
    let start = w.time;
    w.sorties.push((
        r,
        SortieRead {
            safe_mode: short,
            ..read
        },
    ));
    w.tick();
    let begun = w.scouting.revision();
    assert_ne!(begun, ended, "a new safe mode");
    while w.time < start + short {
        w.tick();
    }
    w.sorties.push((
        r,
        SortieRead {
            safe_mode: 0,
            ..read
        },
    ));
    w.tick();
    assert_eq!(w.scouting.revision(), begun, "ended as the atlas expected");
    // With scouting off, the atlas loaded is still the ranking's, so the read still counts.
    w.cfg.enabled = false;
    let off = w.time;
    w.sorties.push((r, read));
    w.tick();
    assert_eq!(
        w.scouting.atlas().get(r).expect("entry").safe_until,
        off + ticks
    );
    w.cfg.enabled = true;
    w.sorties.push((
        r,
        SortieRead {
            safe_mode: 0,
            ..read
        },
    ));
    w.tick();
    // A room the atlas lacks gets no entry from a sortie's read.
    let other = room("E1N3");
    assert!(w.scouting.atlas().get(other).is_none());
    w.sorties.push((other, read));
    w.tick();
    assert!(w.scouting.atlas().get(other).is_none());
    // Nor does a row the sortie did not read.
    w.sorties.push((
        r,
        SortieRead {
            read: false,
            ..read
        },
    ));
    w.tick();
    assert_eq!(w.scouting.atlas().get(r).expect("entry").safe_until, 0);
}

#[test]
fn the_record_is_saved_when_changed_at_most_once_per_window() {
    let mut w = World::new();
    w.tick();
    assert!(!w.scouting.take_save(&w.cfg), "nothing changed");
    w.see(room("E1N1"));
    w.tick();
    assert!(w.scouting.is_dirty());
    assert!(w.scouting.take_save(&w.cfg));
    w.see(room("E1N2"));
    w.tick();
    assert!(!w.scouting.take_save(&w.cfg), "within scout.save_ticks");
    w.time += w.cfg.save_ticks;
    w.tick();
    assert!(w.scouting.take_save(&w.cfg));
    let mut out = Vec::new();
    w.scouting.payload(&mut out, MAX_PAYLOAD);
    let back = Atlas::decode(&out).expect("decodes");
    assert_eq!(back.len(), 2);
    // A record that could not be read is never written over.
    let mut s = Scouting::default();
    s.loaded(RecordLoad::Unavailable).expect("loads");
    assert!(!s.save_due(&w.cfg));
}

#[test]
fn a_loaded_record_is_used_and_a_bad_one_refused() {
    let a = sample_atlas();
    let mut out = Vec::new();
    a.encode(&mut out, MAX_PAYLOAD);
    let mut s = Scouting::default();
    assert_eq!(s.loaded(RecordLoad::Payload(&out)), Ok(()));
    assert_eq!(s.atlas(), &a);
    assert!(!s.is_dirty());
    let mut s = Scouting::default();
    assert_eq!(
        s.loaded(RecordLoad::Payload(&out[..3])),
        Err(RecordError::Short)
    );
    assert!(
        s.is_loaded() && s.is_dirty(),
        "written again on the next save"
    );
}

#[test]
fn rooms_out_of_every_homes_reach_are_pruned_when_the_homes_change() {
    let mut w = World::new();
    w.scouting.atlas.put(RoomIntel::new(room("E1N1"), 10));
    w.scouting.atlas.put(RoomIntel::new(room("E9N9"), 10));
    w.tick();
    assert!(w.scouting.atlas().get(room("E9N9")).is_none());
    assert!(w.scouting.atlas().get(room("E1N1")).is_some());
    assert!(
        w.scouting
            .events()
            .contains(&ScoutEvent::Pruned { rooms: 1 })
    );
    // A second home near E9N9 keeps what is read there.
    w.scouting.atlas.put(RoomIntel::new(room("E9N9"), 10));
    w.homes.push((room("E8N8"), 5));
    w.tick();
    assert!(w.scouting.atlas().get(room("E9N9")).is_some());
}

// ---- Observers ----

/// A home at E13N13 (so every room within `OBSERVER_RANGE` of it lies off this sector's center),
/// reaching one room past the range, at level `level`, with an observer.
fn observing(level: u8) -> World {
    let mut w = World::new();
    w.homes = vec![(room("E13N13"), level)];
    w.cfg.max_distance = OBSERVER_RANGE + 1;
    w.observers = vec![room("E13N13")];
    w
}

#[test]
fn an_observer_looks_at_the_stalest_due_room_in_range() {
    let level = (1..=8u8)
        .find(|&l| StructureType::Observer.controller_structures(u32::from(l)) > 0)
        .expect("an observer at some level");
    let mut w = observing(level);
    w.all_read(w.time);
    let refresh = w.cfg.refresh_ticks;
    let r = OBSERVER_RANGE as i32;
    let home = w.home();
    let edge = home.checked_add((r, 0)).expect("room");
    let older = home.checked_add((-r, 2)).expect("room");
    let past = home.checked_add((r + 1, 0)).expect("room");
    // Due: one at the range's edge read long ago, one read longer ago, one past the range.
    let start = w.time;
    for (room, seen) in [(edge, 10), (older, 5), (past, 1)] {
        w.scouting.atlas.put(RoomIntel {
            known: true,
            ..RoomIntel::new(room, seen)
        });
    }
    // The other rooms are not due yet, for the three ticks below.
    w.time = start + refresh - 10;
    w.tick();
    assert_eq!(
        w.scouting
            .looks()
            .iter()
            .map(|l| l.room)
            .collect::<Vec<_>>(),
        [older],
        "the oldest in range"
    );
    // Once it is read, the next look goes to the edge room, never past the range.
    w.scouting.atlas.put(RoomIntel {
        known: true,
        ..RoomIntel::new(older, w.time)
    });
    w.tick();
    assert_eq!(
        w.scouting
            .looks()
            .iter()
            .map(|l| l.room)
            .collect::<Vec<_>>(),
        [edge]
    );
    // A visible room is not looked at: it is read for free.
    w.see(edge);
    w.tick();
    assert!(w.scouting.looks().is_empty(), "{:?}", w.scouting.looks());
    assert!(w.scouting.stats().looks >= 2);
}

#[test]
fn a_room_never_seen_comes_before_any_read_one() {
    let mut w = observing(8);
    w.all_read(w.time);
    let home = w.home();
    let never = home.checked_add((3, 2)).expect("room");
    assert!(crate::economy::is_remote_room(never));
    w.scouting.atlas.retain(|e| e.room != never);
    let refresh = w.cfg.refresh_ticks;
    w.scouting.atlas.put(RoomIntel {
        known: true,
        ..RoomIntel::new(home.checked_add((1, 1)).expect("room"), 0)
    });
    // The other rooms are not due yet; the one read at tick 0 and the one never read are.
    w.time += refresh - 1;
    w.tick();
    assert_eq!(
        w.scouting.looks().first().map(|l| l.room),
        Some(never),
        "no read at all comes first"
    );
}

#[test]
fn no_observer_looks_below_its_level_when_nothing_is_due_or_when_off() {
    let below = (1..=8u8)
        .rev()
        .find(|&l| StructureType::Observer.controller_structures(u32::from(l)) == 0)
        .expect("a level without observers");
    let mut w = observing(below);
    w.tick();
    assert!(w.scouting.looks().is_empty(), "inactive below its level");
    let mut w = observing(8);
    w.all_read(w.time);
    w.tick();
    assert!(w.scouting.looks().is_empty(), "nothing due");
    let mut w = observing(8);
    w.cfg.observers = false;
    w.tick();
    assert!(w.scouting.looks().is_empty(), "observers off");
}

#[test]
fn a_look_that_gives_no_vision_waits() {
    let mut w = observing(8);
    w.all_read(w.time);
    let home = w.home();
    let far = home.checked_add((OBSERVER_RANGE as i32, 0)).expect("room");
    w.scouting.atlas.retain(|e| e.room != far);
    w.tick();
    assert_eq!(
        w.scouting
            .looks()
            .iter()
            .map(|l| l.room)
            .collect::<Vec<_>>(),
        [far]
    );
    // The room does not show on the next tick (past the world's border, say).
    w.tick();
    assert!(
        w.scouting
            .events()
            .contains(&ScoutEvent::Unseen { room: far })
    );
    let e = w.scouting.atlas().get(far).expect("entry");
    assert!(e.unreachable && !e.known);
    assert!(
        w.scouting.looks().is_empty(),
        "it waits scout.refresh_ticks"
    );
}

#[test]
fn two_observers_take_two_rooms() {
    let mut w = observing(8);
    w.homes.push((room("E15N13"), 8));
    w.observers.push(room("E15N13"));
    w.tick();
    let looks: Vec<RoomName> = w.scouting.looks().iter().map(|l| l.room).collect();
    assert_eq!(looks.len(), 2);
    assert_ne!(looks[0], looks[1]);
}
