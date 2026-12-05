//! Tests for the combat simulation (P10.5, ADR-057). Expectations come from the constants and from
//! independent models: the towers' `kill_ticks` (P7.2) for a member's death, a loop written here for
//! a structure's fall under repair, the engine's damage model (`damage_taken`, V287) recomputed
//! here, and a second engine (`contest`) that plays defenders who switch from tick to tick (ADR-057
//! amendment 1), never from the simulation's own figures.

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    ATTACK_POWER, Boost, CREEP_LIFE_TIME, CREEP_SPAWN_TIME, HEAL_POWER, LAB_BOOST_ENERGY, Part,
    Position, ROOM_SIZE, ResourceType, RoomCoordinate, RoomName, SPAWN_ENERGY_CAPACITY,
    StructureType, TOWER_FALLOFF_RANGE, TOWER_POWER_ATTACK, TOWER_POWER_REPAIR,
    extension_energy_capacity, rampart_hits_max,
};

use super::boosts::{PlanInput, Stock, breach_for, plan};
use super::formation::{MAX_MEMBERS, Member};
use super::heal::plan_heals;
use super::sim::*;
use super::targets::{ECONOMY, TargetKind, reserved_value};
use crate::config::{OFFENSE_MMO, OffenseConfig};
use crate::defense::{Shot, damage_taken, kill_ticks, tower_amount};
use crate::snapshot::{BodyPartRead, LAB_RESOURCES};

use ResourceType as R;

/// A seeded xorshift64, so every run sees the same values.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn room() -> RoomName {
    "W1N1".parse().expect("room")
}

fn at(x: u8, y: u8) -> Position {
    Position::new(
        RoomCoordinate::new(x).expect("x"),
        RoomCoordinate::new(y).expect("y"),
        room(),
    )
}

fn plain(part: Part) -> BodyPartRead {
    BodyPartRead { part, boost: None }
}

fn boosted(part: Part, boost: ResourceType) -> BodyPartRead {
    BodyPartRead {
        part,
        boost: Some(boost),
    }
}

/// A body of runs of plain parts, in order.
fn body(runs: &[(Part, usize)]) -> Vec<BodyPartRead> {
    runs.iter()
        .flat_map(|&(p, n)| std::iter::repeat_n(plain(p), n))
        .collect()
}

fn full(parts: &[BodyPartRead]) -> u32 {
    parts.len() as u32 * BODYPART_HITS
}

/// A member at the 2×2 block's `slot` (0 to 3), whole.
fn fighter(parts: &[BodyPartRead], strikes: bool, slot: usize, cost: u64) -> Fighter<'_> {
    let (x, y) = [(24, 24), (25, 24), (24, 25), (25, 25)][slot];
    Fighter {
        member: Member {
            pos: at(x, y),
            hits: full(parts),
            fatigue: 0,
            parts,
        },
        strikes,
        cost,
    }
}

/// A tower `range` tiles from every member and from the struck structure.
fn tower(range: u32) -> SimTower {
    SimTower {
        to_members: [range; MAX_MEMBERS],
        to_target: range,
    }
}

/// A wall of `hits` that nothing gets through: the play runs its whole length.
fn endless(hits: u32) -> Objective {
    Objective {
        kind: StructureType::Wall,
        hits,
        hits_max: hits,
        count: 1,
        value: 1,
    }
}

/// `amount` times the margin, rounded up (ADR-056), recomputed here.
fn with_margin(amount: u32, cfg: &OffenseConfig) -> u32 {
    (u64::from(amount) * u64::from(cfg.fire_margin_pct)).div_ceil(100) as u32
}

fn capacity(level: u32) -> u32 {
    StructureType::Spawn.controller_structures(level) * SPAWN_ENERGY_CAPACITY
        + StructureType::Extension.controller_structures(level) * extension_energy_capacity(level)
}

fn stock() -> Stock {
    [100_000; LAB_RESOURCES.len()]
}

/// Every defense [`judge`] plays for `towers` towers, in its order: with no fire one aim (they
/// all play alike), with one source of fire no split, else every aim.
fn defenses(towers: usize, foes: bool) -> Vec<Defense> {
    let mut out = Vec::new();
    for firing in 0..=towers {
        let shots = firing + usize::from(foes);
        for aim in Aim::ALL {
            if (shots == 0 && aim != Aim::Kill) || (shots < 2 && aim == Aim::Split) {
                continue;
            }
            out.push(Defense {
                firing: firing as u8,
                aim,
                by: Order::Fire,
            });
        }
    }
    out
}

/// Every defense [`judge`] plays for battle `b`, in its order, built apart from the simulation's
/// own listing: for each count of firing towers, the set that hits the `b.squad` hardest
/// ([`Order::Fire`]), then the set that repairs least ([`Order::Repair`]) unless it is the same
/// set, each with the aims its sources of fire allow.
fn defenses_of(b: &Battle<'_>, cfg: &OffenseConfig) -> Vec<Defense> {
    let n = b.squad.len().min(MAX_MEMBERS);
    // Each tower's amount times `offense.fire_margin_pct`, rounded up (ADR-056).
    let m = |x: u32| (u64::from(x) * u64::from(cfg.fire_margin_pct)).div_ceil(100);
    let fire = |t: &SimTower| -> u64 {
        t.to_members[..n]
            .iter()
            .map(|&r| m(tower_amount(TOWER_POWER_ATTACK, r)))
            .sum()
    };
    let repair = |t: &SimTower| m(tower_amount(TOWER_POWER_REPAIR, t.to_target));
    let towers = &b.towers[..b.towers.len().min(MAX_TOWERS)];
    let mut by_fire: Vec<usize> = (0..towers.len()).collect();
    by_fire.sort_by_key(|&i| (std::cmp::Reverse(fire(&towers[i])), i));
    let mut by_repair: Vec<usize> = (0..towers.len()).collect();
    by_repair.sort_by_key(|&i| (repair(&towers[i]), std::cmp::Reverse(fire(&towers[i])), i));
    let mut out = Vec::new();
    for firing in 0..=towers.len() {
        let mut a: Vec<usize> = by_fire[..firing].to_vec();
        let mut r: Vec<usize> = by_repair[..firing].to_vec();
        a.sort_unstable();
        r.sort_unstable();
        let shots = firing + usize::from(b.foe_fire > 0);
        for (by, set) in [(Order::Fire, &a), (Order::Repair, &r)] {
            if by == Order::Repair && r == a {
                continue;
            }
            let _ = set;
            for aim in Aim::ALL {
                if (shots == 0 && aim != Aim::Kill) || (shots < 2 && aim == Aim::Split) {
                    continue;
                }
                out.push(Defense {
                    firing: firing as u8,
                    aim,
                    by,
                });
            }
        }
    }
    out
}

#[test]
fn max_towers_is_level_eights() {
    assert_eq!(
        MAX_TOWERS as u32,
        StructureType::Tower.controller_structures(8)
    );
}

/// Uses: TOWER_POWER_ATTACK, TOWER_OPTIMAL_RANGE, TOWER_FALLOFF_RANGE, TOWER_FALLOFF (through
/// `tower_amount`), the margin. One tick of every tower at its own range: a member with exactly
/// the damage in hits dies, one with a hit more lives.
#[test]
fn each_tower_shoots_by_its_range_with_the_margin() {
    let cfg = OFFENSE_MMO;
    let ranges = [0, 5, 10, 15, u32::from(TOWER_FALLOFF_RANGE), 40];
    let towers: Vec<SimTower> = ranges.iter().map(|&r| tower(r)).collect();
    let fire: u32 = ranges
        .iter()
        .map(|&r| with_margin(tower_amount(TOWER_POWER_ATTACK, r), &cfg))
        .sum();
    let parts = body(&[(Part::Attack, 40), (Part::Move, 10)]);
    assert!(fire < full(&parts));
    for (hits, dies) in [(fire, true), (fire + 1, false)] {
        let mut f = fighter(&parts, true, 0, 1);
        f.member.hits = hits;
        let squad = [f];
        let b = Battle {
            squad: &squad,
            towers: &towers,
            foe_fire: 0,
            foe_repair: 0,
            objectives: &[endless(u32::MAX)],
            ticks: 1,
        };
        let o = play(
            &b,
            Defense {
                firing: 6,
                aim: Aim::Kill,
                by: Order::Fire,
            },
            &cfg,
        );
        assert_eq!(o.lost == 1, dies, "hits {hits}, fire {fire}");
        assert_eq!(o.ticks, 1);
    }
}

/// A lone member with no healer dies on the tick the towers' own kill count gives (P7.2's
/// `kill_ticks`, an independent loop over the same damage model), boosted TOUGH included, and the
/// play ends there: no striker is left.
#[test]
fn a_lone_member_dies_when_kill_ticks_says() {
    let cfg = OFFENSE_MMO;
    for (towers, range, tough) in [
        (1usize, 0u32, None),
        (2, 12, Some(R::CatalyzedGhodiumAlkalide)),
        (3, 25, Some(R::GhodiumOxide)),
        (6, 3, Some(R::GhodiumAlkalide)),
    ] {
        let mut parts: Vec<BodyPartRead> = (0..10)
            .map(|_| match tough {
                Some(c) => boosted(Part::Tough, c),
                None => plain(Part::Tough),
            })
            .collect();
        parts.extend(body(&[(Part::Attack, 20), (Part::Move, 15)]));
        let shot = with_margin(tower_amount(TOWER_POWER_ATTACK, range), &cfg);
        let shots: Vec<Shot> = (0..towers)
            .map(|_| Shot {
                damage: shot,
                shots: u32::MAX,
            })
            .collect();
        let want =
            kill_ticks(&parts, full(&parts), full(&parts), &shots, 0, 10_000).expect("it dies");
        let squad = [fighter(&parts, true, 0, 777)];
        let ts: Vec<SimTower> = (0..towers).map(|_| tower(range)).collect();
        let b = Battle {
            squad: &squad,
            towers: &ts,
            foe_fire: 0,
            foe_repair: 0,
            objectives: &[endless(u32::MAX)],
            ticks: 10_000,
        };
        let o = play(
            &b,
            Defense {
                firing: towers as u8,
                aim: Aim::Kill,
                by: Order::Fire,
            },
            &cfg,
        );
        assert_eq!(o.first_loss, Some(want), "{towers} towers at {range}");
        assert_eq!((o.lost, o.loss), (1, 777));
        assert_eq!(o.ticks, want, "nothing strikes after it");
    }
}

/// The objective's fall under repair, from a loop written here in the module docs' order (ADR-057
/// amendment 1): each tick it falls when the strike is at least what the repair first leaves it,
/// up to the maximum; otherwise it keeps what the strike first leaves it while the strike alone
/// leaves it standing, and what the repair first leaves it when the strike alone would not.
fn fall_ticks(attack: u32, repair: u32, hits: u32, max: u32, limit: u32) -> Option<u32> {
    let cap = max.max(hits);
    let mut h = hits;
    for t in 1..=limit {
        let restored = (h + repair).min(cap);
        if attack >= restored {
            return Some(t);
        }
        h = if attack < h {
            (h - attack + repair).min(cap)
        } else {
            restored - attack
        };
    }
    None
}

/// Uses: ATTACK_POWER, the `BOOSTS` attack multiplier, TOWER_POWER_REPAIR with its falloff and the
/// margin. A striker with no fire on it: the structures fall on the ticks the loop above gives, one
/// after another, and their values add up.
#[test]
fn structures_fall_under_repair_one_after_another() {
    let cfg = OFFENSE_MMO;
    let mut parts: Vec<BodyPartRead> = (0..20)
        .map(|_| boosted(Part::Attack, R::CatalyzedUtriumAcid))
        .collect();
    parts.extend(body(&[(Part::Move, 20)]));
    let Some(Boost::Attack(m)) = R::CatalyzedUtriumAcid.boost() else {
        panic!("XUH2O boosts attack")
    };
    let attack = 20 * ATTACK_POWER * m;
    let squad = [fighter(&parts, true, 0, 1)];
    for (ranges, objectives) in [
        (
            vec![0u32, 10],
            vec![
                Objective {
                    kind: StructureType::Rampart,
                    hits: 50_000,
                    hits_max: 300_000,
                    count: 1,
                    value: 0,
                },
                Objective {
                    kind: StructureType::Lab,
                    hits: 500,
                    hits_max: 500,
                    count: 3,
                    value: 50_000,
                },
                Objective {
                    kind: StructureType::Spawn,
                    hits: 5_000,
                    hits_max: 5_000,
                    count: 0,
                    value: 15_000,
                },
                Objective {
                    kind: StructureType::Storage,
                    hits: 10_000,
                    hits_max: 10_000,
                    count: 1,
                    value: 30_000,
                },
            ],
        ),
        (vec![], vec![endless(attack * 7)]),
    ] {
        let towers: Vec<SimTower> = ranges.iter().map(|&r| tower(r)).collect();
        let repair: u32 = ranges
            .iter()
            .map(|&r| with_margin(tower_amount(TOWER_POWER_REPAIR, r), &cfg))
            .sum();
        assert!(attack > repair);
        let mut want = 0;
        let mut value = 0;
        let mut count = 0;
        for o in &objectives {
            for _ in 0..o.count {
                want += fall_ticks(attack, repair, o.hits, o.hits_max, 10_000).expect("falls");
                value += o.value;
                count += 1;
            }
        }
        let b = Battle {
            squad: &squad,
            towers: &towers,
            foe_fire: 0,
            foe_repair: 0,
            objectives: &objectives,
            ticks: CREEP_LIFE_TIME,
        };
        let o = play(
            &b,
            Defense {
                firing: 0,
                aim: Aim::Kill,
                by: Order::Fire,
            },
            &cfg,
        );
        assert_eq!(o.cleared, Some(want), "ranges {ranges:?}");
        assert_eq!((o.destroyed, o.value), (count, value));
        assert_eq!((o.ticks, o.lost), (want, 0));
        // A tick short, the last one stands.
        let short = Battle {
            ticks: want - 1,
            ..b
        };
        let o = play(
            &short,
            Defense {
                firing: 0,
                aim: Aim::Kill,
                by: Order::Fire,
            },
            &cfg,
        );
        assert_eq!(o.cleared, None);
        assert_eq!(o.destroyed, count - 1);
    }
}

/// Uses: ATTACK_POWER, BODYPART_HITS. Only live ATTACK parts strike: a member whose front parts
/// are spent strikes with the rest (V286).
#[test]
fn only_live_attack_parts_strike() {
    let cfg = OFFENSE_MMO;
    let parts = body(&[(Part::Attack, 10), (Part::Move, 10)]);
    let mut f = fighter(&parts, true, 0, 1);
    // The first 4 ATTACK parts at 0 hits, the fifth at half: 6 live.
    f.member.hits = full(&parts) - 4 * BODYPART_HITS - BODYPART_HITS / 2;
    let squad = [f];
    let live = 6 * ATTACK_POWER;
    for (hits, falls) in [(live, true), (live + 1, false)] {
        let wall = [endless(hits)];
        let b = Battle {
            squad: &squad,
            towers: &[],
            foe_fire: 0,
            foe_repair: 0,
            objectives: &wall,
            ticks: 1,
        };
        let o = play(
            &b,
            Defense {
                firing: 0,
                aim: Aim::Kill,
                by: Order::Fire,
            },
            &cfg,
        );
        assert_eq!(o.cleared.is_some(), falls, "wall {hits}");
    }
}

/// The repair beats the strike: nothing falls, and the verdict says so.
#[test]
fn a_strike_below_the_repair_destroys_nothing() {
    let cfg = OFFENSE_MMO;
    let parts = body(&[(Part::Attack, 20), (Part::Move, 20)]);
    let attack = 20 * ATTACK_POWER;
    let repair = with_margin(TOWER_POWER_REPAIR, &cfg);
    assert!(attack <= repair);
    let squad = [fighter(&parts, true, 0, 1)];
    let towers = [tower(0)];
    let wall = [Objective {
        kind: StructureType::Rampart,
        hits: attack + 1,
        hits_max: 1_000_000,
        count: 1,
        value: 10_000,
    }];
    let b = Battle {
        squad: &squad,
        towers: &towers,
        foe_fire: 0,
        foe_repair: 0,
        objectives: &wall,
        ticks: CREEP_LIFE_TIME,
    };
    let v = judge(&b, &cfg);
    assert_eq!(v.abort, Some(Why::Nothing));
    assert_eq!(v.worst.value, 0);
    assert_eq!(v.worst.defense.firing, 0, "the tower that repairs");
}

/// Uses: `offense.abort_loss_pct`. The verdict's line: a loss of exactly the share of the value
/// goes, one more aborts, and nothing destroyed aborts whatever the loss.
#[test]
fn the_verdict_weighs_loss_against_value() {
    for pct in [0, OFFENSE_MMO.abort_loss_pct, 100, 1_000] {
        let cfg = OffenseConfig {
            abort_loss_pct: pct,
            ..OFFENSE_MMO
        };
        let value = 40_000u64;
        let allowed = value * u64::from(pct) / 100;
        let o = |loss: u64, value: u64| Outcome {
            defense: Defense {
                firing: 0,
                aim: Aim::Kill,
                by: Order::Fire,
            },
            ticks: 1,
            destroyed: u32::from(value > 0),
            value,
            cleared: None,
            lost: u32::from(loss > 0),
            loss,
            first_loss: None,
            settled: None,
        };
        assert_eq!(why(&o(allowed, value), &cfg), None, "{pct}%");
        assert_eq!(why(&o(allowed + 1, value), &cfg), Some(Why::Loss), "{pct}%");
        assert_eq!(why(&o(0, 0), &cfg), Some(Why::Nothing), "{pct}%");
    }
}

/// A battle where some defenses kill and others repair: the verdict is the worst play by the
/// verdict's own order (an abort first, nothing destroyed before a loss, then the loss over the
/// value), and it plays every defense once.
#[test]
fn the_verdict_keeps_the_worst_defense() {
    let cfg = OFFENSE_MMO;
    let striker = body(&[(Part::Attack, 30), (Part::Move, 10)]);
    let healer = body(&[(Part::Heal, 5), (Part::Move, 5)]);
    let squad = [
        fighter(&striker, true, 0, 3_000),
        fighter(&healer, false, 1, 1_500),
    ];
    let towers = [tower(0), tower(8), tower(30)];
    let labs = [Objective {
        kind: StructureType::Lab,
        hits: 500,
        hits_max: 500,
        count: 10,
        value: 50_000,
    }];
    for foe_fire in [0, 300] {
        let b = Battle {
            squad: &squad,
            towers: &towers,
            foe_fire,
            foe_repair: 0,
            objectives: &labs,
            ticks: 300,
        };
        let v = judge(&b, &cfg);
        let all = defenses_of(&b, &cfg);
        // The near tower fires hardest and repairs most, so the strongest repairers' splits differ.
        assert!(all.iter().any(|d| d.by == Order::Repair));
        assert_eq!(v.plays as usize, all.len());
        let rank = |o: &Outcome| {
            let r = match why(o, &cfg) {
                Some(Why::Nothing) => 2,
                Some(Why::Loss) => 1,
                None => 0,
            };
            let ratio = if o.value == 0 {
                u128::MAX
            } else {
                u128::from(o.loss) * 1_000_000 / u128::from(o.value)
            };
            (r, ratio, std::cmp::Reverse(o.value), o.loss)
        };
        let outcomes: Vec<Outcome> = all.iter().map(|&d| play(&b, d, &cfg)).collect();
        let worst = outcomes.iter().map(rank).max().expect("plays");
        let first = outcomes
            .iter()
            .find(|o| rank(o) == worst)
            .expect("the worst");
        assert_eq!(v.worst, *first, "foe fire {foe_fire}");
        assert_eq!(v.abort, why(first, &cfg));
        let most = outcomes.iter().map(|o| o.loss).max().expect("plays");
        let heaviest = outcomes
            .iter()
            .find(|o| o.loss == most)
            .expect("the heaviest");
        assert_eq!(v.heaviest, *heaviest, "foe fire {foe_fire}");
        assert!(
            outcomes.iter().any(|o| o.lost > 0),
            "some defense kills a member"
        );
    }
}

/// The settled replay (module docs) changes no outcome: seeded random battles, deaths and all,
/// played with and without it give the same figures but `settled`.
#[test]
fn settling_changes_no_outcome() {
    let mut rng = Rng(0x5eed_cafe);
    let mut settled = 0;
    for case in 0..300 {
        let n = 1 + rng.below(MAX_MEMBERS as u64) as usize;
        let bodies: Vec<Vec<BodyPartRead>> = (0..n)
            .map(|_| {
                let mut parts = Vec::new();
                let tough = rng.below(8) as usize;
                let boost = [
                    None,
                    Some(R::GhodiumOxide),
                    Some(R::CatalyzedGhodiumAlkalide),
                ][rng.below(3) as usize];
                for _ in 0..tough {
                    parts.push(BodyPartRead {
                        part: Part::Tough,
                        boost,
                    });
                }
                let work = 1 + rng.below(15) as usize;
                let kind = if rng.below(2) == 0 {
                    Part::Attack
                } else {
                    Part::Heal
                };
                let wb = match (kind, rng.below(2)) {
                    (Part::Attack, 1) => Some(R::UtriumHydride),
                    (Part::Heal, 1) => Some(R::LemergiumOxide),
                    _ => None,
                };
                for _ in 0..work {
                    parts.push(BodyPartRead {
                        part: kind,
                        boost: wb,
                    });
                }
                parts.extend(body(&[(Part::Move, 1 + rng.below(10) as usize)]));
                parts
            })
            .collect();
        let squad: Vec<Fighter<'_>> = bodies
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let mut f = fighter(p, p.iter().any(|x| x.part == Part::Attack), i, 1 + i as u64);
                f.member.hits = 1 + rng.below(u64::from(full(p))) as u32;
                f
            })
            .collect();
        let towers: Vec<SimTower> = (0..rng.below(MAX_TOWERS as u64 + 1))
            .map(|_| SimTower {
                to_members: [
                    rng.below(30) as u32,
                    rng.below(30) as u32,
                    rng.below(30) as u32,
                    rng.below(30) as u32,
                ],
                to_target: rng.below(30) as u32,
            })
            .collect();
        let objectives: Vec<Objective> = (0..1 + rng.below(4))
            .map(|_| {
                let hits = 1 + rng.below(200_000) as u32;
                Objective {
                    kind: StructureType::Rampart,
                    hits,
                    hits_max: hits + rng.below(100_000) as u32,
                    count: rng.below(4) as u32,
                    value: rng.below(60_000),
                }
            })
            .collect();
        let cfg = OffenseConfig {
            fire_margin_pct: 100 + rng.below(101) as u32,
            ..OFFENSE_MMO
        };
        let b = Battle {
            squad: &squad,
            towers: &towers,
            foe_fire: [0, 0, 120, 900][rng.below(4) as usize],
            foe_repair: 0,
            objectives: &objectives,
            ticks: 1 + rng.below(u64::from(CREEP_LIFE_TIME)) as u32,
        };
        for d in defenses_of(&b, &cfg) {
            let fast = super::sim::play_with(&b, d, &cfg, true);
            let slow = super::sim::play_with(&b, d, &cfg, false);
            settled += usize::from(fast.settled.is_some());
            assert_eq!(slow.settled, None);
            assert_eq!(
                Outcome {
                    settled: None,
                    ..fast
                },
                slow,
                "case {case} {d:?}"
            );
        }
    }
    assert!(settled > 100, "{settled} plays settled");
}

/// Seeded random battles keep their books: no more lost than members, a loss only with a death
/// and at most every cost, the value and the count of what fell within what stood, a clear only
/// with everything down, the ticks within the battle's, and the same outcome twice.
#[test]
fn outcomes_keep_their_books() {
    let mut rng = Rng(0xb00c);
    let cfg = OFFENSE_MMO;
    let striker = body(&[(Part::Tough, 4), (Part::Attack, 20), (Part::Move, 12)]);
    let healer = body(&[(Part::Tough, 4), (Part::Heal, 10), (Part::Move, 7)]);
    for case in 0..200 {
        let n = 1 + rng.below(MAX_MEMBERS as u64) as usize;
        let squad: Vec<Fighter<'_>> = (0..n)
            .map(|i| {
                if i % 2 == 0 {
                    fighter(&striker, true, i, 2_000 + rng.below(3_000))
                } else {
                    fighter(&healer, false, i, 1_000 + rng.below(3_000))
                }
            })
            .collect();
        let towers: Vec<SimTower> = (0..rng.below(MAX_TOWERS as u64 + 1))
            .map(|_| tower(rng.below(25) as u32))
            .collect();
        let objectives: Vec<Objective> = (0..rng.below(5))
            .map(|_| {
                let hits = 1 + rng.below(30_000) as u32;
                Objective {
                    kind: StructureType::Extension,
                    hits,
                    hits_max: hits,
                    count: rng.below(5) as u32,
                    value: rng.below(10_000),
                }
            })
            .collect();
        let b = Battle {
            squad: &squad,
            towers: &towers,
            foe_fire: rng.below(1_000) as u32,
            foe_repair: 0,
            objectives: &objectives,
            ticks: rng.below(u64::from(CREEP_LIFE_TIME)) as u32,
        };
        let stands: u32 = objectives.iter().map(|o| o.count).sum();
        let worth: u64 = objectives
            .iter()
            .map(|o| u64::from(o.count) * o.value)
            .sum();
        let costs: u64 = squad.iter().map(|f| f.cost).sum();
        for d in defenses_of(&b, &cfg) {
            let o = play(&b, d, &cfg);
            assert_eq!(o, play(&b, d, &cfg), "case {case}: deterministic");
            assert_eq!(o.defense, d);
            assert!(o.lost as usize <= n, "case {case}");
            assert_eq!(o.lost == 0, o.loss == 0, "case {case}");
            assert!(o.loss <= costs, "case {case}");
            assert_eq!(o.lost > 0, o.first_loss.is_some(), "case {case}");
            assert!(o.destroyed <= stands && o.value <= worth, "case {case}");
            assert!(o.ticks <= b.ticks, "case {case}");
            assert!(o.first_loss.is_none_or(|t| t <= o.ticks), "case {case}");
            assert!(o.settled.is_none_or(|t| t < o.ticks), "case {case}");
            if let Some(t) = o.cleared {
                assert_eq!(
                    (t, o.destroyed, o.value),
                    (o.ticks, stands, worth),
                    "case {case}"
                );
            }
            if stands == 0 {
                assert_eq!(o.ticks, 0, "case {case}: nothing to strike");
            }
        }
    }
}

/// Uses: `CONTROLLER_STRUCTURES`, `CONSTRUCTION_COST`, the structures' `*_HITS`,
/// `RAMPART_HITS_MAX`, `offense.rampart_hits`. The atlas's battle holds one rampart when the room
/// has any and its level allows one, then every economy structure its level allows, the most value
/// a hit first; a reserved room a container a source.
#[test]
fn the_atlas_objectives_follow_the_constants() {
    let cfg = OFFENSE_MMO;
    let mut out = Vec::new();
    for level in 1u8..=8 {
        for ramparts in [0u8, 1, 40] {
            intel_objectives(TargetKind::Owned { level }, ramparts, 2, &cfg, &mut out);
            let max = rampart_hits_max(u32::from(level));
            let economy = if ramparts > 0 && max > 0 {
                let r = out[0];
                assert_eq!(r.kind, StructureType::Rampart);
                assert_eq!((r.hits, r.hits_max), (cfg.rampart_hits.min(max), max));
                assert_eq!((r.count, r.value), (1, 0));
                &out[1..]
            } else {
                &out[..]
            };
            let want: Vec<StructureType> = ECONOMY
                .iter()
                .copied()
                .filter(|t| t.controller_structures(u32::from(level)) > 0)
                .collect();
            assert_eq!(economy.len(), want.len(), "RCL{level}");
            for o in economy {
                assert!(want.contains(&o.kind));
                assert_eq!(o.count, o.kind.controller_structures(u32::from(level)));
                assert_eq!(o.hits, o.kind.initial_hits().expect("hits"));
                assert_eq!(o.hits_max, o.hits);
                assert_eq!(
                    o.value,
                    u64::from(o.kind.construction_cost().expect("cost"))
                );
            }
            for w in economy.windows(2) {
                let (a, b) = (w[0], w[1]);
                assert!(
                    u128::from(a.value) * u128::from(b.hits)
                        >= u128::from(b.value) * u128::from(a.hits),
                    "RCL{level}: {:?} before {:?}",
                    a.kind,
                    b.kind
                );
            }
        }
    }
    for sources in [0usize, 1, 2] {
        intel_objectives(
            TargetKind::Reserved { until: 10 },
            3,
            sources,
            &cfg,
            &mut out,
        );
        if sources == 0 {
            assert!(out.is_empty());
            continue;
        }
        assert_eq!(out.len(), 1);
        let c = out[0];
        assert_eq!(c.kind, StructureType::Container);
        assert_eq!(c.count as usize, sources);
        assert_eq!(
            c.hits,
            StructureType::Container.initial_hits().expect("hits")
        );
        assert_eq!(c.value, reserved_value(1));
    }
}

/// Uses: CREEP_LIFE_TIME, CREEP_SPAWN_TIME, ROOM_SIZE. A squad's ticks at its post: a creep life
/// less the walk and the spawning of every member after the shortest.
#[test]
fn the_atlas_ticks_follow_the_constants() {
    let cfg = OFFENSE_MMO;
    let stock = stock();
    for (towers, level) in [(0u8, 6u32), (1, 6), (2, 7), (3, 8)] {
        let input = PlanInput {
            towers,
            capacity: capacity(level),
            labs: 10,
            stock: &stock,
            max_energy: u64::MAX,
            breach: None,
            distance: 0,
        };
        let p = plan(&input, &cfg).expect("a plan");
        let (a, h) = (p.attacker.len() as u32, p.healer.len() as u32);
        let parts = a * p.shape.attackers() + h * p.shape.healers();
        for distance in [0u32, 1, 5] {
            let want = CREEP_LIFE_TIME
                - distance * u32::from(ROOM_SIZE)
                - (parts - a.min(h)) * CREEP_SPAWN_TIME;
            assert_eq!(
                intel_ticks(&p, distance),
                want,
                "{towers} towers {distance}"
            );
        }
        assert_eq!(intel_ticks(&p, u32::MAX), 0);
    }
}

/// Uses: LAB_BOOST_ENERGY, `BODYPART_COST`. A plan's squad: its attackers first, then its healers,
/// whole and boosted, each next to every other, each costing its body and its boosts' energy.
#[test]
fn a_plan_squad_stands_whole_and_together() {
    let cfg = OFFENSE_MMO;
    let stock = stock();
    for (towers, level) in [(1u8, 6u32), (2, 7), (3, 8)] {
        let input = PlanInput {
            towers,
            capacity: capacity(level),
            labs: 10,
            stock: &stock,
            max_energy: u64::MAX,
            breach: None,
            distance: 0,
        };
        let p = plan(&input, &cfg).expect("a plan");
        let s = PlanSquad::new(&p);
        let mut fighters = Vec::new();
        s.fighters(room(), &mut fighters);
        assert_eq!(fighters.len() as u32, p.shape.members());
        let attackers = p.shape.attackers() as usize;
        let boosted =
            |parts: &[Part]| parts.iter().filter(|&&x| p.boosts.of(x).is_some()).count() as u64;
        for (i, f) in fighters.iter().enumerate() {
            let body = if i < attackers {
                &p.attacker
            } else {
                &p.healer
            };
            assert_eq!(f.strikes, i < attackers);
            assert_eq!(f.member.hits, f.member.hits_max());
            let parts: Vec<Part> = f.member.parts.iter().map(|x| x.part).collect();
            assert_eq!(parts, body.parts());
            for x in f.member.parts {
                assert_eq!(x.boost, p.boosts.of(x.part));
            }
            assert_eq!(
                f.cost,
                u64::from(body.cost()) + boosted(body.parts()) * u64::from(LAB_BOOST_ENERGY)
            );
            for g in &fighters {
                assert!(f.member.pos.get_range_to(g.member.pos) <= 1);
            }
        }
    }
}

/// The boost plan and the simulation agree (ADR-056's risk, closed by ADR-055 amendment 1): every
/// plan for 0 to 4 towers from an RCL6 to RCL8 home, at the plan's own margin, made with and without
/// an RCL7 target's rampart to break (ADR-056 amendment 1), loses no member to
/// any defense of its count, with the heals the squads order (the most damaged member first) and
/// the towers aiming after seeing them.
#[test]
fn every_boost_plan_loses_nothing_to_its_towers() {
    let stock = stock();
    let mut objectives = Vec::new();
    let mut plays = 0;
    for level in 6..=8u32 {
        for pct in [100, OFFENSE_MMO.fire_margin_pct] {
            let cfg = OffenseConfig {
                fire_margin_pct: pct,
                ..OFFENSE_MMO
            };
            for (towers, breach) in (0u8..=4).flat_map(|t| {
                [None, breach_for(TargetKind::Owned { level: 7 }, 5, &cfg)].map(|b| (t, b))
            }) {
                let input = PlanInput {
                    towers,
                    capacity: capacity(level),
                    labs: 10,
                    stock: &stock,
                    max_energy: u64::MAX,
                    breach,
                    distance: 2,
                };
                let Ok(p) = plan(&input, &cfg) else {
                    continue;
                };
                let s = PlanSquad::new(&p);
                let mut fighters = Vec::new();
                s.fighters(room(), &mut fighters);
                intel_objectives(TargetKind::Owned { level: 8 }, 0, 0, &cfg, &mut objectives);
                let ts = vec![AT_HAND; usize::from(towers)];
                let b = Battle {
                    squad: &fighters,
                    towers: &ts,
                    foe_fire: 0,
                    foe_repair: 0,
                    objectives: &objectives,
                    ticks: intel_ticks(&p, 1),
                };
                for d in defenses(ts.len(), false) {
                    let o = play(&b, d, &cfg);
                    assert_eq!(
                        (o.lost, o.first_loss),
                        (0, None),
                        "RCL{level} {pct}% {towers} towers {breach:?} {d:?}"
                    );
                    plays += 1;
                }
            }
        }
    }
    assert!(plays >= 80, "{plays} plays");
}

/// The atlas's verdict on a target a home's plan, made without its rampart (ADR-056 before its
/// amendment 1), holds against: no loss, so the sortie goes when its strike breaks the rampart in
/// its ticks under every tower's repair, and aborts with nothing destroyed when it does not, at the
/// default `offense.rampart_hits` and at a tenth of it. Uses: `offense.rampart_hits`,
/// TOWER_POWER_REPAIR, the margin.
#[test]
fn the_atlas_verdict_goes_when_the_rampart_breaks_in_time() {
    let stock = stock();
    let mut objectives = Vec::new();
    let mut seen = (false, false);
    for rampart_hits in [OFFENSE_MMO.rampart_hits, 100_000] {
        let cfg = OffenseConfig {
            rampart_hits,
            ..OFFENSE_MMO
        };
        for (towers, level) in [(0u8, 6u32), (1, 6), (2, 7), (3, 8)] {
            let input = PlanInput {
                towers,
                capacity: capacity(level),
                labs: 10,
                stock: &stock,
                max_energy: u64::MAX,
                breach: None,
                distance: 0,
            };
            let p = plan(&input, &cfg).expect("a plan");
            let s = PlanSquad::new(&p);
            let mut fighters = Vec::new();
            s.fighters(room(), &mut fighters);
            intel_objectives(TargetKind::Owned { level: 7 }, 5, 0, &cfg, &mut objectives);
            let ts = vec![AT_HAND; usize::from(towers)];
            let ticks = intel_ticks(&p, 2);
            let b = Battle {
                squad: &fighters,
                towers: &ts,
                foe_fire: 0,
                foe_repair: 0,
                objectives: &objectives,
                ticks,
            };
            let v = judge(&b, &cfg);
            assert_eq!(v.worst.lost, 0, "{towers} towers");
            // With every tower repairing, the rampart falls when its fall-ticks loop says.
            let repair = u32::from(towers) * with_margin(TOWER_POWER_REPAIR, &cfg);
            let rampart = objectives[0];
            assert_eq!(rampart.kind, StructureType::Rampart);
            let breaks = fall_ticks(p.attack, repair, rampart.hits, rampart.hits_max, ticks);
            if breaks.is_some() {
                assert!(v.go(), "{towers} towers: {v:?}");
                seen.0 = true;
            } else {
                assert_eq!(v.abort, Some(Why::Nothing), "{towers} towers");
                seen.1 = true;
            }
        }
    }
    assert!(seen.0, "some plan breaks the rampart");
    assert!(seen.1, "some plan does not");
}

/// Uses: TOWER_POWER_ATTACK with the margin, ATTACK_POWER, `offense.abort_loss_pct`. A lone
/// striker the firing tower kills in `dies` ticks, its ATTACK parts at the back of its body so one
/// is live until it dies (V283), destroys one lab of an ATTACK part's hits a tick until then, its
/// last tick's strike included (a tick's intents are decided before its damage lands, V278). The
/// verdict goes from the least value a lab that keeps the loss within its share, and aborts on the
/// loss one below it.
#[test]
fn a_loss_is_weighed_against_what_falls() {
    let cfg = OFFENSE_MMO;
    let striker = body(&[(Part::Tough, 25), (Part::Move, 15), (Part::Attack, 10)]);
    let loss = 3_250u64;
    let squad = [fighter(&striker, true, 0, loss)];
    let towers = [tower(0)];
    let shot = with_margin(TOWER_POWER_ATTACK, &cfg);
    let dies = full(&striker).div_ceil(shot);
    assert!(dies > 2);
    let pct = u64::from(cfg.abort_loss_pct);
    let least = (loss * 100).div_ceil(u64::from(dies) * pct);
    for (value, goes) in [(least, true), (least - 1, false)] {
        let labs = [Objective {
            kind: StructureType::Lab,
            hits: ATTACK_POWER,
            hits_max: ATTACK_POWER,
            count: dies + 5,
            value,
        }];
        let b = Battle {
            squad: &squad,
            towers: &towers,
            foe_fire: 0,
            foe_repair: 0,
            objectives: &labs,
            ticks: CREEP_LIFE_TIME,
        };
        let firing = play(
            &b,
            Defense {
                firing: 1,
                aim: Aim::Kill,
                by: Order::Fire,
            },
            &cfg,
        );
        assert_eq!((firing.lost, firing.first_loss), (1, Some(dies)));
        assert_eq!(firing.destroyed, dies);
        assert_eq!(firing.ticks, dies, "no striker after it");
        let v = judge(&b, &cfg);
        assert_eq!(v.worst, firing, "value {value}");
        assert_eq!(v.go(), goes, "value {value}");
        if !goes {
            assert_eq!(v.abort, Some(Why::Loss));
        }
    }
}

/// The console's text of a verdict, every field in its place, with the heaviest loss only when
/// another play lost more than the worst.
#[test]
fn a_verdict_reads_as_the_console_shows_it() {
    let o = Outcome {
        defense: Defense {
            firing: 2,
            aim: Aim::Split,
            by: Order::Fire,
        },
        ticks: 900,
        destroyed: 12,
        value: 345_000,
        cleared: Some(870),
        lost: 1,
        loss: 4_200,
        first_loss: Some(31),
        settled: Some(5),
    };
    let go = Verdict {
        abort: None,
        worst: o,
        heaviest: o,
        plays: 9,
    };
    assert_eq!(
        go.to_string(),
        "go; worst of 9 defenses: 2 towers firing, split; 12 destroyed (value 345000), cleared at \
         tick 870; 1 lost (energy 4200), the first at tick 31"
    );
    let calm = Outcome {
        defense: Defense {
            firing: 0,
            aim: Aim::Kill,
            by: Order::Fire,
        },
        destroyed: 0,
        value: 0,
        cleared: None,
        lost: 0,
        loss: 0,
        first_loss: None,
        ..o
    };
    let nothing = Verdict {
        abort: Some(Why::Nothing),
        worst: calm,
        heaviest: Outcome {
            defense: Defense {
                firing: 3,
                aim: Aim::Wear,
                by: Order::Fire,
            },
            lost: 2,
            loss: 9_000,
            ..o
        },
        plays: 10,
    };
    assert_eq!(
        nothing.to_string(),
        "abort (nothing of value destroyed); worst of 10 defenses: 0 towers firing, kill; 0 \
         destroyed (value 0); 0 lost (energy 0); heaviest loss 2 lost (energy 9000) to 3 towers \
         firing, wear"
    );
    let loss = Verdict {
        abort: Some(Why::Loss),
        ..go
    };
    assert!(
        loss.to_string()
            .starts_with("abort (loss above its share of the value); ")
    );
}

/// Uses: CREEP_LIFE_TIME. A battle longer than a creep life is played for one creep life at most:
/// a striker no tower touches keeps striking a wall that never falls until then.
#[test]
fn no_battle_outlasts_a_creep_life() {
    let cfg = OFFENSE_MMO;
    let parts = body(&[(Part::Attack, 1), (Part::Move, 1)]);
    let squad = [fighter(&parts, true, 0, 1)];
    let wall = [endless(u32::MAX)];
    for ticks in [CREEP_LIFE_TIME, CREEP_LIFE_TIME + 1, u32::MAX] {
        let b = Battle {
            squad: &squad,
            towers: &[],
            foe_fire: 0,
            foe_repair: 0,
            objectives: &wall,
            ticks,
        };
        let o = play(
            &b,
            Defense {
                firing: 0,
                aim: Aim::Kill,
                by: Order::Fire,
            },
            &cfg,
        );
        assert_eq!(o.ticks, CREEP_LIFE_TIME, "{ticks}");
    }
}

/// Uses: TOWER_POWER_ATTACK with the margin, HEAL_POWER, BODYPART_HITS. The squad plans its heals
/// against every tower that reaches it, not the towers that fire (the combat-math audit's M1): with
/// two towers in reach and one firing, a healer that both shots would kill heals itself, and the
/// firing tower kills the attacker it left unhealed. Planned against the one firing tower, the heal
/// would have gone to the attacker and both would live.
#[test]
fn the_squad_heals_against_every_tower_not_the_split() {
    let cfg = OFFENSE_MMO;
    let shot = with_margin(TOWER_POWER_ATTACK, &cfg);
    let heal = 9 * HEAL_POWER;
    let healer = body(&[(Part::Heal, 9), (Part::Move, 5)]);
    let striker = body(&[(Part::Attack, 10), (Part::Move, 10)]);
    // The healer lives through both shots only by healing itself, and through one either way.
    assert!(full(&healer) <= 2 * shot && full(&healer) + heal > 2 * shot);
    assert!(full(&healer) > shot);
    // The attacker dies to one shot unless healed.
    let hits = shot - heal / 2;
    assert!(hits <= shot && hits + heal > shot);
    let mut a = fighter(&striker, true, 0, 2_000);
    a.member.hits = hits;
    let squad = [a, fighter(&healer, false, 1, 1_500)];
    let towers = [tower(0), tower(0)];
    let wall = [endless(u32::MAX)];
    let b = Battle {
        squad: &squad,
        towers: &towers,
        foe_fire: 0,
        foe_repair: 0,
        objectives: &wall,
        ticks: 1,
    };
    let o = play(
        &b,
        Defense {
            firing: 1,
            aim: Aim::Kill,
            by: Order::Fire,
        },
        &cfg,
    );
    assert_eq!((o.lost, o.loss, o.first_loss), (1, 2_000, Some(1)));
}

/// Uses: TOWER_POWER_ATTACK with the margin. A split sends the firing tower's shot to the member
/// the heals cover least and the hostile creeps' fire to the next: two strikers with no healer,
/// each with exactly the hits of what it takes, both die; all fire on one kills one.
#[test]
fn a_split_lands_the_foes_fire_on_the_second_member() {
    let cfg = OFFENSE_MMO;
    let shot = with_margin(TOWER_POWER_ATTACK, &cfg);
    let foe = shot + shot / 5;
    let parts = body(&[(Part::Attack, 10), (Part::Move, 10)]);
    assert!(foe < full(&parts));
    let mut a = fighter(&parts, true, 0, 1);
    a.member.hits = shot;
    let mut b2 = fighter(&parts, true, 1, 1);
    b2.member.hits = foe;
    // The first carries the larger loss, so the heals (none) cover it least.
    assert!(full(&parts) - shot > full(&parts) - foe);
    let squad = [a, b2];
    let towers = [tower(0)];
    let wall = [endless(u32::MAX)];
    let b = Battle {
        squad: &squad,
        towers: &towers,
        foe_fire: foe,
        foe_repair: 0,
        objectives: &wall,
        ticks: 1,
    };
    let lost = |aim| {
        play(
            &b,
            Defense {
                firing: 1,
                aim,
                by: Order::Fire,
            },
            &cfg,
        )
        .lost
    };
    assert_eq!(lost(Aim::Split), 2);
    assert_eq!(lost(Aim::Kill), 1);
    assert_eq!(lost(Aim::Wear), 1);
}

/// Seeded random battles: more ticks never destroy less or lose less, since a play of `t` ticks is
/// the first `t` ticks of a longer one; and a higher `offense.abort_loss_pct` never aborts more.
#[test]
fn more_ticks_never_destroy_less() {
    let mut rng = Rng(0x7157);
    let striker = body(&[(Part::Tough, 4), (Part::Attack, 20), (Part::Move, 12)]);
    let healer = body(&[(Part::Tough, 4), (Part::Heal, 10), (Part::Move, 7)]);
    for case in 0..150 {
        let n = 1 + rng.below(MAX_MEMBERS as u64) as usize;
        let squad: Vec<Fighter<'_>> = (0..n)
            .map(|i| {
                if i % 2 == 0 {
                    fighter(&striker, true, i, 2_000)
                } else {
                    fighter(&healer, false, i, 1_500)
                }
            })
            .collect();
        let towers: Vec<SimTower> = (0..rng.below(MAX_TOWERS as u64 + 1))
            .map(|_| tower(rng.below(25) as u32))
            .collect();
        let objectives: Vec<Objective> = (0..1 + rng.below(4))
            .map(|_| {
                let hits = 1 + rng.below(20_000) as u32;
                Objective {
                    kind: StructureType::Lab,
                    hits,
                    hits_max: hits,
                    count: 1 + rng.below(4) as u32,
                    value: 1 + rng.below(50_000),
                }
            })
            .collect();
        let short = 1 + rng.below(600) as u32;
        let long = short + rng.below(600) as u32;
        let cfg = OFFENSE_MMO;
        let at = |ticks| Battle {
            squad: &squad,
            towers: &towers,
            foe_fire: [0, 300][case % 2],
            foe_repair: 0,
            objectives: &objectives,
            ticks,
        };
        for d in defenses(towers.len(), case % 2 == 1) {
            let (s, l) = (play(&at(short), d, &cfg), play(&at(long), d, &cfg));
            assert!(
                s.destroyed <= l.destroyed && s.value <= l.value,
                "case {case} {d:?}"
            );
            assert!(s.lost <= l.lost && s.loss <= l.loss, "case {case} {d:?}");
            for pct in [0, 25, 100] {
                let more = OffenseConfig {
                    abort_loss_pct: pct + 1,
                    ..cfg
                };
                let less = OffenseConfig {
                    abort_loss_pct: pct,
                    ..cfg
                };
                assert!(
                    why(&l, &more).is_none() || why(&l, &less).is_some(),
                    "case {case}"
                );
            }
        }
    }
}

/// ADR-056 amendment 1: a plan sized for its target's rampart (`breach_for`, the default
/// `offense.rampart_hits`) breaks it within its ticks at the post, loses no member to any defense
/// of its count, destroys value, and is judged go, for targets at levels 4, 7 and 8 two and five
/// rooms from RCL6 to RCL8 homes. Uses: `offense.rampart_hits`, `RAMPART_HITS_MAX`.
#[test]
fn a_plan_sized_for_the_breach_is_judged_go() {
    let cfg = OFFENSE_MMO;
    let stock = stock();
    let mut objectives = Vec::new();
    let mut judged = 0;
    for target in [4u8, 7, 8] {
        for home in 6..=8u32 {
            for towers in 0u8..=3 {
                for distance in [2u32, 5] {
                    let breach = breach_for(TargetKind::Owned { level: target }, 5, &cfg);
                    let input = PlanInput {
                        towers,
                        capacity: capacity(home),
                        labs: 10,
                        stock: &stock,
                        max_energy: u64::MAX,
                        breach,
                        distance,
                    };
                    let Ok(p) = plan(&input, &cfg) else {
                        continue;
                    };
                    let at = p.breach.expect("a rampart to break");
                    assert!(at <= p.ticks && p.ticks == intel_ticks(&p, distance));
                    let s = PlanSquad::new(&p);
                    let mut fighters = Vec::new();
                    s.fighters(room(), &mut fighters);
                    intel_objectives(
                        TargetKind::Owned { level: target },
                        5,
                        0,
                        &cfg,
                        &mut objectives,
                    );
                    let ts = vec![AT_HAND; usize::from(towers)];
                    let b = Battle {
                        squad: &fighters,
                        towers: &ts,
                        foe_fire: 0,
                        foe_repair: 0,
                        objectives: &objectives,
                        ticks: p.ticks,
                    };
                    let v = judge(&b, &cfg);
                    let case =
                        format!("RCL{target} from RCL{home}, {towers} towers, {distance} rooms");
                    assert!(v.go(), "{case}: {v}");
                    assert_eq!(v.heaviest.loss, 0, "{case}");
                    assert!(v.worst.value > 0, "{case}");
                    judged += 1;
                }
            }
        }
    }
    assert!(judged >= 40, "{judged} plans judged");
}

/// ADR-058: [`Judging`] played a few defenses at a time gives [`judge`]'s verdict, after exactly as
/// many steps as its plays need, and nothing before.
#[test]
fn judging_in_steps_matches_judge() {
    let cfg = OFFENSE_MMO;
    let striker = body(&[(Part::Attack, 30), (Part::Move, 10)]);
    let healer = body(&[(Part::Heal, 5), (Part::Move, 5)]);
    let squad = [
        fighter(&striker, true, 0, 3_000),
        fighter(&healer, false, 1, 1_500),
    ];
    let towers = [tower(0), tower(8), tower(30)];
    let labs = [Objective {
        kind: StructureType::Lab,
        hits: 500,
        hits_max: 500,
        count: 10,
        value: 50_000,
    }];
    for per in [1u32, 2, 5, 100] {
        let b = Battle {
            squad: &squad,
            towers: &towers,
            foe_fire: 300,
            foe_repair: 0,
            objectives: &labs,
            ticks: 300,
        };
        let whole = judge(&b, &cfg);
        let mut j = Judging::default();
        assert_eq!(j.step(&b, &cfg, per), None, "nothing started");
        j.start(&b, &cfg);
        let plays = whole.plays as usize;
        assert_eq!(j.left(), plays);
        let mut steps = 0;
        let v = loop {
            steps += 1;
            if let Some(v) = j.step(&b, &cfg, per) {
                break v;
            }
            assert!(steps <= plays, "{per} a step");
        };
        assert_eq!(v, whole, "{per} a step");
        assert_eq!(steps, plays.div_ceil(per as usize), "{per} a step");
    }
}

/// ADR-058 (ADR-057's audit, M5): the hostile creeps' repair adds to the repairing towers' on the
/// struck structure. A striker of `n` ATTACK parts that out-damages one repairing tower at hand
/// by `net` a tick breaks a rampart of its strike plus `3 × net` hits, at its maximum, on tick 7
/// in the module docs' order (ADR-057 amendment 1): three strikes first, each taking `net`, then
/// a repair first capped at the maximum, which leaves `3 × net`, then three more. With `net`
/// repaired by the creeps as well, it breaks nothing.
///
/// Uses: ATTACK_POWER, TOWER_POWER_REPAIR (with the margin).
#[test]
fn the_foes_repair_adds_to_the_towers() {
    let cfg = OffenseConfig {
        fire_margin_pct: 100,
        ..OFFENSE_MMO
    };
    let n = (TOWER_POWER_REPAIR / ATTACK_POWER + 1) as usize;
    let striker = body(&[(Part::Attack, n), (Part::Move, n)]);
    let squad = [fighter(&striker, true, 0, 1_000)];
    let net = n as u32 * ATTACK_POWER - TOWER_POWER_REPAIR;
    let hits = n as u32 * ATTACK_POWER + 3 * net;
    let wall = [Objective {
        kind: StructureType::Rampart,
        hits,
        hits_max: hits,
        count: 1,
        value: 1,
    }];
    assert!(
        3 * net < TOWER_POWER_REPAIR,
        "the maximum is below strike plus repair"
    );
    let falls = 3 + 1 + 3;
    assert_eq!(
        fall_ticks(
            n as u32 * ATTACK_POWER,
            TOWER_POWER_REPAIR,
            hits,
            hits,
            1000
        ),
        Some(falls)
    );
    let played = |foe_repair: u32| {
        let b = Battle {
            squad: &squad,
            towers: &[tower(0)],
            foe_fire: 0,
            foe_repair,
            objectives: &wall,
            ticks: 2 * falls,
        };
        play(&b, Defense::default(), &cfg)
    };
    let o = played(0);
    assert_eq!((o.destroyed, o.cleared), (1, Some(falls)));
    assert_eq!(played(net).destroyed, 0);
}

/// What a tower does on one tick of a [`contest`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    /// Fire at the member of this index in the squad.
    Fire(usize),
    /// Repair the struck structure, before the squad's strike or after it.
    Repair { early: bool },
}

/// What a defender in a [`contest`] sees on a tick before it acts: the squad's hits at the tick's
/// start and its heals, more than a real defender, which decides from the tick's start (V278), as
/// the simulation's aims see.
struct Seen<'a> {
    tick: u32,
    squad: &'a [Fighter<'a>],
    /// Each member's hits at the tick's start, 0 when dead.
    hits: [u32; MAX_MEMBERS],
    /// Each member's heals this tick.
    heal: [u32; MAX_MEMBERS],
    /// The struck structure's hits and maximum.
    obj: (u32, u32),
    /// The squad's strike this tick.
    strike: u32,
}

impl Seen<'_> {
    fn living(&self) -> Vec<usize> {
        (0..self.squad.len())
            .filter(|&i| self.hits[i] > 0)
            .collect()
    }

    /// Member `i`'s hits after `damage` and its heals, capped; 0 or below is a death (V287).
    fn after(&self, i: usize, damage: u32) -> i64 {
        let f = &self.squad[i];
        let h = self.hits[i];
        (i64::from(h) - i64::from(damage_taken(f.member.parts, h, damage))
            + i64::from(self.heal[i]))
        .min(i64::from(f.member.hits_max()))
    }
}

/// What one contest found.
#[derive(Clone, Copy, Debug, Default)]
struct Contest {
    ticks: u32,
    destroyed: u32,
    value: u64,
    lost: u32,
    loss: u64,
    first_loss: Option<u32>,
    /// It stopped once the squad's hits repeated, so its value is short.
    settled: bool,
}

impl Contest {
    /// As the simulation's outcome, for [`why`].
    fn outcome(&self) -> Outcome {
        Outcome {
            defense: Defense::default(),
            ticks: self.ticks,
            destroyed: self.destroyed,
            value: self.value,
            cleared: None,
            lost: self.lost,
            loss: self.loss,
            first_loss: self.first_loss,
            settled: None,
        }
    }
}

/// The verdict's order of how bad an outcome is (module docs of `sim`), recomputed: an abort
/// before a go, nothing destroyed before a loss, then the loss over the value in millionths, then
/// the less value, then the more loss.
fn badness_of(o: &Outcome, cfg: &OffenseConfig) -> (u8, u128, std::cmp::Reverse<u64>, u64) {
    let rank = match why(o, cfg) {
        Some(Why::Nothing) => 2,
        Some(Why::Loss) => 1,
        None => 0,
    };
    let ratio = if o.value == 0 {
        u128::MAX
    } else {
        u128::from(o.loss) * 1_000_000 / u128::from(o.value)
    };
    (rank, ratio, std::cmp::Reverse(o.value), o.loss)
}

/// Plays `b` with the squad's own heals ([`plan_heals`] against every tower's shot, as the
/// simulation and the squads plan them) and strikes against a defender that picks every tower's
/// action each tick with `pick`, after seeing the heals: fire at any member, or repair the struck
/// structure before or after the strike (the server runs one player's intents at a time, in an
/// order the bot does not set, V179). The engine's order otherwise, as the module docs give it:
/// the strike from the strikers alive at the tick's start, the damage through TOUGH then the
/// heals, capped, a death at 0. With `settle`, the play stops once the squad's hits at a tick's
/// start repeat those of one of the last [`CYCLE`] ticks (for a defender whose choice depends on
/// them alone: no member dies after it).
fn contest(
    b: &Battle<'_>,
    cfg: &OffenseConfig,
    settle: bool,
    mut pick: impl FnMut(&Seen<'_>, &mut [Act]),
) -> Contest {
    assert_eq!(b.foe_fire, 0, "the contest plays towers only");
    let squad = b.squad;
    let n = squad.len();
    let fire = |r: u32| with_margin(tower_amount(TOWER_POWER_ATTACK, r), cfg);
    let repair = |r: u32| with_margin(tower_amount(TOWER_POWER_REPAIR, r), cfg);
    let mut exposed = [0u32; MAX_MEMBERS];
    for t in b.towers {
        for (i, e) in exposed.iter_mut().enumerate().take(n) {
            *e += fire(t.to_members[i]);
        }
    }
    let mut hits = [0u32; MAX_MEMBERS];
    for (h, f) in hits.iter_mut().zip(squad) {
        *h = f.member.hits.min(f.member.hits_max());
    }
    let list: Vec<Objective> = b
        .objectives
        .iter()
        .flat_map(|o| std::iter::repeat_n(*o, o.count as usize))
        .collect();
    let mut out = Contest::default();
    let Some(first) = list.first() else {
        return out;
    };
    let mut k = 0;
    let mut obj_hits = first.hits;
    let mut acts = vec![Act::Repair { early: true }; b.towers.len()];
    let mut history: Vec<[u32; MAX_MEMBERS]> = Vec::new();
    for tick in 0..b.ticks.min(CREEP_LIFE_TIME) {
        if !squad.iter().zip(&hits).any(|(f, &h)| f.strikes && h > 0) {
            break;
        }
        if settle {
            if history.iter().rev().take(CYCLE).any(|h| *h == hits) {
                out.settled = true;
                break;
            }
            history.push(hits);
        }
        let attack: u32 = squad
            .iter()
            .zip(&hits)
            .filter(|(f, h)| f.strikes && **h > 0)
            .map(|(f, &h)| {
                Member {
                    hits: h,
                    ..f.member
                }
                .power()
                .melee_damage()
            })
            .sum();
        let live: Vec<usize> = (0..n).filter(|&i| hits[i] > 0).collect();
        let members: Vec<Member<'_>> = live
            .iter()
            .map(|&i| Member {
                hits: hits[i],
                ..squad[i].member
            })
            .collect();
        let healers: Vec<bool> = live.iter().map(|&i| !squad[i].strikes).collect();
        let incoming: Vec<u32> = live.iter().map(|&i| exposed[i]).collect();
        let plan = plan_heals(&members, &healers, &incoming);
        let mut heal = [0u32; MAX_MEMBERS];
        for o in plan.orders.iter().flatten() {
            heal[live[usize::from(o.target)]] += o.amount;
        }
        let obj = list[k];
        let seen = Seen {
            tick,
            squad,
            hits,
            heal,
            obj: (obj_hits, obj.hits_max),
            strike: attack,
        };
        pick(&seen, &mut acts);
        let mut damage = [0u32; MAX_MEMBERS];
        let (mut early, mut late) = (b.foe_repair, 0);
        for (t, act) in b.towers.iter().zip(&acts) {
            match *act {
                Act::Fire(i) => damage[i] += fire(t.to_members[i]),
                Act::Repair { early: true } => early += repair(t.to_target),
                Act::Repair { early: false } => late += repair(t.to_target),
            }
        }
        for i in 0..n {
            if hits[i] == 0 {
                continue;
            }
            let after = seen.after(i, damage[i]);
            if after <= 0 {
                hits[i] = 0;
                out.lost += 1;
                out.loss += squad[i].cost;
                out.first_loss.get_or_insert(tick + 1);
            } else {
                hits[i] = after as u32;
            }
        }
        out.ticks = tick + 1;
        let cap = obj.hits_max.max(obj_hits);
        let restored = (obj_hits + early).min(cap);
        if attack >= restored {
            out.destroyed += 1;
            out.value += obj.value;
            k += 1;
            match list.get(k) {
                Some(next) => obj_hits = next.hits,
                None => break,
            }
        } else {
            obj_hits = (restored - attack + late).min(cap);
        }
    }
    out
}

/// How bad a tick's end is for the squad under a goal, the larger the worse.
fn score(seen: &Seen<'_>, living: &[usize], damage: &[u32; MAX_MEMBERS], goal: u8) -> i64 {
    let after: Vec<i64> = living.iter().map(|&i| seen.after(i, damage[i])).collect();
    let loss: Vec<i64> = living
        .iter()
        .zip(&after)
        .map(|(&i, &a)| i64::from(seen.squad[i].member.hits_max()) - a)
        .collect();
    match goal {
        // The fewest hits on any member.
        0 => -after.iter().copied().min().unwrap_or(0),
        // The largest loss any member carries.
        1 => loss.iter().copied().max().unwrap_or(0),
        // The loss of all.
        2 => loss.iter().sum(),
        // The lowest share of its maximum on any member, in millionths.
        _ => -living
            .iter()
            .zip(&after)
            .map(|(&i, &a)| a * 1_000_000 / i64::from(seen.squad[i].member.hits_max()))
            .min()
            .unwrap_or(0),
    }
}

/// What a battle's defenders in a switching test found worse than the verdict: a play that loses
/// more members than the verdict's heaviest loss, or one worse by the verdict's own order (a
/// play cut short once its squad settled is weighed on its loss alone).
struct Beaten<'v> {
    verdict: &'v Verdict,
    cfg: OffenseConfig,
    found: Vec<String>,
}

impl Beaten<'_> {
    fn note(&mut self, what: &str, c: Contest) {
        let worse = !c.settled
            && badness_of(&c.outcome(), &self.cfg) > badness_of(&self.verdict.worst, &self.cfg);
        if c.lost > self.verdict.heaviest.lost || worse {
            self.found.push(format!("{what}: {c:?}"));
        }
    }
}

/// A defender that keeps every tower firing, each tick at the members that make `goal`'s score
/// worst for the squad after the heals it sees (four goals, [`score`]): every tower's target
/// tried, so it covers the simulation's three aims and every other spread of the fire.
fn greedy<'t>(
    towers: &'t [SimTower],
    cfg: &OffenseConfig,
    goal: u8,
) -> impl FnMut(&Seen<'_>, &mut [Act]) + 't {
    let cfg = *cfg;
    move |seen, acts| {
        let living = seen.living();
        let m = living.len();
        if m == 0 {
            return;
        }
        let t = towers.len();
        let mut best: Option<(i64, usize)> = None;
        for code in 0..m.pow(t as u32) {
            let mut damage = [0u32; MAX_MEMBERS];
            let mut c = code;
            for tower in towers {
                let i = living[c % m];
                c /= m;
                damage[i] +=
                    with_margin(tower_amount(TOWER_POWER_ATTACK, tower.to_members[i]), &cfg);
            }
            let sc = score(seen, &living, &damage, goal);
            if best.is_none_or(|(b, _)| sc > b) {
                best = Some((sc, code));
            }
        }
        if let Some((_, mut c)) = best {
            for act in acts.iter_mut() {
                *act = Act::Fire(living[c % m]);
                c /= m;
            }
        }
    }
}

/// A defender that picks each tower's action at random each tick: fire at a random living member
/// at the tower's own rate, else repair, before or after the strike at random.
fn random(rng: &mut Rng, towers: usize) -> impl FnMut(&Seen<'_>, &mut [Act]) {
    let chance: Vec<u64> = (0..towers).map(|_| rng.below(101)).collect();
    let mut picks = Rng(rng.next() | 1);
    move |seen, acts| {
        let living = seen.living();
        for (k, act) in acts.iter_mut().enumerate() {
            *act = if picks.below(100) < chance[k] && !living.is_empty() {
                Act::Fire(living[picks.below(living.len() as u64) as usize])
            } else {
                Act::Repair {
                    early: picks.below(2) == 0,
                }
            };
        }
    }
}

/// The repair in the order that slows the kill most (module docs): after the strike while the
/// strike alone leaves the structure standing (a repair before it can be capped at the maximum
/// and wasted), before it otherwise.
fn slowest(seen: &Seen<'_>) -> Act {
    Act::Repair {
        early: seen.strike >= seen.obj.0,
    }
}

/// The boost plans of `every_boost_plan_loses_nothing_to_its_towers` at the default margin,
/// against the atlas's battle, meet defenders that switch from tick to tick, which ADR-057's
/// verdict does not play: greedy fire at whichever members hurt the squad most after its heals,
/// under each of four goals; random choices of fire, target, repair and its order; every tower
/// repairing in the order that slows the kill most; and fire for 20 ticks, then that repair. None
/// loses a member or does worse for the squad, by the verdict's own order, than the verdict's
/// worst defense.
#[test]
fn a_switching_defender_never_beats_an_atlas_plan() {
    let cfg = OFFENSE_MMO;
    let stock = stock();
    let mut objectives = Vec::new();
    let mut rng = Rng(0x5eed_51a1);
    let mut battles = 0;
    let mut found = Vec::new();
    for level in 6..=8u32 {
        for (towers, breach) in (0u8..=4).flat_map(|t| {
            [None, breach_for(TargetKind::Owned { level: 7 }, 5, &cfg)].map(|b| (t, b))
        }) {
            let input = PlanInput {
                towers,
                capacity: capacity(level),
                labs: 10,
                stock: &stock,
                max_energy: u64::MAX,
                breach,
                distance: 2,
            };
            let Ok(p) = plan(&input, &cfg) else {
                continue;
            };
            let s = PlanSquad::new(&p);
            let mut fighters = Vec::new();
            s.fighters(room(), &mut fighters);
            let (target, ramparts) = match breach {
                Some(_) => (TargetKind::Owned { level: 7 }, 5),
                None => (TargetKind::Owned { level: 8 }, 0),
            };
            intel_objectives(target, ramparts, 0, &cfg, &mut objectives);
            let ts = vec![AT_HAND; usize::from(towers)];
            let b = Battle {
                squad: &fighters,
                towers: &ts,
                foe_fire: 0,
                foe_repair: 0,
                objectives: &objectives,
                ticks: intel_ticks(&p, 1),
            };
            let v = judge(&b, &cfg);
            battles += 1;
            let mut beaten = Beaten {
                verdict: &v,
                cfg,
                found: Vec::new(),
            };
            for goal in 0..4u8 {
                let c = contest(&b, &cfg, true, greedy(&ts, &cfg, goal));
                beaten.note(&format!("greedy, goal {goal}"), c);
            }
            for _ in 0..2 {
                let c = contest(&b, &cfg, false, random(&mut rng, ts.len()));
                beaten.note("random", c);
            }
            let c = contest(&b, &cfg, false, |seen, acts| acts.fill(slowest(seen)));
            beaten.note("every tower repairing, the slowest order", c);
            let c = contest(&b, &cfg, false, |seen, acts| {
                let living = seen.living();
                for (t, act) in acts.iter_mut().enumerate() {
                    *act = match living.get(t % living.len().max(1)) {
                        Some(&i) if seen.tick < 20 => Act::Fire(i),
                        _ => slowest(seen),
                    };
                }
            });
            beaten.note("fire for 20 ticks, then repair", c);
            found.extend(beaten.found.into_iter().map(|f| {
                format!(
                    "RCL{level}, {towers} towers, breach {}: {f}",
                    breach.is_some()
                )
            }));
        }
    }
    assert!(found.is_empty(), "{found:#?}");
    assert!(battles >= 20, "{battles} battles");
}

/// Seeded random battles of strikers and healers on a 2×2 block (so each member's range to a
/// tower is within one of the others'), with towers at their own ranges and structures at or
/// below their maximum, judged go with their ticks cut to the worst defense's clear, meet the
/// switching defenders of `a_switching_defender_never_beats_an_atlas_plan` and every split with
/// its repairers in the slowest order and its firing towers on the member with the fewest hits.
/// None loses more members than the verdict's heaviest play, or does worse for the squad by the
/// verdict's own order.
#[test]
fn a_switching_defender_never_beats_a_judged_squad() {
    let mut rng = Rng(0x5eed_d1cf);
    let cfg = OFFENSE_MMO;
    let striker = body(&[(Part::Tough, 4), (Part::Attack, 20), (Part::Move, 12)]);
    let healer = body(&[(Part::Tough, 4), (Part::Heal, 10), (Part::Move, 7)]);
    let mut go = 0;
    let mut found = Vec::new();
    for case in 0..60 {
        let n = 1 + rng.below(MAX_MEMBERS as u64) as usize;
        let squad: Vec<Fighter<'_>> = (0..n)
            .map(|i| {
                if i % 2 == 0 {
                    fighter(&striker, true, i, 2_000)
                } else {
                    fighter(&healer, false, i, 1_000)
                }
            })
            .collect();
        let towers: Vec<SimTower> = (0..rng.below(5))
            .map(|_| {
                let r = rng.below(24) as u32;
                SimTower {
                    to_members: [
                        r + rng.below(2) as u32,
                        r + rng.below(2) as u32,
                        r + rng.below(2) as u32,
                        r + rng.below(2) as u32,
                    ],
                    to_target: (r + rng.below(3) as u32).saturating_sub(1),
                }
            })
            .collect();
        let objectives: Vec<Objective> = (0..1 + rng.below(4))
            .map(|_| {
                let hits_max = 1 + rng.below(30_000) as u32;
                let hits = if rng.below(2) == 0 {
                    hits_max
                } else {
                    1 + rng.below(u64::from(hits_max)) as u32
                };
                Objective {
                    kind: StructureType::Spawn,
                    hits,
                    hits_max,
                    count: 1 + rng.below(4) as u32,
                    value: 1 + rng.below(10_000),
                }
            })
            .collect();
        let mut b = Battle {
            squad: &squad,
            towers: &towers,
            foe_fire: 0,
            foe_repair: 0,
            objectives: &objectives,
            ticks: 1 + rng.below(200) as u32,
        };
        let mut v = judge(&b, &cfg);
        if let Some(t) = v.worst.cleared {
            b.ticks = t;
            v = judge(&b, &cfg);
        }
        if !v.go() {
            continue;
        }
        go += 1;
        let mut beaten = Beaten {
            verdict: &v,
            cfg,
            found: Vec::new(),
        };
        for goal in 0..4u8 {
            let c = contest(&b, &cfg, true, greedy(&towers, &cfg, goal));
            beaten.note(&format!("greedy, goal {goal}"), c);
        }
        for _ in 0..3 {
            let c = contest(&b, &cfg, false, random(&mut rng, towers.len()));
            beaten.note("random", c);
        }
        for mask in 0..(1usize << towers.len()) {
            let c = contest(&b, &cfg, false, |seen, acts| {
                let low = seen.living().into_iter().min_by_key(|&i| seen.hits[i]);
                for (k, act) in acts.iter_mut().enumerate() {
                    *act = match (mask & (1 << k) != 0, low) {
                        (true, Some(i)) => Act::Fire(i),
                        _ => slowest(seen),
                    };
                }
            });
            beaten.note(&format!("split {mask:b}, the slowest repair"), c);
        }
        found.extend(
            beaten
                .found
                .into_iter()
                .map(|f| format!("case {case}: {f}")),
        );
    }
    assert!(found.is_empty(), "{found:#?}");
    assert!(go >= 10, "{go} battles judged go");
}

/// Uses: ATTACK_POWER, the `BOOSTS` attack multiplier, TOWER_POWER_REPAIR with the margin,
/// SPAWN_HITS. The one way a switching defender was found to beat the verdict before ADR-057
/// amendment 1: the order of the repair. A repair before the strike is wasted on a structure at
/// its maximum, so a defender whose repair lands after the strike while the strike alone leaves
/// the spawn standing, and before it on the tick it would not, keeps it standing a tick longer
/// than repairing first every tick would (the server runs one player's intents at a time, in an
/// order the bot does not set, V179). A striker
/// of `A` hits a tick against a spawn of `SPAWN_HITS` under `R` of repair: the repair always first
/// has it fall on the first tick `t` with `SPAWN_HITS − t × (A − R) ≤ R`, the slower order on the
/// first with `SPAWN_HITS − t × (A − R) ≤ 0`, a tick later. The simulation plays the slower one:
/// with the battle's ticks at the first, the verdict aborts with nothing destroyed, as that
/// defender's play does; at the second it goes, and that defender cannot stop it.
#[test]
fn a_full_structure_falls_on_the_slower_orders_tick() {
    use rustedscreep_consts::SPAWN_HITS;
    let cfg = OFFENSE_MMO;
    // The MOVE parts in front take the tower's fire, so every ATTACK part strikes throughout.
    let mut parts = body(&[(Part::Move, 30)]);
    parts.extend((0..20).map(|_| boosted(Part::Attack, R::CatalyzedUtriumAcid)));
    let Some(Boost::Attack(m)) = R::CatalyzedUtriumAcid.boost() else {
        panic!("XUH2O boosts attack")
    };
    let attack = 20 * ATTACK_POWER * m;
    let repair = with_margin(TOWER_POWER_REPAIR, &cfg);
    let falls = |slack: u32| {
        (1..)
            .find(|&t| SPAWN_HITS <= t * (attack - repair) + slack)
            .unwrap_or(0)
    };
    // With the maximum at least the strike plus the repair, the slower order's repair is never
    // capped, so the spawn loses `A − R` a tick from its maximum.
    assert!(SPAWN_HITS >= attack + repair);
    let (repair_first, slower) = (falls(repair), falls(0));
    assert_eq!(slower, repair_first + 1, "attack {attack}, repair {repair}");
    let squad = [fighter(&parts, true, 0, 1)];
    let objectives = [Objective {
        kind: StructureType::Spawn,
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
        count: 1,
        value: 15_000,
    }];
    let towers = [AT_HAND];
    let b = Battle {
        squad: &squad,
        towers: &towers,
        foe_fire: 0,
        foe_repair: 0,
        objectives: &objectives,
        ticks: slower,
    };
    let v = judge(&b, &cfg);
    assert!(v.go(), "{v:?}");
    assert_eq!(v.worst.cleared, Some(slower));
    let c = contest(&b, &cfg, false, |seen, acts| acts.fill(slowest(seen)));
    assert_eq!((c.destroyed, c.ticks), (1, slower), "{c:?}");
    let shorter = Battle {
        ticks: repair_first,
        ..b
    };
    let v = judge(&shorter, &cfg);
    assert_eq!(v.abort, Some(Why::Nothing), "{v:?}");
    let c = contest(&shorter, &cfg, false, |seen, acts| acts.fill(slowest(seen)));
    assert_eq!((c.destroyed, c.value), (0, 0), "{c:?}");
}
