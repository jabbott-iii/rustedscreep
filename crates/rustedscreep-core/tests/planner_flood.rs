//! The flood candidate (P4.2, ADR-007) on the whole corpus in the harness's three modes (fresh, a
//! standing spawn on open ground, one by the controller): every plan valid, the same plan again
//! with a fresh scratch, the same plan stepped one phase at a time with a new scratch each step,
//! and the measures (`cargo test --test planner_flood -- --nocapture`); the cost of each step is
//! an ignored test.

mod common;

use common::harness;
use std::time::Instant;

use rustedscreep_consts::{CONSTRUCTION_COST_ROAD_SWAMP_RATIO, ROOM_AREA, StructureType};
use rustedscreep_core::economy::RECEIVER_RANGE;
use rustedscreep_core::movement::{TerrainKind, Tile};
use rustedscreep_core::planner::layout::Gate;
use rustedscreep_core::planner::rules::{blocks, earliest_level};
use rustedscreep_core::planner::{MAX_LEVEL, Scratch, flood, validate};
use rustedscreep_core::scheduler::Step;

#[test]
fn every_room_gets_a_valid_plan() {
    harness::assert_valid(&harness::run_all(flood::plan));
}

#[test]
fn plans_are_deterministic() {
    harness::assert_deterministic(flood::plan);
}

#[test]
fn stepping_with_a_new_scratch_each_step_gives_the_same_plan() {
    harness::each(|room, mode, input| {
        let whole = flood::plan(input, &mut Scratch::default());
        let mut run = flood::Run::new(input);
        let stepped = loop {
            match run.step(input, &mut Scratch::default()) {
                Ok(Step::More) => continue,
                Ok(Step::Done) => break Ok(run.finish()),
                Err(e) => break Err(e),
            }
        };
        assert_eq!(whole, stepped, "{} {mode:?}", room.name);
    });
}

/// ADR-033 on the whole corpus in every mode (a fresh start, a standing spawn on open ground, one
/// by the controller), so the wall policy holds for any room the bot plans, with no code for any
/// one room: every plan is valid (the validator's exits, reach and defense rules count walls as part
/// of the line, so every exit side the bare room reaches is still reached and every wall is built
/// and repaired from reached ground); no wall stands on a road, and each belongs from the first level
/// ramparts are allowed; every rampart stands over another planned structure, on a planned road, or
/// next to ground hostile creeps reach from the exits past the line (a gate: one per region of that
/// ground, or a tile the plan keeps clear, which the layout does not record). Prints each plan's
/// counts and the corpus' totals (2026-11-23: 214 plans, 1011 ramparts of which 338 gates off
/// roads, 4635 walls, where every one of the 5646 was a rampart before).
///
/// ADR-033 amendment 1 (the user's request, 2026-12-01): every exit gate (a gate next to that
/// ground) stands on a road, and a road only the gates need serves the ramparts from the line's
/// level. Prints the road tiles only the gates need and their build cost (`CONSTRUCTION_COST` of a
/// road, times `CONSTRUCTION_COST_ROAD_SWAMP_RATIO` on swamp). 2026-12-01: the same 214 plans,
/// 1011 ramparts and 4635 walls, and 0 gates off roads.
#[test]
fn every_line_is_walls_but_its_gates() {
    let first = earliest_level(StructureType::Rampart, 0).expect("ramparts");
    let road_cost = StructureType::Road.construction_cost().expect("road cost");
    let (mut plans, mut ramparts, mut walls, mut gates) = (0u32, 0u32, 0u32, 0u32);
    let (mut exits, mut gate_tiles, mut gate_energy) = (0u32, 0u32, 0u32);
    harness::each(|room, mode, input| {
        let Ok(layout) = flood::plan(input, &mut Scratch::default()) else {
            return;
        };
        let what = format!("{} {mode:?}", room.name);
        plans += 1;
        assert!(validate(input, &layout).valid(), "{what}");
        let has =
            |t: Tile, k: StructureType| layout.items.iter().any(|i| i.tile == t && i.kind == k);
        let under = |t: Tile| {
            layout.items.iter().any(|i| {
                i.tile == t && !matches!(i.kind, StructureType::Road | StructureType::Rampart)
            })
        };
        for w in layout.of(StructureType::Wall) {
            assert!(
                !has(w.tile, StructureType::Road),
                "{what}: a wall on a road at {:?}",
                w.tile
            );
            assert_eq!(w.level, first, "{what}: {w:?}");
        }
        // The ground hostile creeps reach from the exits past the line, by region.
        let natural = |t: Tile| {
            t == input.controller || input.sources.contains(&t) || input.mineral == Some(t)
        };
        let open = |t: Tile| {
            input.terrain.kind(t) != TerrainKind::Wall
                && !natural(t)
                && !has(t, StructureType::Rampart)
                && !has(t, StructureType::Wall)
        };
        let mut region = vec![0u16; ROOM_AREA];
        let mut regions = 0u16;
        for i in 0..ROOM_AREA {
            let Some(start) = Tile::from_index(i) else {
                continue;
            };
            if !start.is_edge() || !open(start) || region[i] != 0 {
                continue;
            }
            regions += 1;
            region[i] = regions;
            let mut stack = vec![start];
            while let Some(t) = stack.pop() {
                for (_, n) in t.neighbors() {
                    if open(n) && region[n.index()] == 0 {
                        region[n.index()] = regions;
                        stack.push(n);
                    }
                }
            }
        }
        let mut off_road = 0u16;
        for r in layout.of(StructureType::Rampart) {
            if under(r.tile) {
                continue;
            }
            let exit = r.tile.neighbors().any(|(_, n)| region[n.index()] != 0);
            if exit {
                exits += 1;
                assert!(
                    has(r.tile, StructureType::Road),
                    "{what}: the exit gate at {:?} has no road",
                    r.tile
                );
            }
            if has(r.tile, StructureType::Road) {
                continue;
            }
            assert!(exit, "{what}: the rampart at {:?} is no gate", r.tile);
            off_road += 1;
        }
        // The road tiles only the gates need: no other gate's structure is served by them.
        let (mut own_tiles, mut own_energy) = (0u32, 0u32);
        for need in &layout.needs {
            let only_ramparts = Gate::ALL
                .iter()
                .all(|&g| (g == Gate::Ramparts) == (need.from[g.index()] != u8::MAX));
            if !only_ramparts {
                continue;
            }
            assert_eq!(need.from[Gate::Ramparts.index()], first, "{what}: {need:?}");
            own_tiles += 1;
            own_energy += match input.terrain.kind(need.tile) {
                TerrainKind::Swamp => road_cost * CONSTRUCTION_COST_ROAD_SWAMP_RATIO,
                _ => road_cost,
            };
        }
        gate_tiles += own_tiles;
        gate_energy += own_energy;
        println!(
            "{what}: ramparts {}, walls {}, gates off roads {off_road}, regions {regions}, \
             gate road tiles {own_tiles} ({own_energy} energy)",
            layout.count(StructureType::Rampart, MAX_LEVEL),
            layout.count(StructureType::Wall, MAX_LEVEL)
        );
        ramparts += layout.count(StructureType::Rampart, MAX_LEVEL);
        walls += layout.count(StructureType::Wall, MAX_LEVEL);
        gates += u32::from(off_road);
    });
    assert!(plans > 0);
    println!("{plans} plans: {ramparts} ramparts ({gates} gates off roads), {walls} walls");
    println!(
        "{exits} exit gates, all on roads; {gate_tiles} road tiles only the gates need, \
         {gate_energy} energy to build ({:.1} tiles and {:.0} energy a plan)",
        f64::from(gate_tiles) / f64::from(plans),
        f64::from(gate_energy) / f64::from(plans)
    );
}

/// ADR-052 (the user's request, 2026-12-01) on the whole corpus in every mode: the controller link
/// stands where at least one upgrade post is next to both it and the controller container, so an
/// upgrader there can drain the link and fall back on the container. A post is a tile within
/// `RECEIVER_RANGE` of the controller that a creep can stand on once the plan is built (no terrain
/// wall, natural object, or planned obstacle), the container's own tile among them. Prints how far
/// the link stands from the container and the posts next to both (2026-12-01: 211 of 214 plans
/// with the link next to the container and 3 at range 2, 4.22 such posts a plan; with the earlier
/// rule, the most posts next to either, 194 plans had none and the mean was 0.19).
#[test]
fn the_controller_link_stands_beside_its_container() {
    let (mut plans, mut shared_sum) = (0u32, 0usize);
    let mut by_range = [0u32; 8];
    harness::each(|room, mode, input| {
        let Ok(layout) = flood::plan(input, &mut Scratch::default()) else {
            return;
        };
        let what = format!("{} {mode:?}", room.name);
        let (Some(container), Some(link)) = (
            layout.roles.controller_container,
            layout.roles.controller_link,
        ) else {
            panic!("{what}: no controller container or link");
        };
        let standable = |t: Tile| {
            !t.is_edge()
                && input.terrain.kind(t) != TerrainKind::Wall
                && t != input.controller
                && !input.sources.contains(&t)
                && input.mineral != Some(t)
                && !layout.items.iter().any(|i| i.tile == t && blocks(i.kind))
        };
        let shared = (0..ROOM_AREA)
            .filter_map(Tile::from_index)
            .filter(|&t| {
                t.range(input.controller) <= RECEIVER_RANGE
                    && standable(t)
                    && t.range(container) <= 1
                    && t.range(link) <= 1
            })
            .count();
        assert!(
            shared > 0,
            "{what}: no post next to both the link {link:?} and the container {container:?}"
        );
        plans += 1;
        shared_sum += shared;
        let range = usize::from(link.range(container)).min(by_range.len() - 1);
        by_range[range] += 1;
    });
    assert!(plans > 0);
    println!(
        "{plans} plans: link to container by range {by_range:?}, {:.2} posts next to both a plan",
        shared_sum as f64 / f64::from(plans)
    );
}

#[test]
fn measures() {
    println!(
        "{}",
        harness::summary("flood", &harness::run_all(flood::plan))
    );
}

/// The cost of each step (the Optional tier's time slices, P4.3), native and timed, so not part of
/// the gate: `cargo test --release -p rustedscreep-core --test planner_flood -- --ignored
/// --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn step_costs() {
    let table = harness::step_costs("flood", 3, flood::plan, |input, s| {
        let mut run = flood::Run::new(input);
        let mut out = Vec::new();
        loop {
            let phase = run.phase();
            let t0 = Instant::now();
            let r = run.step(input, s);
            out.push((phase, t0.elapsed().as_secs_f64() * 1e3));
            if r != Ok(Step::More) {
                break (out, r == Ok(Step::Done));
            }
        }
    });
    println!("{table}");
}
