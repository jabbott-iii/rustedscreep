//! Criterion benches for the towers' combat sim (P7.2), native only: one hostile's fight against
//! six towers (`kill_ticks`, with and without a boosted TOUGH front), its effective hit points
//! (`effective_hits`), and a whole room's plan with six towers and ten hostiles (assessment and
//! tower choice); and the offense combat simulation's verdict (P10.5, `offense::judge`) on the
//! boost plan of a home against a target the atlas counts, every defense played; and the siege
//! breaker's targeting (P11.2, `offense::breaker_target`): one search over a walled base and the
//! choice of its nearest economy structure; and its breach (P11.3, `offense::breaker_breach`): a
//! fresh breach's tick that plans on a whole read of that base, the tick that plans around a tile
//! its steps failed into, and a tick on a partial read that does not plan; and its survival rules
//! (P11.4, `offense::breaker_survival`): a tick's judgment on a partial read of that base. Run with
//! `cargo bench -p rustedscreep-core --bench combat`.

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use rustedscreep_consts::{
    Part, Position, ResourceType, RoomCoordinate, RoomName, StructureType, TOWER_CAPACITY,
    TOWER_ENERGY_COST, TOWER_POWER_ATTACK,
};
use rustedscreep_core::config::{DEFENSE_MMO, OFFENSE_MMO};
use rustedscreep_core::defense::{
    Shot, Threats, TowerControl, effective_hits, kill_ticks, tower_amount,
};
use rustedscreep_core::offense::{
    AT_HAND, Battle, PlanInput, PlanSquad, TargetKind, intel_objectives, intel_ticks, judge, plan,
};
use rustedscreep_core::snapshot::{
    BodyPartRead, BodyRead, Controller, CreepRow, LAB_RESOURCES, ObjectKey, Snapshot,
    StructureStatic, TickContext,
};

fn part(part: Part, boost: Option<ResourceType>) -> BodyPartRead {
    BodyPartRead { part, boost }
}

/// A 50-part body: boosted TOUGH in front (or plain), then RANGED_ATTACK, HEAL and MOVE.
fn body(boosted: bool) -> Vec<BodyPartRead> {
    let tough = boosted.then_some(ResourceType::CatalyzedGhodiumAlkalide);
    let mut parts = vec![part(Part::Tough, tough); 10];
    parts.extend(vec![part(Part::RangedAttack, None); 15]);
    parts.extend(vec![part(Part::Heal, None); 10]);
    parts.extend(vec![part(Part::Move, None); 15]);
    parts
}

fn at(x: u8, y: u8) -> Position {
    let room: RoomName = "W1N1".parse().expect("room");
    Position::new(
        RoomCoordinate::new(x).expect("x"),
        RoomCoordinate::new(y).expect("y"),
        room,
    )
}

fn combat(c: &mut Criterion) {
    let mut g = c.benchmark_group("combat");
    let towers: Vec<Shot> = (0..6)
        .map(|i| Shot {
            damage: tower_amount(TOWER_POWER_ATTACK, 4 + 3 * i),
            shots: TOWER_CAPACITY / TOWER_ENERGY_COST,
        })
        .collect();
    for boosted in [false, true] {
        let parts = body(boosted);
        let hits = 50 * 100;
        let name = if boosted {
            "kill-ticks-boosted"
        } else {
            "kill-ticks-plain"
        };
        g.bench_function(name, |b| {
            b.iter(|| {
                kill_ticks(
                    black_box(&parts),
                    hits,
                    hits,
                    black_box(&towers),
                    black_box(200),
                    DEFENSE_MMO.max_kill_ticks,
                )
            })
        });
    }
    let parts = body(true);
    g.bench_function("effective-hits-boosted", |b| {
        b.iter(|| effective_hits(black_box(&parts), black_box(4321)))
    });

    // A room with six towers and ten 50-part hostiles, boosted and not, around its center.
    let mut snap = Snapshot::default();
    snap.begin(TickContext::from_raw(1000, 20, 500.0, 10_000));
    snap.rooms
        .push("W1N1".parse().expect("room"), Controller::Mine { level: 8 });
    for i in 0..10u8 {
        let row = CreepRow {
            pos: at(20 + i, 25 + i % 3),
            my: false,
            spawning: false,
            fatigue: 0,
        };
        snap.creeps
            .push(ObjectKey(u128::from(i) + 1), row)
            .expect("hostile");
        let index = snap.creeps.len() - 1;
        snap.creeps.set_assessed(index, 50 * 100);
        snap.creeps
            .set_body(index, BodyRead::of(&body(i % 2 == 0)).expect("fits"));
    }
    for i in 0..6u8 {
        let handle = snap
            .structures
            .push(ObjectKey(1000 + u128::from(i)), || {
                Ok(StructureStatic {
                    kind: StructureType::Tower,
                    pos: at(10 + 6 * i, 10),
                })
            })
            .expect("tower");
        let row = u32::try_from(snap.structures.len() - 1).expect("small");
        snap.towers.push(handle, row, TOWER_CAPACITY);
    }
    snap.finish();
    let mut threats = Threats::default();
    let mut control = TowerControl::default();
    g.bench_function("room-plan-6-towers-10-hostiles", |b| {
        b.iter(|| {
            threats.assess(&snap, &DEFENSE_MMO);
            control.begin(&snap, &threats, &DEFENSE_MMO);
            for unit in 0..control.unit_count() {
                let _ = control.plan_room(unit, &snap, &threats, &DEFENSE_MMO);
            }
            control.finish(1000, &threats);
            black_box(control.orders().len())
        })
    });

    // The combat simulation's verdict: a home's boost plan (every compound in stock) against a
    // target of the home's level with ramparts, as the atlas counts it, every defense played.
    // The last faces more towers than its plan was sized for, so its members die instead of
    // settling: every tick before the end runs the heal search.
    let stock = [100_000u32; LAB_RESOURCES.len()];
    for (towers, facing, level, capacity) in [
        (1u8, 1u8, 6u8, 2_300u32),
        (3, 3, 8, 12_900),
        (3, 5, 8, 12_900),
    ] {
        let input = PlanInput {
            towers,
            capacity,
            labs: 10,
            stock: &stock,
            max_energy: u64::MAX,
            breach: None,
            distance: 0,
        };
        let p = plan(&input, &OFFENSE_MMO).expect("a plan");
        let squad = PlanSquad::new(&p);
        let mut fighters = Vec::new();
        squad.fighters(at(25, 25).room_name(), &mut fighters);
        let mut objectives = Vec::new();
        intel_objectives(
            TargetKind::Owned { level },
            10,
            0,
            &OFFENSE_MMO,
            &mut objectives,
        );
        let ts = vec![AT_HAND; usize::from(facing)];
        let battle = Battle {
            squad: &fighters,
            towers: &ts,
            foe_fire: 0,
            foe_repair: 0,
            objectives: &objectives,
            ticks: intel_ticks(&p, 2),
        };
        let name = format!(
            "sortie-judge-{}-for-{towers}-facing-{facing}-towers-rcl{level}",
            p.shape.as_str()
        );
        g.bench_function(name, |b| b.iter(|| judge(black_box(&battle), &OFFENSE_MMO)));
    }
    g.finish();
}

/// An RCL8-like base around (25, 25): economy structures and towers inside a ring of ramparts at
/// range 7 (1 000 000 hits), a ring of walls at range 9 (3 000 000 hits, every eighth one 300 000),
/// swamp bands, two source containers outside, and the breaker on the north edge.
fn breaker_target(c: &mut Criterion) {
    use rustedscreep_consts::{DISMANTLE_POWER, MOVE_COST_PLAIN, MOVE_COST_ROAD, MOVE_COST_SWAMP};
    use rustedscreep_core::movement::{
        CostGrid, CostProfile, TerrainGrid, Tile, structure_footprint,
    };
    use rustedscreep_core::offense::breaker_target::{TargetScratch, choose, search};
    use rustedscreep_core::offense::sortie::Building;
    use rustedscreep_core::snapshot::{ObjectKind, ObjectRow, ObjectStatic};

    let mut snap = Snapshot::default();
    snap.begin(TickContext::from_raw(1000, 20, 500.0, 10_000));
    let mut key = 5000u128;
    let mut buildings = Vec::new();
    let mut add = |kind: StructureType, x: u8, y: u8, hits: u32| {
        key += 1;
        let handle = snap
            .objects
            .push(
                ObjectKey(key),
                || {
                    Ok(ObjectStatic {
                        kind: ObjectKind::Hostile(kind),
                        pos: at(x, y),
                    })
                },
                ObjectRow::default(),
            )
            .expect("object");
        buildings.push(Building {
            handle,
            kind,
            tile: Tile::new(x, y).expect("tile"),
            hits,
            hits_max: hits,
            energy: 0,
        });
    };
    let core = |x: u8, y: u8| -> u8 { x.abs_diff(25).max(y.abs_diff(25)) };
    let mut n = 0u32;
    for x in 19..=31u8 {
        for y in 19..=31u8 {
            let r = core(x, y);
            if r == 0 || r > 5 || (x + y) % 2 == 1 {
                continue; // roads between them
            }
            n += 1;
            let kind = match n {
                1..=3 => StructureType::Spawn,
                4..=9 => StructureType::Tower,
                10 => StructureType::Storage,
                11 => StructureType::Terminal,
                12 => StructureType::Factory,
                13 => StructureType::PowerSpawn,
                14..=23 => StructureType::Lab,
                24..=27 => StructureType::Link,
                _ => StructureType::Extension,
            };
            add(kind, x, y, 5_000);
        }
    }
    for x in 16..=34u8 {
        for y in 16..=34u8 {
            match core(x, y) {
                7 => add(StructureType::Rampart, x, y, 1_000_000),
                9 => {
                    let hits = if (x + y) % 8 == 0 { 300_000 } else { 3_000_000 };
                    add(StructureType::Wall, x, y, hits);
                }
                _ => {}
            }
        }
    }
    add(StructureType::Container, 6, 8, 250_000);
    add(StructureType::Container, 44, 40, 250_000);
    let mut raw = vec![0u8; rustedscreep_consts::ROOM_AREA];
    for (i, cell) in raw.iter_mut().enumerate() {
        let (x, y) = (i % 50, i / 50);
        if (x / 5 + y / 7) % 4 == 0 {
            *cell = 2; // swamp
        }
    }
    let terrain = TerrainGrid::from_row_major(&raw).expect("terrain");
    let objects: Vec<_> = buildings
        .iter()
        .filter_map(|b| structure_footprint(b.kind, false, false).map(|f| (b.tile, f)))
        .collect();
    let c8 = |v: u32| u8::try_from(v).expect("small");
    let mut room = CostGrid::default();
    room.build(
        &terrain,
        objects.iter().copied(),
        CostProfile {
            road: c8(MOVE_COST_ROAD),
            plain: c8(MOVE_COST_PLAIN),
            swamp: c8(MOVE_COST_SWAMP),
        },
    );
    let plain = c8(MOVE_COST_PLAIN);
    // 20 WORK parts boosted with XZH2O (dismantle ×4).
    let dismantle = 20 * DISMANTLE_POWER * 4;
    let from = Tile::new(25, 0).expect("tile");
    let mut scratch = TargetScratch::default();
    let mut g = c.benchmark_group("breaker-target");
    g.bench_function("search-and-choose-walled-base", |b| {
        b.iter(|| {
            search(
                black_box(&buildings),
                &room,
                from,
                dismantle,
                plain,
                &mut scratch,
            );
            black_box(choose(&buildings, None, &room, 25, &scratch))
        })
    });
    g.finish();

    use rustedscreep_core::config::BREAKER_MMO;
    use rustedscreep_core::offense::breaker_breach::{Breach, BreachScratch, View};
    let profile = CostProfile {
        road: c8(MOVE_COST_ROAD),
        plain,
        swamp: c8(MOVE_COST_SWAMP),
    };
    let whole = View {
        at: from,
        fatigue: 0,
        dismantle,
        buildings: &buildings,
        whole: true,
        grid: &room,
        terrain: Some(&terrain),
        profile,
    };
    let partial = View {
        fatigue: 1,
        buildings: &[],
        whole: false,
        ..whole
    };
    let mut bs = BreachScratch::default();
    let mut g = c.benchmark_group("breaker-breach");
    // A fresh breach on a whole read: what fell (nothing), the search, the choice, the way and what
    // must fall, the passing candidates, and the orders.
    g.bench_function("plan-tick-walled-base", |b| {
        b.iter_batched(
            Breach::default,
            |mut br| {
                let o = br.tick(black_box(&whole), &BREAKER_MMO, &mut bs);
                (br, o)
            },
            BatchSize::SmallInput,
        )
    });
    // A step that failed `breaker.stuck_ticks` times (the breaker stays on its tile), then the
    // whole read it asks for: the search, the search with the tile closed, and the way of the one
    // kept, the most a tick plans.
    let mut stuck = Breach::default();
    stuck.tick(&whole, &BREAKER_MMO, &mut bs);
    let held = View {
        fatigue: 0,
        ..partial
    };
    for _ in 0..BREAKER_MMO.stuck_ticks {
        stuck.tick(&held, &BREAKER_MMO, &mut bs);
    }
    assert!(stuck.wants_whole(), "stuck");
    g.bench_function("detour-tick-walled-base", |b| {
        b.iter_batched(
            || stuck.clone(),
            |mut br| {
                let o = br.tick(black_box(&whole), &BREAKER_MMO, &mut bs);
                (br, o)
            },
            BatchSize::SmallInput,
        )
    });
    // A partial read holding nothing it named (the breaker on the edge, its first barrier far), tired
    // so it orders no step: what every tick between plans costs.
    let mut breach = Breach::default();
    breach.tick(&whole, &BREAKER_MMO, &mut bs);
    g.bench_function("partial-tick-walled-base", |b| {
        b.iter(|| black_box(breach.tick(black_box(&partial), &BREAKER_MMO, &mut bs)))
    });
    g.finish();

    // The survival rules (P11.4) on the same base with its six towers armed: the breach planned on
    // a whole read, the rules' first tick on it, then a tick on a partial read holding what must
    // fall (`to_read`): the fight from now over the way and what must fall, before any kill; and
    // the same tick told a target fell, so it also prices the reserve for a new target, from that
    // target's post back along the way (a long walk out: the trail is the entry tile alone).
    use rustedscreep_core::config::MMO;
    use rustedscreep_core::offense::breaker_breach::{Fell, Known, Orders};
    use rustedscreep_core::offense::breaker_survival::{Breaker, Survival, to_read};
    let armed: Vec<Building> = buildings
        .iter()
        .map(|b| Building {
            energy: if b.kind == StructureType::Tower {
                TOWER_CAPACITY
            } else {
                b.energy
            },
            ..*b
        })
        .collect();
    let whole = View {
        buildings: &armed,
        ..whole
    };
    // 20 TOUGH parts boosted with XGHO2 (damage ×0.3), 20 WORK, 10 MOVE boosted with XZHO2
    // (fatigue ×4).
    let me = Breaker {
        hits: 50 * 100,
        parts: 50,
        tough: 20,
        ratio: 30,
        weight: 40,
        moves: 10,
        fatigue_mult: 4,
        ticks_to_live: 1200,
    };
    let cfg = MMO.config;
    let mut breach = Breach::default();
    let first = breach.tick(&whole, &BREAKER_MMO, &mut bs);
    let mut sv = Survival::default();
    sv.judge(&whole, &me, &breach, &first, 0, &cfg);
    let keep: Vec<Known> = to_read(&breach).collect();
    let read: Vec<Building> = armed
        .iter()
        .filter(|b| keep.contains(&Known::of(b)))
        .copied()
        .collect();
    let partial = View {
        fatigue: 1,
        buildings: &read,
        whole: false,
        ..whole
    };
    let orders = breach.tick(&partial, &BREAKER_MMO, &mut bs);
    let mut g = c.benchmark_group("breaker-survival");
    g.bench_function("judge-partial-tick-walled-base", |b| {
        b.iter(|| black_box(sv.judge(black_box(&partial), &me, &breach, &orders, 1, &cfg)))
    });
    let target = breach.aim().expect("a target").target;
    let fell = Orders {
        fell: Some(Fell {
            known: target,
            passing: false,
            target: true,
        }),
        ..orders
    };
    g.bench_function("judge-after-a-kill-walled-base", |b| {
        b.iter(|| black_box(sv.judge(black_box(&partial), &me, &breach, &fell, 1, &cfg)))
    });
    g.finish();
}

criterion_group!(benches, combat, breaker_target);
criterion_main!(benches);
