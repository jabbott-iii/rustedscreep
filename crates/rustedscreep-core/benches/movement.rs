//! Criterion benches for the flow fields (P2.1, `movement::FlowField`), native only. A flow field
//! holds every tile's path cost to a goal, so each creep heading there reads its next step from it.
//! The benches time:
//! - one field per room of the 72-room terrain corpus to the room's first source (a miner's goal,
//!   next to it) and to its controller (an upgrader's goal, within `upgradeController`'s range);
//! - one field on the median room by wall share, alone, and one to the open exits of one of its
//!   sides (the in-room leg of an inter-room route);
//! - a cache hit: `FieldCache::get` for a field already built on the grid's version, the cost a
//!   creep pays on every tick after the first, with the cache full (`movement.field_cache_size`
//!   fields) and the field found last;
//! - the cost grid every field is built on (`CostGrid::build`), for every room of the corpus.
//!
//! The grids hold the terrain and the controller, sources, and minerals as the movement scan blocks
//! them (`Movement::set_statics`, `structure_footprint`), with the `mmo` profile's step costs
//! (`movement::profile(&MOVEMENT_MMO)`). Run with `cargo bench -p rustedscreep-core --bench movement`.

#[path = "../tests/common/mod.rs"]
mod common;

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use rustedscreep_consts::{ROOM_SIZE, RoomName, StructureType, Terrain};
use rustedscreep_core::config::MOVEMENT_MMO;
use rustedscreep_core::movement::{
    self, Aim, CostGrid, Dial, FieldCache, FlowField, Footprint, Goal, TerrainGrid, Tile,
    structure_footprint,
};

use common::corpus::{self, CorpusRoom};

/// A miner's goal: a tile next to its source (`harvest` works at range 1).
const NEAR: u8 = 1;

/// An upgrader's goal: a tile within `upgradeController`'s range of the controller
/// (`inRangeTo(target, 3)`, V187), as `economy::upgrading` plans its posts.
const UPGRADE_RANGE: u8 = 3;

/// One corpus room with its terrain and the footprints the movement scan would hold for it.
struct Room {
    name: RoomName,
    terrain: TerrainGrid,
    objects: Vec<(Tile, Footprint)>,
    controller: Tile,
    source: Tile,
    walls: usize,
}

impl Room {
    /// The room, or `None` for one with no source (no miner's goal to time).
    fn of(r: &CorpusRoom) -> Option<Self> {
        let source = *r.sources.first()?;
        let controller = structure_footprint(StructureType::Controller, false, false)
            .expect("a controller is an obstacle (OBSTACLE_OBJECT_TYPES)");
        let mut objects: Vec<(Tile, Footprint)> = r
            .sources
            .iter()
            .copied()
            .chain(r.minerals.iter().map(|&(_, t)| t))
            .map(|t| (t, Footprint::Blocked))
            .collect();
        objects.push((r.controller, controller));
        objects.sort_unstable_by_key(|&(t, _)| t);
        let walls = r
            .raw
            .iter()
            .filter(|&&b| b & Terrain::Wall as u8 != 0)
            .count();
        Some(Self {
            name: r.name,
            terrain: r.terrain(),
            objects,
            controller: r.controller,
            source,
            walls,
        })
    }

    fn build(&self, grid: &mut CostGrid) {
        grid.build(
            &self.terrain,
            self.objects.iter().copied(),
            movement::profile(&MOVEMENT_MMO),
        );
    }

    fn mining_goal(&self) -> Goal {
        Goal {
            tile: self.source,
            range: NEAR,
        }
    }
}

fn movement_benches(c: &mut Criterion) {
    let rooms: Vec<Room> = corpus::load().iter().filter_map(Room::of).collect();
    assert!(!rooms.is_empty(), "the corpus has rooms with a source");
    let grids: Vec<CostGrid> = rooms
        .iter()
        .map(|r| {
            let mut grid = CostGrid::default();
            r.build(&mut grid);
            grid
        })
        .collect();
    let mut field = FlowField::default();
    let mut dial = Dial::default();

    let mut g = c.benchmark_group("flow-field");
    g.bench_function("corpus-to-first-source", |b| {
        b.iter(|| {
            for (room, grid) in rooms.iter().zip(&grids) {
                black_box(field.compute(black_box(grid), room.mining_goal(), &mut dial));
            }
        });
    });
    g.bench_function("corpus-to-controller", |b| {
        b.iter(|| {
            for (room, grid) in rooms.iter().zip(&grids) {
                let goal = Goal {
                    tile: room.controller,
                    range: UPGRADE_RANGE,
                };
                black_box(field.compute(black_box(grid), goal, &mut dial));
            }
        });
    });

    // The median room by wall share, alone.
    let mut order: Vec<usize> = (0..rooms.len()).collect();
    order.sort_by_key(|&i| (rooms[i].walls, rooms[i].name));
    let median = order[order.len() / 2];
    let (room, grid) = (&rooms[median], &grids[median]);
    g.bench_function("median-room-to-first-source", |b| {
        b.iter(|| black_box(field.compute(black_box(grid), room.mining_goal(), &mut dial)));
    });
    // Every open exit on one side: the aim's tile is the side's middle and its range the room's
    // width. The side is the first of top, right, bottom, and left with an open exit, so the field
    // spreads from real goal tiles.
    let (mid, last) = (ROOM_SIZE / 2, ROOM_SIZE - 1);
    let exit = [(mid, 0), (last, mid), (mid, last), (0, mid)]
        .into_iter()
        .filter_map(|(x, y)| Tile::new(x, y))
        .map(|tile| {
            Aim::Exit(Goal {
                tile,
                range: ROOM_SIZE,
            })
        })
        .find(|&aim| field.compute(grid, aim, &mut dial) > 0)
        .expect("the median room has an open exit");
    g.bench_function("median-room-to-side-exits", |b| {
        b.iter(|| black_box(field.compute(black_box(grid), exit, &mut dial)));
    });

    // A full cache, the field asked for found last: each room's mining field, then the median's.
    let capacity = MOVEMENT_MMO.field_cache_size as usize;
    let mut cache = FieldCache::default();
    cache.set_policy(capacity, true);
    for (r, gr) in rooms
        .iter()
        .zip(&grids)
        .filter(|(r, _)| r.name != room.name)
        .take(capacity.saturating_sub(1))
    {
        cache.get(r.name, r.mining_goal(), gr, 1, 0);
    }
    let (_, built) = cache.get(room.name, room.mining_goal(), grid, 1, 0);
    assert!(built, "the median room's field is built on its first use");
    assert_eq!(cache.len(), capacity.min(rooms.len()));
    g.bench_function("cache-hit-full-cache", |b| {
        b.iter(|| {
            let (f, built) = cache.get(room.name, black_box(room.mining_goal()), grid, 1, 1);
            black_box((f.distance(room.controller), built))
        });
    });
    let (_, built) = cache.get(room.name, room.mining_goal(), grid, 1, 1);
    assert!(!built, "a hit builds nothing");
    g.finish();

    let mut g = c.benchmark_group("cost-grid");
    let mut scratch = CostGrid::default();
    g.bench_function("corpus-build", |b| {
        b.iter(|| {
            for room in &rooms {
                room.build(black_box(&mut scratch));
            }
        });
    });
    g.finish();
}

criterion_group!(benches, movement_benches);
criterion_main!(benches);
