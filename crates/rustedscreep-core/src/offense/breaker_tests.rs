//! Tests for the siege breaker's body solver (P11.1, ADR-061). Every expectation comes from the
//! constants and the engine's models recomputed here: fatigue played tick by tick (V54, V55),
//! damage through `damage_taken` (V287), and a structure under dismantle and repair played in the
//! combat simulation's order (ADR-057), never from the plan's own figures.

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    Boost, CONTAINER_HITS, CREEP_LIFE_TIME, DISMANTLE_POWER, EXTENSION_HITS, LAB_BOOST_ENERGY,
    LAB_BOOST_MINERAL, LAB_ENERGY_CAPACITY, LAB_MINERAL_CAPACITY, MAX_CREEP_SIZE, MOVE_COST_PLAIN,
    MOVE_COST_ROAD, MOVE_COST_SWAMP, MOVE_POWER, Part, ROOM_SIZE, ResourceType,
    SPAWN_ENERGY_CAPACITY, SPAWN_HITS, STORAGE_HITS, StructureType, TOWER_POWER_ATTACK,
    TOWER_POWER_REPAIR, extension_energy_capacity, rampart_hits_max,
};

use super::boosts::{Breach, Limits, NoPlan, Stock, base_minerals, compounds_for, tough_ratio};
use super::breaker::*;
use super::breaker_survival::{Breaker, Why};
use super::sim::MAX_TOWERS;
use super::targets::TargetKind;
use crate::config::{BREAKER_MMO, BreakerConfig, OFFENSE_MMO, OffenseConfig};
use crate::defense::damage_taken;
use crate::snapshot::{BodyPartRead, LAB_RESOURCES, lab_resource};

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

    fn range(&mut self, lo: u32, hi: u32) -> u32 {
        lo + self.below(u64::from(hi - lo + 1)) as u32
    }
}

/// A stock holding `n` of every lab resource.
fn full(n: u32) -> Stock {
    [n; LAB_RESOURCES.len()]
}

fn held(s: &Stock, r: ResourceType) -> u32 {
    s[lab_resource(r).expect("lab resource")]
}

/// A home's energy capacity at `level`: its spawns' and its extensions' (`CONTROLLER_STRUCTURES`,
/// `SPAWN_ENERGY_CAPACITY`, `EXTENSION_ENERGY_CAPACITY`).
fn capacity(level: u32) -> u32 {
    StructureType::Spawn.controller_structures(level) * SPAWN_ENERGY_CAPACITY
        + StructureType::Extension.controller_structures(level) * extension_energy_capacity(level)
}

/// `value × pct / 100` rounded up: the margin as the solver applies it (ADR-056).
fn margin(value: u32) -> u32 {
    (u64::from(value) * u64::from(OFFENSE_MMO.fire_margin_pct)).div_ceil(100) as u32
}

/// The ticks a step takes, played as the engine does (V54, V55): the move adds `weight × cost`
/// fatigue, each tick's end removes `MOVE_POWER × moves × mult` (clamped at 0), and the creep moves
/// again on the first tick that starts at 0.
fn played_step(weight: u32, cost: u32, moves: u32, mult: u32) -> u32 {
    let removes = MOVE_POWER * moves * mult;
    let mut fatigue = weight * cost;
    let mut ticks = 1;
    fatigue = fatigue.saturating_sub(removes);
    while fatigue > 0 {
        ticks += 1;
        fatigue = fatigue.saturating_sub(removes);
    }
    ticks
}

/// The tick a structure list falls to `dismantle` a tick under `repair` a tick, played in the
/// combat simulation's order (ADR-057 amendment 1): a structure falls when the strike of
/// `min(dismantle, hits)` (V537) takes all the repair first leaves it, up to its maximum;
/// otherwise it keeps what the strike first leaves it while the strike alone leaves it standing,
/// and what the repair first leaves it when the strike alone would not; `None` past `limit`
/// ticks.
fn played_kill(dismantle: u32, repair: u32, objective: &[Breach], limit: u32) -> Option<u32> {
    let mut tick = 0;
    for b in objective {
        let cap = b.hits_max.max(b.hits);
        let mut hits = b.hits;
        loop {
            tick += 1;
            if tick > limit {
                return None;
            }
            let restored = (hits + repair).min(cap);
            if dismantle.min(restored) >= restored {
                break;
            }
            hits = if dismantle < hits {
                (hits - dismantle + repair).min(cap)
            } else {
                restored - dismantle
            };
        }
    }
    Some(tick)
}

#[test]
fn step_ticks_follow_the_fatigue_rules() {
    let fatigue: Vec<u32> = std::iter::once(1)
        .chain(compounds_for(Part::Move).map(|c| match c.boost() {
            Some(Boost::Move(m)) => m,
            other => panic!("{c:?} boosts MOVE as {other:?}"),
        }))
        .collect();
    for weight in 1..MAX_CREEP_SIZE {
        for moves in 1..=MAX_CREEP_SIZE - weight {
            for &mult in &fatigue {
                for cost in [MOVE_COST_ROAD, MOVE_COST_PLAIN, MOVE_COST_SWAMP] {
                    assert_eq!(
                        step_ticks(weight, cost, moves, mult),
                        played_step(weight, cost, moves, mult),
                        "weight {weight}, moves {moves}, boost {mult}, cost {cost}"
                    );
                }
            }
        }
    }
    assert_eq!(step_ticks(10, MOVE_COST_PLAIN, 0, 1), u32::MAX);
}

#[test]
fn ground_costs_are_the_engines() {
    assert_eq!(Ground::Road.cost(), MOVE_COST_ROAD);
    assert_eq!(Ground::Plain.cost(), MOVE_COST_PLAIN);
    assert_eq!(Ground::Swamp.cost(), MOVE_COST_SWAMP);
}

#[test]
fn the_move_count_is_the_fewest_within_the_slack() {
    let mut rng = Rng(0x5eed_b4ea_0001);
    for _ in 0..2000 {
        let route = Route {
            road: rng.range(0, 120),
            plain: rng.range(0, 120),
            swamp: rng.range(0, 40),
        };
        let weight = rng.range(1, MAX_CREEP_SIZE - 1);
        let mult = [1, 2, 3, 4][rng.below(4) as usize];
        let slack = rng.range(0, 400);
        let max = MAX_CREEP_SIZE - weight;
        let limit = u64::from(route.steps()) * u64::from(100 + slack) / 100;
        let within = |m: u32| u64::from(route.ticks(weight, m, mult)) <= limit;
        match moves_for_route(&route, weight, mult, slack, max) {
            Some(m) => {
                assert!((1..=max).contains(&m));
                assert!(within(m), "{route:?} weight {weight} m {m}");
                assert!(
                    m == 1 || !within(m - 1),
                    "{route:?} weight {weight}: {m} is not the fewest"
                );
                // A larger slack never asks for more MOVE parts.
                let looser = moves_for_route(&route, weight, mult, slack + 50, max);
                assert!(looser.is_some_and(|l| l <= m));
            }
            None => assert!(!within(max), "{route:?} weight {weight}"),
        }
        // No slack: one step a tick on every tile.
        if let Some(m) = moves_for_route(&route, weight, mult, 0, max) {
            assert_eq!(route.ticks(weight, m, mult), route.steps());
        }
    }
}

/// TUNING's examples for the default `breaker.route_slack_pct`.
#[test]
fn the_default_slack_matches_tunings_examples() {
    assert_eq!(BREAKER_MMO.route_slack_pct, 25);
    let slack = BREAKER_MMO.route_slack_pct;
    let weight = 20;
    let plain_speed = weight * MOVE_COST_PLAIN / MOVE_POWER;
    // An all-plain route walks one step a tick on plains.
    let plains = Route {
        plain: 100,
        ..Route::default()
    };
    assert_eq!(
        moves_for_route(&plains, weight, 1, slack, MAX_CREEP_SIZE - weight),
        Some(plain_speed)
    );
    // A route 75% road may walk its plains at half speed.
    let roads = Route {
        road: 75,
        plain: 25,
        ..Route::default()
    };
    assert_eq!(
        moves_for_route(&roads, weight, 1, slack, MAX_CREEP_SIZE - weight),
        Some(plain_speed / 2)
    );
    // A plain-speed body passes with 6% swamp, not with 7%.
    let swampy = |swamp| Route {
        plain: 100 - swamp,
        swamp,
        ..Route::default()
    };
    assert_eq!(
        moves_for_route(&swampy(6), weight, 1, slack, MAX_CREEP_SIZE - weight),
        Some(plain_speed)
    );
    assert!(
        moves_for_route(&swampy(7), weight, 1, slack, MAX_CREEP_SIZE - weight)
            .is_some_and(|m| m > plain_speed)
    );
}

#[test]
fn dismantle_boosts_are_the_zynthium_hydrides() {
    let found: Vec<(ResourceType, u32)> = dismantle_compounds()
        .map(|c| (c, dismantle_multiplier(c).expect("a dismantle boost")))
        .collect();
    let expected: Vec<(ResourceType, u32)> = LAB_RESOURCES
        .iter()
        .filter_map(|&c| match c.boost() {
            Some(Boost::Dismantle(m)) => Some((c, m)),
            _ => None,
        })
        .collect();
    assert_eq!(found, expected);
    assert_eq!(
        found.iter().map(|&(c, _)| c).collect::<Vec<_>>(),
        [
            R::ZynthiumHydride,
            R::ZynthiumAcid,
            R::CatalyzedZynthiumAcid
        ]
    );
    assert_eq!(dismantle_multiplier(R::UtriumHydride), None);
}

/// Every TOUGH option: none, then the three compounds, with the ratio in hundredths.
fn tough_options() -> Vec<(Option<ResourceType>, u32)> {
    std::iter::once((None, 100))
        .chain(compounds_for(Part::Tough).map(|c| (Some(c), tough_ratio(c).expect("ratio"))))
        .collect()
}

#[test]
fn the_tough_loss_bounds_the_engines_within_one_hit() {
    let tough = MAX_CREEP_SIZE - 2;
    for (compound, ratio) in tough_options() {
        let mut parts = vec![
            BodyPartRead {
                part: Part::Tough,
                boost: compound,
            };
            tough as usize
        ];
        parts.push(BodyPartRead {
            part: Part::Work,
            boost: None,
        });
        parts.push(BodyPartRead {
            part: Part::Move,
            boost: None,
        });
        let hits = MAX_CREEP_SIZE * BODYPART_HITS;
        for damage in 0..=8000 {
            let ours = tough_loss(damage, ratio);
            if ours > tough * BODYPART_HITS {
                continue;
            }
            let engine = damage_taken(&parts, hits, damage);
            assert!(
                engine <= ours && ours <= engine + 1,
                "{compound:?}, damage {damage}: engine {engine}, ours {ours}"
            );
        }
    }
}

#[test]
fn the_work_parts_stay_whole_for_the_survival_ticks() {
    let mut rng = Rng(0x5eed_b4ea_0002);
    let options = tough_options();
    for _ in 0..3000 {
        let (compound, ratio) = options[rng.below(options.len() as u64) as usize];
        let tough = rng.range(1, 40);
        let work = rng.range(1, MAX_CREEP_SIZE - tough - 1);
        let moves = rng.range(1, MAX_CREEP_SIZE - tough - work);
        let mut parts = vec![
            BodyPartRead {
                part: Part::Tough,
                boost: compound,
            };
            tough as usize
        ];
        parts.extend(std::iter::repeat_n(
            BodyPartRead {
                part: Part::Work,
                boost: None,
            },
            (work + moves) as usize,
        ));
        let whole = (work + moves) * BODYPART_HITS;
        let mut hits = (tough + work + moves) * BODYPART_HITS;
        // An approach of varying fire, then a steady fire at the post.
        let mut left = tough * BODYPART_HITS;
        for _ in 0..rng.range(0, 6) {
            let fire = rng.range(0, 1500);
            let each = tough_loss(fire, ratio);
            if each > left {
                break;
            }
            left -= each;
            hits -= damage_taken(&parts, hits, fire);
            assert!(hits >= whole, "the approach reached a WORK part");
        }
        let fire = rng.range(0, 4000);
        let survival = survival_ticks(left, tough_loss(fire, ratio));
        if fire == 0 {
            assert_eq!(survival, u32::MAX);
            continue;
        }
        for tick in 0..survival {
            hits -= damage_taken(&parts, hits, fire);
            assert!(
                hits >= whole,
                "{compound:?} T{tough}: tick {} of {survival} reached a WORK part",
                tick + 1
            );
        }
    }
}

#[test]
fn kill_ticks_match_a_played_strike() {
    const LIMIT: u32 = 100_000;
    let mut rng = Rng(0x5eed_b4ea_0003);
    let mut within = 0;
    for _ in 0..3000 {
        let dismantle = rng.range(1, 8000);
        let repair = rng.range(0, 6000);
        let mut objective = Vec::new();
        for _ in 0..rng.range(1, 3) {
            let hits = rng.range(1, 400_000);
            let hits_max = hits + rng.range(0, 100_000);
            objective.push(Breach { hits, hits_max });
        }
        let ours = kill_ticks(dismantle, repair, &objective);
        let played = played_kill(dismantle, repair, &objective, LIMIT);
        match ours {
            Some(t) if t <= LIMIT => {
                within += 1;
                assert_eq!(
                    played,
                    Some(t),
                    "{dismantle} against {repair} on {objective:?}"
                );
            }
            _ => assert_eq!(
                played, None,
                "{dismantle} against {repair} on {objective:?}"
            ),
        }
    }
    assert!(within >= 1500, "only {within} kills within {LIMIT} ticks");
}

/// A full structure whose repair before the strike would be capped falls sooner than its hits to
/// strike allow (ADR-061 amendment 1). With a dismantle of 4/5 of a spawn's hits a tick and 3/5 of
/// them of repair, the strike first leaves it at 4/5 on tick 1, only the repair first saves it on
/// tick 2 (leaving 1/5), and on tick 3 the repair first restores it to 4/5 at most, which the
/// strike takes. By its hits alone it could stand `(hits − 1) / (dismantle − repair)` = 4 ticks.
/// The approach's repair changes nothing on a structure at its maximum.
#[test]
fn a_capped_repair_ends_the_latest_fall_sooner() {
    assert_eq!(SPAWN_HITS % 5, 0);
    let fifth = SPAWN_HITS / 5;
    let (dismantle, repair) = (4 * fifth, 3 * fifth);
    let spawn = [Breach {
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
    }];
    assert_eq!(
        played_kill(dismantle, repair, &spawn, CREEP_LIFE_TIME),
        Some(3)
    );
    assert_eq!(latest_fall(dismantle, repair, &spawn, 0), Some(3));
    assert_eq!(latest_fall(dismantle, repair, &spawn, 10), Some(3));
    assert_eq!((SPAWN_HITS - 1) / (dismantle - repair) + 1, 5);
}

/// The latest fall counts the repair a structure behind another can take while that one stands
/// (ADR-061 amendment 1): on the tick the first falls whatever the repair, every tower can repair
/// the second instead. A rampart of one tick's dismantle, at twice a tower's repair, falls on tick
/// 2 (only the repair first saves it on tick 1), so the half-full spawn behind it starts a tick's
/// repair higher and falls a tick later than from its own hits.
#[test]
fn the_latest_fall_counts_repair_behind_a_falling_structure() {
    let repair = TOWER_POWER_REPAIR;
    let dismantle = 2 * repair;
    let rampart = Breach {
        hits: dismantle,
        hits_max: rampart_hits_max(2),
    };
    let spawn = Breach {
        hits: SPAWN_HITS / 2,
        hits_max: SPAWN_HITS,
    };
    let first = played_kill(dismantle, repair, &[rampart], CREEP_LIFE_TIME).expect("falls");
    assert_eq!(first, 2);
    let behind = |b: Breach| played_kill(dismantle, repair, &[b], CREEP_LIFE_TIME).expect("falls");
    let raised = Breach {
        hits: spawn.hits + repair,
        ..spawn
    };
    let played = first + behind(raised);
    assert!(played > first + behind(spawn), "{played}");
    let latest = latest_fall(dismantle, repair, &[rampart, spawn], 0).expect("falls");
    assert!(played <= latest, "{played} against {latest}");
}

/// Towers whose repairs split around the strike beat the bound by the order, which needs one
/// player's intents at a time (V179): every tower's repair in a tick on the same side of the
/// strike (the combat-math audit of ADR-061 amendment 1). Against the spawn of
/// [`a_capped_repair_ends_the_latest_fall_sooner`], a dismantle of 4/5 of its hits a tick and three
/// towers that each repair 1/5, a defender that repairs with one tower more before the strike each
/// tick (none on tick 1) and the rest after it leaves the spawn 1/5 lower each tick. It falls on
/// tick 5, as the bound by the hits to strike allows, not by tick 3.
#[test]
fn towers_split_around_the_strike_beat_the_bound_by_the_order() {
    assert_eq!(SPAWN_HITS % 5, 0);
    let fifth = SPAWN_HITS / 5;
    let (dismantle, towers) = (4 * fifth, 3);
    let mut hits = SPAWN_HITS;
    let mut tick = 0;
    loop {
        tick += 1;
        let before = (tick - 1).min(towers) * fifth;
        hits = (hits + before).min(SPAWN_HITS);
        hits -= dismantle.min(hits);
        if hits == 0 {
            break;
        }
        hits = (hits + towers * fifth - before).min(SPAWN_HITS);
        assert!(tick < SPAWN_HITS, "the spawn never falls");
    }
    let repair = towers * fifth;
    let spawn = [Breach {
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
    }];
    assert_eq!(tick, (SPAWN_HITS - 1) / (dismantle - repair) + 1);
    assert_eq!(latest_fall(dismantle, repair, &spawn, 0), Some(3));
    assert!(tick > 3);
}

/// The latest tick at the post the last structure of `objective` falls to `dismantle` a tick, over
/// every schedule of towers that repair `repairs` each. For `approach` ticks before the first
/// strike each tower repairs any structure or none. Then each tick each tower repairs any standing
/// structure or none, up to its maximum (V534), every repair of the tick before the strike or every
/// one after it (V179), and the strike takes `min(dismantle, hits)` from the first standing
/// structure (V537); a repair of a destroyed structure does nothing. Searched exhaustively, each
/// state once. `dismantle` must beat every tower's repair together, so the struck structure loses
/// hits every tick and the search ends.
fn searched_fall(dismantle: u32, repairs: &[u32], objective: &[Breach], approach: u32) -> u32 {
    type Memo = std::collections::HashMap<(u32, usize, Vec<u32>), u32>;
    /// Each different way the towers' repair can fall on the structures from `current` on.
    fn splits(repairs: &[u32], current: usize, len: usize) -> Vec<Vec<u32>> {
        let mut all = std::collections::BTreeSet::new();
        let choices = len - current + 1;
        for mut code in 0..choices.pow(repairs.len() as u32) {
            let mut on = vec![0; len];
            for &r in repairs {
                let pick = code % choices;
                code /= choices;
                if pick > 0 {
                    on[current + pick - 1] += r;
                }
            }
            all.insert(on);
        }
        all.into_iter().collect()
    }
    fn repaired(hits: &mut [u32], maxes: &[u32], on: &[u32]) {
        for ((h, &max), &r) in hits.iter_mut().zip(maxes).zip(on) {
            if *h > 0 && *h < max {
                *h = (*h + r).min(max);
            }
        }
    }
    fn search(
        d: u32,
        repairs: &[u32],
        maxes: &[u32],
        state: (u32, usize, Vec<u32>),
        memo: &mut Memo,
    ) -> u32 {
        if let Some(&ticks) = memo.get(&state) {
            return ticks;
        }
        let (approach, current, hits) = state.clone();
        let mut latest = 0;
        for on in splits(repairs, current, hits.len()) {
            if approach > 0 {
                let mut h = hits.clone();
                repaired(&mut h, maxes, &on);
                let next = (approach - 1, current, h);
                latest = latest.max(search(d, repairs, maxes, next, memo));
                continue;
            }
            for early in [true, false] {
                let mut h = hits.clone();
                if early {
                    repaired(&mut h, maxes, &on);
                }
                h[current] -= d.min(h[current]);
                if !early {
                    repaired(&mut h, maxes, &on);
                }
                let ticks = if h[current] > 0 {
                    1 + search(d, repairs, maxes, (0, current, h), memo)
                } else if current + 1 < h.len() {
                    1 + search(d, repairs, maxes, (0, current + 1, h), memo)
                } else {
                    1
                };
                latest = latest.max(ticks);
            }
        }
        memo.insert(state, latest);
        latest
    }
    assert!(dismantle > repairs.iter().sum::<u32>());
    let maxes: Vec<u32> = objective.iter().map(|b| b.hits_max.max(b.hits)).collect();
    let hits: Vec<u32> = objective.iter().map(|b| b.hits).collect();
    search(
        dismantle,
        repairs,
        &maxes,
        (approach, 0, hits),
        &mut Memo::default(),
    )
}

/// No schedule of the towers' repairs has the objective fall later than [`latest_fall`], and
/// when every structure after the first is at its maximum one reaches it (ADR-061 amendment 1;
/// the combat-math audit's test). The falls do not change with the unit of the hits, so the cases
/// are small enough to search every schedule ([`searched_fall`]): one to three structures, one to
/// three towers with their own repair, and up to three approach ticks.
#[test]
fn no_defender_beats_the_latest_fall_on_small_cases() {
    let mut rng = Rng(0x5eed_b4ea_000b);
    let mut reached = 0;
    for case in 0..2000 {
        let len = rng.range(1, 3) as usize;
        let towers = if len == 3 {
            rng.range(1, 2)
        } else {
            rng.range(1, 3)
        };
        let repairs: Vec<u32> = (0..towers).map(|_| rng.range(1, 4)).collect();
        let repair: u32 = repairs.iter().sum();
        let dismantle = repair + rng.range(1, 8);
        let objective: Vec<Breach> = (0..len)
            .map(|i| {
                let hits_max = rng.range(1, 30);
                let full = i > 0 && rng.below(2) == 0;
                Breach {
                    hits: if full {
                        hits_max
                    } else {
                        rng.range(1, hits_max)
                    },
                    hits_max,
                }
            })
            .collect();
        let approach = rng.range(0, 3);
        let searched = searched_fall(dismantle, &repairs, &objective, approach);
        let bound = latest_fall(dismantle, repair, &objective, approach).expect("falls");
        let why = format!("case {case}: {dismantle} against {repairs:?} on {objective:?}");
        assert!(
            searched <= bound,
            "{why}: searched {searched}, bound {bound}"
        );
        if objective[1..].iter().all(|b| b.hits >= b.hits_max) {
            assert_eq!(searched, bound, "{why}");
            reached += 1;
        }
    }
    assert!(
        reached >= 1000,
        "only {reached} cases with the later structures full"
    );
}

/// [`latest_fall`] is monotone (ADR-061 amendment 1): more repair, more approach ticks, more hits on
/// a structure at the same maximum, or a higher maximum never bring the fall earlier, and more
/// dismantle never makes it later. A fall that never comes counts as the latest.
#[test]
fn latest_fall_is_monotone() {
    let mut rng = Rng(0x5eed_b4ea_000c);
    let late = |t: Option<u32>| t.unwrap_or(u32::MAX);
    for case in 0..2000 {
        let dismantle = rng.range(1, 6000);
        let repair = rng.range(0, 5000);
        let approach = rng.range(0, 20);
        let objective: Vec<Breach> = (0..rng.range(1, 3))
            .map(|_| {
                let hits_max = rng.range(1, 20_000);
                Breach {
                    hits: rng.range(1, hits_max),
                    hits_max,
                }
            })
            .collect();
        let ours = late(latest_fall(dismantle, repair, &objective, approach));
        let why = format!("case {case}: {dismantle} against {repair} on {objective:?}, {approach}");
        let fall = |d: u32, r: u32, o: &[Breach], a: u32| late(latest_fall(d, r, o, a));
        assert!(
            fall(dismantle, repair + 1, &objective, approach) >= ours,
            "{why}"
        );
        assert!(
            fall(dismantle, repair, &objective, approach + 1) >= ours,
            "{why}"
        );
        assert!(
            fall(dismantle + 1, repair, &objective, approach) <= ours,
            "{why}"
        );
        for i in 0..objective.len() {
            let mut higher = objective.clone();
            higher[i].hits_max += 1;
            assert!(
                fall(dismantle, repair, &higher, approach) >= ours,
                "{why}: {i}"
            );
            if objective[i].hits < objective[i].hits_max {
                let mut fuller = objective.clone();
                fuller[i].hits += 1;
                assert!(
                    fall(dismantle, repair, &fuller, approach) >= ours,
                    "{why}: {i}"
                );
            }
        }
    }
}

/// A random input with storage for its slices.
struct Case {
    towers: Vec<TowerFire>,
    approach: Vec<Exposed>,
    route: Route,
    objective: Vec<Breach>,
    capacity: u32,
    labs: u32,
    stock: Stock,
    max_energy: u64,
}

impl Case {
    fn random(rng: &mut Rng) -> Self {
        let towers: Vec<TowerFire> = (0..rng.range(0, MAX_TOWERS as u32))
            .map(|_| TowerFire::at(rng.range(1, 25), rng.range(1, 25)))
            .collect();
        let grounds = [Ground::Road, Ground::Plain, Ground::Swamp];
        let approach: Vec<Exposed> = (0..rng.range(0, 12))
            .map(|_| Exposed {
                ground: grounds[rng.below(3) as usize],
                fire: towers.iter().map(|t| t.fire * rng.range(0, 1)).sum::<u32>(),
            })
            .collect();
        let mut route = Route {
            road: rng.range(0, 60),
            plain: rng.range(0, 100),
            swamp: rng.range(0, 20),
        };
        for step in &approach {
            match step.ground {
                Ground::Road => route.road += 1,
                Ground::Plain => route.plain += 1,
                Ground::Swamp => route.swamp += 1,
            }
        }
        let mut objective = Vec::new();
        if rng.below(3) == 0 {
            let hits_max = rampart_hits_max(rng.range(2, 8));
            objective.push(Breach {
                hits: rng.range(1, 60_000).min(hits_max),
                hits_max,
            });
        }
        let hits = [SPAWN_HITS, EXTENSION_HITS, STORAGE_HITS][rng.below(3) as usize];
        objective.push(Breach {
            hits,
            hits_max: hits,
        });
        let mut stock = full(0);
        for slot in &mut stock {
            if rng.below(3) != 0 {
                *slot = rng.range(0, 3000);
            }
        }
        Self {
            towers,
            approach,
            route,
            objective,
            capacity: capacity(rng.range(4, 8)),
            labs: rng.range(0, 3),
            stock,
            max_energy: if rng.below(2) == 0 {
                u64::MAX
            } else {
                u64::from(rng.range(1000, 20_000))
            },
        }
    }

    fn input(&self) -> BreakerInput<'_> {
        BreakerInput {
            towers: &self.towers,
            approach: &self.approach,
            route: self.route,
            objective: &self.objective,
            capacity: self.capacity,
            labs: self.labs,
            stock: &self.stock,
            max_energy: self.max_energy,
        }
    }
}

/// A body's shape and boosts, as the played fight takes them.
#[derive(Clone, Copy)]
struct Fighter {
    tough: u32,
    work: u32,
    moves: u32,
    boosts: BreakerBoosts,
}

impl Fighter {
    fn of(p: &BreakerPlan) -> Self {
        let count = |part| p.body.count(part) as u32;
        Self {
            tough: count(Part::Tough),
            work: count(Part::Work),
            moves: count(Part::Move),
            boosts: p.boosts,
        }
    }

    fn fatigue(&self) -> u32 {
        self.boosts.moves.map_or(1, |c| match c.boost() {
            Some(Boost::Move(m)) => m,
            _ => panic!("not a MOVE boost"),
        })
    }

    fn dismantle(&self) -> u32 {
        let m = self.boosts.work.map_or(1, |c| match c.boost() {
            Some(Boost::Dismantle(m)) => m,
            _ => panic!("not a dismantle boost"),
        });
        self.work * DISMANTLE_POWER * m
    }

    fn walk(&self, route: &Route) -> u32 {
        let weight = self.tough + self.work;
        [
            (route.road, MOVE_COST_ROAD),
            (route.plain, MOVE_COST_PLAIN),
            (route.swamp, MOVE_COST_SWAMP),
        ]
        .iter()
        .map(|&(n, cost)| n * played_step(weight, cost, self.moves, self.fatigue()))
        .sum()
    }

    fn parts(&self) -> Vec<BodyPartRead> {
        let read = |part, n| {
            std::iter::repeat_n(
                BodyPartRead {
                    part,
                    boost: self.boosts.of(part),
                },
                n as usize,
            )
        };
        read(Part::Tough, self.tough)
            .chain(read(Part::Work, self.work))
            .chain(read(Part::Move, self.moves))
            .collect()
    }
}

/// The objective after `restored` hits went to it before the first strike, each structure in turn
/// up to its maximum, as towers that repair while the breaker walks in leave it.
fn raised(objective: &[Breach], restored: u32) -> Vec<Breach> {
    let mut left = restored;
    objective
        .iter()
        .map(|b| {
            let add = left.min(b.hits_max - b.hits.min(b.hits_max));
            left -= add;
            Breach {
                hits: b.hits + add,
                ..*b
            }
        })
        .collect()
}

/// The towers' fire with the margin for the split `mask` (a set bit fires), and the others'
/// repair.
fn split(case: &Case, mask: u32) -> (u32, u32) {
    let n = case.towers.len();
    let fire = (0..n)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| margin(case.towers[i].fire))
        .sum();
    let repair = (0..n)
        .filter(|i| mask & (1 << i) == 0)
        .map(|i| margin(case.towers[i].repair))
        .sum();
    (fire, repair)
}

/// The ticks of `f`'s approach, played (V54, V55).
fn approach_ticks(f: &Fighter, case: &Case) -> u32 {
    case.approach
        .iter()
        .map(|s| played_step(f.tough + f.work, s.ground.cost(), f.moves, f.fatigue()))
        .sum()
}

/// Plays `f` against `case` for every split of the towers between fire and repair at the post,
/// with the engine's damage (V287) and fatigue (V54, V55), each tick's repair before the strike. A
/// defender that fires through the approach must not reach a WORK part before the tick the
/// objective falls (whose `dismantle` runs before its fire lands, V278); one that repairs through
/// it must not keep the objective standing past the creep's ticks at its post (module docs,
/// ADR-061). Returns the fall tick with every tower firing throughout, and the latest fall of any
/// split after every tower's repair on the approach, or what failed.
fn fight(f: &Fighter, case: &Case) -> Result<(u32, u32), String> {
    let parts = f.parts();
    let walk = f.walk(&case.route);
    let ticks = CREEP_LIFE_TIME
        .checked_sub(walk)
        .filter(|&t| t > 0)
        .ok_or("the walk takes its life")?;
    let dismantle = f.dismantle();
    let weight = f.tough + f.work;
    let whole = (f.work + f.moves) * BODYPART_HITS;
    let mut hits = (f.tough + f.work + f.moves) * BODYPART_HITS;
    for step in &case.approach {
        for _ in 0..played_step(weight, step.ground.cost(), f.moves, f.fatigue()) {
            hits -= damage_taken(&parts, hits, margin(step.fire)).min(hits);
            if hits < whole {
                return Err("the approach reached a WORK part".into());
            }
        }
    }
    let n = case.towers.len();
    let all = (1u32 << n) - 1;
    let (_, all_repair) = split(case, 0);
    let repaired = raised(&case.objective, all_repair * approach_ticks(f, case));
    let mut extremes = (0, 0);
    for mask in 0..=all {
        let (fire, repair) = split(case, mask);
        let fall = played_kill(dismantle, repair, &case.objective, ticks)
            .ok_or_else(|| format!("split {mask:b}: the objective stands past {ticks} ticks"))?;
        let mut h = hits;
        for tick in 1..fall {
            h -= damage_taken(&parts, h, fire).min(h);
            if h < whole {
                return Err(format!(
                    "split {mask:b}: tick {tick} of {fall} reached a WORK part"
                ));
            }
        }
        let late = played_kill(dismantle, repair, &repaired, ticks).ok_or_else(|| {
            format!("split {mask:b}: repaired on the approach, it stands past {ticks} ticks")
        })?;
        if mask == all {
            extremes.0 = fall;
        }
        extremes.1 = extremes.1.max(late);
    }
    Ok(extremes)
}

/// [`fight`] for a plan, with its walk, ticks and dismantle checked against the played ones.
fn play(p: &BreakerPlan, case: &Case) -> (u32, u32) {
    let f = Fighter::of(p);
    assert_eq!(p.walk, f.walk(&case.route));
    assert_eq!(p.ticks, CREEP_LIFE_TIME - p.walk);
    assert_eq!(p.dismantle, f.dismantle());
    fight(&f, case).unwrap_or_else(|e| panic!("{p:?}: {e}"))
}

/// The plan's body, cost, loads and limits.
fn check_limits(p: &BreakerPlan, case: &Case) {
    let parts = p.body.parts();
    assert!(parts.len() <= MAX_CREEP_SIZE as usize);
    let rank = |part: &Part| match part {
        Part::Tough => 0,
        Part::Work => 1,
        Part::Move => 2,
        other => panic!("a {other:?} part"),
    };
    assert!(
        parts.windows(2).all(|w| rank(&w[0]) <= rank(&w[1])),
        "{parts:?}"
    );
    assert!(p.body.count(Part::Work) >= 1 && p.body.count(Part::Move) >= 1);
    assert!(p.body.cost() <= case.capacity);
    let mut minerals = 0u64;
    let mut boost_energy = 0u64;
    for l in p.loads() {
        let parts = p.body.count(l.part) as u32;
        assert_eq!(l.parts, parts);
        assert_eq!(l.units, parts * LAB_BOOST_MINERAL);
        assert_eq!(l.energy, parts * LAB_BOOST_ENERGY);
        assert!(l.units <= LAB_MINERAL_CAPACITY && l.energy <= LAB_ENERGY_CAPACITY);
        assert!(l.units <= held(&case.stock, l.compound), "{l:?}");
        minerals += u64::from(l.units) * u64::from(base_minerals(l.compound));
        boost_energy += u64::from(l.energy);
    }
    assert!(p.compounds() <= case.labs);
    assert_eq!(p.minerals, minerals);
    assert_eq!(p.energy, u64::from(p.body.cost()) + boost_energy);
    assert!(p.energy <= case.max_energy);
}

#[test]
fn every_plan_holds_when_played() {
    let mut rng = Rng(0x5eed_b4ea_0004);
    let mut planned = 0;
    let mut by_order_earlier = 0;
    for _ in 0..300 {
        let case = Case::random(&mut rng);
        if let Ok(p) = plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO) {
            planned += 1;
            check_limits(&p, &case);
            let (etk, late) = play(&p, &case);
            assert_eq!(p.etk, etk);
            let (_, latest) = standing(&Fighter::of(&p), &case).expect("a latest fall");
            assert_eq!(u64::from(p.etk_latest), latest + 1);
            // The bound by the order is the earlier one while a tower repairs (ADR-061 amendment
            // 1): a repair before the strike would be capped at a structure's maximum.
            let (_, by_repair) = by_hits(&Fighter::of(&p), &case);
            if !case.towers.is_empty() && by_repair.is_some_and(|n| n > latest) {
                by_order_earlier += 1;
            }
            assert!(
                late <= p.etk_latest && p.etk_latest <= p.ticks,
                "{p:?}: played {late}"
            );
            assert!(p.survival.saturating_add(1) >= p.etk);
            let n = case.towers.len();
            let fire: u32 = case.towers.iter().map(|t| margin(t.fire)).sum();
            let repair: u32 = case.towers.iter().map(|t| margin(t.repair)).sum();
            assert_eq!((p.fire, p.repair), (fire, repair), "{n} towers");
        }
    }
    assert!(planned >= 40, "only {planned} of 300 cases planned");
    assert!(
        by_order_earlier >= 5,
        "the bound by the order is the earlier in only {by_order_earlier} plans with towers"
    );
}

/// Every plan `holding` finds holds when played, and the plan chosen is the preferred one: the
/// fewest base minerals, then the earliest worst-case fall, then the least energy.
#[test]
fn the_plan_is_the_least_that_holds() {
    let mut rng = Rng(0x5eed_b4ea_0005);
    for _ in 0..40 {
        let mut case = Case::random(&mut rng);
        case.stock = full(3000);
        case.labs = 3;
        case.max_energy = u64::MAX;
        let mut all = Vec::new();
        holding(
            &case.input(),
            &OFFENSE_MMO,
            &BREAKER_MMO,
            Limits::ALL,
            |p| all.push(p),
        );
        let chosen = plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO);
        let Some(first) = all.first() else {
            assert!(chosen.is_err());
            continue;
        };
        let chosen = chosen.expect("a plan");
        let key = |p: &BreakerPlan| (p.minerals, p.walk + p.etk_latest, p.energy);
        assert!(all.iter().all(|p| key(&chosen) <= key(p)));
        assert!(key(&chosen) <= key(first));
        for p in &all {
            check_limits(p, &case);
            play(p, &case);
        }
    }
}

/// The body with the most WORK parts that fits beside `tough` TOUGH parts and at least
/// `min_moves` MOVE parts, with the MOVE parts the route needs (module docs), within
/// `MAX_CREEP_SIZE` and the capacity.
fn widest(tough: u32, min_moves: u32, boosts: BreakerBoosts, case: &Case) -> Option<Fighter> {
    let probe = Fighter {
        tough,
        work: 0,
        moves: 0,
        boosts,
    };
    (1..MAX_CREEP_SIZE - tough).rev().find_map(|work| {
        let weight = tough + work;
        let moves = moves_for_route(
            &case.route,
            weight,
            probe.fatigue(),
            BREAKER_MMO.route_slack_pct,
            MAX_CREEP_SIZE - weight,
        )?
        .max(min_moves);
        let cost =
            tough * Part::Tough.cost() + work * Part::Work.cost() + moves * Part::Move.cost();
        (weight + moves <= MAX_CREEP_SIZE && cost <= case.capacity).then_some(Fighter {
            work,
            moves,
            ..probe
        })
    })
}

/// The bodies the solver tries for `tough` TOUGH parts, in order (module docs): the widest, then
/// one MOVE part more at a time while a step under fire takes more than one tick.
fn candidates(tough: u32, boosts: BreakerBoosts, case: &Case) -> Vec<Fighter> {
    let mut out = Vec::new();
    let mut next = widest(tough, 0, boosts, case);
    while let Some(f) = next {
        out.push(f);
        let slowed = case.approach.iter().any(|s| {
            s.fire > 0 && played_step(f.tough + f.work, s.ground.cost(), f.moves, f.fatigue()) > 1
        });
        next = if slowed {
            widest(tough, f.moves + 1, boosts, case)
        } else {
            None
        };
    }
    out
}

/// The towers' fire on the post and repair on the objective, with the margin.
fn scaled_towers(case: &Case) -> Vec<(u32, u32)> {
    case.towers
        .iter()
        .map(|t| (margin(t.fire), margin(t.repair)))
        .collect()
}

/// The objective's hits to strike and the most ticks they let it stand at the post against `f`
/// (module docs, condition 1's bound by the hits to strike), recomputed: its hits, what every
/// tower restores over `f`'s approach up to the structures' maximums, and a tick's dismantle for
/// each structure before the last; then `(hits − 1) / (dismantle − every tower's repair)` ticks,
/// `None` when the dismantle does not beat every tower's repair.
fn by_hits(f: &Fighter, case: &Case) -> (u64, Option<u64>) {
    let d = u64::from(f.dismantle());
    let (_, all_repair) = split(case, 0);
    let all_repair = u64::from(all_repair);
    let restored = all_repair * u64::from(approach_ticks(f, case));
    let room: u64 = case
        .objective
        .iter()
        .map(|b| u64::from(b.hits_max - b.hits.min(b.hits_max)))
        .sum();
    let structures = case.objective.len() as u64;
    let hits = case
        .objective
        .iter()
        .map(|b| u64::from(b.hits))
        .sum::<u64>()
        + restored.min(room)
        + (structures - 1) * d;
    (
        hits,
        (d > all_repair).then(|| (hits - 1) / (d - all_repair)),
    )
}

/// The latest tick at the post the objective falls against `f` (module docs, condition 1's bound
/// by the order; ADR-061 amendment 1), played: each structure in turn under every tower's repair
/// in the slower order ([`played_kill`]), from its hits plus every tower's repair over `f`'s
/// approach and over the ticks the structures before it stand, up to its maximum. `None` when a
/// structure stands past `CREEP_LIFE_TIME` ticks, longer than any creep's ticks at its post.
fn fall_by_order(f: &Fighter, case: &Case) -> Option<u64> {
    let (_, all_repair) = split(case, 0);
    let mut before = u64::from(approach_ticks(f, case));
    let mut fall = 0u64;
    for b in &case.objective {
        let hits_max = b.hits_max.max(b.hits);
        let hits = (u64::from(b.hits) + u64::from(all_repair) * before).min(u64::from(hits_max));
        let start = Breach {
            hits: hits as u32,
            hits_max,
        };
        let ticks = played_kill(f.dismantle(), all_repair, &[start], CREEP_LIFE_TIME)?;
        fall += u64::from(ticks);
        before += u64::from(ticks);
    }
    Some(fall)
}

/// The objective's hits to strike ([`by_hits`]) and the most ticks it can stand at the post
/// against `f` (module docs, condition 1): the lesser of [`by_hits`]' bound and one tick before
/// [`fall_by_order`]'s. `None` when neither bounds it within `CREEP_LIFE_TIME` ticks.
fn standing(f: &Fighter, case: &Case) -> Option<(u64, u64)> {
    let (hits, by_repair) = by_hits(f, case);
    let by_order = fall_by_order(f, case).map(|t| t - 1);
    let latest = match (by_repair, by_order) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }?;
    Some((hits, latest))
}

/// The most fire towers land over `n` ticks while restoring at least `need` hits, a tower-tick
/// spent on one or the other and fractions allowed: the repair from the towers that give up the
/// least fire for it first (module docs), unrounded. `None` when they cannot restore that much.
fn most_fire(towers: &[(u32, u32)], n: u64, need: u64) -> Option<f64> {
    let mut by_ratio: Vec<(u32, u32)> = towers
        .iter()
        .copied()
        .filter(|&(f, r)| f > 0 || r > 0)
        .collect();
    by_ratio.sort_by(|a, b| {
        let ra = f64::from(a.1) / f64::from(a.0);
        let rb = f64::from(b.1) / f64::from(b.0);
        rb.partial_cmp(&ra).expect("a ratio")
    });
    let all: f64 = towers.iter().map(|&(f, _)| f64::from(f)).sum();
    let mut need = need as f64;
    let mut lost = 0.0;
    for (f, r) in by_ratio {
        if r == 0 {
            continue;
        }
        let take = need.min(n as f64 * f64::from(r));
        lost += take * f64::from(f) / f64::from(r);
        need -= take;
    }
    (need <= 0.0).then_some(n as f64 * all - lost)
}

/// Whether `f` holds against `case` in the solver's model, within `slack` hits (module docs): its
/// walk and approach as played, the objective's latest fall ([`standing`]) within the creep's
/// ticks, and for every count `n` of ticks the objective can stand, the TOUGH loss of the most fire
/// the towers can land in them while restoring what keeps it standing ([`most_fire`]), taken as
/// `ratio ×` the fire plus one hit a tick of fire ([`tough_loss`]'s bound, at most one hit above
/// the engine's, tested above), within the TOUGH hits the approach leaves plus `slack`.
///
/// Unrounded, that loss is concave in `n`; the solver rounds it up at the ends of its pieces,
/// which adds less than two hits. So a plan's body holds here with no slack, and a body the solver
/// refuses fails with a slack of −2.
fn bounded(f: &Fighter, case: &Case, slack: f64) -> bool {
    let Some(ticks) = CREEP_LIFE_TIME
        .checked_sub(f.walk(&case.route))
        .filter(|&t| t > 0)
    else {
        return false;
    };
    let ratio = f
        .boosts
        .tough
        .map_or(100, |c| tough_ratio(c).expect("ratio"));
    let weight = f.tough + f.work;
    let approach: u32 = case
        .approach
        .iter()
        .map(|s| {
            played_step(weight, s.ground.cost(), f.moves, f.fatigue())
                * tough_loss(margin(s.fire), ratio)
        })
        .sum();
    let Some(left) = (f.tough * BODYPART_HITS).checked_sub(approach) else {
        return false;
    };
    let Some((hits, latest)) = standing(f, case) else {
        return false;
    };
    if latest + 1 > u64::from(ticks) {
        return false;
    }
    let towers = scaled_towers(case);
    let d = u64::from(f.dismantle());
    (0..=latest).all(|n| {
        let need = (n * d).saturating_sub(hits);
        let fire = most_fire(&towers, n, need).expect("the towers can keep it standing");
        let rounding = if fire > 0.0 { n as f64 } else { 0.0 };
        fire * f64::from(ratio) / 100.0 + rounding <= f64::from(left) + slack
    })
}

/// For its boost set a plan's body holds in the solver's model ([`bounded`]) and the bodies the
/// solver tries before it do not, and its TOUGH count is the least: no body the solver tries with
/// one TOUGH part fewer holds. Those fail within the solver's rounding (two hits); the engine's own
/// loss may let one of them hold, since the bound costs at most one hit a tick.
#[test]
fn the_tough_count_is_the_least_that_holds() {
    let mut rng = Rng(0x5eed_b4ea_0007);
    let mut checked = 0;
    for _ in 0..150 {
        let mut case = Case::random(&mut rng);
        case.stock = full(3000);
        case.labs = 3;
        case.max_energy = u64::MAX;
        let Ok(p) = plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO) else {
            continue;
        };
        let f = Fighter::of(&p);
        let tried = candidates(f.tough, f.boosts, &case);
        let at = tried
            .iter()
            .position(|c| (c.work, c.moves) == (f.work, f.moves))
            .expect("the plan's body is tried");
        assert!(bounded(&tried[at], &case, 1e-6), "{p:?}");
        for c in &tried[..at] {
            assert!(
                !bounded(c, &case, -2.0),
                "W{} M{} holds too",
                c.work,
                c.moves
            );
        }
        // A set with a TOUGH compound boosts at least one TOUGH part.
        if f.tough == 0 || (f.tough == 1 && f.boosts.tough.is_some()) {
            continue;
        }
        checked += 1;
        for fewer in candidates(f.tough - 1, f.boosts, &case) {
            assert!(
                !bounded(&fewer, &case, -2.0),
                "T{} W{} M{} holds too against {} towers",
                fewer.tough,
                fewer.work,
                fewer.moves,
                case.towers.len()
            );
        }
    }
    assert!(checked >= 10, "only {checked} armored plans");
}

#[test]
fn with_no_tower_every_free_part_works() {
    let objective = [Breach {
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
    }];
    let stock = full(0);
    for level in 2..=8 {
        let input = BreakerInput {
            towers: &[],
            approach: &[],
            route: Route {
                plain: u32::from(ROOM_SIZE),
                ..Route::default()
            },
            objective: &objective,
            capacity: capacity(level),
            labs: 0,
            stock: &stock,
            max_energy: u64::MAX,
        };
        let p = plan(&input, &OFFENSE_MMO, &BREAKER_MMO).expect("a plan");
        // An all-plain route at the default slack needs one step a tick on plains: `ceil(w ×
        // MOVE_COST_PLAIN / MOVE_POWER)` MOVE parts for `w` WORK parts (V54, V55).
        let moves = |w: u32| (w * MOVE_COST_PLAIN).div_ceil(MOVE_POWER);
        let work = (1..MAX_CREEP_SIZE)
            .filter(|&w| {
                w + moves(w) <= MAX_CREEP_SIZE
                    && w * Part::Work.cost() + moves(w) * Part::Move.cost() <= capacity(level)
            })
            .max()
            .expect("a WORK part fits");
        assert_eq!(p.body.count(Part::Tough), 0, "level {level}");
        assert_eq!(p.body.count(Part::Work) as u32, work, "level {level}");
        assert_eq!(p.body.count(Part::Move) as u32, moves(work));
        assert_eq!(p.boosts, BreakerBoosts::default());
        assert_eq!(p.etk, SPAWN_HITS.div_ceil(work * DISMANTLE_POWER));
        assert_eq!(p.survival, u32::MAX);
    }
}

/// The refusals name the limit, in the squads' order (ADR-056 amendment 2).
#[test]
fn a_refused_plan_names_the_limit_that_stops_it() {
    let towers = [TowerFire::AT_HAND];
    let objective = [Breach {
        hits: SPAWN_HITS,
        hits_max: SPAWN_HITS,
    }];
    let rampart = rampart_hits_max(8);
    let behind = [
        Breach {
            hits: rampart,
            hits_max: rampart,
        },
        objective[0],
    ];
    let approach = [Exposed {
        ground: Ground::Plain,
        fire: TOWER_POWER_ATTACK,
    }; 4];
    let empty = full(0);
    let stocked = full(3000);
    let input = |objective, stock, labs, max_energy| BreakerInput {
        towers: &towers,
        approach: &approach,
        route: Route {
            plain: 50,
            ..Route::default()
        },
        objective,
        capacity: capacity(8),
        labs,
        stock,
        max_energy,
    };
    let go = |i: BreakerInput<'_>| plan(&i, &OFFENSE_MMO, &BREAKER_MMO);
    let p = go(input(&objective, &stocked, 3, u64::MAX)).expect("a boosted plan");
    assert!(p.compounds() > 0, "the case wants a boosted plan");
    assert_eq!(
        go(input(&objective, &empty, 3, u64::MAX)),
        Err(NoPlan::Stock)
    );
    // Every plan has a WORK and a MOVE part.
    let cheapest = u64::from(Part::Work.cost() + Part::Move.cost());
    assert!(p.energy >= cheapest);
    assert_eq!(
        go(input(&objective, &stocked, 3, cheapest - 1)),
        Err(NoPlan::Energy)
    );
    assert_eq!(
        go(input(&objective, &stocked, 0, u64::MAX)),
        Err(NoPlan::Labs)
    );
    // A full rampart in the way: no lone breaker takes a tower's fire for as long.
    assert_eq!(
        go(input(&behind, &stocked, 3, u64::MAX)),
        Err(NoPlan::Beyond)
    );
}

/// A plan that holds against more towers holds against fewer: a tower more never makes a plan
/// possible.
#[test]
fn a_tower_more_never_helps() {
    let mut rng = Rng(0x5eed_b4ea_0006);
    for _ in 0..80 {
        let mut case = Case::random(&mut rng);
        case.stock = full(3000);
        case.labs = 3;
        case.max_energy = u64::MAX;
        if case.towers.len() >= MAX_TOWERS {
            continue;
        }
        let fewer = plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO);
        case.towers
            .push(TowerFire::at(rng.range(1, 25), rng.range(1, 25)));
        if plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO).is_ok() {
            assert!(
                fewer.is_ok(),
                "{} towers plan, {} do not",
                case.towers.len(),
                case.towers.len() - 1
            );
        }
    }
}

#[test]
fn a_tower_at_range_uses_the_falloff() {
    let near = TowerFire::at(1, 5);
    assert_eq!(near, TowerFire::AT_HAND);
    let far = TowerFire::at(40, 40);
    // From `TOWER_FALLOFF_RANGE` on a tower keeps `1 − TOWER_FALLOFF` of its power (V239, V533).
    let kept =
        |power: u32| (f64::from(power) * (1.0 - rustedscreep_consts::TOWER_FALLOFF)).floor() as u32;
    assert_eq!(far.fire, kept(TOWER_POWER_ATTACK));
    assert_eq!(far.repair, kept(TOWER_POWER_REPAIR));
}

#[test]
fn an_input_from_the_atlas_follows_its_counts() {
    let cfg = BreakerConfig {
        intel_approach_steps: 7,
        ..BREAKER_MMO
    };
    let intel = Intel::new(2, TargetKind::Owned { level: 6 }, 3, 2, &OFFENSE_MMO, &cfg);
    let stock = full(0);
    let input = intel.input(capacity(6), 3, &stock, 1234);
    assert_eq!(input.towers, &[TowerFire::AT_HAND; 2]);
    assert_eq!(input.approach.len(), 7);
    assert!(
        input
            .approach
            .iter()
            .all(|s| s.ground == Ground::Plain && s.fire == 2 * TOWER_POWER_ATTACK)
    );
    assert_eq!(
        input.route,
        Route {
            plain: 2 * u32::from(ROOM_SIZE),
            ..Route::default()
        }
    );
    let rampart = OFFENSE_MMO.rampart_hits.min(rampart_hits_max(6));
    assert_eq!(
        input.objective,
        &[
            Breach {
                hits: rampart,
                hits_max: rampart_hits_max(6)
            },
            Breach {
                hits: SPAWN_HITS,
                hits_max: SPAWN_HITS
            }
        ]
    );
    assert_eq!(
        (input.capacity, input.labs, input.max_energy),
        (capacity(6), 3, 1234)
    );
    // No rampart counted: the spawn alone; a reserved room: its container; past `MAX_TOWERS`
    // towers, `MAX_TOWERS`; an approach longer than the route lengthens the route.
    let bare = Intel::new(
        9,
        TargetKind::Owned { level: 8 },
        0,
        0,
        &OFFENSE_MMO,
        &BREAKER_MMO,
    );
    let bare_input = bare.input(1, 0, &stock, 0);
    assert_eq!(
        bare_input.objective,
        &[Breach {
            hits: SPAWN_HITS,
            hits_max: SPAWN_HITS
        }]
    );
    assert_eq!(bare_input.towers.len(), MAX_TOWERS);
    assert_eq!(bare_input.route.plain, BREAKER_MMO.intel_approach_steps);
    let reserved = Intel::new(
        0,
        TargetKind::Reserved { until: 0 },
        2,
        1,
        &OFFENSE_MMO,
        &BREAKER_MMO,
    );
    assert_eq!(
        reserved.input(1, 0, &stock, 0).objective,
        &[Breach {
            hits: CONTAINER_HITS,
            hits_max: CONTAINER_HITS
        }]
    );
}

/// From the atlas's counts at the default settings (module docs), with every compound in stock, a
/// plan holds only against one tower and no counted rampart; without compounds, against none.
#[test]
fn the_atlas_guess_plans_only_against_one_tower_and_no_rampart() {
    // Two towers: on a route of plains (`distance × ROOM_SIZE` steps, at the default slack one
    // step a tick), the approach under both towers' fire takes more TOUGH hits than the heaviest
    // body that walks plains at one tick a step carries, with the best TOUGH and MOVE compounds
    // and one WORK part.
    let ratio = compounds_for(Part::Tough)
        .map(|c| tough_ratio(c).expect("ratio"))
        .min()
        .expect("a TOUGH compound");
    let fatigue = compounds_for(Part::Move)
        .map(|c| match c.boost() {
            Some(Boost::Move(m)) => m,
            other => panic!("{c:?} boosts MOVE as {other:?}"),
        })
        .max()
        .expect("a MOVE compound");
    let weight = (1..MAX_CREEP_SIZE)
        .filter(|&w| w + (w * MOVE_COST_PLAIN).div_ceil(MOVE_POWER * fatigue) <= MAX_CREEP_SIZE)
        .max()
        .expect("a body");
    let approach =
        BREAKER_MMO.intel_approach_steps * tough_loss(2 * margin(TOWER_POWER_ATTACK), ratio);
    assert!(approach > (weight - 1) * BODYPART_HITS);
    let stocked = full(LAB_MINERAL_CAPACITY);
    let empty = full(0);
    for level in 6..=8u8 {
        for towers in 1..=MAX_TOWERS as u8 {
            for ramparts in [0, 1] {
                let intel = Intel::new(
                    towers,
                    TargetKind::Owned { level },
                    ramparts,
                    1,
                    &OFFENSE_MMO,
                    &BREAKER_MMO,
                );
                let go = |stock| {
                    let input = intel.input(capacity(u32::from(level)), 3, stock, u64::MAX);
                    plan(&input, &OFFENSE_MMO, &BREAKER_MMO)
                };
                let at = format!("RCL{level}, {towers} towers, {ramparts} ramparts");
                if towers == 1 && ramparts == 0 {
                    assert!(go(&stocked).is_ok(), "{at}");
                    assert_eq!(go(&empty), Err(NoPlan::Stock), "{at}");
                } else {
                    assert_eq!(go(&stocked), Err(NoPlan::Beyond), "{at}");
                    assert_eq!(go(&empty), Err(NoPlan::Beyond), "{at}");
                }
            }
        }
    }
}

/// The audit's case for the MOVE search: a route mostly of roads, whose fewest MOVE parts within
/// the slack walk its plains, the approach among them, at two ticks a step. The approach then
/// takes more TOUGH hits than any body carries; a MOVE part more halves it, and the plan holds.
#[test]
fn a_plains_approach_on_a_road_route_still_plans() {
    let case = Case {
        towers: vec![TowerFire::AT_HAND],
        approach: vec![
            Exposed {
                ground: Ground::Plain,
                fire: TOWER_POWER_ATTACK,
            };
            10
        ],
        route: Route {
            road: 160,
            plain: 40,
            swamp: 0,
        },
        objective: vec![Breach {
            hits: SPAWN_HITS,
            hits_max: SPAWN_HITS,
        }],
        capacity: capacity(8),
        labs: 3,
        stock: full(LAB_MINERAL_CAPACITY),
        max_energy: u64::MAX,
    };
    let p = plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO).expect("a plan");
    play(&p, &case);
    let f = Fighter::of(&p);
    let weight = f.tough + f.work;
    let fewest = moves_for_route(
        &case.route,
        weight,
        f.fatigue(),
        BREAKER_MMO.route_slack_pct,
        MAX_CREEP_SIZE - weight,
    )
    .expect("walks the route");
    assert!(f.moves > fewest, "{p:?}");
    let plain = |m| played_step(weight, MOVE_COST_PLAIN, m, f.fatigue());
    assert!(plain(f.moves) < plain(fewest));
}

/// Towers that repair a rampart below its maximum while the breaker walks in raise it before the
/// first strike: the latest fall counts it (module docs).
#[test]
fn towers_that_repair_on_the_approach_slow_the_kill() {
    let hits_max = rampart_hits_max(4);
    let case = Case {
        towers: vec![TowerFire::AT_HAND],
        approach: vec![
            Exposed {
                ground: Ground::Plain,
                fire: TOWER_POWER_ATTACK,
            };
            4
        ],
        route: Route {
            plain: u32::from(ROOM_SIZE),
            ..Route::default()
        },
        objective: vec![
            // A rampart worn to three ticks of a tower's repair.
            Breach {
                hits: 3 * margin(TOWER_POWER_REPAIR),
                hits_max,
            },
            Breach {
                hits: SPAWN_HITS,
                hits_max: SPAWN_HITS,
            },
        ],
        capacity: capacity(8),
        labs: 3,
        stock: full(LAB_MINERAL_CAPACITY),
        max_energy: u64::MAX,
    };
    let p = plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO).expect("a plan");
    let (_, late) = play(&p, &case);
    let f = Fighter::of(&p);
    let repair = margin(TOWER_POWER_REPAIR);
    let restored = repair * approach_ticks(&f, &case);
    let rampart = raised(&case.objective, restored)[0].hits;
    assert!(rampart > case.objective[0].hits && rampart < hits_max);
    // By the hits to strike, the objective stands at most `(hits to strike − 1) / (dismantle −
    // repair)` ticks, the hits to strike counting the raised rampart, the spawn, and a dismantle
    // for the rampart's kill. By the order, it falls at the latest when the raised rampart and then
    // the full spawn fall under the repair in the slower order (ADR-061 amendment 1). The plan
    // takes the earlier.
    let strike = rampart + SPAWN_HITS + p.dismantle;
    let by_hits = (strike - 1) / (p.dismantle - repair) + 1;
    let raised_first = [
        Breach {
            hits: rampart,
            hits_max,
        },
        case.objective[1],
    ];
    let by_order = played_kill(p.dismantle, repair, &raised_first, p.ticks).expect("falls");
    assert_eq!(p.etk_latest, by_hits.min(by_order));
    let without = kill_ticks(p.dismantle, p.repair, &case.objective).expect("falls");
    let with =
        kill_ticks(p.dismantle, p.repair, &raised(&case.objective, restored)).expect("falls");
    assert!(with > without, "{with} against {without}");
    assert!(late <= p.etk_latest && with <= p.etk_latest);
}

/// What a tower does on a tick, as a defender in [`switching`] picks it.
#[derive(Clone, Copy, Debug)]
enum Act {
    Fire,
    /// Repair the objective's structure at this index.
    Repair {
        at: usize,
    },
}

/// Plays `f` against a defender that picks every tower's action each tick with `pick` (the tick
/// from 1, the objective as it stands, the index of the structure the breaker strikes, and the
/// actions to fill): fire at the breaker, or repair any structure of the objective up to its
/// maximum. `pick` returns whether the tick's repairs land before the breaker's `dismantle` or
/// after it: the server runs the players' intents in no fixed order, but one player's at a time
/// (V179), so every tower's repair lands on the same side. A repair of a destroyed structure does
/// nothing, and the fire lands after every intent (V278). Returns the tick at the post the
/// objective falls, or what failed.
fn switching(
    f: &Fighter,
    case: &Case,
    ticks: u32,
    mut pick: impl FnMut(u32, &[Breach], usize, &mut [Act]) -> bool,
) -> Result<u32, String> {
    let parts = f.parts();
    let dismantle = f.dismantle();
    let whole = (f.work + f.moves) * BODYPART_HITS;
    let mut hits = (f.tough + f.work + f.moves) * BODYPART_HITS;
    let towers = scaled_towers(case);
    let mut objective = case.objective.clone();
    let mut acts = vec![Act::Fire; towers.len()];
    let repair = |b: &mut Breach, r: u32| {
        if b.hits > 0 {
            b.hits = (b.hits + r).min(b.hits_max.max(b.hits));
        }
    };
    let mut tick = 0;
    for step in &case.approach {
        for _ in 0..played_step(f.tough + f.work, step.ground.cost(), f.moves, f.fatigue()) {
            tick += 1;
            // No strike on the approach, so the order changes nothing.
            pick(tick, &objective, 0, &mut acts);
            let mut raw = 0;
            for (i, act) in acts.iter().enumerate() {
                match *act {
                    Act::Fire => raw += case.towers[i].fire,
                    Act::Repair { at } => repair(&mut objective[at], towers[i].1),
                }
            }
            // The approach's fire with the margin on the sum, as the solver takes it.
            hits -= damage_taken(&parts, hits, margin(raw)).min(hits);
            if hits < whole {
                return Err(format!("approach tick {tick} reached a WORK part"));
            }
        }
    }
    let mut current = 0;
    for at in 1..=ticks {
        tick += 1;
        if hits < whole {
            return Err(format!(
                "the dismantle of post tick {at} has a WORK part damaged"
            ));
        }
        let early = pick(tick, &objective, current, &mut acts);
        let mut fire = 0;
        for (i, act) in acts.iter().enumerate() {
            match *act {
                Act::Fire => fire += towers[i].0,
                Act::Repair { at } if early => repair(&mut objective[at], towers[i].1),
                Act::Repair { .. } => {}
            }
        }
        let b = &mut objective[current];
        b.hits -= dismantle.min(b.hits);
        if !early {
            for (i, act) in acts.iter().enumerate() {
                if let Act::Repair { at } = *act {
                    repair(&mut objective[at], towers[i].1);
                }
            }
        }
        if objective[current].hits == 0 {
            current += 1;
            if current == objective.len() {
                return Ok(at);
            }
        }
        hits -= damage_taken(&parts, hits, fire).min(hits);
    }
    Err(format!("the objective stands past {ticks} ticks"))
}

/// A defender that switches each tower between fire and repair from tick to tick, on the approach
/// and at the post, repairs any structure of the objective, and has its repairs land before or
/// after the breaker's strike, never beats a plan (module docs): the WORK parts stay whole until
/// the objective falls, and it falls by the plan's latest. The towers' fire on the post and repair
/// on the objective vary, some towers only fire or only repair, the rampart is sometimes full and
/// the structure behind it below its maximum, and the defenders played are:
/// random choices; every tower firing on the first tick at the post (when a repair of a structure
/// at its maximum is wasted), then each split, with the repairs first or last; firing for the
/// first ticks at the post, then repairing; repairing the last structure first, on the approach
/// and at the post; one that each tick repairs just enough, with the towers that give up the
/// least fire for it, to keep the struck structure standing, and fires the rest; and one that
/// repairs the struck structure with every tower that can, in the slower order each tick
/// (ADR-061 amendment 1), which reaches the bound by the order ([`fall_by_order`]) whenever every
/// structure after the first is at its maximum, and once more with no repair wasted: on the
/// approach on the first structure with room, and on a tick the struck structure falls whatever
/// the repair, on the next one.
#[test]
fn a_switching_defender_never_beats_a_plan() {
    let mut rng = Rng(0x5eed_b4ea_0008);
    let mut planned = 0;
    let mut reached = 0;
    for _ in 0..300 {
        let mut case = Case::random(&mut rng);
        for t in &mut case.towers {
            match rng.below(6) {
                0 => t.fire = 0,
                1 => t.repair = 0,
                _ => {}
            }
        }
        // A rampart at the least maximum, full, so the approach's repair goes behind it.
        if case.objective.len() > 1 && rng.below(3) == 0 {
            let full = rampart_hits_max(2);
            case.objective[0] = Breach {
                hits: full,
                hits_max: full,
            };
        }
        // A damaged structure behind the rampart.
        if case.objective.len() > 1 && rng.below(2) == 0 {
            let last = case.objective.last_mut().expect("a structure");
            last.hits = rng.range(1, last.hits_max);
        }
        // Every tower reaches every step of the approach.
        let all: u32 = case.towers.iter().map(|t| t.fire).sum();
        for step in &mut case.approach {
            step.fire = all;
        }
        case.stock = full(LAB_MINERAL_CAPACITY);
        case.labs = 3;
        case.max_energy = u64::MAX;
        let Ok(p) = plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO) else {
            continue;
        };
        planned += 1;
        let f = Fighter::of(&p);
        let n = case.towers.len();
        let towers = scaled_towers(&case);
        let check = |name: &str, fall: Result<u32, String>| {
            let fall = fall.unwrap_or_else(|e| panic!("{p:?} against {towers:?}, {name}: {e}"));
            assert!(
                fall <= p.etk_latest,
                "{p:?} against {towers:?}, {name}: falls on tick {fall}"
            );
        };
        // Random choices: each tower fires at its own rate, else repairs a structure with room
        // (the struck one when none has), the repairs first or last at random.
        for _ in 0..20 {
            let chance: Vec<u64> = (0..n).map(|_| rng.below(101)).collect();
            let mut picks = Rng(rng.next() | 1);
            let fall = switching(&f, &case, p.ticks, |_, objective, current, acts| {
                for (i, act) in acts.iter_mut().enumerate() {
                    *act = if picks.below(100) < chance[i] {
                        Act::Fire
                    } else {
                        let room: Vec<usize> = (current..objective.len())
                            .filter(|&k| objective[k].hits < objective[k].hits_max)
                            .collect();
                        let at = if room.is_empty() {
                            current
                        } else {
                            room[picks.below(room.len() as u64) as usize]
                        };
                        Act::Repair { at }
                    };
                }
                picks.below(2) == 0
            });
            check("random", fall);
        }
        // Every split, after a first tick at the post of fire, its repairs first or last.
        let post = approach_ticks(&f, &case) + 1;
        for mask in 0..(1u32 << n) {
            for early in [true, false] {
                let fall = switching(&f, &case, p.ticks, |tick, _, current, acts| {
                    for (i, act) in acts.iter_mut().enumerate() {
                        *act = if tick == post || mask & (1 << i) != 0 {
                            Act::Fire
                        } else {
                            Act::Repair { at: current }
                        };
                    }
                    early
                });
                check(&format!("split {mask:b}, early {early}"), fall);
            }
        }
        // Fire for the first ticks at the post, then repair first.
        for _ in 0..5 {
            let until = post + rng.below(u64::from(p.etk_latest) + 1) as u32;
            let fall = switching(&f, &case, p.ticks, |tick, _, current, acts| {
                for act in acts.iter_mut() {
                    *act = if tick < until {
                        Act::Fire
                    } else {
                        Act::Repair { at: current }
                    };
                }
                true
            });
            check(&format!("fire until {until}"), fall);
        }
        // Repair the last structure with room first, else the struck one, at a random rate and
        // order; on the approach, every tower repairs.
        for _ in 0..5 {
            let chance = rng.below(101);
            let mut picks = Rng(rng.next() | 1);
            let fall = switching(&f, &case, p.ticks, |tick, objective, current, acts| {
                let at = (current..objective.len())
                    .rev()
                    .find(|&k| objective[k].hits < objective[k].hits_max)
                    .unwrap_or(current);
                for act in acts.iter_mut() {
                    *act = if tick >= post && picks.below(100) < chance {
                        Act::Fire
                    } else {
                        Act::Repair { at }
                    };
                }
                picks.below(2) == 0
            });
            check("the last first", fall);
        }
        // Repair just enough to keep the struck structure standing, from the towers with the most
        // repair for their fire, and fire the rest; on the approach, every tower fires or every
        // tower repairs the first structure with room.
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|&a, &b| {
            let (fa, ra) = towers[a];
            let (fb, rb) = towers[b];
            (u64::from(rb) * u64::from(fa)).cmp(&(u64::from(ra) * u64::from(fb)))
        });
        for approach_repairs in [false, true] {
            let fall = switching(&f, &case, p.ticks, |tick, objective, current, acts| {
                if tick < post {
                    let first = (0..objective.len())
                        .find(|&k| objective[k].hits < objective[k].hits_max)
                        .unwrap_or(0);
                    for act in acts.iter_mut() {
                        *act = if approach_repairs {
                            Act::Repair { at: first }
                        } else {
                            Act::Fire
                        };
                    }
                    return true;
                }
                let b = objective[current];
                let mut hits = b.hits;
                for &i in &order {
                    acts[i] = if hits <= f.dismantle() && hits < b.hits_max && towers[i].1 > 0 {
                        hits = (hits + towers[i].1).min(b.hits_max);
                        Act::Repair { at: current }
                    } else {
                        Act::Fire
                    };
                }
                true
            });
            check(&format!("stall, approach repairs {approach_repairs}"), fall);
        }
        // Repair the struck structure with every tower that can, on the approach too, in the
        // slower order: after the strike while the strike alone leaves it standing, before it
        // otherwise. The towers with no repair fire.
        let fall = switching(&f, &case, p.ticks, |_, objective, current, acts| {
            for (i, act) in acts.iter_mut().enumerate() {
                *act = if towers[i].1 > 0 {
                    Act::Repair { at: current }
                } else {
                    Act::Fire
                };
            }
            f.dismantle() >= objective[current].hits
        });
        check("the slower order", fall.clone());
        if case.objective[1..].iter().all(|b| b.hits >= b.hits_max) {
            let by_order = fall_by_order(&f, &case).expect("falls by the order");
            assert_eq!(
                fall.map(u64::from),
                Ok(by_order),
                "{p:?} against {towers:?}: the slower order reaches the bound by the order"
            );
            reached += 1;
        }
        // The same, wasting no repair: on the approach every tower that can repairs the first
        // structure with room, and on a tick the struck structure falls whatever the repair, the
        // next one. The bound by the order counts the repair of a structure while those before it
        // stand (ADR-061 amendment 1).
        let all_repair: u32 = towers.iter().map(|t| t.1).sum();
        let fall = switching(&f, &case, p.ticks, |tick, objective, current, acts| {
            let b = objective[current];
            let certain = f.dismantle() >= (b.hits + all_repair).min(b.hits_max.max(b.hits));
            let at = if tick < post {
                (0..objective.len())
                    .find(|&k| objective[k].hits < objective[k].hits_max)
                    .unwrap_or(0)
            } else if certain && current + 1 < objective.len() {
                current + 1
            } else {
                current
            };
            for (i, act) in acts.iter_mut().enumerate() {
                *act = if towers[i].1 > 0 {
                    Act::Repair { at }
                } else {
                    Act::Fire
                };
            }
            f.dismantle() >= b.hits
        });
        check("the slower order, no repair wasted", fall);
    }
    assert!(planned >= 40, "only {planned} of 300 cases planned");
    assert!(
        reached >= 60,
        "the slower order played against the bound in only {reached} plans"
    );
}

/// A tower that neither fires nor repairs (one out of energy, say) changes no plan, wherever it is
/// in the list.
#[test]
fn a_tower_that_does_nothing_changes_nothing() {
    let idle = TowerFire { fire: 0, repair: 0 };
    let mut rng = Rng(0x5eed_b4ea_000a);
    let mut planned = 0;
    for _ in 0..80 {
        let mut case = Case::random(&mut rng);
        case.stock = full(3000);
        case.labs = 3;
        case.max_energy = u64::MAX;
        if case.towers.len() >= MAX_TOWERS {
            continue;
        }
        let before = plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO);
        planned += u32::from(before.is_ok());
        let at = rng.below(case.towers.len() as u64 + 1) as usize;
        case.towers.insert(at, idle);
        assert_eq!(plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO), before);
    }
    assert!(planned >= 10, "only {planned} plans");
}

/// More stock, more labs or a larger energy cap never lose a plan, and a smaller fire margin never
/// loses one: each only relaxes what a plan must meet.
#[test]
fn a_looser_input_never_loses_a_plan() {
    let mut rng = Rng(0x5eed_b4ea_0009);
    let tighter = OffenseConfig {
        fire_margin_pct: OFFENSE_MMO.fire_margin_pct + 25,
        ..OFFENSE_MMO
    };
    let mut kept = 0;
    for _ in 0..200 {
        let mut case = Case::random(&mut rng);
        let before = plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO);
        if plan(&case.input(), &tighter, &BREAKER_MMO).is_ok() {
            assert!(
                before.is_ok(),
                "a larger margin planned, the default did not"
            );
        }
        if before.is_err() {
            continue;
        }
        kept += 1;
        for slot in &mut case.stock {
            *slot += rng.range(0, 3000);
        }
        case.labs += rng.range(0, 2);
        case.max_energy = case.max_energy.saturating_mul(2);
        assert!(plan(&case.input(), &OFFENSE_MMO, &BREAKER_MMO).is_ok());
    }
    assert!(kept >= 20, "only {kept} plans to loosen");
}

/// The parts a plan spawns, each with the plan's boost for its type ([`BOOSTED`]).
fn spawned(p: &BreakerPlan) -> Vec<BodyPartRead> {
    p.body
        .parts()
        .iter()
        .map(|&part| BodyPartRead {
            part,
            boost: match part {
                Part::Tough => p.boosts.tough,
                Part::Work => p.boosts.work,
                Part::Move => p.boosts.moves,
                _ => None,
            },
        })
        .collect()
}

/// P11.5 (ADR-065): the judgment before a breaker goes in ([`holds_now`]) agrees with its plan.
/// The breaker as it spawned holds on the atlas's guess it was planned on, as does the same breaker
/// with just the life its walk and its latest fall take; a tick less, or no life past the walk,
/// and it does not (`Life`). With its TOUGH parts' hits spent it fails as `ToughGone`, and with no
/// dismantle as `NoWork`.
#[test]
fn a_planned_breaker_holds_before_it_goes_in() {
    let intel = Intel::new(
        1,
        TargetKind::Owned { level: 8 },
        0,
        1,
        &OFFENSE_MMO,
        &BREAKER_MMO,
    );
    let stock = full(LAB_MINERAL_CAPACITY);
    let input = intel.input(capacity(8), 3, &stock, u64::MAX);
    let p = plan(&input, &OFFENSE_MMO, &BREAKER_MMO).expect("a plan");
    let parts = spawned(&p);
    let count = u32::try_from(parts.len()).expect("small");
    let whole = count * BODYPART_HITS;
    let (me, dismantle) = Breaker::of_body(&parts, whole, CREEP_LIFE_TIME);
    assert_eq!(dismantle, p.dismantle);
    assert_eq!(holds_now(&input, &me, dismantle, &OFFENSE_MMO), Ok(()));
    let needs = p.walk + p.etk_latest;
    for (ttl, expected) in [
        (needs, Ok(())),
        (needs - 1, Err(Why::Life)),
        (p.walk, Err(Why::Life)),
    ] {
        let (b, _) = Breaker::of_body(&parts, whole, ttl);
        assert_eq!(
            holds_now(&input, &b, dismantle, &OFFENSE_MMO),
            expected,
            "{ttl} ticks to live"
        );
    }
    let tough =
        u32::try_from(parts.iter().filter(|b| b.part == Part::Tough).count()).expect("small");
    assert!(tough > 0, "a tower's fire takes TOUGH parts");
    let (spent, _) = Breaker::of_body(&parts, (count - tough) * BODYPART_HITS, CREEP_LIFE_TIME);
    assert_eq!(
        holds_now(&input, &spent, dismantle, &OFFENSE_MMO),
        Err(Why::ToughGone)
    );
    assert_eq!(holds_now(&input, &me, 0, &OFFENSE_MMO), Err(Why::NoWork));
}
