//! Tests for boost planning (P10.4, ADR-056). Every expectation comes from the constants and the
//! engine's damage model (`damage_taken`, V287) recomputed here, never from the plan's own figures.

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    ATTACK_POWER, Boost, CREEP_LIFE_TIME, CREEP_SPAWN_TIME, HEAL_POWER, LAB_BOOST_ENERGY,
    LAB_BOOST_MINERAL, LAB_ENERGY_CAPACITY, LAB_MINERAL_CAPACITY, MAX_CREEP_SIZE, MOVE_COST_PLAIN,
    Part, Position, ROOM_SIZE, ResourceType, RoomCoordinate, RoomName, SPAWN_ENERGY_CAPACITY,
    StructureType, TOWER_POWER_ATTACK, TOWER_POWER_REPAIR, extension_energy_capacity,
    rampart_hits_max,
};

use super::Gait;
use super::boosts::*;
use super::targets::TargetKind;
use crate::config::{OFFENSE_MMO, OffenseConfig};
use crate::defense::damage_taken;
use crate::economy::terminal_range;
use crate::snapshot::{
    BodyPartRead, LAB_RESOURCES, LabState, ObjectKey, Snapshot, StructureStatic, TickContext,
    lab_resource,
};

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

fn room(name: &str) -> RoomName {
    name.parse().expect("room")
}

/// A stock holding `n` of every lab resource.
fn full(n: u32) -> Stock {
    [n; LAB_RESOURCES.len()]
}

fn stock_with(items: &[(ResourceType, u32)]) -> Stock {
    let mut s = [0; LAB_RESOURCES.len()];
    for &(r, n) in items {
        s[lab_resource(r).expect("lab resource")] = n;
    }
    s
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

fn input(towers: u8, capacity: u32, stock: &Stock) -> PlanInput<'_> {
    PlanInput {
        towers,
        capacity,
        labs: 10,
        stock,
        max_energy: u64::MAX,
        breach: None,
        distance: 0,
    }
}

fn reads_of(body: &[Part], boosts: &Boosts) -> Vec<BodyPartRead> {
    body.iter()
        .map(|&part| BodyPartRead {
            part,
            boost: boosts.of(part),
        })
        .collect()
}

fn count(body: &[Part], part: Part) -> u32 {
    body.iter().filter(|&&p| p == part).count() as u32
}

/// `BOOSTS[part][compound]`'s multiplier, or 1 unboosted.
fn mult_of(part: Part, compound: Option<ResourceType>) -> u32 {
    match (part, compound.and_then(ResourceType::boost)) {
        (Part::Attack, Some(Boost::Attack(m)))
        | (Part::Heal, Some(Boost::Heal(m)))
        | (Part::Move, Some(Boost::Move(m))) => m,
        (_, None) => 1,
        other => panic!("not a boost of that part: {other:?}"),
    }
}

/// The tick (from 1) a structure of `hits` (at most `max`) falls to `attack` a tick while `repair`
/// a tick is restored to it, up to `max`, within `limit` ticks, in the combat simulation's order
/// (ADR-057 amendment 1), played tick by tick: it falls when the strike is at least what the
/// repair first leaves it; otherwise it keeps what the strike first leaves it while the strike
/// alone leaves it standing, and what the repair first leaves it when the strike alone would not.
fn fall_loop(attack: u32, repair: u32, hits: u32, max: u32, limit: u32) -> Option<u32> {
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

/// The tick (from 1) the same structure falls when each tick's repair lands before the strike
/// where `first(tick)` says so and after it otherwise, the two orders the server can run one
/// player's intents in (V179); `None` within `limit` ticks.
fn fall_in_order(
    attack: u32,
    repair: u32,
    hits: u32,
    max: u32,
    limit: u32,
    mut first: impl FnMut(u32) -> bool,
) -> Option<u32> {
    let cap = max.max(hits);
    let mut h = hits;
    for t in 1..=limit {
        if first(t) {
            h = (h + repair).min(cap);
            if attack >= h {
                return Some(t);
            }
            h -= attack;
        } else {
            if attack >= h {
                return Some(t);
            }
            h = (h - attack + repair).min(cap);
        }
    }
    None
}

/// Every condition of a plan (module docs), recomputed from the constants and the engine model.
fn assert_holds(p: &SquadPlan, inp: &PlanInput<'_>, cfg: &OffenseConfig) {
    let towers = u64::from(inp.towers);
    let margin = u64::from(cfg.fire_margin_pct);
    let fire = (towers * u64::from(TOWER_POWER_ATTACK) * margin).div_ceil(100) as u32;
    let repair = (towers * u64::from(TOWER_POWER_REPAIR) * margin).div_ceil(100) as u32;
    assert_eq!((p.fire, p.repair), (fire, repair));
    let heal_parts = count(p.healer.parts(), Part::Heal);
    let heal = p.shape.healers() * heal_parts * HEAL_POWER * mult_of(Part::Heal, p.boosts.heal);
    assert_eq!(p.heal, heal);
    let attack = p.shape.attackers()
        * count(p.attacker.parts(), Part::Attack)
        * ATTACK_POWER
        * mult_of(Part::Attack, p.boosts.attack);
    assert_eq!(p.attack, attack);
    // Condition 3.
    assert!(attack > repair, "{attack} > {repair}");
    for (role, body, work) in [
        ("attacker", &p.attacker, Part::Attack),
        ("healer", &p.healer, Part::Heal),
    ] {
        let parts = body.parts();
        assert!(parts.len() <= MAX_CREEP_SIZE as usize);
        assert!(body.cost() <= inp.capacity, "{role} costs {}", body.cost());
        // TOUGH first, then the work parts, MOVE last.
        let t = count(parts, Part::Tough) as usize;
        let w = count(parts, work) as usize;
        let m = count(parts, Part::Move) as usize;
        assert!(
            w >= 1 && m >= 1 && t + w + m == parts.len(),
            "{role} {parts:?}"
        );
        assert!(parts[..t].iter().all(|&x| x == Part::Tough));
        assert!(parts[t..t + w].iter().all(|&x| x == work));
        assert!(parts[t + w..].iter().all(|&x| x == Part::Move));
        let reads = reads_of(parts, &p.boosts);
        let max = parts.len() as u32 * BODYPART_HITS;
        // Condition 1: two unhealed ticks stay within the TOUGH, which still absorbs a third; each
        // tick no worse than the first but for the engine's one rounding of the saving (V287).
        let first = damage_taken(&reads, max, fire);
        let second = damage_taken(&reads, max - first, fire);
        let tough = t as u32 * BODYPART_HITS;
        assert!(
            first + second <= tough,
            "{role}: {first} + {second} within TOUGH {tough}"
        );
        assert!(second <= first + 1, "{role}: {second} <= {first} + 1");
        if fire > 0 {
            let third = damage_taken(&reads, max - first - second, fire);
            assert!(
                third <= first + 1,
                "{role}: a third tick {third} absorbed like the first"
            );
        }
        // Condition 2, against either tick's loss.
        assert!(
            heal >= second && heal >= first,
            "{role}: heal {heal} >= {first}, {second}"
        );
        assert!(p.loss >= second && p.first_loss >= first);
        // Condition 4: one step a tick on plains, with the boost's fatigue multiplier.
        assert_eq!(
            Gait::of(&reads, max).step_ticks(MOVE_COST_PLAIN),
            Some(1),
            "{role}"
        );
    }
    assert!(heal >= p.loss);
    // The loads: within one lab each, the stock, and the labs.
    let mut minerals = 0u64;
    let mut boost_energy = 0u64;
    let mut compounds = 0;
    for part in BOOSTED {
        let Some(c) = p.boosts.of(part) else {
            continue;
        };
        compounds += 1;
        assert!(boosts_part(part, c), "{c:?} boosts {part:?}");
        let n = p.shape.attackers() * count(p.attacker.parts(), part)
            + p.shape.healers() * count(p.healer.parts(), part);
        assert!(n > 0, "{c:?} boosts some part");
        let units = n * LAB_BOOST_MINERAL;
        assert!(units <= LAB_MINERAL_CAPACITY && n * LAB_BOOST_ENERGY <= LAB_ENERGY_CAPACITY);
        assert!(units <= held(inp.stock, c), "{c:?}: {units} in stock");
        minerals += u64::from(units) * u64::from(base_minerals(c));
        boost_energy += u64::from(n * LAB_BOOST_ENERGY);
    }
    assert!(compounds <= inp.labs);
    assert_eq!(p.compounds(), compounds);
    assert_eq!(p.minerals, minerals);
    let energy = u64::from(p.attacker.cost()) * u64::from(p.shape.attackers())
        + u64::from(p.healer.cost()) * u64::from(p.shape.healers())
        + boost_energy;
    assert_eq!(p.energy, energy);
    assert!(energy <= inp.max_energy);
    // Condition 5: the squad's ticks at its post, a creep life less the walk and the spawning of
    // every member after the shortest, and the rampart's fall under the full repair within them,
    // the repair first, by a tick-by-tick loop.
    let (a, h) = (p.attacker.len() as u32, p.healer.len() as u32);
    let parts = a * p.shape.attackers() + h * p.shape.healers();
    let ticks = CREEP_LIFE_TIME
        .saturating_sub(inp.distance * u32::from(ROOM_SIZE))
        .saturating_sub((parts - a.min(h)) * CREEP_SPAWN_TIME);
    assert_eq!(p.ticks, ticks);
    match inp.breach {
        None => assert_eq!(p.breach, None),
        Some(b) => {
            let falls = fall_loop(attack, repair, b.hits, b.hits_max, ticks);
            assert_eq!(p.breach, falls, "the rampart {b:?}");
            assert!(
                falls.is_some_and(|t| t <= ticks),
                "{falls:?} within {ticks}"
            );
        }
    }
}

#[test]
fn every_boosted_part_has_three_compounds() {
    let mut seen = Vec::new();
    for part in BOOSTED {
        let list: Vec<_> = compounds_for(part).collect();
        assert_eq!(list.len(), 3, "{part:?}: {list:?}");
        for &c in &list {
            let matches = matches!(
                (part, c.boost()),
                (Part::Tough, Some(Boost::Tough(_)))
                    | (Part::Attack, Some(Boost::Attack(_)))
                    | (Part::Heal, Some(Boost::Heal(_)))
                    | (Part::Move, Some(Boost::Move(_)))
            );
            assert!(matches, "{c:?} for {part:?}");
            assert!(!seen.contains(&c));
            seen.push(c);
        }
        // Each tier multiplies more than the last (or, for TOUGH, lets less damage through).
        let tiers: Vec<f64> = list
            .iter()
            .map(|c| match c.boost() {
                Some(Boost::Tough(r)) => 1.0 / f64::from(r),
                Some(Boost::Attack(m) | Boost::Heal(m) | Boost::Move(m)) => f64::from(m),
                other => panic!("{other:?}"),
            })
            .collect();
        assert!(tiers.windows(2).all(|w| w[0] < w[1]), "{part:?}: {tiers:?}");
    }
    // RANGED_ATTACK's compounds boost none of the four.
    assert!(!BOOSTED.iter().any(|&p| boosts_part(p, R::KeaniumOxide)));
}

#[test]
fn base_minerals_follow_the_reaction_chains() {
    for &r in &LAB_RESOURCES {
        match r.reaction_components() {
            Some([a, b]) => assert_eq!(base_minerals(r), base_minerals(a) + base_minerals(b)),
            None => assert_eq!(base_minerals(r), 1, "{r:?}"),
        }
    }
    // Each tier of a family costs more than the one below (XGHO2 above GHO2 above GO).
    for part in BOOSTED {
        let costs: Vec<u32> = compounds_for(part).map(base_minerals).collect();
        assert!(costs.windows(2).all(|w| w[0] < w[1]), "{part:?}: {costs:?}");
    }
    // The module docs' example, from REACTIONS (V409): X + (GO + OH) = X + ((G + O) + (O + H)),
    // G = ZK + UL = Z + K + U + L.
    assert_eq!(base_minerals(R::CatalyzedGhodiumAlkalide), 8);
}

#[test]
fn moves_for_steps_once_a_tick_on_plains() {
    let mults: Vec<u32> = std::iter::once(1)
        .chain(compounds_for(Part::Move).map(|c| mult_of(Part::Move, Some(c))))
        .collect();
    for &mult in &mults {
        for weight in 0..MAX_CREEP_SIZE {
            let m = moves_for(weight, mult);
            assert!(m >= 1);
            let gait = Gait {
                weight,
                moves: m * mult,
            };
            assert_eq!(
                gait.step_ticks(MOVE_COST_PLAIN),
                Some(1),
                "w {weight} x{mult}"
            );
            if m > 1 {
                let fewer = Gait {
                    weight,
                    moves: (m - 1) * mult,
                };
                assert!(
                    fewer.step_ticks(MOVE_COST_PLAIN) > Some(1),
                    "least: w {weight}"
                );
            }
        }
    }
}

/// `n` TOUGH parts boosted with `compound` and one MOVE part behind them.
fn tough_body(compound: Option<ResourceType>, n: u32) -> Vec<BodyPartRead> {
    let mut v: Vec<BodyPartRead> = (0..n)
        .map(|_| BodyPartRead {
            part: Part::Tough,
            boost: compound,
        })
        .collect();
    v.push(BodyPartRead {
        part: Part::Move,
        boost: None,
    });
    v
}

/// The `damage` ratio of a TOUGH boost, as the engine's decimal (`BOOSTS`, V287).
fn ratio_of(c: ResourceType) -> f64 {
    match c.boost() {
        Some(Boost::Tough(r)) => (f64::from(r) * 100.0).round() / 100.0,
        other => panic!("{other:?}"),
    }
}

/// Whether `n` TOUGH parts hold the loss of two unhealed ticks of `fire` within their hits and
/// still absorb a third tick's whole fire with the hits left (boosted, over the ratio; unboosted,
/// as hits); then each tick costs at most one hit more than the first (the engine rounds the
/// saving once, from a sum of pieces, V287).
fn holds_three_ticks(compound: Option<ResourceType>, n: u32, fire: u32) -> bool {
    let body = tough_body(compound, n);
    let max = body.len() as u32 * BODYPART_HITS;
    let first = damage_taken(&body, max, fire);
    let second = damage_taken(&body, max.saturating_sub(first), fire);
    let tough = n * BODYPART_HITS;
    if first + second > tough {
        return false;
    }
    let ratio = compound.map_or(1.0, ratio_of);
    let absorbs = f64::from(tough - first - second) / ratio >= f64::from(fire) - 1e-9;
    if absorbs {
        assert!(
            second <= first + 1,
            "{compound:?} {n} {fire}: {second} vs {first}"
        );
        let third = damage_taken(&body, max - first - second, fire);
        assert!(
            third <= first + 1,
            "{compound:?} {n} {fire}: {third} vs {first}"
        );
    }
    absorbs
}

#[test]
fn tough_for_is_the_least_tough_that_holds_an_unhealed_tick() {
    let options: Vec<Option<ResourceType>> = std::iter::once(None)
        .chain(compounds_for(Part::Tough).map(Some))
        .collect();
    for &c in &options {
        assert_eq!(
            tough_for(c, 0),
            c.is_none().then_some(0),
            "{c:?} with no fire"
        );
        let mut last = 0;
        for fire in (1..=12_000).step_by(37) {
            let Some(n) = tough_for(c, fire) else {
                // Past the most a body holds: no count up to MAX_CREEP_SIZE − 2 does it.
                assert!(
                    !holds_three_ticks(c, MAX_CREEP_SIZE - 2, fire),
                    "{c:?} {fire}"
                );
                continue;
            };
            assert!(holds_three_ticks(c, n, fire), "{c:?} {fire}: {n}");
            assert!(
                n == 1 || !holds_three_ticks(c, n - 1, fire),
                "least: {c:?} {fire}"
            );
            assert!(n >= last, "monotone in the fire");
            last = n;
            if c.is_none() {
                // Unboosted TOUGH is hit points alone (V279): three ticks of the whole fire.
                assert_eq!(n, (3 * fire).div_ceil(BODYPART_HITS));
            } else {
                assert!(
                    n <= (3 * fire).div_ceil(BODYPART_HITS),
                    "a boost never needs more"
                );
            }
        }
    }
    // A better tier never needs more parts.
    for fire in (1..=12_000).step_by(41) {
        let ns: Vec<u32> = compounds_for(Part::Tough)
            .map(|c| tough_for(Some(c), fire).unwrap_or(u32::MAX))
            .collect();
        assert!(ns.windows(2).all(|w| w[0] >= w[1]), "{fire}: {ns:?}");
    }
    // Pinned at one full tower's fire at the default margin, 750 (the combat-math audit's T4):
    // a boosted member first loses `fire − round(fire × (1 − ratio))` (V287), and its TOUGH needs
    // two of those plus `ratio × fire` to absorb a third tick; unboosted, three fires. XGHO2:
    // 225 + 225 + 225 = 675, 7 parts; GHO2: 375 × 2 + 375 = 1125, 12; GO: 525 × 2 + 525 = 1575, 16;
    // none: 2250, 23.
    let (fire, _) = fire_and_repair(1, &OFFENSE_MMO);
    assert_eq!(fire, 750);
    for c in compounds_for(Part::Tough) {
        let r = ratio_of(c);
        let first = f64::from(fire) - (f64::from(fire) * (1.0 - r)).round();
        let need = 2.0 * first + r * f64::from(fire);
        let want = (need / f64::from(BODYPART_HITS) - 1e-9).ceil() as u32;
        assert_eq!(tough_for(Some(c), fire), Some(want), "{c:?}");
    }
    let pinned: Vec<Option<u32>> = compounds_for(Part::Tough)
        .map(|c| tough_for(Some(c), fire))
        .collect();
    assert_eq!(pinned, vec![Some(16), Some(12), Some(7)]);
    assert_eq!(tough_for(None, fire), Some(23));
    // Not a TOUGH boost.
    assert_eq!(tough_for(Some(R::UtriumHydride), 600), None);
}

#[test]
fn fire_and_repair_scale_every_tower_by_the_margin() {
    for towers in 0u8..=6 {
        for pct in [100, OFFENSE_MMO.fire_margin_pct, 300] {
            let cfg = OffenseConfig {
                fire_margin_pct: pct,
                ..OFFENSE_MMO
            };
            let t = u32::from(towers);
            assert_eq!(
                fire_and_repair(towers, &cfg),
                (
                    (t * TOWER_POWER_ATTACK * pct).div_ceil(100),
                    (t * TOWER_POWER_REPAIR * pct).div_ceil(100)
                )
            );
        }
    }
}

#[test]
fn no_towers_send_an_unboosted_duo() {
    let stock = full(100_000);
    for level in 1..=8 {
        let cap = capacity(level);
        let inp = input(0, cap, &stock);
        let Ok(p) = plan(&inp, &OFFENSE_MMO) else {
            // Below one ATTACK, one HEAL and their MOVE parts (BODYPART_COST).
            assert!(cap < Part::Heal.cost() + Part::Move.cost());
            continue;
        };
        assert_holds(&p, &inp, &OFFENSE_MMO);
        assert_eq!(p.shape, Shape::Duo);
        assert_eq!(p.boosts, Boosts::default());
        assert_eq!(p.minerals, 0);
        // No TOUGH, one HEAL, and the most ATTACK parts that fit: one more with its MOVE would
        // not.
        assert_eq!(count(p.healer.parts(), Part::Heal), 1);
        let a = count(p.attacker.parts(), Part::Attack);
        let pair = Part::Attack.cost() + Part::Move.cost();
        assert_eq!(a, (cap / pair).min(MAX_CREEP_SIZE / 2));
    }
}

#[test]
fn every_plan_holds_by_the_engine_model() {
    let mut rng = Rng(0x5eed_b005_7001);
    let mut planned = 0;
    let mut boosted = 0;
    for _ in 0..400 {
        let towers = rng.below(7) as u8;
        // Half the homes at the levels with labs (`CONTROLLER_STRUCTURES`, RCL6 to 8), where
        // boosted plans are possible; the rest at any level.
        let level = if rng.below(2) == 0 {
            6 + rng.below(3) as u32
        } else {
            1 + rng.below(8) as u32
        };
        let cap = capacity(level);
        let mut stock = [0u32; LAB_RESOURCES.len()];
        for s in &mut stock {
            *s = match rng.below(3) {
                0 => 0,
                1 => rng.below(1_500) as u32,
                _ => 100_000,
            };
        }
        let cfg = OffenseConfig {
            fire_margin_pct: 100 + rng.below(101) as u32,
            ..OFFENSE_MMO
        };
        let inp = PlanInput {
            towers,
            capacity: cap,
            labs: rng.below(11) as u32,
            stock: &stock,
            max_energy: if rng.below(2) == 0 {
                u64::MAX
            } else {
                rng.below(40_000)
            },
            // A rampart to break first in half the cases (condition 5), up to RCL8's most.
            breach: (rng.below(2) == 0).then(|| {
                let hits_max = rampart_hits_max(2 + rng.below(7) as u32);
                Breach {
                    hits: 1 + rng.below(u64::from(hits_max.min(2_000_000))) as u32,
                    hits_max,
                }
            }),
            distance: rng.below(6) as u32,
        };
        if let Ok(p) = plan(&inp, &cfg) {
            assert_holds(&p, &inp, &cfg);
            planned += 1;
            boosted += usize::from(p.compounds() > 0);
        }
    }
    // The sample reaches both kinds of plan.
    assert!(
        planned > 50 && boosted > 20,
        "{planned} plans, {boosted} boosted"
    );
}

#[test]
fn the_plan_spends_the_fewest_minerals_of_all_that_hold() {
    let mut rng = Rng(0xfeed_1234);
    for _ in 0..40 {
        let towers = rng.below(5) as u8;
        let cap = capacity(5 + rng.below(4) as u32);
        let stock = full(100_000);
        let inp = PlanInput {
            towers,
            capacity: cap,
            labs: 2 + rng.below(9) as u32,
            stock: &stock,
            max_energy: u64::MAX,
            breach: None,
            distance: 0,
        };
        let mut all = Vec::new();
        holding(&inp, &OFFENSE_MMO, Limits::ALL, |p| all.push(p));
        let chosen = plan(&inp, &OFFENSE_MMO);
        let Some(best) = all.iter().min_by_key(|p| p.key()) else {
            assert!(chosen.is_err());
            continue;
        };
        let chosen = chosen.expect("a plan");
        // The least (minerals, energy, members, Reverse(attack)), the first on a tie.
        assert_eq!(chosen.key(), best.key());
        let first = all.iter().find(|p| p.key() == best.key()).expect("first");
        assert_eq!(&chosen, first);
        assert!(all.iter().all(|p| p.minerals >= chosen.minerals));
    }
}

#[test]
fn more_towers_never_open_a_plan() {
    let stock = full(100_000);
    for level in 1..=8 {
        let cap = capacity(level);
        let mut possible = true;
        for towers in 0u8..=6 {
            let ok = plan(&input(towers, cap, &stock), &OFFENSE_MMO).is_ok();
            assert!(
                possible || !ok,
                "level {level}: {towers} towers after a refusal"
            );
            possible = ok;
        }
    }
}

#[test]
fn a_refused_plan_names_the_limit_that_stops_it() {
    let stock = full(100_000);
    let cap = capacity(8);
    // Beyond: no duo or quad of two healers holds `CONTROLLER_STRUCTURES`' most towers.
    let towers = StructureType::Tower.controller_structures(8) as u8;
    let inp = input(towers, cap, &stock);
    let mut any = false;
    holding(&inp, &OFFENSE_MMO, Limits::NONE, |_| any = true);
    assert!(!any);
    assert_eq!(plan(&inp, &OFFENSE_MMO), Err(NoPlan::Beyond));

    // One tower at the smallest level that allows labs: no unboosted plan holds there.
    let level = (1..=8)
        .find(|&l| StructureType::Lab.controller_structures(l) > 0)
        .expect("labs");
    let small = capacity(level);
    let empty = [0u32; LAB_RESOURCES.len()];
    let mut unboosted = false;
    holding(&input(1, small, &stock), &OFFENSE_MMO, Limits::NONE, |p| {
        unboosted |= p.compounds() == 0;
    });
    assert!(!unboosted, "one tower needs a boost at RCL{level}");
    // Stock: none of any compound.
    assert_eq!(
        plan(&input(1, small, &empty), &OFFENSE_MMO),
        Err(NoPlan::Stock)
    );
    // Labs: none to boost in.
    let no_labs = PlanInput {
        labs: 0,
        ..input(1, small, &stock)
    };
    assert_eq!(plan(&no_labs, &OFFENSE_MMO), Err(NoPlan::Labs));
    // Energy: a cap below every plan's cost.
    let poor = PlanInput {
        max_energy: 100,
        ..input(1, small, &stock)
    };
    assert_eq!(plan(&poor, &OFFENSE_MMO), Err(NoPlan::Energy));
    // Short of compounds and over the energy cap: the stock is named first, since a larger
    // balance never brings a compound (ADR-056 amendment 2).
    let poor_and_short = PlanInput {
        max_energy: 100,
        ..input(1, small, &empty)
    };
    assert_eq!(plan(&poor_and_short, &OFFENSE_MMO), Err(NoPlan::Stock));
    // Breach: RCL8's fullest rampart, which no plan breaks in a creep life, though plans hold
    // without it; it is named before the stock, the energy, and the labs.
    let fortress = PlanInput {
        breach: Some(Breach {
            hits: rampart_hits_max(8),
            hits_max: rampart_hits_max(8),
        }),
        max_energy: 100,
        ..input(1, cap, &empty)
    };
    let mut held_without = false;
    holding(&fortress, &OFFENSE_MMO, Limits::NONE, |_| {
        held_without = true
    });
    assert!(held_without);
    assert_eq!(plan(&fortress, &OFFENSE_MMO), Err(NoPlan::Breach));
    // And with the limits lifted each holds.
    assert!(plan(&input(1, small, &stock), &OFFENSE_MMO).is_ok());
}

#[test]
fn a_plan_uses_only_the_compounds_in_stock() {
    let cap = capacity(8);
    // Only the tier-1 compounds of the four part types.
    let tier1: Vec<(ResourceType, u32)> = BOOSTED
        .iter()
        .filter_map(|&p| compounds_for(p).next())
        .map(|c| (c, 100_000))
        .collect();
    let stock = stock_with(&tier1);
    for towers in 0u8..=4 {
        let inp = input(towers, cap, &stock);
        if let Ok(p) = plan(&inp, &OFFENSE_MMO) {
            assert_holds(&p, &inp, &OFFENSE_MMO);
            for part in BOOSTED {
                if let Some(c) = p.boosts.of(part) {
                    assert!(tier1.iter().any(|&(t, _)| t == c), "{c:?}");
                }
            }
        }
    }
}

#[test]
fn loads_count_each_boosted_part_once() {
    let stock = full(100_000);
    let inp = input(3, capacity(8), &stock);
    let p = plan(&inp, &OFFENSE_MMO).expect("three towers hold at RCL8");
    let loads: Vec<Load> = p.loads().collect();
    assert_eq!(loads.len() as u32, p.compounds());
    for l in &loads {
        assert_eq!(l.compound, p.boosts.of(l.part).expect("boosted"));
        assert_eq!(l.parts, p.parts(l.part));
        assert_eq!(l.units, l.parts * LAB_BOOST_MINERAL);
        assert_eq!(l.energy, l.parts * LAB_BOOST_ENERGY);
    }
}

/// A plan whose loads are known: one of every compound the loads list.
fn plan_with_loads() -> SquadPlan {
    let stock = full(100_000);
    plan(&input(3, capacity(8), &stock), &OFFENSE_MMO).expect("a plan")
}

#[test]
fn the_home_alone_is_ready() {
    let p = plan_with_loads();
    let home = room("W5N5");
    let mut need = [0u32; LAB_RESOURCES.len()];
    for l in p.loads() {
        need[lab_resource(l.compound).expect("lab")] = l.units;
    }
    let mut fetches = Vec::new();
    assert_eq!(
        check_stock(
            &p,
            home,
            &need,
            &[(room("W6N5"), full(10_000))],
            &mut fetches
        ),
        StockCheck::Ready
    );
    assert!(fetches.is_empty());
    // One unit short at home, and another terminal holds it.
    let first = p.loads().next().expect("a load");
    let mut short = need;
    short[lab_resource(first.compound).expect("lab")] -= 1;
    assert_eq!(
        check_stock(
            &p,
            home,
            &short,
            &[(room("W6N5"), full(10_000))],
            &mut fetches
        ),
        StockCheck::Fetch
    );
    assert_eq!(
        fetches,
        vec![Fetch {
            from: room("W6N5"),
            compound: first.compound,
            amount: 1,
        }]
    );
}

#[test]
fn fetches_come_from_the_nearest_terminals_first() {
    let p = plan_with_loads();
    let home = room("W5N5");
    let l = p.loads().next().expect("a load");
    let c = l.compound;
    let near_small = room("W6N5");
    let near_big = room("W5N6");
    let far = room("W9N9");
    assert_eq!(
        terminal_range(home, near_small),
        terminal_range(home, near_big)
    );
    assert!(terminal_range(home, far) > terminal_range(home, near_big));
    let third = l.units / 3;
    let others = [
        (far, stock_with(&[(c, l.units)])),
        (near_small, stock_with(&[(c, third)])),
        (near_big, stock_with(&[(c, third + 1)])),
        // The home in the list gives nothing to itself.
        (home, stock_with(&[(c, l.units)])),
    ];
    // Every other load at home already.
    let mut home_stock = full(10_000);
    home_stock[lab_resource(c).expect("lab")] = 0;
    let mut fetches = Vec::new();
    assert_eq!(
        check_stock(&p, home, &home_stock, &others, &mut fetches),
        StockCheck::Fetch
    );
    // The nearest two first, the bigger of them first, then the far one for the rest.
    let want = vec![
        Fetch {
            from: near_big,
            compound: c,
            amount: third + 1,
        },
        Fetch {
            from: near_small,
            compound: c,
            amount: third,
        },
        Fetch {
            from: far,
            compound: c,
            amount: l.units - third - (third + 1),
        },
    ];
    assert_eq!(fetches, want);
    assert_eq!(fetches.iter().map(|f| f.amount).sum::<u32>(), l.units);
}

#[test]
fn a_shortage_names_the_compound_and_what_is_missing() {
    let p = plan_with_loads();
    let home = room("W5N5");
    let l = p.loads().next().expect("a load");
    let c = l.compound;
    let mut home_stock = full(10_000);
    home_stock[lab_resource(c).expect("lab")] = 10;
    let others = [(room("W6N5"), stock_with(&[(c, 20)]))];
    let mut fetches = vec![Fetch {
        from: home,
        compound: c,
        amount: 1,
    }];
    assert_eq!(
        check_stock(&p, home, &home_stock, &others, &mut fetches),
        StockCheck::Short {
            compound: c,
            missing: l.units - 30,
        }
    );
    assert!(fetches.is_empty());
}

/// A snapshot with a tick begun, for lab handles.
fn snapshot() -> Snapshot {
    let mut snap = Snapshot::default();
    snap.begin(TickContext::from_raw(1, 20, 500.0, 10_000));
    snap
}

fn lab(snap: &mut Snapshot, i: u32, kind: Option<ResourceType>, amount: u32) -> LabState {
    let at = Position::new(
        RoomCoordinate::new(10 + i as u8).expect("x"),
        RoomCoordinate::new(10).expect("y"),
        room("W5N5"),
    );
    let handle = snap
        .structures
        .push(ObjectKey(500 + u128::from(i)), || {
            Ok(StructureStatic {
                kind: StructureType::Lab,
                pos: at,
            })
        })
        .expect("lab");
    LabState {
        handle,
        row: i,
        at,
        kind,
        amount,
        cooldown: 0,
        energy: 0,
    }
}

#[test]
fn home_stock_adds_what_the_labs_hold() {
    let mut snap = snapshot();
    let labs = [
        lab(&mut snap, 0, Some(R::CatalyzedGhodiumAlkalide), 300),
        lab(&mut snap, 1, None, 0),
        lab(&mut snap, 2, Some(R::Hydrogen), 5),
    ];
    let terminal = stock_with(&[(R::CatalyzedGhodiumAlkalide, 1_000), (R::Oxygen, 7)]);
    let s = home_stock(&terminal, &labs);
    assert_eq!(held(&s, R::CatalyzedGhodiumAlkalide), 1_300);
    assert_eq!(held(&s, R::Hydrogen), 5);
    assert_eq!(held(&s, R::Oxygen), 7);
    let pool = pooled([&terminal, &s]);
    assert_eq!(held(&pool, R::CatalyzedGhodiumAlkalide), 2_300);
}

fn load(compound: ResourceType, part: Part) -> Load {
    Load {
        compound,
        part,
        parts: 10,
        units: 10 * LAB_BOOST_MINERAL,
        energy: 10 * LAB_BOOST_ENERGY,
    }
}

#[test]
fn labs_holding_a_compound_boost_it_then_empty_ones() {
    let mut snap = snapshot();
    let labs = [
        lab(&mut snap, 0, Some(R::Hydrogen), 50),
        lab(&mut snap, 1, None, 0),
        lab(&mut snap, 2, Some(R::CatalyzedLemergiumAlkalide), 600),
        lab(&mut snap, 3, None, 0),
    ];
    let loads = [
        load(R::CatalyzedGhodiumAlkalide, Part::Tough),
        load(R::CatalyzedLemergiumAlkalide, Part::Heal),
        load(R::CatalyzedZynthiumAlkalide, Part::Move),
        load(R::CatalyzedUtriumAcid, Part::Attack),
    ];
    let mut out = Vec::new();
    assert!(assign_labs(loads, &labs, &mut out));
    let by: Vec<(usize, ResourceType)> = out.iter().map(|l| (l.lab, l.load.compound)).collect();
    assert_eq!(
        by,
        vec![
            (1, R::CatalyzedGhodiumAlkalide),
            (2, R::CatalyzedLemergiumAlkalide),
            (3, R::CatalyzedZynthiumAlkalide),
            // No empty lab left: the one holding hydrogen is emptied first.
            (0, R::CatalyzedUtriumAcid),
        ]
    );
    // Too few labs: nothing assigned.
    assert!(!assign_labs(loads, &labs[..3], &mut out));
    assert!(out.is_empty());
}

#[test]
fn every_set_tried_beats_the_repair_and_fits_its_labs() {
    // Every plan the search keeps, not only the chosen one, over margins whose repair is a whole
    // number of ATTACK parts' power (`TOWER_POWER_REPAIR × pct / 100` a multiple of
    // `ATTACK_POWER`), where an attack equal to the repair can occur.
    let stock = full(100_000);
    let mut equal_reachable = false;
    let mut over_a_lab = false;
    for pct in [150u32, 300] {
        let cfg = OffenseConfig {
            fire_margin_pct: pct,
            ..OFFENSE_MMO
        };
        for towers in 1u8..=4 {
            let (_, repair) = fire_and_repair(towers, &cfg);
            equal_reachable |= repair % ATTACK_POWER == 0;
            for level in 6..=8 {
                holding(
                    &input(towers, capacity(level), &stock),
                    &cfg,
                    Limits::NONE,
                    |p| {
                        assert!(p.attack > p.repair, "{} > {}", p.attack, p.repair);
                        for l in p.loads() {
                            assert!(l.units <= LAB_MINERAL_CAPACITY, "{l:?}");
                            assert!(l.energy <= LAB_ENERGY_CAPACITY, "{l:?}");
                        }
                    },
                );
            }
        }
    }
    assert!(equal_reachable);
    // The one-lab limit binds: a quad's tier-1 TOUGH against three full towers would take more
    // than one lab holds.
    let (fire, _) = fire_and_repair(3, &OFFENSE_MMO);
    let go = compounds_for(Part::Tough).next().expect("tier 1");
    let n = tough_for(Some(go), fire).expect("fits a body");
    over_a_lab |= Shape::Quad.members() * n * LAB_BOOST_MINERAL > LAB_MINERAL_CAPACITY;
    assert!(over_a_lab, "{n} parts a member");
}

/// How the towers split a tick's fire (the sim below): all on the member the heals cover least,
/// the audit's split (one tower's shot there and the rest on the next), or seeded chunks.
#[derive(Clone, Copy, Debug)]
enum Fire {
    Focus,
    Split,
    Random(u64),
}

/// Runs `ticks` of the engine's order (damage with the TOUGH saving, then the heals, the cap,
/// and the body refilled from the back, V287, V283) on a plan's members, the healers ordered by
/// `plan_heals` and the towers aiming after seeing the heals (worse than the engine, where both
/// choose at once). Returns the most any member's deficit reached, and its TOUGH's hits.
fn run_fire(p: &SquadPlan, fire: Fire, ticks: u32) -> (u32, u32) {
    let mut bodies: Vec<(Vec<BodyPartRead>, bool)> = Vec::new();
    for _ in 0..p.shape.attackers() {
        bodies.push((reads_of(p.attacker.parts(), &p.boosts), false));
    }
    for _ in 0..p.shape.healers() {
        bodies.push((reads_of(p.healer.parts(), &p.boosts), true));
    }
    let n = bodies.len();
    let max: Vec<u32> = bodies
        .iter()
        .map(|(b, _)| b.len() as u32 * BODYPART_HITS)
        .collect();
    let tough = count(p.attacker.parts(), Part::Tough) * BODYPART_HITS;
    let mut hits = max.clone();
    let mut rng = Rng(match fire {
        Fire::Random(seed) => seed,
        _ => 1,
    });
    let mut worst = 0;
    for _ in 0..ticks {
        // Every healer heals the member with the largest deficit at the tick's start (the first
        // on a tie; the first attacker when none has one), as the plan assumes.
        let target = (0..n)
            .max_by_key(|&i| (max[i] - hits[i], std::cmp::Reverse(i)))
            .unwrap_or(0);
        let mut heal = vec![0u32; n];
        heal[target] = p.heal;
        // The members the heals cover least first: the deficit left after them.
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by_key(|&i| std::cmp::Reverse((max[i] - hits[i]) as i64 - heal[i] as i64));
        let mut dmg = vec![0u32; n];
        match fire {
            Fire::Focus => dmg[order[0]] = p.fire,
            Fire::Split => {
                let one = TOWER_POWER_ATTACK.min(p.fire);
                dmg[order[0]] += one;
                dmg[order[1 % n]] += p.fire - one;
            }
            Fire::Random(_) => {
                let chunks = 6;
                for c in 0..chunks {
                    let part = p.fire / chunks + u32::from(c < p.fire % chunks);
                    dmg[rng.below(n as u64) as usize] += part;
                }
            }
        }
        for i in 0..n {
            let taken = damage_taken(&bodies[i].0, hits[i], dmg[i]);
            let after = (hits[i] as i64 - taken as i64 + heal[i] as i64).min(max[i] as i64);
            assert!(after > 0, "member {i} died: {fire:?}");
            hits[i] = after as u32;
            worst = worst.max(max[i] - hits[i]);
        }
    }
    (worst, tough)
}

#[test]
fn a_lab_holding_a_later_loads_compound_keeps_it() {
    // The combat-math audit's M2: lab 0 holds the HEAL load's compound, lab 1 another mineral;
    // the TOUGH load, listed first, must not take lab 0.
    let mut snap = snapshot();
    let labs = [
        lab(&mut snap, 0, Some(R::CatalyzedLemergiumAlkalide), 600),
        lab(&mut snap, 1, Some(R::Hydrogen), 50),
    ];
    let loads = [
        load(R::CatalyzedGhodiumAlkalide, Part::Tough),
        load(R::CatalyzedLemergiumAlkalide, Part::Heal),
    ];
    let mut out = Vec::new();
    assert!(assign_labs(loads, &labs, &mut out));
    let by: Vec<(usize, ResourceType)> = out.iter().map(|l| (l.lab, l.load.compound)).collect();
    assert_eq!(
        by,
        vec![
            (1, R::CatalyzedGhodiumAlkalide),
            (0, R::CatalyzedLemergiumAlkalide)
        ]
    );
    // Two labs hold the HEAL compound and one another mineral: the TOUGH load takes the lab with
    // the other mineral, not the second holder of a compound the plan uses.
    let labs = [
        lab(&mut snap, 2, Some(R::CatalyzedLemergiumAlkalide), 600),
        lab(&mut snap, 3, Some(R::CatalyzedLemergiumAlkalide), 300),
        lab(&mut snap, 4, Some(R::Hydrogen), 50),
    ];
    assert!(assign_labs(loads, &labs, &mut out));
    let by: Vec<(usize, ResourceType)> = out.iter().map(|l| (l.lab, l.load.compound)).collect();
    assert_eq!(
        by,
        vec![
            (2, R::CatalyzedGhodiumAlkalide),
            (0, R::CatalyzedLemergiumAlkalide)
        ]
    );
}

#[test]
fn a_higher_level_never_loses_a_plan_and_a_higher_margin_never_opens_one() {
    let stock = full(100_000);
    for towers in 0u8..=6 {
        let mut had = false;
        for level in 1..=8 {
            let ok = plan(&input(towers, capacity(level), &stock), &OFFENSE_MMO).is_ok();
            assert!(ok || !had, "{towers} towers: RCL{level} lost a plan");
            had = ok;
        }
        for level in 6..=8 {
            let mut possible = true;
            for pct in (100..=300).step_by(25) {
                let cfg = OffenseConfig {
                    fire_margin_pct: pct,
                    ..OFFENSE_MMO
                };
                let ok = plan(&input(towers, capacity(level), &stock), &cfg).is_ok();
                assert!(
                    possible || !ok,
                    "{towers} towers at RCL{level}: {pct}% opened one"
                );
                possible = ok;
            }
        }
    }
}

#[test]
fn a_split_or_focused_fire_never_reaches_a_working_part() {
    // The combat-math audit's T1 and T2: every plan for one to four towers from an RCL6 to RCL8
    // home, at two margins, under focused, split and random fire for 300 ticks each. The healers
    // heal the most damaged member (as the plan assumes); the towers aim after seeing the heals.
    // No member dies, and no member's loss ever passes its TOUGH's hits, so no working part loses
    // a hit.
    let stock = full(100_000);
    let mut runs = 0;
    for level in 6..=8 {
        for pct in [100, OFFENSE_MMO.fire_margin_pct] {
            let cfg = OffenseConfig {
                fire_margin_pct: pct,
                ..OFFENSE_MMO
            };
            for towers in 1u8..=4 {
                let Ok(p) = plan(&input(towers, capacity(level), &stock), &cfg) else {
                    continue;
                };
                for fire in [
                    Fire::Focus,
                    Fire::Split,
                    Fire::Random(7),
                    Fire::Random(99),
                    Fire::Random(3),
                    Fire::Random(12_345),
                    Fire::Random(0xdead),
                    Fire::Random(42),
                ] {
                    let (worst, tough) = run_fire(&p, fire, 300);
                    assert!(
                        worst <= tough,
                        "RCL{level} {pct}% {towers} towers {fire:?}: loss {worst} past TOUGH {tough}"
                    );
                    runs += 1;
                }
            }
        }
    }
    assert!(runs >= 8 * 12, "{runs} runs");
}

/// Uses: nothing but the order itself (ADR-057 amendment 1). `breach_ticks`' closed form equals
/// the loop that plays the combat simulation's order, over 2000 seeded cases, `None` exactly when
/// the loop never ends it.
#[test]
fn breach_ticks_follow_the_simulations_order() {
    let mut rng = Rng(0x00b4_eac4);
    for case in 0..2000 {
        let attack = 1 + rng.below(5_000) as u32;
        let repair = rng.below(5_000) as u32;
        let hits_max = 1 + rng.below(60_000) as u32;
        let hits = 1 + rng.below(u64::from(hits_max)) as u32;
        let b = Breach { hits, hits_max };
        // Every case ends within this many ticks if it ends at all (net at least 1 a tick).
        let limit = hits_max + repair + 2;
        assert_eq!(
            breach_ticks(attack, repair, &b),
            fall_loop(attack, repair, hits, hits_max, limit),
            "case {case}: {attack} against {repair} on {b:?}"
        );
    }
}

/// Uses: nothing but the order itself (ADR-057 amendment 1, V179). Whatever order the server runs
/// the repair and the strike in, tick by tick, the structure falls no later than `breach_ticks`
/// says, and the slowest order (the strike first whenever it alone leaves the structure standing,
/// the repair first otherwise) falls exactly then. The fall never comes earlier for more hits or
/// more repair, nor later for more attack. 2000 seeded cases, half at the maximum, each also in a
/// random order a tick.
#[test]
fn breach_ticks_is_the_latest_fall_of_any_order() {
    let mut rng = Rng(0x00b4_eac5);
    // `None` (it never falls) as the latest of all.
    let latest = |t: Option<u32>| t.unwrap_or(u32::MAX);
    let mut later = 0;
    for case in 0..2000 {
        let attack = 1 + rng.below(5_000) as u32;
        let repair = rng.below(5_000) as u32;
        let hits_max = 2 + rng.below(60_000) as u32;
        let hits = if rng.below(2) == 0 {
            hits_max
        } else {
            1 + rng.below(u64::from(hits_max - 1)) as u32
        };
        let b = Breach { hits, hits_max };
        let limit = 2 * (hits_max + repair + 2);
        let ours = breach_ticks(attack, repair, &b);
        let mut order = Rng(rng.next() | 1);
        let random = fall_in_order(attack, repair, hits, hits_max, limit, |_| {
            order.below(2) == 0
        });
        let repair_first = fall_in_order(attack, repair, hits, hits_max, limit, |_| true);
        let mut h = hits;
        let slowest = fall_in_order(attack, repair, hits, hits_max, limit, |_| {
            let first = attack >= h;
            h = if first {
                (h + repair).min(hits_max).saturating_sub(attack)
            } else {
                (h - attack + repair).min(hits_max)
            };
            first
        });
        let why = format!("case {case}: {attack} against {repair} on {b:?}");
        assert_eq!(slowest, ours, "{why}");
        for (name, fall) in [("random", random), ("repair first", repair_first)] {
            assert!(latest(fall) <= latest(ours), "{why}: {name} {fall:?}");
        }
        if latest(repair_first) < latest(ours) {
            later += 1;
        }
        // One more hit (at the same maximum too, which the breaker's latest fall relies on, ADR-061
        // amendment 1), one more repair, one less attack: never an earlier fall.
        let more = Breach {
            hits: hits + 1,
            hits_max: hits_max + 1,
        };
        assert!(
            latest(breach_ticks(attack, repair, &more)) >= latest(ours),
            "{why}"
        );
        if hits < hits_max {
            let fuller = Breach {
                hits: hits + 1,
                hits_max,
            };
            assert!(
                latest(breach_ticks(attack, repair, &fuller)) >= latest(ours),
                "{why}"
            );
        }
        assert!(
            latest(breach_ticks(attack, repair + 1, &b)) >= latest(ours),
            "{why}"
        );
        assert!(
            latest(breach_ticks(attack - 1, repair, &b)) >= latest(ours),
            "{why}"
        );
    }
    assert!(later > 0, "no case where repairing first falls earlier");
}

/// Uses: ATTACK_POWER, TOWER_POWER_REPAIR. Where a structure's maximum is below the strike plus
/// the repair, the slower order is the strike first only until the strike alone would destroy
/// the structure; then the repair first, capped at the maximum, keeps it. Strikers of `n` ATTACK
/// parts beat one tower's repair by `net` a tick; a rampart of their strike plus `3 × net` hits,
/// at its maximum, takes three strikes first, one capped repair first that leaves `3 × net`, and
/// three more: it falls on tick 7, against tick 4 with the repair always first. The amendment's
/// first formula (the strike-first remainder on every tick) played it falling on tick
/// `ceil(hits / net)`, 84, which no order of the repair and the strike reaches.
#[test]
fn a_capped_repair_first_ends_the_slower_order() {
    let n = TOWER_POWER_REPAIR / ATTACK_POWER + 1;
    let attack = n * ATTACK_POWER;
    let net = attack - TOWER_POWER_REPAIR;
    let hits = attack + 3 * net;
    assert!(
        3 * net < TOWER_POWER_REPAIR,
        "the maximum is below strike plus repair"
    );
    let b = Breach {
        hits,
        hits_max: hits,
    };
    assert_eq!(
        breach_ticks(attack, TOWER_POWER_REPAIR, &b),
        Some(3 + 1 + 3)
    );
    let first = |_: u32| true;
    assert_eq!(
        fall_in_order(attack, TOWER_POWER_REPAIR, hits, hits, 1000, first),
        Some(4)
    );
    assert!(hits.div_ceil(net) > 7, "{} ticks", hits.div_ceil(net));
}

/// Uses: `RAMPART_HITS_MAX`, `offense.rampart_hits`. An owned room the atlas counts a rampart in
/// gets one of `offense.rampart_hits`, at most its level's maximum, which is its maximum; a room
/// with none, a level that allows none, and a reserved room get none.
#[test]
fn breach_for_follows_the_constants() {
    let cfg = OFFENSE_MMO;
    for level in 0u8..=8 {
        let max = rampart_hits_max(u32::from(level));
        for ramparts in [0u8, 1, 200] {
            let b = breach_for(TargetKind::Owned { level }, ramparts, &cfg);
            if ramparts == 0 || max == 0 {
                assert_eq!(b, None, "RCL{level} {ramparts}");
            } else {
                assert_eq!(
                    b,
                    Some(Breach {
                        hits: cfg.rampart_hits.min(max),
                        hits_max: max,
                    }),
                    "RCL{level}"
                );
            }
        }
    }
    assert_eq!(breach_for(TargetKind::Reserved { until: 9 }, 3, &cfg), None);
}

/// A bigger rampart or a farther target never opens a plan: condition 5 only takes plans away
/// as the rampart's hits rise and the ticks at the post fall.
#[test]
fn a_bigger_or_farther_breach_never_opens_a_plan() {
    let stock = full(100_000);
    let cfg = OFFENSE_MMO;
    for level in 6..=8u32 {
        for towers in 0u8..=3 {
            let mut last = true;
            for hits in [0u32, 200_000, 1_000_000, 3_000_000, 10_000_000, 30_000_000] {
                let inp = PlanInput {
                    breach: (hits > 0).then_some(Breach {
                        hits,
                        hits_max: rampart_hits_max(8),
                    }),
                    distance: 2,
                    ..input(towers, capacity(level), &stock)
                };
                let ok = plan(&inp, &cfg).is_ok();
                assert!(
                    last || !ok,
                    "RCL{level} {towers} towers: {hits} opens a plan"
                );
                last = ok;
            }
            let mut last = true;
            for distance in 0..=12u32 {
                let inp = PlanInput {
                    breach: Some(Breach {
                        hits: 1_000_000,
                        hits_max: rampart_hits_max(8),
                    }),
                    distance,
                    ..input(towers, capacity(level), &stock)
                };
                let ok = plan(&inp, &cfg).is_ok();
                assert!(
                    last || !ok,
                    "RCL{level} {towers} towers: {distance} rooms opens a plan"
                );
                last = ok;
            }
        }
    }
}
