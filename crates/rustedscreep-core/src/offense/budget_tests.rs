//! Tests of the offense budgets (P10.1, ADR-053, `offense::budget`). Expected values derive from
//! `CREEP_LIFE_TIME` (the energy window), `CPU_BUCKET_MAX`, `CONTROLLER_STRUCTURES` (through
//! `planner::rules`), and the offense config.

use rustedscreep_consts::StructureType;
use rustedscreep_consts::{CPU_BUCKET_MAX, CPU_TICK_LIMIT_MAX, CREEP_LIFE_TIME, RoomName};

use super::PRIORITY_OFFENSE;
use super::budget::{OffenseBudget, Refusal};
use crate::config::{OFFENSE_MMO, OffenseConfig, SCHEDULER_MMO};
use crate::planner::rules::earliest_level;
use crate::scheduler::{Budget, TickRecord, TickStats};
use crate::snapshot::{Controller, Snapshot, TickContext};

const LIMIT: u32 = 20;
const HOME: &str = "E2N2";
const OTHER: &str = "E4N2";

fn room(name: &str) -> RoomName {
    name.parse().expect("room")
}

/// The config these tests run on: on, a home level the test rooms reach, and a short base-load
/// mean so the launch check is ready after a few ticks.
fn on() -> OffenseConfig {
    OffenseConfig {
        enabled: true,
        cpu_mean_loops: 3,
        ..OFFENSE_MMO
    }
}

/// A tick as the engine reports it (V37), with `rooms` owned at their levels.
fn snapshot(time: u32, bucket: u32, rooms: &[(&str, u8)]) -> Snapshot {
    let mut snap = Snapshot::default();
    let tick_limit = CPU_TICK_LIMIT_MAX.min(bucket + LIMIT);
    snap.begin(TickContext::from_raw(
        time,
        LIMIT,
        f64::from(tick_limit),
        i32::try_from(bucket).expect("fits"),
    ));
    for &(name, level) in rooms {
        snap.rooms.push(room(name), Controller::Mine { level });
    }
    snap
}

/// The scheduler's record of a finished loop whose base load was `base` CPU.
fn record(time: u32, loop_index: u32, base: f64) -> TickRecord {
    let bucket = i32::try_from(CPU_BUCKET_MAX).expect("fits");
    let ctx = TickContext::from_raw(time, LIMIT, f64::from(CPU_TICK_LIMIT_MAX), bucket);
    TickRecord {
        time,
        loop_index,
        budget: Budget::compute(&ctx, &SCHEDULER_MMO, loop_index),
        stats: TickStats::default(),
        spent: base,
        committed: 0.0,
        optional: 0.0,
        clock_broken: false,
    }
}

/// A budget run from tick `start` through tick `to` with `rooms` owned and a base load of `base`
/// a loop, `income` set for each room every tick (as the glue sets it from the upgraders' plan).
struct Run {
    budget: OffenseBudget,
    time: u32,
    loops: u32,
    rooms: Vec<(&'static str, u8)>,
    bucket: u32,
    base: f64,
    income: u64,
    cfg: OffenseConfig,
}

impl Run {
    fn new(start: u32, rooms: &[(&'static str, u8)], income: u64) -> Self {
        let mut run = Self {
            budget: OffenseBudget::default(),
            time: start,
            loops: 0,
            rooms: rooms.to_vec(),
            bucket: CPU_BUCKET_MAX,
            base: 2.0,
            income,
            cfg: on(),
        };
        run.tick();
        run
    }

    /// Runs one tick at `self.time`, then moves the clock on by one.
    fn tick(&mut self) {
        let snap = snapshot(self.time, self.bucket, &self.rooms);
        let last = (self.loops > 0).then(|| record(self.time - 1, self.loops - 1, self.base));
        self.budget.begin(&snap, last.as_ref(), &self.cfg);
        for &(name, _) in &self.rooms {
            self.budget.set_income(room(name), self.income, &self.cfg);
        }
        self.loops += 1;
        self.time += 1;
    }

    /// Runs until `self.time` is `at` (the tick there has begun, and `self.time` is one past it).
    fn run_to(&mut self, at: u32) {
        while self.time <= at {
            self.tick();
        }
    }

    fn allowance(&self) -> u64 {
        self.income * u64::from(self.cfg.income_pct) / 100
    }
}

/// SPEC §4b and §4c: offense spawns below economy and defense. Every other role's priority is
/// above the offense creeps', so the spawn queue (which never spends around a waiting request)
/// gives an offense creep a room's energy only after every other request is met.
#[test]
fn the_offense_priority_is_below_every_economy_and_defense_role() {
    use crate::defense::PRIORITY_DEFENDER;
    use crate::defense::remote::PRIORITY_REMOTE_DEFENDER;
    use crate::economy::{
        PRIORITY_FACTORY_HAULER, PRIORITY_HAULER, PRIORITY_LAB_HAULER, PRIORITY_LOW,
        PRIORITY_MINER, PRIORITY_MINERAL_HAULER, PRIORITY_MINERAL_MINER, PRIORITY_NORMAL,
        PRIORITY_POWER_HAULER, PRIORITY_RECOVERY, PRIORITY_REMOTE_HAULER, PRIORITY_REMOTE_MINER,
        PRIORITY_RESERVER, PRIORITY_SCOUT, PRIORITY_UPGRADER,
    };
    use crate::expansion::PRIORITY_EXPLORER;
    use crate::expansion::claimer::PRIORITY_CLAIMER;
    use crate::signing::PRIORITY_SIGNER;
    let others = [
        PRIORITY_RECOVERY,
        PRIORITY_LOW,
        PRIORITY_NORMAL,
        PRIORITY_MINER,
        PRIORITY_HAULER,
        PRIORITY_UPGRADER,
        PRIORITY_REMOTE_MINER,
        PRIORITY_REMOTE_HAULER,
        PRIORITY_RESERVER,
        PRIORITY_SCOUT,
        PRIORITY_CLAIMER,
        PRIORITY_EXPLORER,
        PRIORITY_SIGNER,
        PRIORITY_MINERAL_MINER,
        PRIORITY_MINERAL_HAULER,
        PRIORITY_LAB_HAULER,
        PRIORITY_FACTORY_HAULER,
        PRIORITY_POWER_HAULER,
        PRIORITY_DEFENDER,
        PRIORITY_REMOTE_DEFENDER,
    ];
    for p in others {
        assert!(PRIORITY_OFFENSE < p, "{PRIORITY_OFFENSE} must be below {p}");
    }
}

/// Uses: CONTROLLER_STRUCTURES (through `planner::rules`). The default home level is the first
/// at which labs may stand, so a home can prepare a sortie's boosts (P10.4).
#[test]
fn the_default_home_level_is_the_first_with_labs() {
    let labs = earliest_level(StructureType::Lab, 1).expect("labs are allowed at some level");
    assert_eq!(OFFENSE_MMO.min_level, u32::from(labs));
    const {
        assert!(
            OFFENSE_MMO.enabled,
            "offense is on by default (ADR-053 amendment 2)"
        )
    };
}

/// The CPU share is `offense.cpu_pct` of the CPU limit, and the launch cap
/// `offense.launch_cpu_pct` of it; both follow the limit each tick.
#[test]
fn the_cpu_limits_follow_the_cpu_limit() {
    let run = Run::new(100, &[(HOME, 6)], 0);
    let cfg = run.cfg;
    let share = f64::from(LIMIT) * f64::from(cfg.cpu_pct) / 100.0;
    assert!((run.budget.share().cpu() - share).abs() < 1e-9);
    assert_eq!(run.budget.share().spent(), 0.0);
    let cap = f64::from(LIMIT) * f64::from(cfg.launch_cpu_pct) / 100.0;
    assert!((run.budget.launch_cap(&cfg) - cap).abs() < 1e-9);
}

/// Uses: CREEP_LIFE_TIME. A home funds nothing for a creep life after it is first seen in a global
/// (fail closed after a reset), and from then on up to its allowance.
#[test]
fn a_home_opens_a_creep_life_after_it_is_first_seen() {
    let start = 1_000;
    let mut run = Run::new(start, &[(HOME, 6)], 40_000);
    let opens = start + CREEP_LIFE_TIME;
    let allowance = run.allowance();
    run.run_to(opens - 1);
    let home = run.budget.home(room(HOME)).expect("a home");
    assert_eq!(home.opens(), opens);
    assert_eq!(home.balance(opens - 1), 0);
    assert_eq!(
        run.budget.check(room(HOME), 1, 0.0, &run.cfg).err(),
        Some(Refusal::Opens { at: opens })
    );
    run.tick();
    assert_eq!(
        run.budget.home(room(HOME)).expect("a home").balance(opens),
        allowance
    );
    assert!(
        run.budget
            .check(room(HOME), allowance, 0.0, &run.cfg)
            .is_ok()
    );
}

/// Every check in its order: each refusal shows until its cause is fixed, then the next one.
#[test]
fn the_checks_come_in_order() {
    let start = 5_000;
    let mut run = Run::new(start, &[(HOME, 5)], 0);
    let mut cfg = OffenseConfig {
        enabled: false,
        ..run.cfg
    };
    let r = |run: &Run, cfg: &OffenseConfig, room_name: &str, energy: u64, cpu: f64| {
        run.budget.check(room(room_name), energy, cpu, cfg).err()
    };
    assert_eq!(r(&run, &cfg, HOME, 0, 0.0), Some(Refusal::Off));
    cfg.enabled = true;
    assert_eq!(r(&run, &cfg, OTHER, 0, 0.0), Some(Refusal::NotHome));
    assert_eq!(
        r(&run, &cfg, HOME, 0, 0.0),
        Some(Refusal::Level {
            level: 5,
            min: cfg.min_level
        })
    );
    run.rooms = vec![(HOME, 6)];
    run.tick();
    run.budget.set_threats([room(HOME)]);
    assert_eq!(r(&run, &cfg, HOME, 0, 0.0), Some(Refusal::Threat));
    run.bucket = cfg.bucket_min - 1;
    run.tick();
    assert_eq!(
        r(&run, &cfg, HOME, 0, 0.0),
        Some(Refusal::Bucket {
            bucket: cfg.bucket_min - 1,
            min: cfg.bucket_min
        })
    );
    // The mean holds one loop per tick after the first; `on()` asks for 3.
    run.bucket = cfg.bucket_min;
    run.tick();
    assert_eq!(
        r(&run, &cfg, HOME, 0, 0.0),
        Some(Refusal::Warming {
            loops: 2,
            of: cfg.cpu_mean_loops
        })
    );
    run.tick();
    let cap = f64::from(LIMIT) * f64::from(cfg.launch_cpu_pct) / 100.0;
    let room_left = cap - run.base;
    assert_eq!(
        r(&run, &cfg, HOME, 0, room_left + 1.0),
        Some(Refusal::Cpu {
            projected: run.base + room_left + 1.0,
            cap
        })
    );
    assert!(matches!(
        r(&run, &cfg, HOME, 0, f64::NAN),
        Some(Refusal::Cpu { .. })
    ));
    assert_eq!(r(&run, &cfg, HOME, 0, room_left), Some(Refusal::NoIncome));
    run.income = 40_000;
    run.tick();
    let allowance = run.allowance();
    assert_eq!(
        r(&run, &cfg, HOME, allowance + 1, 0.0),
        Some(Refusal::Exceeds {
            need: allowance + 1,
            allowance
        })
    );
    let opens = start + CREEP_LIFE_TIME;
    assert_eq!(
        r(&run, &cfg, HOME, allowance, 0.0),
        Some(Refusal::Opens { at: opens })
    );
    run.run_to(opens);
    let grant = run
        .budget
        .launch(room(HOME), allowance - 1, 0.0, &cfg)
        .expect("funded");
    assert_eq!(
        r(&run, &cfg, HOME, 2, 0.0),
        Some(Refusal::Short { have: 1, need: 2 })
    );
    assert_eq!(r(&run, &cfg, HOME, 1, 0.0), None);
    run.budget.settle(grant);
}

/// Uses: CREEP_LIFE_TIME. The launches of any creep life sum to at most the home's allowance, over
/// a long seeded run of launches of random costs, some settled early with part unspent, and the
/// window frees a launch's share exactly a creep life after it.
#[test]
fn the_charges_of_any_creep_life_stay_within_the_allowance() {
    let start = 10_000;
    let mut run = Run::new(start, &[(HOME, 8)], 30_000);
    run.run_to(start + CREEP_LIFE_TIME);
    let allowance = run.allowance();
    // (tick, net energy) per launch, kept to check every window.
    let mut launched: Vec<(u32, u64)> = Vec::new();
    let mut grants = Vec::new();
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let end = run.time + 4 * CREEP_LIFE_TIME;
    while run.time < end {
        let now = run.time - 1;
        if next() % 40 == 0 {
            let cost = next() % (allowance / 2 + 1);
            if let Ok(mut grant) = run.budget.launch(room(HOME), cost, 0.0, &run.cfg) {
                let used = next() % (cost + 1);
                assert!(grant.spend(used));
                launched.push((now, used));
                if next() % 2 == 0 {
                    run.budget.settle(grant);
                } else {
                    // Kept out: the full cost stays charged.
                    if let Some(last) = launched.last_mut() {
                        last.1 = cost;
                    }
                    grants.push(grant);
                }
            }
        }
        // Every window of a creep life ending now.
        let window: u64 = launched
            .iter()
            .filter(|(at, _)| now - at < CREEP_LIFE_TIME)
            .map(|(_, e)| e)
            .sum();
        assert!(window <= allowance, "{window} > {allowance} at {now}");
        let home = run.budget.home(room(HOME)).expect("a home");
        assert_eq!(home.spent(now), window, "the ledger at {now}");
        assert_eq!(home.balance(now), allowance - window);
        run.tick();
    }
    assert!(launched.len() > 10, "the run launched {}", launched.len());
    for g in grants {
        run.budget.settle(g);
    }
    assert_eq!(run.budget.home(room(HOME)).expect("a home").out(), 0);
}

/// A grant draws no more than its launch charged; settling it gives back what it did not spend;
/// and the upgraders leave out exactly what the sorties still out were charged (ADR-053
/// amendment 1), only for the home that funded them.
#[test]
fn a_grant_bounds_its_sortie_and_settling_ends_the_upkeep() {
    let start = 20_000;
    let mut run = Run::new(start, &[(HOME, 7), (OTHER, 7)], 20_000);
    run.run_to(start + CREEP_LIFE_TIME);
    let allowance = run.allowance();
    let now = run.time - 1;
    assert_eq!(run.budget.upkeep(room(HOME)), 0);
    let mut a = run
        .budget
        .launch(room(HOME), allowance / 2, 0.0, &run.cfg)
        .expect("funded");
    let b = run
        .budget
        .launch(room(HOME), allowance / 4, 0.0, &run.cfg)
        .expect("funded");
    assert_eq!(
        (a.home(), a.funded(), a.left()),
        (room(HOME), allowance / 2, allowance / 2)
    );
    assert_eq!(run.budget.home(room(HOME)).expect("a home").out(), 2);
    assert_eq!(
        run.budget.upkeep(room(HOME)),
        allowance / 2 + allowance / 4,
        "both charges, not the whole share"
    );
    assert_eq!(run.budget.upkeep(room(OTHER)), 0, "only the funding home");
    assert!(a.spend(allowance / 2 - 10));
    assert!(!a.spend(11), "no more than was charged");
    assert_eq!(a.left(), 10);
    run.budget.settle(a);
    let home = run.budget.home(room(HOME)).expect("a home");
    assert_eq!(home.spent(now), allowance / 2 - 10 + allowance / 4);
    assert_eq!(
        run.budget.upkeep(room(HOME)),
        allowance / 4,
        "only the charge of the sortie still out"
    );
    run.budget.settle(b);
    assert_eq!(run.budget.upkeep(room(HOME)), 0);
    assert_eq!(
        run.budget.home(room(HOME)).expect("a home").spent(now),
        allowance / 2 - 10
    );
}

/// The allowance follows the yield and `offense.income_pct` from the next tick; a lower one may
/// leave the last creep life's charges above it, which then holds every launch until they age out.
/// The upgraders' upkeep is the charge throughout, whatever the share, and ends when the charge
/// ages out even with its sortie still out.
#[test]
fn the_allowance_follows_the_yield_and_the_share() {
    let start = 30_000;
    let mut run = Run::new(start, &[(HOME, 8)], 30_000);
    run.run_to(start + CREEP_LIFE_TIME);
    let before = run.allowance();
    let grant = run
        .budget
        .launch(room(HOME), before, 0.0, &run.cfg)
        .expect("funded");
    let launched = run.time - 1;
    assert_eq!(run.budget.upkeep(room(HOME)), before);
    run.cfg.income_pct /= 2;
    run.tick();
    let home = run.budget.home(room(HOME)).expect("a home");
    assert_eq!(home.allowance(), run.allowance());
    assert!(run.allowance() < before);
    assert_eq!(
        run.budget.upkeep(room(HOME)),
        before,
        "the charge, not the share"
    );
    assert_eq!(
        home.balance(run.time - 1),
        0,
        "the charge is above the new share"
    );
    run.run_to(launched + CREEP_LIFE_TIME);
    let home = run.budget.home(room(HOME)).expect("a home");
    assert_eq!(
        home.balance(run.time - 1),
        run.allowance(),
        "the charge aged out"
    );
    assert_eq!(home.out(), 1);
    assert_eq!(
        run.budget.upkeep(room(HOME)),
        0,
        "an aged charge holds nothing back"
    );
    run.budget.settle(grant);
}

/// A room that stops being owned drops its ledger: a grant from it settles harmlessly, and if the
/// room is owned again it opens a creep life later, as after a reset. A grant from the old ledger
/// that settles while a sortie of the new one is out leaves that sortie out.
#[test]
fn a_lost_home_drops_its_ledger() {
    let start = 40_000;
    let mut run = Run::new(start, &[(HOME, 8)], 30_000);
    run.run_to(start + CREEP_LIFE_TIME);
    let old = run
        .budget
        .launch(room(HOME), 100, 0.0, &run.cfg)
        .expect("funded");
    let gone = run
        .budget
        .launch(room(HOME), 100, 0.0, &run.cfg)
        .expect("funded");
    run.rooms.clear();
    run.tick();
    assert!(run.budget.home(room(HOME)).is_none());
    assert_eq!(run.budget.upkeep(room(HOME)), 0);
    run.budget.settle(gone);
    run.rooms = vec![(HOME, 8)];
    let back = run.time;
    run.tick();
    assert_eq!(
        run.budget.home(room(HOME)).expect("a home").opens(),
        back + CREEP_LIFE_TIME
    );
    run.run_to(back + CREEP_LIFE_TIME);
    let new = run
        .budget
        .launch(room(HOME), 100, 0.0, &run.cfg)
        .expect("funded");
    run.budget.settle(old);
    let home = run.budget.home(room(HOME)).expect("a home");
    assert_eq!(
        home.out(),
        1,
        "the old ledger's grant ends none of the new one's"
    );
    assert_eq!(
        run.budget.upkeep(room(HOME)),
        100,
        "the new sortie's charge"
    );
    run.budget.settle(new);
    assert_eq!(run.budget.home(room(HOME)).expect("a home").out(), 0);
}
