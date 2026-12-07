//! Tests of the sortie telemetry (P11.6, ADR-066): the cost of a body, the end codes, the fight's
//! tally of damage gross and as read, the payload's round trip and refusals, and the ring with its
//! load. Expectations derive from the constants (`BODYPART_COST`, `LAB_BOOST_ENERGY`,
//! `LAB_BOOST_MINERAL`, `DISMANTLE_POWER`, `CONSTRUCTION_COST`).

use rustedscreep_consts::{
    DISMANTLE_POWER, LAB_BOOST_ENERGY, LAB_BOOST_MINERAL, Part, ResourceType, RoomName,
    StructureType,
};

use super::breaker_breach::{Fell, Known};
use super::breaker_survival::Why as BreakerWhy;
use super::breaker_target_tests::{Handles, tile};
use super::sortie::{Abort, Bar};
use super::telemetry::*;
use crate::signing::RecordLoad;
use crate::snapshot::BodyPartRead;

fn room(name: &str) -> RoomName {
    name.parse().expect("room")
}

/// Every end, each once.
fn every_end() -> Vec<End> {
    let mut ends = vec![
        End::Cleared,
        End::Died,
        End::StageTime,
        End::BoostTime,
        End::Short,
        End::Threat,
        End::Death,
        End::Life,
        End::Verdict,
        End::Tough,
        End::NoWay,
        End::Off,
        End::Defended,
    ];
    ends.extend(
        [Bar::Ally, Bar::SafeMode, Bar::Closed, Bar::Lost]
            .into_iter()
            .map(End::Target),
    );
    ends.extend(
        [
            BreakerWhy::NoWork,
            BreakerWhy::ToughGone,
            BreakerWhy::Stalled,
            BreakerWhy::Survival,
            BreakerWhy::Outrepaired,
            BreakerWhy::Life,
            BreakerWhy::NoRegrets,
        ]
        .into_iter()
        .map(End::Breaker),
    );
    ends
}

/// A report with every part filled.
fn full_report(n: u32) -> Report {
    let mut fight = Fight::begin(84_000_900, 5_000, 1_000);
    fight.ticks = 41;
    fight.strikes = 33;
    fight.dealt = 165_000;
    fight.taken_off = 101_234;
    fight.first_kill = Some((19, 14));
    fight.hits = 4_400;
    fight.tough = 400;
    fight.barriers = 1;
    Report {
        home: room("E7N57"),
        target: room("E8N57"),
        launched: 84_000_000 + n,
        ended: 84_001_200 + n,
        end: End::Breaker(BreakerWhy::NoRegrets),
        died: false,
        spend: Some(Spend {
            tough: 10,
            work: 25,
            moves: 15,
            energy: 4_210,
            compounds: 1_500,
        }),
        plan: Some(Planned {
            etk: 12,
            etk_latest: 30,
            survival: 240,
            fire: 1_800,
            repair: 1_600,
            dismantle: 5_000,
        }),
        fight: Some(fight),
        kills: 2,
        value: 15_000 + 3_000,
    }
}

/// A sortie rebuilt after a reset that never fought: no plan, no fight.
fn sparse_report() -> Report {
    Report {
        home: room("W1N1"),
        target: room("W2N1"),
        launched: 7,
        ended: 9,
        end: End::Target(Bar::SafeMode),
        died: true,
        spend: None,
        plan: None,
        fight: None,
        kills: 0,
        value: 0,
    }
}

fn payload(reports: &[Report]) -> Vec<u8> {
    let mut t = Telemetry::default();
    t.no_record();
    for &r in reports {
        t.add(r);
    }
    let mut out = Vec::new();
    t.payload(&mut out);
    out
}

/// SPEC §4b: "log the cost (energy and boosts)". Each part's `BODYPART_COST`, and each boosted
/// part's `LAB_BOOST_ENERGY` and `LAB_BOOST_MINERAL`, whatever its compound.
#[test]
fn a_body_costs_its_parts_and_its_boosts() {
    let part = |part, boost| BodyPartRead { part, boost };
    let body = [
        part(Part::Tough, Some(ResourceType::CatalyzedGhodiumAlkalide)),
        part(Part::Tough, Some(ResourceType::CatalyzedGhodiumAlkalide)),
        part(Part::Work, Some(ResourceType::CatalyzedZynthiumAcid)),
        part(Part::Work, None),
        part(Part::Work, None),
        part(Part::Move, None),
        part(Part::Move, Some(ResourceType::CatalyzedZynthiumAlkalide)),
    ];
    let s = Spend::of_body(&body);
    assert_eq!((s.tough, s.work, s.moves), (2, 3, 2));
    let parts: u32 = body.iter().map(|p| p.part.cost()).sum();
    let boosted = 4;
    assert_eq!(s.energy, parts + boosted * LAB_BOOST_ENERGY);
    assert_eq!(s.compounds, boosted * LAB_BOOST_MINERAL);
    assert_eq!(Spend::of_body(&[]), Spend::default());
}

/// Each end has its own code, and the code gives it back; a code past the table is refused. An
/// abort's text is the sortie's own.
#[test]
fn each_end_keeps_its_code_and_its_text() {
    let ends = every_end();
    let mut codes: Vec<u8> = ends.iter().map(|e| e.code()).collect();
    for (&e, &c) in ends.iter().zip(&codes) {
        assert_eq!(End::from_code(c), Some(e), "{e:?}");
    }
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), ends.len(), "codes are distinct");
    let past = codes.last().copied().expect("codes") + 1;
    assert_eq!(End::from_code(past), None);
    assert_eq!(End::from_code(u8::MAX), None);
    assert_eq!(
        End::Breaker(BreakerWhy::Stalled).as_str(),
        Abort::Breaker(BreakerWhy::Stalled).as_str()
    );
    assert_eq!(
        End::Target(Bar::Ally).as_str(),
        Abort::Target(Bar::Ally).as_str()
    );
    assert_eq!(End::Defended.as_str(), Abort::Defended.as_str());
}

/// No abort: cleared once it reached Leave, else a death; an abort keeps its reason.
#[test]
fn a_sortie_ends_cleared_dead_or_aborted() {
    assert_eq!(End::of(None, true), End::Cleared);
    assert_eq!(End::of(None, false), End::Died);
    assert_eq!(
        End::of(Some(Abort::Breaker(BreakerWhy::ToughGone)), true),
        End::Breaker(BreakerWhy::ToughGone)
    );
    assert_eq!(
        End::of(
            Some(Abort::Short {
                compound: ResourceType::CatalyzedGhodiumAlkalide,
                missing: 30,
            }),
            true
        ),
        End::Short
    );
}

/// The user's "Read and gross": the dismantle of every strike sent, and the hits each took off as
/// the next read shows, net of the towers' repair; a felling strike counts the hits it found. A
/// strike takes off at most its power (`dismantle.js`: `Math.min(power, hits)`, V537), so a fall or
/// a loss past it between two reads is not counted as the strike's.
#[test]
fn the_fight_counts_damage_gross_and_as_read() {
    let mut h = Handles::new();
    let spawn_at = tile(20, 20);
    let power = 10 * DISMANTLE_POWER;
    let repair = power / 4;
    let start = 2 * power;
    let spawn = |h: &mut Handles, hits| h.building(StructureType::Spawn, spawn_at, hits);
    let known = Known {
        tile: spawn_at,
        kind: StructureType::Spawn,
    };
    let strike = Some((known, true, power));
    let mut f = Fight::begin(100, 5_000, 1_000);
    // Tick 100: it strikes the spawn at full hits.
    let b = [spawn(&mut h, start)];
    f.tick(100, 5_000, 1_000, None, &b, strike);
    assert_eq!(f.pending(), Some(known));
    // Tick 101: the strike less a tower's repair shows; it strikes again.
    let second = start - power + repair;
    let b = [spawn(&mut h, second)];
    f.tick(101, 4_900, 900, None, &b, strike);
    assert_eq!(f.taken_off, power - repair);
    // Tick 102: every tower repaired it as much as the strike: nothing more taken off.
    let b = [spawn(&mut h, second)];
    f.tick(102, 4_800, 800, None, &b, strike);
    assert_eq!(f.taken_off, power - repair);
    // Tick 103: one tower's repair again; it strikes what is left, less than one strike.
    let third = second - power + repair;
    assert!(third < power);
    let b = [spawn(&mut h, third)];
    f.tick(103, 4_700, 700, None, &b, strike);
    assert_eq!(f.taken_off, 2 * (power - repair));
    // Tick 104: it fell to the last strike, which took off the hits it found.
    let fell = Fell {
        known,
        passing: false,
        target: true,
    };
    f.tick(104, 4_600, 600, Some(fell), &[], None);
    assert_eq!(f.taken_off, start, "every hit it had, net of the repair");
    assert_eq!(f.strikes, 4);
    assert_eq!(f.dealt, 4 * power);
    // The gap: one tower's repair twice, a whole strike repaired once, and the last one's overkill.
    assert_eq!(f.dealt - f.taken_off, 2 * repair + power + (power - third));
    assert_eq!(f.first_kill, Some((104 - 100, 4)));
    assert_eq!(f.pending(), None);
    assert_eq!((f.ticks, f.hits_in, f.tough_in), (5, 5_000, 1_000));
    assert_eq!((f.hits, f.tough), (4_600, 600));
    assert_eq!(f.barriers, 0);

    // Past the strike's power: another attacker takes 3 strikes' worth between two reads, then
    // the owner destroys the spawn while it holds more than one strike's hits.
    let mut f = Fight::begin(200, 5_000, 1_000);
    let b = [spawn(&mut h, start + 3 * power)];
    f.tick(200, 5_000, 1_000, None, &b, strike);
    let b = [spawn(&mut h, start)];
    f.tick(201, 5_000, 1_000, None, &b, strike);
    assert_eq!(f.taken_off, power, "at most the strike's power");
    let gone = Fell {
        known,
        passing: false,
        target: true,
    };
    f.tick(202, 5_000, 1_000, Some(gone), &[], None);
    assert_eq!(f.taken_off, 2 * power, "at most the strike's power");
    assert_eq!(f.first_kill, Some((2, 2)));
}

/// A broken rampart counts as a barrier and is no kill; a passing kill is not the first kill of a
/// target; a strike whose structure the read does not hold is not taken for a fall on a fight tick.
#[test]
fn barriers_and_passing_kills_are_counted_apart() {
    let mut h = Handles::new();
    let at = tile(10, 10);
    let rampart = Known {
        tile: at,
        kind: StructureType::Rampart,
    };
    let ext = Known {
        tile: tile(11, 10),
        kind: StructureType::Extension,
    };
    let power = DISMANTLE_POWER;
    let mut f = Fight::begin(0, 100, 0);
    let b = [h.building(StructureType::Rampart, at, power)];
    f.tick(0, 100, 0, None, &b, Some((rampart, false, power)));
    let fell = |known| Fell {
        known,
        passing: false,
        target: false,
    };
    f.tick(1, 100, 0, Some(fell(rampart)), &[], None);
    assert_eq!((f.barriers, f.first_kill, f.taken_off), (1, None, power));
    let b = [h.building(StructureType::Extension, ext.tile, power)];
    f.tick(2, 100, 0, None, &b, Some((ext, false, power)));
    f.tick(3, 100, 0, Some(fell(ext)), &[], None);
    assert_eq!(f.first_kill, None, "a passing kill is no target's");
    assert_eq!(f.taken_off, 2 * power);
    // Not held by the read and not seen to fall: no hits counted, no fall.
    let b = [h.building(StructureType::Extension, ext.tile, power)];
    f.tick(4, 100, 0, None, &b, Some((ext, true, power)));
    f.tick(5, 100, 0, None, &[], None);
    assert_eq!(f.taken_off, 2 * power);
    assert_eq!(f.pending(), None);
}

/// ADR-065's audit L5: the strike sent as it left, settled by one read that holds it by id: gone
/// from the read, it fell; standing, its hits taken off count.
#[test]
fn the_strike_before_a_leave_is_settled_by_its_read() {
    let mut h = Handles::new();
    let at = tile(30, 30);
    let known = Known {
        tile: at,
        kind: StructureType::Spawn,
    };
    let power = 4 * DISMANTLE_POWER;
    let mut f = Fight::begin(0, 100, 0);
    let b = [h.building(StructureType::Spawn, at, power)];
    f.tick(0, 100, 0, None, &b, Some((known, true, power)));
    assert_eq!(
        f.settle_by_id(&[], 1),
        Some(Settled::Fell(StructureType::Spawn))
    );
    assert_eq!((f.taken_off, f.first_kill), (power, Some((1, 1))));
    assert_eq!(f.settle_by_id(&[], 2), None, "settled once");
    let b = [h.building(StructureType::Spawn, at, 3 * power)];
    f.tick(2, 100, 0, None, &b, Some((known, true, power)));
    let b = [h.building(StructureType::Spawn, at, 2 * power)];
    assert_eq!(f.settle_by_id(&b, 3), Some(Settled::Stands));
    assert_eq!(f.taken_off, 2 * power);
}

/// A report survives the payload: every part, and a rebuilt sortie's empty parts; each report
/// takes [`REPORT_LEN`] bytes after the count.
#[test]
fn a_report_round_trips() {
    let reports = [full_report(0), sparse_report(), full_report(1)];
    let bytes = payload(&reports);
    assert_eq!(bytes.len(), 1 + reports.len() * REPORT_LEN);
    assert_eq!(decode(&bytes), Ok(reports.to_vec()));
    let mut no_kill = full_report(2);
    if let Some(f) = no_kill.fight.as_mut() {
        f.first_kill = None;
    }
    assert_eq!(decode(&payload(&[no_kill])), Ok(vec![no_kill]));
    for end in every_end() {
        let r = Report {
            end,
            ..sparse_report()
        };
        assert_eq!(decode(&payload(&[r])), Ok(vec![r]));
    }
}

/// A payload cut short, too long, over the cap, or with a code this build does not know is
/// refused.
#[test]
fn a_bad_payload_is_refused() {
    assert_eq!(decode(&[]), Err(RecordError::Short));
    assert_eq!(decode(&[0]), Ok(Vec::new()));
    let one = payload(&[full_report(0)]);
    assert_eq!(decode(&one[..one.len() - 1]), Err(RecordError::Short));
    let mut long = one.clone();
    long.push(0);
    assert_eq!(decode(&long), Err(RecordError::Long));
    let over = u8::try_from(MAX_REPORTS + 1).expect("small");
    assert_eq!(decode(&[over]), Err(RecordError::TooMany(over)));
    // The end code is the payload's 14th byte after the count (two rooms, two ticks).
    let mut bad_end = one.clone();
    bad_end[1 + 12] = u8::MAX;
    assert_eq!(decode(&bad_end), Err(RecordError::Code("end", u8::MAX)));
    let mut bad_flags = one;
    bad_flags[1 + 13] = 0x80;
    assert_eq!(decode(&bad_flags), Err(RecordError::Code("flags", 0x80)));
}

/// The ring keeps the newest [`MAX_REPORTS`], oldest first.
#[test]
fn the_record_keeps_the_newest_reports() {
    let mut t = Telemetry::default();
    t.no_record();
    let extra = 3;
    for n in 0..u32::try_from(MAX_REPORTS).expect("small") + extra {
        t.add(full_report(n));
    }
    assert_eq!(t.reports().len(), MAX_REPORTS);
    assert_eq!(
        t.reports().first().map(|r| r.launched),
        Some(full_report(extra).launched)
    );
    assert_eq!(
        t.reports().last().map(|r| r.launched),
        Some(full_report(u32::try_from(MAX_REPORTS).expect("small") + extra - 1).launched)
    );
    let totals = t.totals();
    let one = full_report(0);
    let n = u64::try_from(MAX_REPORTS).expect("small");
    assert_eq!(totals.sorties, u32::try_from(MAX_REPORTS).expect("small"));
    assert_eq!(
        totals.energy,
        n * u64::from(one.spend.expect("spend").energy)
    );
    assert_eq!(totals.value, n * u64::from(one.value));
    assert_eq!(totals.dealt, n * u64::from(one.fight.expect("fight").dealt));
}

/// Reports that end before the record loads follow the loaded ones, and are written then; a load
/// with nothing new writes nothing.
#[test]
fn reports_before_the_load_follow_the_loaded_ones() {
    let old = payload(&[full_report(0)]);
    let mut t = Telemetry::default();
    assert_eq!(t.state(), RecordState::Loading);
    t.add(full_report(5));
    assert!(!t.take_save(), "not before the load");
    assert_eq!(t.loaded(RecordLoad::Payload(&old)), Ok(()));
    assert_eq!(t.reports(), &[full_report(0), full_report(5)]);
    assert!(t.take_save());
    assert!(!t.take_save(), "once");
    t.save_failed();
    assert!(t.take_save(), "again after a failed write");
    let mut quiet = Telemetry::default();
    assert_eq!(quiet.loaded(RecordLoad::Payload(&old)), Ok(()));
    assert!(!quiet.take_save());
    assert_eq!(quiet.loaded(RecordLoad::Empty), Ok(()), "loads once");
    assert_eq!(quiet.reports().len(), 1);
}

/// A record this build refuses is written over once a report comes; one that could not be read is
/// never written in this global; with no segment, reports live in the heap.
#[test]
fn a_refused_record_is_replaced_and_an_unread_one_kept() {
    let mut refused = Telemetry::default();
    assert_eq!(
        refused.loaded(RecordLoad::Refused),
        Err(RecordError::Refused)
    );
    assert!(!refused.take_save());
    refused.add(full_report(0));
    assert!(refused.take_save());
    let mut garbled = Telemetry::default();
    assert_eq!(
        garbled.loaded(RecordLoad::Payload(&[3])),
        Err(RecordError::Short)
    );
    assert_eq!(garbled.state(), RecordState::Kept);
    let mut unread = Telemetry::default();
    unread.add(full_report(0));
    assert_eq!(
        unread.loaded(RecordLoad::Unavailable),
        Err(RecordError::Unavailable)
    );
    unread.add(full_report(1));
    assert!(!unread.take_save());
    assert_eq!(unread.reports().len(), 2);
    let mut heap = Telemetry::default();
    heap.no_record();
    heap.add(full_report(0));
    assert!(!heap.take_save());
    assert_eq!(heap.state(), RecordState::NoRecord);
}
