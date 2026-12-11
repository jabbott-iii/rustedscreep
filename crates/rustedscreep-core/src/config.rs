//! Tunable thresholds and the server profiles. Every threshold lives here and is mirrored field for
//! field in `docs/TUNING.md` (CLAUDE.md); the doc-sync test below fails when the two diverge.
//!
//! - Each subsystem's thresholds are one struct ([`LoaderConfig`], [`SchedulerConfig`], ...), and a
//!   [`Config`] holds one of each.
//! - A server [`Profile`] names a [`Config`], and [`PROFILES`] is the table (ROADMAP P1 module 10).
//!   The core track has [`MMO`]; the optional tracks add `private` (PS1) and `season` (SE2) as new
//!   rows, which changes no `mmo` value.
//! - [`FIELDS`] describes every field: its runtime key, its safe range (the clamp for runtime
//!   overrides and TUNING.md's safe-range column) and whether a runtime override may change it.
//!   [`RULES`] are the constraints between two fields that a range alone cannot state.
//! - [`overrides`]: runtime overrides from the console, validated and clamped, kept in a RawMemory
//!   segment across global resets.
//!
//! The loader's values are here too, although the loader is TypeScript: it runs before the wasm is
//! instantiated, so `npm run build` prints [`LOADER_MMO`] with the `loader_config` example and injects
//! the JSON into the bundle. They cannot be overridden at runtime.

pub mod overrides;

use core::fmt;

use rustedscreep_consts::{
    CARRY_CAPACITY, CONTAINER_CAPACITY, CPU_BUCKET_MAX, CPU_TICK_LIMIT_MAX, CREEP_LIFE_TIME,
    CREEP_RANGED_ACTION_RANGE, CREEP_SPAWN_TIME, ENERGY_REGEN_TIME, INTENT_CPU_COST,
    LAB_MINERAL_CAPACITY, LAB_REACTION_AMOUNT, LINK_CAPACITY, MAX_CONSTRUCTION_SITES,
    MAX_CREEP_SIZE, MOVE_COST_PLAIN, MOVE_COST_ROAD, MOVE_COST_SWAMP, NUKE_LAND_TIME,
    NUKER_COOLDOWN, OBSERVER_RANGE, POWER_CREEP_LIFE_TIME, POWER_CREEP_MAX_LEVEL,
    POWER_SPAWN_POWER_CAPACITY, RAMPART_DECAY_AMOUNT, RAMPART_DECAY_TIME, RAMPART_HITS_MAX_RCL2,
    ROOM_SIZE, SOURCE_ENERGY_CAPACITY, TERMINAL_CAPACITY, TERMINAL_COOLDOWN, TOWER_CAPACITY,
    TOWER_FALLOFF, TOWER_POWER_ATTACK, extra, rampart_hits_max,
};

/// How the loader recovers after a trap or an aborted tick (ADR-003).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryMode {
    /// `Game.cpu.halt()` on the next tick: a global reset and a full recompile (ADR-003 option (a)).
    Halt,
    /// Re-instantiate from the cached `WebAssembly.Module` (ADR-003 option (b)), and halt after
    /// repeated failures. Off by default until `trap-test` shows it correct and cheaper.
    Reinstantiate,
}

impl RecoveryMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Halt => "halt",
            Self::Reinstantiate => "reinstantiate",
        }
    }
}

/// Loader thresholds; `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoaderConfig {
    /// Lowest bucket at which a boot (require, compile, instantiate) may start. Unit: CPU.
    pub boot_bucket_min: u32,
    /// Compile on one tick and instantiate on the next, so one tick never pays for both.
    pub boot_split_ticks: bool,
    /// Recovery after a trap or an aborted tick.
    pub recovery_mode: RecoveryMode,
    /// Incidents older than this many ticks do not count toward backoff. Unit: ticks.
    pub backoff_window_ticks: u32,
    /// Incidents within the window before the loader delays the next boot.
    pub backoff_incidents: u32,
    /// First boot delay once backoff starts; it doubles per further incident. Unit: ticks.
    pub backoff_base_ticks: u32,
    /// Cap on the boot delay, so the bot always retries without human action. Unit: ticks.
    pub backoff_max_ticks: u32,
    /// `groupInterval` passed to `Game.notify`. Unit: minutes.
    pub notify_group_minutes: u32,
    /// Most traps one `rustedscreep.trapTest(n)` console command may schedule.
    pub trap_test_max: u32,
}

/// Loader values for the official MMO.
pub const LOADER_MMO: LoaderConfig = LoaderConfig {
    // CPU_TICK_LIMIT_MAX − the free-tier limit of 20 (V35): from here every boot tick gets the full
    // tickLimit (V37). Set at the P1 gate from the MMO cold start (V149, V150; TUNING.md).
    boot_bucket_min: 480,
    boot_split_ticks: true,
    recovery_mode: RecoveryMode::Halt,
    backoff_window_ticks: 1000,
    backoff_incidents: 3,
    backoff_base_ticks: 100,
    backoff_max_ticks: 3200,
    notify_group_minutes: 60,
    trap_test_max: 20,
};

impl LoaderConfig {
    /// The values as JSON with camelCase keys, for `npm run build` to inject into the bundle.
    pub fn to_json(&self) -> String {
        format!(
            concat!(
                "{{\"bootBucketMin\":{},\"bootSplitTicks\":{},\"recoveryMode\":\"{}\",",
                "\"backoffWindowTicks\":{},\"backoffIncidents\":{},\"backoffBaseTicks\":{},",
                "\"backoffMaxTicks\":{},\"notifyGroupMinutes\":{},\"trapTestMax\":{}}}"
            ),
            self.boot_bucket_min,
            self.boot_split_ticks,
            self.recovery_mode.as_str(),
            self.backoff_window_ticks,
            self.backoff_incidents,
            self.backoff_base_ticks,
            self.backoff_max_ticks,
            self.notify_group_minutes,
            self.trap_test_max,
        )
    }
}

/// Scheduler thresholds (ROADMAP P1 module 6); `docs/TUNING.md` gives each one's rationale and safe
/// range, and `crate::scheduler::Budget::compute` states the formula they feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedulerConfig {
    /// Percent of `Game.cpu.tickLimit` that no tier may spend: it is left for work after the decide
    /// step (the act layer's calls, the flushes, the loader) and for the overshoot of the units run
    /// since the last clock sample. Unit: percent.
    pub tick_reserve_pct: u32,
    /// Lowest bucket at which the Standard tier runs. Unit: CPU.
    pub standard_bucket_min: u32,
    /// Lowest bucket at which the Optional tier runs. Unit: CPU.
    pub optional_bucket_min: u32,
    /// Bucket at which the Optional tier's cap equals `Game.cpu.limit`. Unit: CPU.
    pub bucket_target: u32,
    /// Bucket above the target raises the Optional cap by 1 CPU per this many CPU of surplus, and a
    /// bucket below it lowers the cap the same way, so the surplus (or deficit) closes over about
    /// this many ticks. Unit: ticks.
    pub surplus_spread_ticks: u32,
    /// Loops a new global (after a global reset or a re-instantiation) runs before the Optional tier
    /// may run. Unit: loops.
    pub optional_warmup_loops: u32,
    /// Most units (or steps) a time-sliced job runs between two clock samples. Unit: units.
    pub max_units_per_sample: u32,
    /// Bad clock readings (NaN, infinite or negative) in one tick after which the clock counts as
    /// broken and every tier, Critical included, stops for the rest of the tick. Unit: readings.
    pub bad_samples_to_break: u32,
    /// Most fault reports logged per window, across all jobs; further faults are counted, and the
    /// window's closing note names their jobs. Unit: reports.
    pub fault_reports_per_window: u32,
    /// Length of the fault-report window. Unit: ticks.
    pub fault_window_ticks: u32,
}

/// Scheduler values for the official MMO.
pub const SCHEDULER_MMO: SchedulerConfig = SchedulerConfig {
    tick_reserve_pct: 10,
    standard_bucket_min: 2000,
    optional_bucket_min: 3000,
    bucket_target: 9000,
    surplus_spread_ticks: 100,
    optional_warmup_loops: 1,
    max_units_per_sample: 16,
    bad_samples_to_break: 2,
    fault_reports_per_window: 10,
    fault_window_ticks: 100,
};

/// Profiler settings (ROADMAP P1 module 8), used only by a build with rustedscreep-wasm's `profiler`
/// feature; `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfilerConfig {
    /// Loops per statistics window; a global's first loop is kept apart. Unit: loops.
    pub window_loops: u32,
    /// Closed windows kept in the heap and written to the stats segment, the oldest dropped first.
    /// Unit: windows.
    pub history_windows: u32,
    /// The RawMemory segment the statistics are written to when a window closes (0 to 99,
    /// `rustedscreep_consts::extra::MEMORY_SEGMENT_COUNT`). Unit: segment id.
    pub stats_segment: u8,
}

/// Profiler values for the official MMO.
pub const PROFILER_MMO: ProfilerConfig = ProfilerConfig {
    window_loops: 1000,
    history_windows: 8,
    stats_segment: 99,
};

/// Segment manager settings (ROADMAP P1 module 9); `docs/TUNING.md` gives each one's rationale and
/// safe range. Writes and loads run only while the Standard tier does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PersistConfig {
    /// Most segments the manager keeps active at once with `setActiveSegments`; the rest of the
    /// wanted loads follow as these complete. Unit: segments.
    pub max_active_segments: u8,
    /// Ticks a requested segment may be missing after its activation tick before the load fails and
    /// its owner rebuilds. Unit: ticks.
    pub load_retries: u8,
    /// Most segments written per tick. Unit: segments.
    pub max_writes_per_tick: u8,
    /// The segment the self-test (`rustedscreep.persistTest()`) writes and reads back (0 to 99,
    /// `rustedscreep_consts::extra::MEMORY_SEGMENT_COUNT`). Unit: segment id.
    pub self_test_segment: u8,
    /// The segment that keeps the runtime config overrides across global resets ([`overrides`];
    /// 0 to 99). Unit: segment id.
    pub config_segment: u8,
    /// The segment that keeps the planner's record across global resets: each owned room's plan
    /// anchor and adopted containers and links (`planner::record`, ADR-027; 0 to 99). Unit:
    /// segment id.
    pub planner_segment: u8,
    /// The segment that keeps the controller signer's record across global resets: per room the
    /// sign it showed, when it was seen, its controller's tile, the seen towers, and the signers
    /// lost there (`signing::Book`, ADR-030; 0 to 99). Unit: segment id.
    pub sign_segment: u8,
    /// The segment that keeps the atlas across global resets: per room near a home what the bot
    /// last saw of it (`expansion::Atlas`, ADR-039; 0 to 99). Unit: segment id.
    pub atlas_segment: u8,
    /// The segment that keeps the ally list across global resets: the players offense never
    /// targets (`offense::Allies`, ADR-054; 0 to 99). Unit: segment id.
    pub allies_segment: u8,
    /// The segment that keeps the siege breakers' last sortie reports across global resets: each
    /// one's cost, damage dealt, and the body solver's predictions next to what happened
    /// (`offense::telemetry`, ADR-066; 0 to 99). Unit: segment id.
    pub telemetry_segment: u8,
}

/// Segment manager values for the official MMO.
pub const PERSIST_MMO: PersistConfig = PersistConfig {
    max_active_segments: 8,
    load_retries: 3,
    max_writes_per_tick: 2,
    self_test_segment: 98,
    config_segment: 97,
    planner_segment: 96,
    sign_segment: 95,
    atlas_segment: 94,
    allies_segment: 93,
    telemetry_segment: 92,
};

/// How much the bot logs, least verbose first. rustedscreep-wasm maps it to `log::LevelFilter`
/// (`log` with a minimal logger, ADR-014). It starts at warn, with no "error" or "off": faults, failed JS calls
/// and refused records are warnings, and they always print (the rate limits bound them).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    Warn,
    Info,
    Debug,
    Trace,
}

impl LogLevel {
    pub const ALL: [Self; 4] = [Self::Warn, Self::Info, Self::Debug, Self::Trace];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Warn => "warn",
            Self::Info => "info",
            Self::Debug => "debug",
            Self::Trace => "trace",
        }
    }

    /// The level named `text` (lowercase, as [`Self::as_str`] prints it).
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.as_str() == text)
    }
}

/// Logging settings (ROADMAP P1 module 10); `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogConfig {
    /// The most verbose level printed. Unit: level.
    pub level: LogLevel,
    /// The skipped-object log (`crate::snapshot::SkipLog`) prints at most one line per this many
    /// ticks, with the counts since the line before. Unit: ticks.
    pub skip_window_ticks: u32,
    /// Findings of the constants self-check (P1.11) printed one per line when it completes, once per
    /// global; the rest are counted in its summary line. Unit: lines.
    pub consts_findings: u32,
}

/// Logging values for the official MMO.
pub const LOG_MMO: LogConfig = LogConfig {
    level: LogLevel::Info,
    skip_window_ticks: 100,
    consts_findings: 20,
};

/// Cache toggles. Each one off replaces its cache with a read every tick; all off is the naive
/// baseline that measures what the caches save (ROADMAP evidence conventions). Only a runtime
/// override turns one off (every profile keeps them on), and the bot removes such overrides itself
/// after `naive_max_ticks` or below `naive_stop_bucket` (ADR-022, [`overrides::Store::naive_tick`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheConfig {
    /// Keep each structure's type and position from the tick it is first seen (P1.5); off, the
    /// snapshot reads both every tick. Unit: flag.
    pub structure_static: bool,
    /// Keep each room's terrain, scanned objects and cost grid (P2.1); off, the movement glue reads
    /// the terrain and scans the room every tick, and the grid is rebuilt every tick. Unit: flag.
    pub movement_grid: bool,
    /// Keep flow fields between requests (P2.1); off, every request builds its field again and
    /// nothing is kept. Unit: flag.
    pub flow_fields: bool,
    /// Longest naive span (ADR-022): after this many ticks with a cache override off, counted from
    /// the span's first loop, the bot removes those overrides itself. 1000 is one profiler window
    /// (`ProfilerConfig::window_loops`), so a span set on a window's last tick fills the next
    /// window exactly. Unit: ticks. Safe range 1 to 10000.
    pub naive_max_ticks: u32,
    /// The bucket below which a naive span ends at once (ADR-022). At the free tier's 20 CPU the
    /// surplus formula turns Optional off at `bucket_target` − limit × `surplus_spread_ticks` (7000
    /// with `SCHEDULER_MMO`), so 8000 ends a span while Optional work still runs (the config test
    /// checks it); a lower override lets a span run on with Optional off. Unit: CPU. Safe range 0 to
    /// `CPU_BUCKET_MAX` (10000).
    pub naive_stop_bucket: u32,
}

impl CacheConfig {
    /// Whether any cache is off: the tick runs (part of) the naive baseline.
    #[inline]
    pub fn naive(&self) -> bool {
        !(self.structure_static && self.movement_grid && self.flow_fields)
    }
}

/// Cache toggles for the official MMO: every cache on; a naive span lasts one profiler window at
/// most and ends below bucket 8000.
pub const CACHE_MMO: CacheConfig = CacheConfig {
    structure_static: true,
    movement_grid: true,
    flow_fields: true,
    naive_max_ticks: 1000,
    naive_stop_bucket: 8000,
};

/// Movement thresholds (ROADMAP P2, movement); `docs/TUNING.md` gives each one's rationale and safe
/// range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MovementConfig {
    /// Cost of stepping onto a road (a road on a wall tile included). Unit: cost per tile.
    pub road_cost: u8,
    /// Cost of stepping onto plain terrain. Unit: cost per tile.
    pub plain_cost: u8,
    /// Cost of stepping onto swamp terrain. Unit: cost per tile.
    pub swamp_cost: u8,
    /// A room with own creeps that is owned or had a move request within this many ticks has its
    /// objects scanned again this long after the last scan. Unit: ticks.
    pub scan_interval_ticks: u32,
    /// Earliest rescan after the last one when a move failed into a tile with no creep on it (the
    /// grid may be missing an object). Unit: ticks.
    pub rescan_min_ticks: u32,
    /// Most flow fields kept; the least recently used goes first. Unit: fields.
    pub field_cache_size: u32,
    /// A field unused for more than this many ticks is dropped, and so is a room no own creep has been
    /// in for longer. Unit: ticks.
    pub field_idle_ticks: u32,
    /// Failed moves in a row (or ticks the traffic manager kept a mover in place) before the creep
    /// searches a detour around the creeps in its way. Unit: ticks.
    pub stuck_ticks: u8,
    /// Most entries one detour search may pop before it gives up. Unit: entries.
    pub detour_max_pops: u32,
    /// How deep the traffic manager may push a chain of creeps out of a mover's way. Unit: creeps.
    pub shove_depth: u8,
    /// Most tiles one mover's chain search may try to claim. Unit: claims.
    pub shove_claims: u32,
    /// A creep whose move the game refused (no active MOVE part) is held as fixed this long before
    /// it is asked to move again. Unit: ticks.
    pub immobile_retry_ticks: u32,
    /// A tile moves kept failing into with no creep seen on it stays blocked this long. Unit: ticks.
    pub suspect_ticks: u32,
    /// Most nodes one inter-room route search (PathFinder's `maxOps`, V163) may expand before it
    /// gives up. Unit: ops.
    pub route_max_ops: u32,
    /// Most rooms one route search may enter (PathFinder's `maxRooms`; rooms its callback blocks do
    /// not count, V165). Unit: rooms.
    pub route_max_rooms: u8,
    /// A cached route exit is searched again this long after it was found, and a room a creep could
    /// not cross into is held closed this long. Unit: ticks.
    pub route_ttl_ticks: u32,
    /// A creep whose route search found nothing (or whose found exit it cannot reach) does not
    /// search again for the same target from the same room for this long. Unit: ticks.
    pub route_retry_ticks: u32,
    /// Most routes kept whole (each a search's room visits and exits, shared by creeps in its origin
    /// room); the least recently used goes first. Unit: routes.
    pub route_cache_size: u32,
}

/// Movement values for the official MMO. Uses: MOVE_COST_ROAD, MOVE_COST_PLAIN, MOVE_COST_SWAMP
/// (the engine's fatigue rates per tile, V54, V154), which the config test checks fit a `u8`.
pub const MOVEMENT_MMO: MovementConfig = MovementConfig {
    road_cost: MOVE_COST_ROAD as u8,
    plain_cost: MOVE_COST_PLAIN as u8,
    swamp_cost: MOVE_COST_SWAMP as u8,
    scan_interval_ticks: 50,
    rescan_min_ticks: 10,
    field_cache_size: 32,
    field_idle_ticks: 300,
    stuck_ticks: 2,
    detour_max_pops: 5000,
    shove_depth: 2,
    shove_claims: 256,
    immobile_retry_ticks: 50,
    suspect_ticks: 10,
    route_max_ops: 4000,
    route_max_rooms: 16,
    route_ttl_ticks: CREEP_LIFE_TIME,
    route_retry_ticks: 100,
    route_cache_size: 64,
};

/// Spawn queue thresholds (ROADMAP P2's minimal spawn path, P5's global queue); `docs/TUNING.md`
/// gives the rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpawnConfig {
    /// A spawn whose `spawnCreep` call the game refused (or that threw) takes no order for this
    /// long, so another spawn of its room can take the request. Unit: ticks.
    pub hold_ticks: u32,
    /// A request whose home is an owned room with no own spawn is served by a room with one at most
    /// this far away (`spawning::room_distance`, the larger of the two room-coordinate differences)
    /// whose capacity fits its body: the nearest that starts the tick full with a ready spawn while
    /// the Standard tier runs, else the nearest, where it waits. 0: no room spawns for another
    /// (P5.1). Default 3: a helped creep's best walk, `ROOM_SIZE` ticks a room, stays within a
    /// tenth of `CREEP_LIFE_TIME`; safe range 0 to 10. Unit: rooms.
    pub help_range: u32,
    /// Replace creeps that hold a post before they die (P5.2, `spawning::lead`): the miners, the
    /// haulers and the upgraders count a creep whose `ticksToLive` is within its successor's spawn
    /// time, walk and `replace_margin_ticks` as due and ask for the successor while it still works
    /// (the opening's workers, a pool, are not replaced early: measured, TUNING). Off, a job asks
    /// only once the creep is gone, and each handover leaves the post empty for the successor's
    /// spawn time and walk. Unit: flag.
    pub replace: bool,
    /// What a replacement's lead adds to the successor's spawn time and walk (P5.2): the ticks its
    /// order may wait for energy or a spawn, where the spawn puts the creep, and a miner's
    /// successor's step around the held mining tile (the walk itself is an upper bound on the
    /// plan's way, `economy::sizing::walk_ticks_max`). The successor's
    /// early ticks cost this much of its life (20 of `CREEP_LIFE_TIME`, 1.3% of a body); an order
    /// that waits longer leaves the post empty for the rest. The lead stays at most half a life
    /// whatever this is. Default 20; safe range 0 to 300. Unit: ticks.
    pub replace_margin_ticks: u32,
    /// While a room's spawn queue waits for energy (P5.3, `Spawner::waits_for_energy`), bring it
    /// the energy that lies in the room's stores: its workers fill the spawns and extensions even
    /// while haulers fill, taking from piles and containers, and while the spawns have more room
    /// than the haulers hold, an empty hauler with too little at its own mining tile for a load
    /// takes one from a mining tile no hauler takes from or from the controller container (never
    /// storing that load back). Off, the queue waits for what the haulers bring from their sources.
    /// Unit: flag.
    pub refill_from_stores: bool,
}

/// Spawn queue values for the official MMO.
pub const SPAWN_MMO: SpawnConfig = SpawnConfig {
    hold_ticks: 20,
    help_range: 3,
    replace: true,
    replace_margin_ticks: 20,
    refill_from_stores: true,
};

/// RCL1–3 opening thresholds (ROADMAP P2.4): worker counts, recovery, scavenging, the downgrade
/// guard and the stall watchdog; `docs/TUNING.md` gives the rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpeningConfig {
    /// Most workers per owned room, whatever its sources could keep busy: each costs about one
    /// work intent and one move a tick. Unit: creeps.
    pub max_workers: u32,
    /// Fewer workers than this that can work and new ones spawn with the energy the room holds,
    /// not its full capacity; the recovery after a zero-creep room ends at this count. At most
    /// `max_workers`. Unit: creeps.
    pub min_workers: u32,
    /// A worker request that waited this long, with no new worker, for the room to hold its
    /// full-capacity body caps the room's bodies at the most energy it held meanwhile, until the
    /// room is seen full. Unit: ticks.
    pub wait_ticks: u32,
    /// The least energy in a pile, tombstone, ruin or container that a gathering worker fetches
    /// (less when its store needs less). Unit: energy.
    pub scavenge_min: u32,
    /// Below this `ticksToDowngrade` one worker upgrades before building and upgrading by the
    /// others, until its store is empty; the guard ends `CONTROLLER_DOWNGRADE_RESTORE` above it.
    /// Unit: ticks.
    pub downgrade_guard_ticks: u32,
    /// Workers that upgrade while others build, once filling the spawns is covered; none while
    /// the room's upgraders take the controller's energy (P3.4). Unit: creeps.
    pub min_upgraders: u32,
    /// A room whose controller progress, sources' energy (harvesting) and construction progress all
    /// stood still this long while it had workers is reported and planned again. Unit: ticks.
    pub stall_ticks: u32,
    /// Places extension sites as the level allows (ADR-020's interim pattern) in the Optional
    /// tier, in a room the interim placement serves (`PlannerConfig::enabled` off, or a room with
    /// no valid plan). A room with a ready plan places its extensions from the plan whatever this
    /// says (P4.3, ADR-026). Off, such a room builds only sites placed by hand.
    pub place_extensions: bool,
    /// The worker solver (P3.6, `economy::sizing::worker_plan`) takes the fewest workers among the
    /// bodies whose value (energy put to use over a creep life, net of their bodies) is within this
    /// share of the room's yield and build work of the best one. Unit: percent.
    pub body_slack_pct: u32,
}

/// Opening values for the official MMO.
pub const OPENING_MMO: OpeningConfig = OpeningConfig {
    max_workers: 20,
    min_workers: 2,
    wait_ticks: 300,
    scavenge_min: 50,
    downgrade_guard_ticks: 4000,
    min_upgraders: 1,
    stall_ticks: 1500,
    place_extensions: true,
    body_slack_pct: 2,
};

/// Static mining switches (ROADMAP P3.1, ADR-023) and the P3 gate's harvest target;
/// `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MiningConfig {
    /// Requests a static miner for each source of an owned room whose capacity pays for one that
    /// drains it (`economy::mining`). Off, no new miner is requested; live ones keep mining.
    pub enabled: bool,
    /// Places a container site on each source's mining tile (ADR-023) in the Optional tier, once
    /// the room's capacity pays for the source's miner. Off, miners drop their energy on a pile
    /// unless a container is there already.
    pub place_containers: bool,
    /// The P3 gate's harvest-efficiency target: per source, the energy harvested in each
    /// regeneration cycle against its capacity, averaged over the cycles of one miner life
    /// (`CREEP_LIFE_TIME / ENERGY_REGEN_TIME`). The gate reads it (TEST_PLAN §8); no tick does, so
    /// it has no runtime key. Unit: percent.
    pub harvest_efficiency_pct: u32,
}

/// Mining values for the official MMO.
pub const MINING_MMO: MiningConfig = MiningConfig {
    enabled: true,
    place_containers: true,
    harvest_efficiency_pct: 95,
};

/// The link network's switches and send threshold (ROADMAP P3.2, ADR-024); `docs/TUNING.md` gives
/// each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkConfig {
    /// Runs the network (`economy::mining`): a miner beside a built source link gets a CARRY part
    /// and transfers its harvest into the link, and source links send to the controller link. Off,
    /// new miners have no CARRY, no miner transfers and no link sends; workers still take from the
    /// controller link.
    pub enabled: bool,
    /// Places link sites (ADR-024) in the Optional tier from the level that allows links: the
    /// controller link, then a source link beside each mining tile, farthest source first. Off,
    /// the network runs only links that are there already.
    pub place_links: bool,
    /// The most source links the bot places, farthest source from the spawn first; the other
    /// sources keep their containers, which feed the spawn and the extensions, until P4's storage
    /// link. Links placed by hand run whatever this says. Unit: links.
    pub source_links: u32,
    /// A source link sends once it can move at least this much to the controller link: its energy
    /// and the controller link's room both reach it. Unit: energy.
    pub send_min: u32,
    /// A source link whose `transferEnergy` call the game refused (or that threw) sends no more for
    /// this long: every check the game makes is modeled (V216), so a refusal means something the
    /// bot cannot see, and the hold keeps it (and its log line) from repeating every tick.
    /// Unit: ticks.
    pub hold_ticks: u32,
}

/// Link values for the official MMO.
pub const LINK_MMO: LinkConfig = LinkConfig {
    enabled: true,
    place_links: true,
    source_links: 1,
    send_min: LINK_CAPACITY / 4,
    hold_ticks: 20,
};

/// Repairs (ROADMAP P3.5): the workers repair the containers on the mining plan's tiles, the only
/// decaying structures the bot builds before P4 (V214); containers elsewhere are never repaired
/// (the user's choice, 2026-11-16). `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RepairConfig {
    /// Lets the opening's workers repair the containers on their room's mining tiles
    /// (`economy::Opening`, in the Standard tier after filling, the downgrade guard and
    /// `opening.min_upgraders`, before building). Off, no container is repaired, and an owned
    /// room's container lasts about 24550 ticks (V214).
    pub enabled: bool,
    /// A container is repaired once its hits fall below this share of its `hitsMax`
    /// (`CONTAINER_HITS`, V223), and then up to full, by one worker at a time that is already
    /// within repair range of it. Unit: percent.
    pub start_pct: u32,
    /// Below this share of its `hitsMax` a container under repair also takes a worker that must walk
    /// to it (the nearest with energy); above it only a worker already within repair range repairs
    /// it, which at an unlinked source costs no walk (its gatherers take their loads there). At most
    /// `start_pct`. Unit: percent.
    pub walk_pct: u32,
}

/// Repair values for the official MMO.
pub const REPAIR_MMO: RepairConfig = RepairConfig {
    enabled: true,
    start_pct: 80,
    walk_pct: 50,
};

/// Haulers (ROADMAP P3.3, ADR-025): creeps that carry a mined source's energy from its mining tile
/// to the spawns and extensions, then to the controller container. `docs/TUNING.md` gives each
/// one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HaulingConfig {
    /// Requests haulers for each mined source that sends no energy through a link, once the
    /// room's controller container stands (`economy::hauling`). Off, no new hauler is requested;
    /// live ones keep hauling, and the opening's workers carry once none is left.
    pub enabled: bool,
    /// Places the controller container's site (ADR-025) in the Optional tier, after the mining
    /// tiles' containers, once a source's miner is paid for, the room is at `container_level` and
    /// haulers are on. Off, haulers start only once a container stands within upgrading range of
    /// the controller (placed by hand).
    pub place_container: bool,
    /// The controller level from which the controller container's site is placed: below it the
    /// room's energy goes to its level's extensions and the mining tiles' containers first.
    /// Unit: level.
    pub container_level: u32,
    /// The most haulers one source gets, besides those due for replacement (P5.2: a due hauler no
    /// longer counts, so its successor is ordered while it still hauls): past it the source's
    /// container fills and its overflow piles, so the cap bounds the spawn time a long trip at a
    /// low capacity can take. Unit: creeps.
    pub max_per_source: u32,
    /// Spare carrying the sizing adds on top of the source's yield over a hauler's round, which is
    /// a lower bound (a walk can take a tick more per tile with rounding, and traffic). Unit:
    /// percent.
    pub margin_pct: u32,
    /// A tower is filled (by haulers, or by the opening's workers where they fill) once its spawns
    /// and extensions are full and the tower has at least this much room, so no trip is made for a
    /// shot or two (P7.2). Unit: energy.
    pub tower_refill_min: u32,
    /// The least energy a stray (a pile off the mining tiles, a tombstone or a ruin, ADR-067) must
    /// still hold when a gathering hauler reaches it for the hauler to go for it first (less when
    /// its store needs less). A pile loses `ceil(amount / ENERGY_DECAY)` a tick on the way. Unit:
    /// energy.
    pub stray_min: u32,
    /// How long after an armed hostile was last seen in a room its haulers fetch no stray
    /// (ADR-067): one that steps over the room's edge and back would otherwise turn them toward a
    /// stray and back every tick. Unit: ticks.
    pub stray_wait_ticks: u32,
}

/// Hauling values for the official MMO.
pub const HAULING_MMO: HaulingConfig = HaulingConfig {
    enabled: true,
    place_container: true,
    container_level: 3,
    max_per_source: 4,
    margin_pct: 0,
    tower_refill_min: 200,
    stray_min: 50,
    stray_wait_ticks: 20,
};

/// Upgraders (ROADMAP P3.4): WORK-heavy creeps at posts next to the controller container and the
/// controller links, sized to the energy that reaches the controller. `docs/TUNING.md` gives each
/// one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpgradingConfig {
    /// Requests upgraders for a room whose controller container or controller link stands and gets
    /// a source's energy (hauled or sent), sized to that energy less every other creep's body
    /// (`economy::upgrading`); the opening's workers then size no worker for those sources. Off, no
    /// new upgrader is requested; live ones keep upgrading, and the workers upgrade again.
    pub enabled: bool,
    /// Posts next to the first fed store (the controller container while a counted source is
    /// hauled) that no upgrader takes, the ones nearest the spawn: room for the haulers that unload
    /// into the container and the workers that take from it. An upgrader at its post is never
    /// shoved off it. Unit: tiles.
    pub free_tiles: u32,
    /// The most WORK parts a worker gets while upgraders take the controller's energy: the room's
    /// workers then only build, repair and fill, their body is solved within it (P3.6), and their
    /// bodies come out of the upgraders' budget. One repeat of the former 1:1:1 pattern held one
    /// WORK part. Unit: WORK parts.
    pub worker_repeats: u32,
    /// A room's miner, or hauler, counts toward the upgraders' budget for this long after the room
    /// last had one (spawning ones count): with `spawn.replace` off (P5.2), or a replacement whose
    /// order waits until the creep is gone, the replacement shows only from the tick after its
    /// order, so without it each death would hand the controller's energy back to the workers for
    /// a tick or more and rebuild both plans. Unit: ticks.
    pub crew_grace_ticks: u32,
}

/// Upgrading values for the official MMO.
pub const UPGRADING_MMO: UpgradingConfig = UpgradingConfig {
    enabled: true,
    free_tiles: 2,
    worker_repeats: 2,
    crew_grace_ticks: MAX_CREEP_SIZE * CREEP_SPAWN_TIME,
};

/// The base planner (ROADMAP P4.3, ADR-007, ADR-026): each owned room with a spawn is planned once a
/// global by `planner::flood` (Optional, a phase a step) and its sites are placed from the plan.
/// `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlannerConfig {
    /// Plans each owned room with a spawn and places its sites from the plan
    /// (`planner::build`): the plan's spawns, extensions and roads, and the containers and links
    /// `economy::mining` asks for, on the plan's tiles. Off, the interim placement of ADR-020 and
    /// ADR-023 to ADR-025 runs as before; on, it waits for the room's plan and runs only for a room
    /// that has none.
    pub enabled: bool,
    /// Destroys an own structure that stands off the plan where a planned structure due at the
    /// room's level and placed by the bot needs its tile, or that cuts one off from the plan's
    /// first spawn (ADR-026): one at a time per room, never a spawn, never with a hostile creep in
    /// the room. A due road counts too (ADR-026's amendment, 2026-11-18), but clears only an
    /// off-plan extension (never a link, tower, storage or late structure, whose store or service a
    /// destroy would lose). Off, such a planned structure waits.
    pub replace: bool,
    /// Places the storage and the hub link (nothing uses them before P5 and P6; the user's choice,
    /// 2026-11-18). Like every gate here, off it also leaves out the plan's roads that serve only
    /// what it gates (`planner::layout::RoadNeed`).
    pub storage: bool,
    /// Places the towers (filled and fired since P7.2).
    pub towers: bool,
    /// Places the ramparts (when ramparts are built is P7's, ADR-007; on since P7.3, ADR-032, whose
    /// workers keep them at [`UpkeepConfig::rampart_permille`] of their level's hits).
    pub ramparts: bool,
    /// Places the nuker in every room at RCL8, whether offense is on or not. Off, it is placed only
    /// in a room that wants one (P10.7, ADR-059, `offense::nukes::Nukes::wants_nuker`): a nuker
    /// stands there, or the room is at RCL8 with a terminal while offense is on.
    pub late: bool,
    /// Places the observer (at RCL8, the only level that allows one), which the atlas's observer
    /// loop uses (P8.1, ADR-039). Split from [`Self::late`].
    pub observer: bool,
    /// Places the terminal, the extractor and the mineral container (from RCL6, the level that
    /// allows the first two, V393), which mineral mining uses (P9.1, ADR-044: the terminal is
    /// where the minerals go). Split from [`Self::late`].
    pub minerals: bool,
    /// Places the labs (3 at RCL6, 6 at RCL7, 10 at RCL8, `CONTROLLER_STRUCTURES`), which lab
    /// reactions use (P9.2, ADR-045), but only in a room that wants them: one where an own lab
    /// stands, or whose terminal holds a target's next step (`economy::labs::pick`), which takes
    /// at least `LabsConfig::batch_min` of every base mineral in the target's chain, not only the
    /// two reagents of its first step: X, H, O, and one of Z, L, K, or U for the cheapest targets
    /// (`economy::labs::Labs::wants_labs`; the user's choice, ADR-045: build the labs once
    /// reagents are on hand). Split from [`Self::late`].
    pub labs: bool,
    /// Places the factory (1 from RCL7, `CONTROLLER_STRUCTURES`), which compresses a room's
    /// surplus minerals into bars (P9.3, ADR-046), but only in a room that wants it: one where an
    /// own factory stands, or whose terminal holds a batch of a mineral above
    /// [`FactoryConfig::mineral_keep`] with its bars under [`FactoryConfig::bar_max`]
    /// (`economy::factory::Factories::wants_factory`; the user's choice, ADR-046: build the
    /// factory once it has work). Split from [`Self::late`].
    pub factory: bool,
    /// Places the power spawn (1 at RCL8, `CONTROLLER_STRUCTURES`), which processes the power a
    /// room's terminal holds into the account's global power level (P9.6, ADR-049), but only in
    /// a room that wants it: one where an own power spawn stands, or whose terminal holds at
    /// least [`PowerConfig::build_min`] power (`economy::power::Powers::wants_power`; the user's
    /// choice, ADR-049: build the power spawn once it has work). Split from [`Self::late`].
    pub power: bool,
    /// The most own construction sites a room may hold before the placement waits: one site a
    /// tick goes out, first the economy's containers and links on the plan's tiles (ADR-023 to
    /// ADR-025's timing), then the plan's items by type (spawns, extensions, ... roads). Unit:
    /// sites.
    pub max_sites: u32,
    /// How long a room whose placement found nothing to do waits before it looks again when
    /// nothing it watches changed (the level, the room's structures, sites and containers, the
    /// number of footprints in movement's last scan of it). It also bounds three holds: the
    /// room's destroys after an `ERR_BUSY`, a type refused with `ERR_RCL_NOT_ENOUGH` (or until
    /// the level changes), and a destroy's replacement that never gets its site. Unit: ticks.
    pub verify_ticks: u32,
    /// The distance-transform value (over open, not-kept-clear ground) a hub needs in a fresh room
    /// (`planner::flood`). Unit: tiles (Chebyshev).
    pub hub_clearance: u8,
    /// The extra steps the fill counts to a slot within ranged reach of ground no rampart can close
    /// off (`planner::flood`). Unit: steps along the road network.
    pub exposed_penalty: u8,
}

/// Planner values for the official MMO.
pub const PLANNER_MMO: PlannerConfig = PlannerConfig {
    enabled: true,
    replace: true,
    storage: false,
    towers: true,
    ramparts: true,
    late: false,
    observer: true,
    minerals: true,
    labs: true,
    factory: true,
    power: true,
    max_sites: 10,
    verify_ticks: 500,
    hub_clearance: 3,
    exposed_penalty: 8,
};

/// Remote mining (ROADMAP P6): the prices of the profit model (`economy::remote_profit`) and its
/// choice of a plan for a room (`economy::best_plan`), and the remote manager's limits (P6.2,
/// ADR-029, `economy::Remotes`). `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemoteConfig {
    /// Runs remote mining: the scouts, the choice of remote rooms and their creeps' requests. Off,
    /// no remote creep is requested, and the ones alive keep working until they die.
    pub enabled: bool,
    /// The most remote rooms one home mines at once. Unit: rooms.
    pub max_rooms: u32,
    /// The least controller level a home mines remote rooms at. Unit: RCL.
    pub min_level: u32,
    /// The most of each of the home's spawns' time its remote rooms' creeps may take, by the
    /// profit model's spawn ticks over a creep life. Unit: per mille of a spawn's time.
    pub spawn_permille: u32,
    /// The most own construction sites one remote room holds before its placement waits (one site
    /// a tick goes out: the containers, then the roads). Unit: sites.
    pub max_sites: u32,
    /// A remote miner repairs its container below this share of `CONTAINER_HITS`. Unit: percent.
    pub container_repair_pct: u32,
    /// The snapshot reads a remote room's roads (for their hits) every this many ticks, on the
    /// ticks divisible by it. Unit: ticks.
    pub road_read_ticks: u32,
    /// A candidate room seen longer ago than this, and not mined, is scouted again when the home
    /// wants another remote room. Unit: ticks.
    pub rescout_ticks: u32,
    /// A mined room where armed hostile creeps are seen has its creeps wait in the home this long
    /// after the last sight of them (P6.3; P7's defenders may end it sooner). Unit: ticks.
    pub evacuate_ticks: u32,
    /// An abandoned room is not chosen again for this long (P6.3), and the threats that abandon a
    /// room are counted within it. Unit: ticks.
    pub abandon_ticks: u32,
    /// This many threats within `abandon_ticks` abandon a room (P6.3). Unit: threats.
    pub contest_threats: u32,
    /// The window over which a mined room's delivered energy is set against its creeps' bodies
    /// (P6.3); a window that delivered less abandons the room, but not a room's first window in a
    /// global. Unit: ticks.
    pub audit_ticks: u32,
    /// The bot's own CPU for each remote creep each tick it is alive (its share of the snapshot,
    /// the decisions and the act step's calls), on top of `INTENT_CPU_COST` for each billed intent.
    /// Unit: µCPU (millionths of a CPU).
    pub creep_ucpu: u32,
    /// The ticks a remote's one-time builds (a container not standing yet, the road tiles not
    /// built yet) are spread over: what a remote is expected to be held. A longer horizon favors
    /// roads. Unit: ticks.
    pub horizon_ticks: u32,
    /// The best plan for a room is the one with the least CPU among those whose net energy is
    /// within this share of the best plan's gross yield of the best net (the model's walks are
    /// lower bounds). Unit: percent.
    pub slack_pct: u32,
}

/// Remote mining values for the official MMO.
pub const REMOTE_MMO: RemoteConfig = RemoteConfig {
    enabled: true,
    max_rooms: 2,
    min_level: 3,
    spawn_permille: 400,
    max_sites: 5,
    container_repair_pct: 80,
    road_read_ticks: 5,
    rescout_ticks: 20_000,
    evacuate_ticks: 1500,
    abandon_ticks: 20_000,
    contest_threats: 3,
    audit_ticks: 3000,
    creep_ucpu: 10_000,
    horizon_ticks: 30_000,
    slack_pct: 2,
};

/// The controller signer (ADR-030, `signing::Signing`): one cheap creep for the whole bot that signs
/// every controller it can reach with `signing::SIGN_TEXT`. `docs/TUNING.md` gives each one's
/// rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignConfig {
    /// Runs the signer: its requests, its trips and its signs. Off, no signer is requested, and one
    /// alive stands where it is until it dies.
    pub enabled: bool,
    /// The least controller level a home has before it sends signers: the opening's energy goes to
    /// the economy first (remote mining starts at the same level, `remote.min_level`). Unit: RCL.
    pub min_level: u32,
    /// The farthest a candidate room lies from a home, in rooms (the larger of the two room
    /// coordinate differences). The default, `CREEP_LIFE_TIME / (ROOM_SIZE - 1) + 1`, is the most
    /// rooms a straight walk crosses in one life; the route's length is the real bound. Unit: rooms.
    pub max_distance: u32,
    /// A room seen with the text is looked at again after this long, for a sign another player
    /// replaced. Unit: ticks.
    pub recheck_ticks: u32,
    /// A room given up on (no route, no body that survives its towers, the server's own sign, too
    /// many signers lost or signs answered, `max_overwrites`) is tried again after this long.
    /// Unit: ticks.
    pub retry_ticks: u32,
    /// Signers lost in one room before it waits `retry_ticks`. Unit: creeps.
    pub max_deaths: u32,
    /// Times the owner of one room answered the signer while it was there (a sign that did not
    /// show on the next read, or the text replaced between two reads in a row) before the room
    /// waits `retry_ticks`. A sign found replaced on a later visit is written over and starts the
    /// count over. Unit: signs.
    pub max_overwrites: u32,
    /// Added to the modeled tower damage before a body is sized for a towered room. Unit: percent.
    pub damage_margin_pct: u32,
    /// Ticks of life a trip must leave spare by the walk's estimate. Unit: ticks.
    pub life_margin_ticks: u32,
    /// PathFinder's `maxOps` for a trip's route search (V163). Unit: ops.
    pub route_max_ops: u32,
    /// PathFinder's `maxRooms` for a trip's route search (at most 64, V163). Unit: rooms.
    pub route_max_rooms: u32,
    /// The record is written at most once per this many ticks while it has changes. Unit: ticks.
    pub save_ticks: u32,
}

/// Signer values for the official MMO.
pub const SIGN_MMO: SignConfig = SignConfig {
    enabled: true,
    min_level: 3,
    max_distance: CREEP_LIFE_TIME / (ROOM_SIZE as u32 - 1) + 1,
    recheck_ticks: 100_000,
    retry_ticks: 100_000,
    max_deaths: 2,
    max_overwrites: 2,
    damage_margin_pct: 25,
    life_margin_ticks: 50,
    route_max_ops: 10_000,
    route_max_rooms: 64,
    save_ticks: 100,
};

/// Scouting (ROADMAP P8.1, ADR-039, `expansion::Scouting`): the atlas's reads, the explorer, and
/// the observers. `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScoutConfig {
    /// Runs scouting: the atlas's reads, the explorer, and the observers. Off, nothing is read, no
    /// explorer is requested (one alive stands where it is until it dies), and no observer looks.
    pub enabled: bool,
    /// Runs the observer loop (each own observer looks at the stalest due room in range). Off, the
    /// reads and the explorer go on.
    pub observers: bool,
    /// The least controller level a home has before its rooms are scouted (remote mining and the
    /// signer start at the same level). Unit: RCL.
    pub min_level: u32,
    /// The farthest a scouted room lies from a home, by the larger of the two room-coordinate
    /// differences. The default is `OBSERVER_RANGE`, so the explorer and an observer cover one
    /// square (the user's choice). Unit: rooms.
    pub max_distance: u32,
    /// A room's record is due again this long after it was read (or marked unreachable). Unit:
    /// ticks.
    pub refresh_ticks: u32,
    /// The most visible rooms the snapshot reads for the atlas in one tick. Unit: rooms.
    pub max_reads: u32,
    /// Ticks of life a trip must leave spare by the walk's estimate. Unit: ticks.
    pub life_margin_ticks: u32,
    /// PathFinder's `maxOps` for a trip's route search (V163). Unit: ops.
    pub route_max_ops: u32,
    /// PathFinder's `maxRooms` for a trip's route search (at most 64, V163). Unit: rooms.
    pub route_max_rooms: u32,
    /// The record is written at most once per this many ticks while it has changes. Unit: ticks.
    pub save_ticks: u32,
}

/// Scouting values for the official MMO.
pub const SCOUT_MMO: ScoutConfig = ScoutConfig {
    enabled: true,
    observers: true,
    min_level: 3,
    max_distance: OBSERVER_RANGE,
    refresh_ticks: 50_000,
    max_reads: 4,
    life_margin_ticks: 50,
    route_max_ops: 10_000,
    route_max_rooms: 64,
    save_ticks: 100,
};

/// Claim scoring (ROADMAP P8.2, ADR-041, `expansion::Claims`): which room the bot should own
/// next, ranked from the atlas, the best few checked with the base planner. The weights are in
/// milli-energy a tick (me/t, a thousandth of an energy unit each tick), the score's unit.
/// `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaimConfig {
    /// Runs claim scoring: the ranking and the plan checks, in the Optional tier. Off, nothing is
    /// scored or planned.
    pub enabled: bool,
    /// The fewest sources a candidate has. Unit: sources.
    pub min_sources: u32,
    /// The farthest a candidate lies from a home of its status, by the larger of the two
    /// room-coordinate differences. Unit: rooms.
    pub max_distance: u32,
    /// The share of a reserved neighbor's yield the remotes term counts. Unit: percent.
    pub remote_pct: u32,
    /// The distance term: this for each room between a candidate and its nearest home. Unit: me/t
    /// a room.
    pub distance_cost: u32,
    /// The farthest another player's room counts in the foreign term. Unit: rooms.
    pub threat_range: u32,
    /// The foreign term for a room another player owns at the highest level, one room inside
    /// `threat_range`'s end. Unit: me/t.
    pub foreign_cost: u32,
    /// How many of the top candidates are planned before one is chosen. Unit: rooms.
    pub plan_count: u32,
    /// The ranking is rebuilt from the atlas this often. Unit: ticks.
    pub score_ticks: u32,
    /// Sends a claimer to the best candidate while the global control level (GCL) allows another
    /// room (P8.3, ADR-042, `expansion::Claiming`), and places the first spawn's site in a claimed
    /// room. Off, no claimer is ordered, a live one ends, and no spawn site is placed. Unit: flag.
    pub claimers: bool,
    /// The lowest controller level of the home a claimer is ordered from. Unit: RCL.
    pub min_home_level: u32,
    /// A room whose claim failed (no route, a claimer lost on the way, a refused call) is not
    /// claimed again for this long. Unit: ticks.
    pub retry_ticks: u32,
    /// The CPU limit's share one more room may bring the bot to (P8.4,
    /// `expansion::Claiming::cpu_check`): a claimer is ordered only while the base load's mean
    /// (`scheduler::CpuLoad`, each loop's CPU less its Optional work's), times one more room over
    /// the owned rooms, is at most this share of `Game.cpu.limit`. Unit: percent.
    pub cpu_pct: u32,
    /// The loops the base load's mean covers; a global orders no claimer before its mean holds this
    /// many. Unit: loops.
    pub cpu_mean_loops: u32,
}

/// Claim scoring values for the official MMO.
pub const CLAIM_MMO: ClaimConfig = ClaimConfig {
    enabled: true,
    min_sources: 1,
    max_distance: 3,
    remote_pct: 30,
    distance_cost: 1_000,
    threat_range: 2,
    foreign_cost: 4_000,
    plan_count: 3,
    score_ticks: 1_000,
    claimers: true,
    min_home_level: 4,
    retry_ticks: 5_000,
    cpu_pct: 80,
    cpu_mean_loops: CREEP_LIFE_TIME,
};

/// Defense (ROADMAP P7, `defense::Threats`). `docs/TUNING.md` gives each one's rationale and safe
/// range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DefenseConfig {
    /// A room's threat ends once no dangerous hostile has been seen there for this long, so a
    /// hostile that steps out over the edge and back stays one threat. Unit: ticks.
    pub threat_end_ticks: u32,
    /// The least time between two log lines that a room's threat changed (its count of dangerous or
    /// boosted hostiles). Unit: ticks.
    pub threat_log_ticks: u32,
    /// The most ticks the combat sim may take to kill a hostile for the towers to fire at it (P7.2):
    /// a target that takes longer, or never dies (its heal matches the towers), is not shot, since
    /// each shot costs `TOWER_ENERGY_COST`. Unit: ticks.
    pub max_kill_ticks: u32,
    /// A tower heals own creeps only while it holds at least this, keeping the rest for shots
    /// (P7.2). Unit: energy.
    pub heal_reserve: u32,
    /// The towers stop firing at a creep whose hits came out above the sim's on this many ticks in
    /// a row (P7.2: a rampart on its tile, a power effect, an inactive tower). Unit: ticks.
    pub miss_ticks: u32,
    /// Lets the bot activate safe mode in an owned room when ADR-035's triggers say so (P7.4,
    /// `defense::safe_mode`). Off, it never calls `activateSafeMode`, and the towers still count no
    /// hostile heal in a room already in its safe mode.
    pub safe_mode: bool,
    /// The safe-mode triggers count a hostile this many tiles beyond its reach of a core structure
    /// or the controller: an activation protects only from the next tick on (V328), and a creep
    /// moves at most one tile a tick. Unit: tiles.
    pub safe_mode_lead: u32,
    /// The most `activateSafeMode` calls in one room in one threat (P7.4): a call that threw, or
    /// that the game accepted but that did not take effect (V326, V338), may be made again up to
    /// this many in all. Unit: calls.
    pub safe_mode_calls: u32,
    /// Lets an owned room spawn defenders when ADR-036 says the towers cannot win (P7.5,
    /// `defense::defenders`). Off, no defender is requested; living ones still fight.
    pub defenders: bool,
    /// The most defenders one home keeps alive (P7.5): the team the combat sim sizes, at full
    /// capacity, is at most this many, and a hostile that needs more is not answered with
    /// defenders. Unit: creeps.
    pub max_defenders: u32,
    /// Lets a home send remote defenders into a remote room it mines when ADR-037 says they win and
    /// pay (P7.6, `defense::remote`). Off, none is requested; living ones still fight and guard,
    /// and a room's wait still ends when a creep sees it with no armed hostile.
    pub remote_defenders: bool,
    /// The most remote defenders one remote room keeps alive (P7.6): the cheapest team the sim says
    /// wins has at most this many bodies with the living ones, and a raid that needs more is
    /// answered by the wait alone. Unit: creeps.
    pub max_remote_defenders: u32,
    /// The most of a remote defender's hits the sim lets it lose in a fight (P7.6). At most 50, its
    /// MOVE parts' share, so in the sim every RANGED_ATTACK and HEAL part stays live. Unit: percent.
    pub remote_loss_pct: u32,
}

/// Defense values for the official MMO.
pub const DEFENSE_MMO: DefenseConfig = DefenseConfig {
    threat_end_ticks: 20,
    threat_log_ticks: 50,
    max_kill_ticks: 50,
    heal_reserve: TOWER_CAPACITY / 2,
    miss_ticks: 3,
    safe_mode: true,
    safe_mode_lead: 1,
    safe_mode_calls: 3,
    defenders: true,
    max_defenders: 3,
    remote_defenders: true,
    max_remote_defenders: 2,
    remote_loss_pct: 40,
};

/// Upkeep (ROADMAP P7.3, ADR-032): the opening's workers repair the roads and own ramparts of their
/// owned rooms (the containers are [`RepairConfig`]'s). Towers repair nothing (the user's choice,
/// 2026-11-23: their energy is for fights). `docs/TUNING.md` gives each one's rationale and safe
/// range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpkeepConfig {
    /// Lets the workers repair roads and ramparts. Off, neither is read or repaired, and a new
    /// rampart is gone at its first decay (V304).
    pub enabled: bool,
    /// Every this many ticks the snapshot reads every road's and own rampart's hits in each owned
    /// room; between reads only the one a worker stands next to is read. Below
    /// `RAMPART_DECAY_TIME`, so no rampart takes two decay steps between reads. Unit: ticks.
    pub read_ticks: u32,
    /// A road is repaired once its hits fall below this share of its `hitsMax`, and then up to
    /// full, when the room has no site to build. Unit: percent.
    pub road_start_pct: u32,
    /// Below this share of its `hitsMax` a road is repaired before the room's sites are built.
    /// At most `road_start_pct`. Unit: percent.
    pub road_urgent_pct: u32,
    /// A rampart is kept at this share of `rampart_hits_max` at its room's level (V236). Unit:
    /// permille.
    pub rampart_permille: u32,
    /// A rampart is raised to its target once it falls below this share of it, when the room has
    /// no site to build. Unit: percent.
    pub rampart_start_pct: u32,
    /// Below this many hits (or its target, if lower) a rampart is repaired before the room's
    /// sites are built: a new one has `RAMPART_HITS` (1) and is gone at its first decay step,
    /// about `RAMPART_DECAY_TIME` ticks after it is built (V302, V304). Unit: hits.
    pub rampart_floor: u32,
    /// A rampart a worker has started below `rampart_floor` stays before the room's sites until
    /// it reaches this many hits (or its target, if lower): each visit then gives a rampart near
    /// the floor this much before its worker moves on, rather than the few hits that take it back
    /// over the floor. At least `rampart_floor`. Unit: hits.
    pub rampart_refill: u32,
}

/// Upkeep values for the official MMO.
pub const UPKEEP_MMO: UpkeepConfig = UpkeepConfig {
    enabled: true,
    read_ticks: 50,
    road_start_pct: 50,
    road_urgent_pct: 20,
    rampart_permille: 10,
    rampart_start_pct: 90,
    rampart_floor: 10 * RAMPART_DECAY_AMOUNT,
    rampart_refill: 20 * RAMPART_DECAY_AMOUNT,
};

/// Mineral mining (ROADMAP P9.1, ADR-044): in each owned room with an own extractor on its mineral,
/// a container next to the mineral and an own terminal, one mineral miner stands on the container
/// and harvests, and mineral haulers carry the mineral from the container to the terminal
/// (`economy::minerals`). `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MineralsConfig {
    /// Requests the mineral miner and haulers of a room that can mine. Off, none is requested, the
    /// miner harvests no more, and a room is read only while a hauler has the mineral to carry
    /// (in the container or in its store), which it then delivers.
    pub enabled: bool,
    /// A room stops mining once its terminal holds this much of the room's mineral, and starts
    /// again below it (the user's choice, ADR-044: mine under a stock cap). Unit: units of the
    /// mineral.
    pub stock_max: u32,
    /// A room also stops mining while its terminal has less free room than this (the terminal's
    /// one pool holds every resource, V401), so the container's load still fits. Unit: units.
    pub free_min: u32,
    /// The most WORK parts a mineral miner gets; below it the room's energy capacity sets the
    /// count. Unit: WORK parts.
    pub max_work: u32,
    /// A room with an extractor is read again after this many ticks (its mineral, container,
    /// extractor and terminal), or sooner when its mineral's regeneration is due. A room with a
    /// mineral creep out of the spawn that can act (the room mines, its container holds some of
    /// the mineral, or a hauler carries some) is read every tick the Standard tier runs. Unit:
    /// ticks.
    pub read_ticks: u32,
}

/// Mineral values for the official MMO.
pub const MINERALS_MMO: MineralsConfig = MineralsConfig {
    enabled: true,
    stock_max: 100_000,
    free_min: CONTAINER_CAPACITY,
    max_work: 24,
    read_ticks: 100,
};

/// Lab reactions (ROADMAP P9.2, ADR-045): in each owned room with an own terminal and at least
/// three own labs, two source labs hold a reaction's reagents and the other labs within
/// `LAB_REACTION_RANGE` of both make its product, for the first target compound whose terminal
/// stock is below its goal, at the deepest step of its chain whose two reagents the terminal holds
/// (`economy::labs`; the user's choices: a target list with stock goals, a lab hauler, compounds
/// only, no boosting). `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabsConfig {
    /// Picks new jobs, requests the lab hauler and runs the reactions. Off, no job starts and no
    /// reaction runs, a room is read only while its lab hauler carries something (which it then
    /// takes to the terminal), and no room wants labs built ([`PlannerConfig::labs`]).
    pub enabled: bool,
    /// The stock goal of the first target, XGHO2 (catalyzed ghodium alkalide, TOUGH parts take
    /// 30% of the damage, the siege breaker's armor, SPEC §4b): a job for it or its chain starts
    /// while the terminal holds at least [`Self::batch_min`] less than this. 0 takes it off the
    /// list. Unit: units of the compound.
    pub goal_xgho2: u32,
    /// The second target's goal, XZH2O (catalyzed zynthium acid, dismantle ×4, the breaker's WORK
    /// parts). As [`Self::goal_xgho2`]. Unit: units.
    pub goal_xzh2o: u32,
    /// The third target's goal, XZHO2 (catalyzed zynthium alkalide, fatigue from MOVE ×4, the
    /// breaker's MOVE parts). As [`Self::goal_xgho2`]. Unit: units.
    pub goal_xzho2: u32,
    /// The fourth target's goal, XLHO2 (catalyzed lemergium alkalide, heal ×4, squad healers).
    /// As [`Self::goal_xgho2`]. Unit: units.
    pub goal_xlho2: u32,
    /// The fifth target's goal, XKHO2 (catalyzed keanium alkalide, ranged attack ×4, ranged
    /// defenders and squads). As [`Self::goal_xgho2`]. Unit: units.
    pub goal_xkho2: u32,
    /// The sixth target's goal, XUH2O (catalyzed utrium acid, attack ×4, melee attackers). As
    /// [`Self::goal_xgho2`]. Unit: units.
    pub goal_xuh2o: u32,
    /// The seventh target's goal, XGH2O (catalyzed ghodium acid, upgrade ×2, upgraders). As
    /// [`Self::goal_xgho2`]. Unit: units.
    pub goal_xgh2o: u32,
    /// The least a job makes: a step starts only when it can make this much (or the target's whole
    /// shortfall, when that is less) from what the terminal holds, so the hauler's trips and the
    /// final emptying are spread over enough units. It is also how much a room's terminal must
    /// hold of each base mineral in a target's chain, not only of the two reagents of its first
    /// step, before the room wants its labs built ([`PlannerConfig::labs`]). Unit: units.
    pub batch_min: u32,
    /// The most CARRY parts of the lab hauler; below it the room's energy capacity sets the count.
    /// The body has a MOVE part for every `MOVE_POWER / MOVE_COST_ROAD` CARRY parts, so it walks
    /// roads loaded at a tile a tick. Unit: CARRY parts.
    pub hauler_carry: u32,
    /// A room with an own terminal is read again after this many ticks (its terminal's stock, its
    /// labs' minerals and cooldowns) when nothing is due sooner: it is read every tick the
    /// Standard tier runs while its lab hauler has work, and on the tick an output lab's reaction
    /// is due. It is also how long a room's reactions wait after a refused one. Unit: ticks.
    pub read_ticks: u32,
}

/// Lab values for the official MMO.
pub const LABS_MMO: LabsConfig = LabsConfig {
    enabled: true,
    goal_xgho2: LAB_MINERAL_CAPACITY,
    goal_xzh2o: LAB_MINERAL_CAPACITY,
    goal_xzho2: LAB_MINERAL_CAPACITY,
    goal_xlho2: LAB_MINERAL_CAPACITY,
    goal_xkho2: LAB_MINERAL_CAPACITY,
    goal_xuh2o: LAB_MINERAL_CAPACITY,
    goal_xgh2o: LAB_MINERAL_CAPACITY,
    batch_min: 10 * CARRY_CAPACITY,
    hauler_carry: 10,
    read_ticks: 100,
};

/// The factory (ROADMAP P9.3, ADR-046): in each owned room with an own factory and an own
/// terminal, a factory hauler loads the factory from the terminal with a batch of the first
/// mineral the room holds above [`Self::mineral_keep`] and the energy for it, the factory
/// compresses it into its bar at most once a pacing interval, and the bars go back to the
/// terminal (`economy::factory`; the user's choices: bars from the surplus, the source haulers
/// fill the terminal with energy, a factory hauler, the factory built once it has work).
/// `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FactoryConfig {
    /// Picks the mineral to compress, requests the factory hauler, opens the terminal to the
    /// haulers' energy and orders `produce`. Off, nothing is produced or requested, a room is read
    /// only while its factory hauler carries something (which it then takes to the terminal), and
    /// no room wants a factory built ([`PlannerConfig::factory`]).
    pub enabled: bool,
    /// The most of each mineral a room keeps unpressed: the factory compresses a mineral only
    /// while the terminal, the factory and the hauler hold at least a batch's worth more than
    /// this (the user's choice, ADR-046: bars from the surplus), so the labs (P9.2) and terminal
    /// balancing (P9.4) keep that much at hand. Unit: units of the mineral.
    pub mineral_keep: u32,
    /// The factory stops compressing a mineral once the room holds this many of its bar (in the
    /// terminal, the factory and the hauler), so bars cannot fill the terminal while nothing
    /// sells them (P9.5). Unit: units of the bar.
    pub bar_max: u32,
    /// While its factory compresses, the room's source haulers deliver energy to the terminal
    /// after the spawns, extensions and towers until it holds this much (the user's choice,
    /// ADR-046: the haulers fill the terminal). Unit: energy.
    pub energy_keep: u32,
    /// The most energy the factory spends in a creep life (`CREEP_LIFE_TIME`): it produces at
    /// most once every `CREEP_LIFE_TIME × a batch's energy / energy_per_life` ticks (never sooner
    /// than the recipe's cooldown), and while it compresses, the upgraders' budget leaves this
    /// much out (`economy::Upgrading::set_factory`). Unit: energy per creep life.
    pub energy_per_life: u32,
    /// The most CARRY parts of the factory hauler; below it the room's energy capacity sets the
    /// count. The body has a MOVE part for every `MOVE_POWER / MOVE_COST_ROAD` CARRY parts, so it
    /// walks roads loaded at a tile a tick. Unit: CARRY parts.
    pub hauler_carry: u32,
    /// A room with an own factory (or an own terminal at a level that allows one) is read again
    /// after this many ticks (its terminal's and factory's stocks, the factory's cooldown) when
    /// nothing is due sooner: it is read every tick the Standard tier runs while its factory
    /// hauler has work, and on the tick the next batch is due. It is also how long a room's
    /// factory waits after a refused `produce`. Unit: ticks.
    pub read_ticks: u32,
}

/// Factory values for the official MMO.
pub const FACTORY_MMO: FactoryConfig = FactoryConfig {
    enabled: true,
    mineral_keep: 3 * LAB_MINERAL_CAPACITY,
    bar_max: 20_000,
    energy_keep: 1_000,
    energy_per_life: 3_000,
    hauler_carry: 10,
    read_ticks: 100,
};

/// Terminal balancing (ROADMAP P9.4, ADR-047): the owned rooms' own terminals send each other the
/// base minerals, so that every terminal holds up to [`Self::mineral_keep`] of each of them from
/// the terminals that hold more (`economy::terminals`; the user's choices: the base minerals, the
/// source haulers fill a send's fee).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalsConfig {
    /// Plans and orders the sends, and opens a terminal waiting for its fee to the source
    /// haulers. Off, no terminal is read for balancing and nothing is sent.
    pub enabled: bool,
    /// How much of each base mineral every terminal is filled up to, and how much a terminal
    /// keeps of each when it gives (it gives only what it holds above this). A room's labs react
    /// only from its own terminal (ADR-045), so this puts every base mineral in reach of every
    /// room's labs. Unit: units of the mineral.
    pub mineral_keep: u32,
    /// The least a send moves: a terminal is filled only while it lacks at least this much of a
    /// mineral, and gives only while it holds at least this much above [`Self::mineral_keep`].
    /// Each send is an intent (0.2 CPU) and starts a `TERMINAL_COOLDOWN`. Unit: units.
    pub send_min: u32,
    /// While a planned send waits for its fee, the giving room's source haulers (where its
    /// hauling plan wants any) deliver energy to its terminal once the spawns, extensions and
    /// towers are full, until it holds this much (the user's choice, ADR-047: the haulers fill the
    /// fee). A send is never planned larger than this much energy pays the fee of. Unit: energy.
    pub energy_keep: u32,
    /// The farthest two terminals send to each other: the larger of the two rooms' horizontal and
    /// vertical distance in rooms, the distance of the fee (`1 - exp(-range / 30)` of the amount,
    /// V432, V433). Unit: rooms.
    pub max_range: u32,
    /// With two or more terminals, every one is read again after this many ticks (its cooldown,
    /// free room, energy and base minerals) and the sends planned, when nothing is due sooner: the
    /// plan runs again when the terminals that sent come off their cooldown, and on the tick after
    /// a waiting terminal holds its fee. It is also how long a terminal waits after a refused
    /// `send`. Unit: ticks.
    pub read_ticks: u32,
}

/// Terminal-balancing values for the official MMO.
pub const TERMINALS_MMO: TerminalsConfig = TerminalsConfig {
    enabled: true,
    mineral_keep: LAB_MINERAL_CAPACITY,
    send_min: 1_000,
    energy_keep: 1_000,
    max_range: 10,
    read_ticks: 100,
};

/// Market policy (P9.5). The optional job deals on public orders for base minerals, and sells
/// the commodities the bot has no use for (ADR-048 amendment 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketConfig {
    /// Enable autonomous deals on external base mineral orders.
    pub enabled: bool,
    /// Ticks between market slots. The schedule comes from the game tick.
    pub scan_ticks: u32,
    /// Maximum quotes inspected from one filtered book per slot, but for a purchase
    /// [`Self::buy_needed`] allows past the price limit, which reads the whole book.
    pub scan_orders: u32,
    /// Minimum number of units in a deal.
    pub min_amount: u32,
    /// Maximum number of units in a deal and per market slot.
    pub max_amount: u32,
    /// Highest purchase price in thousandths of a credit per unit, but for the stock
    /// [`Self::buy_needed`] buys at any price. Zero disables buying, that stock included.
    pub buy_max_milli: u32,
    /// Lowest sale price in thousandths of a credit per unit. Zero disables selling.
    pub sell_min_milli: u32,
    /// Whole credits an automated purchase must leave in the account.
    pub credit_floor: u32,
    /// Energy that must remain in the local terminal after the fee.
    pub energy_keep: u32,
    /// Maximum terminal stock to fill toward when buying each base mineral.
    pub buy_target: u32,
    /// Buys a base mineral at any price, past [`Self::buy_max_milli`], while a terminal holds less
    /// than [`LabsConfig::batch_min`] of it (never above [`Self::buy_target`]): the least of each
    /// base mineral in a chain before the labs start one (`economy::labs::pick`), so a mineral no
    /// room mines never keeps the labs from starting (ADR-048 amendment 3, the user's "uncap the
    /// price of buying base minerals that the terminal is missing"). Only while the labs are on ([`LabsConfig::enabled`]) and
    /// buying is ([`Self::buy_max_milli`] and [`Self::buy_target`] above 0). Such a purchase reads
    /// the whole sell book, not [`Self::scan_orders`] of it, and takes its cheapest order however
    /// dear; [`Self::credit_floor`] still holds. Off, every purchase keeps to `buy_max_milli`.
    pub buy_needed: bool,
    /// Minimum local stock after selling a base mineral.
    pub sell_keep: u32,
    /// Lowest sale price of a commodity, as a percent of the median of its daily average prices
    /// over the market's history (`getHistory`, 14 days, V601). Zero disables commodity sales.
    pub commodity_pct: u32,
}

/// The MMO's market settings: on by default (ADR-048 amendment 1, the user's choice of
/// 2026-12-07). Trading spends credits, so check the price limits against your account.
pub const MARKET_MMO: MarketConfig = MarketConfig {
    enabled: true,
    scan_ticks: 100,
    scan_orders: 64,
    min_amount: 100,
    max_amount: 1_000,
    buy_max_milli: 2_000,
    sell_min_milli: 100,
    credit_floor: 1_000,
    energy_keep: 1_000,
    buy_target: LAB_MINERAL_CAPACITY,
    buy_needed: true,
    sell_keep: 30_000,
    commodity_pct: 80,
};

/// Power processing (ROADMAP P9.6, ADR-049): in each owned room with an own power spawn and an own
/// terminal at RCL8, a power hauler carries the terminal's power to the power spawn, the source
/// haulers bring it the energy the controller container has no room for, and the power spawn
/// processes 1 power and `POWER_SPAWN_ENERGY_RATIO` energy a tick while it holds both, which
/// raises the account's global power level (`economy::power`; the user's choices: only the power
/// the terminal holds, only the energy the upgraders cannot spend, the source haulers and a power
/// hauler, the power spawn built once it has work). `docs/TUNING.md` gives each one's rationale
/// and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerConfig {
    /// Orders `processPower`, requests the power hauler and opens the power spawn to the source
    /// haulers' spare energy. Off, nothing is processed or requested, a room is read only while
    /// its power hauler carries something (which it then takes to the terminal), and no room
    /// wants a power spawn built ([`PlannerConfig::power`]).
    pub enabled: bool,
    /// The least power a room's terminal holds before the room wants a power spawn built
    /// (100000 energy, `CONSTRUCTION_COST`), so a few stray units do not start the build. A room
    /// where an own power spawn stands wants it whatever it holds. Unit: units of power.
    pub build_min: u32,
    /// The most CARRY parts of the power hauler; below it the room's energy capacity sets the
    /// count. The body has a MOVE part for every `MOVE_POWER / MOVE_COST_ROAD` CARRY parts. Two
    /// parts carry `POWER_SPAWN_POWER_CAPACITY` (100), a full power spawn's load. Unit: CARRY
    /// parts.
    pub hauler_carry: u32,
    /// A room with an own power spawn (or an own terminal at RCL8) is read again after this many
    /// ticks (the power spawn's energy and power, the terminal's power and free room) when
    /// nothing is due sooner: it is read on the tick after a hauler's transfer into the power
    /// spawn, and every tick the Standard tier runs while its power hauler has work. It is also
    /// how long a room's power spawn waits after a refused `processPower`. Unit: ticks.
    pub read_ticks: u32,
}

/// Power-processing values for the official MMO.
pub const POWER_MMO: PowerConfig = PowerConfig {
    enabled: true,
    build_min: POWER_SPAWN_POWER_CAPACITY,
    hauler_carry: 2,
    read_ticks: 100,
};

/// Power creeps (ROADMAP P9.7, ADR-050): the account's operators, hero units that belong to the
/// account rather than to a room (`economy::operators`). The bot spends each free power level
/// itself, on one operator at a time in a fixed order of the powers it uses (PWR_GENERATE_OPS,
/// PWR_OPERATE_EXTENSION, PWR_OPERATE_TOWER), spawns each operator at an active own power spawn,
/// renews it there, enables power in its room, and casts the three powers (the user's choices: the
/// bot spends the levels, one operator deepened first, the extension and tower powers).
/// `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerCreepsConfig {
    /// Drives the account's operators: spawns each at an active own power spawn, renews it,
    /// enables power in its room, casts its powers and carries its ops. Off, no operator is
    /// spawned, renewed or ordered (a spawned one stands until it dies of age), and nothing is
    /// created or upgraded.
    pub enabled: bool,
    /// Lets the bot spend the account's free power levels: it creates an operator and spends each
    /// later level on the next power of its order. Off, the levels stay free for the user; the
    /// operators that exist are still driven while [`Self::enabled`] is on.
    pub upgrade: bool,
    /// The account's data (each operator's level, powers, cooldowns and spawn state, and the GPL)
    /// is read again after this many ticks when nothing is due sooner: it is also read on the tick
    /// after a create, an upgrade, a spawn or a refused call, and on a global reset's first read.
    /// Unit: ticks.
    pub read_ticks: u32,
    /// An operator goes to renew once its `ticksToLive` is at most its walk to the power spawn plus
    /// this many ticks. `renew` resets it to `POWER_CREEP_LIFE_TIME` whatever is left (V471), so an
    /// early renew loses nothing but a walk; a late one costs an 8-hour respawn wait. Unit: ticks.
    pub renew_ticks: u32,
    /// Ops an operator keeps in its own store. When its store has no room for the next
    /// PWR_GENERATE_OPS yield it takes the ops above this to its room's terminal, and when it holds
    /// less than half of this it takes ops back from the terminal. Unit: ops.
    pub ops_keep: u32,
    /// Ops the extension casts leave in an operator that has learned PWR_OPERATE_TOWER, so a fight
    /// finds ops for the towers. Unit: ops.
    pub tower_reserve: u32,
    /// An extension cast goes out once the room's extensions miss at least this share of what one
    /// cast can fill (`effect[level - 1]` of their total capacity, V478), and the source holds that
    /// much. Unit: percent.
    pub extension_pct: u32,
}

/// Power creep values for the official MMO.
pub const POWER_CREEPS_MMO: PowerCreepsConfig = PowerCreepsConfig {
    enabled: true,
    upgrade: true,
    read_ticks: 100,
    renew_ticks: 300,
    ops_keep: 100,
    tower_reserve: 6 * extra::POWER_INFO_OPERATE_TOWER.ops,
    extension_pct: 50,
};

/// Pixels (ROADMAP P9.8, ADR-051): with a full bucket, the Optional job `pixels` calls
/// `Game.cpu.generatePixel`, which turns `PIXEL_CPU_COST` (10000) CPU of the bucket into one pixel,
/// an account resource the market trades. No pixel while an owned room has an open threat, a naive
/// span runs, or the tick's CPU leaves no room for the charge, and after the bot's own pixel the
/// Standard tier's bucket gate is waived (Standard capped below the CPU limit, the waiver suspended
/// while an owned room has an open threat) until the bucket refills (`scheduler::Pixels`; the user's choices: on by default, Standard kept running,
/// a threat holds a pixel). `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelsConfig {
    /// Generates pixels. Off, the job calls nothing; a waiver already running still ends as it
    /// would. Default on (the user's choice). Unit: flag.
    pub enabled: bool,
    /// Lowest bucket, read at the tick's start, at which the job calls `generatePixel`. The bucket
    /// holds at most `CPU_BUCKET_MAX` (10000), and a pixel costs `PIXEL_CPU_COST` (10000), or
    /// `extra::PIXEL_CPU_COST_UPGRADED` (9000) with the Pixelization Deluxe Upgrade (V493), so the
    /// default is a full bucket; 9000 suits only an account with the upgrade. Without it the game
    /// refuses a call below 10000, and after the first such refusal the bot waits for a full bucket
    /// for the rest of the global. Unit: CPU. Safe range `extra::PIXEL_CPU_COST_UPGRADED` to
    /// `CPU_BUCKET_MAX`.
    pub bucket_min: u32,
    /// Ticks after a call before the next. An accepted call also waits this long for the drop, the
    /// bucket reading more than `CPU_TICK_LIMIT_MAX` below the call's (the sign the pixel was
    /// taken), and with no drop by then the next call waits this long again. The drop is inferred
    /// to show on the next tick (V489) and a second call in a tick is undocumented (V490), so the
    /// wait keeps one call to one pixel. Unit: ticks. Safe range 1 to 1000.
    pub settle_ticks: u32,
}

/// The MMO's pixel settings.
pub const PIXELS_MMO: PixelsConfig = PixelsConfig {
    enabled: true,
    bucket_min: CPU_BUCKET_MAX,
    settle_ticks: 10,
};

/// Offense budgets (ROADMAP P10.1, ADR-053, `offense::OffenseBudget`): the energy and CPU every
/// offense spend must pass, enforced before any offense creep exists. `docs/TUNING.md` gives each
/// one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OffenseConfig {
    /// Runs offense. Off, the budget funds no sortie, whatever its other checks say. Default on
    /// (ADR-053 amendment 2, the user's "make offense on by default", 2026-12-03; it was off, the
    /// user's first choice, since on the MMO an attack hits a real player): with it on, a sortie
    /// launches at the best-ranked target by itself (ADR-054). Unit: flag.
    pub enabled: bool,
    /// The lowest controller level of a home that funds a sortie. The default, 6, is the first
    /// level `CONTROLLER_STRUCTURES` allows labs at, so a sortie's boosts can be prepared (P10.4).
    /// Unit: RCL. Safe range 1 to 8.
    pub min_level: u32,
    /// The share of a home's yield per creep life (the energy that reaches its controller's
    /// stores, `economy::UpgradePlan::delivered`) that offense may spend over a rolling creep life.
    /// The upgraders' budget leaves the same share out while a sortie the home funded is staged or
    /// out. Unit: percent. Safe range 1 to 100.
    pub income_pct: u32,
    /// The share of `Game.cpu.limit` that offense work may spend in one tick, on top of its tiers'
    /// caps. It is checked between squads, so a squad runs whole or holds for the tick, and the
    /// last squad run can take the tick's offense CPU past the share by its own cost. Unit:
    /// percent. Safe range 1 to 100.
    pub cpu_pct: u32,
    /// A sortie launches only while the base load's mean (`scheduler::CpuLoad`: each loop's CPU
    /// less its Optional work's) plus the sortie's estimated CPU a tick is at most this share of
    /// `Game.cpu.limit`. Unit: percent. Safe range 1 to 100.
    pub launch_cpu_pct: u32,
    /// The lowest bucket, read at the tick's start, at which a sortie launches. Unit: CPU. Safe
    /// range 0 to `CPU_BUCKET_MAX`.
    pub bucket_min: u32,
    /// The loops the base load's mean covers for the launch check. A global launches no sortie
    /// before its mean holds this many. Unit: loops. Safe range 1 to 100000.
    pub cpu_mean_loops: u32,
    /// The farthest a target may lie from the home that funds it (`spawning::room_distance`,
    /// ADR-054). The default, 5, is a guess: a squad crosses a room in about `ROOM_SIZE` ticks, so
    /// 5 rooms there and back take about a third of a creep life. Unit: rooms. Safe range 1 to
    /// `OBSERVER_RANGE` (the atlas's reach, `scout.max_distance`).
    pub max_distance: u32,
    /// Every target's cost before its defense and distance (`offense::targets`): the sortie a
    /// two-source home funds at the default `offense.income_pct`, 2 × `SOURCE_ENERGY_CAPACITY` /
    /// `ENERGY_REGEN_TIME` × `CREEP_LIFE_TIME` × 25%. Unit: energy. Safe range 1 to 1000000.
    pub base_cost: u32,
    /// A target's cost per room from its home: the share of a creep life a sortie of
    /// `offense.base_cost` spends walking one room there and back, 2 × `base_cost` × `ROOM_SIZE`
    /// / `CREEP_LIFE_TIME`. Unit: energy a room. Safe range 0 to 100000.
    pub distance_cost: u32,
    /// The hits assumed for each rampart of a target, at most its level's `RAMPART_HITS_MAX`; a
    /// rampart's cost is the WORK parts that dismantle them in a creep life. It is also the rampart
    /// a boost plan must break within its life (`offense::boosts::breach_for`, ADR-056 amendment 1)
    /// and the one the combat simulation strikes first (ADR-057), so a larger guess buys stronger
    /// attackers. The default, the most a level-3 room's rampart holds, is a guess (the atlas
    /// counts ramparts, not their hits). Unit: hits. Safe range 1 to `RAMPART_HITS_MAX` at RCL8.
    pub rampart_hits: u32,
    /// A target's cost per hostile creep seen there at its read. The default, 1000, is a guess,
    /// about one small armed creep's body (most creeps seen in a room are its owner's workers).
    /// Unit: energy a creep. Safe range 0 to 100000.
    pub creep_cost: u32,
    /// The longest the ranking stands before it is built again, for the safe modes, cooldowns, and
    /// reservations that end with time (it is also rebuilt when the atlas, the homes, the ally
    /// list, or the config change). A ranking is pure Rust over the atlas. Unit: ticks. Safe range
    /// 1 to 10000.
    pub score_ticks: u32,
    /// How many more effective hits the weakest member of a duo or quad must keep before its
    /// members trade places for that alone (`offense::formation::rearrange`, ADR-055's "Face and
    /// shield"); trading places to keep a member alive or to face the target needs no margin. It
    /// keeps the members from trading back and forth as heals and damage move the hits each tick.
    /// The default, 150, is one tower's shot at its longest range, `TOWER_POWER_ATTACK` × (1 −
    /// `TOWER_FALLOFF`) (V239): a smaller gain is within one shot's noise. Unit: hit points. Safe
    /// range 0 to 100000.
    pub rotate_margin: u32,
    /// How far ahead of a group's rearmost formation another may get before it holds
    /// (`offense::formation::group_holds`, the user's "Groups of duos/quads", ADR-055). The
    /// default, 3, is `CREEP_RANGED_ACTION_RANGE`, the reach of `rangedHeal` and `rangedAttack`,
    /// so one formation's healers and ranged attackers can still reach the next one's members.
    /// Unit: tiles (Chebyshev, across rooms by world coordinates). Safe range 1 to 100.
    pub group_spread: u32,
    /// The margin a squad's boost plan is sized with (`offense::boosts`, ADR-056): it survives
    /// this share of the target's towers' full fire (`TOWER_POWER_ATTACK` each) and out-damages
    /// this share of their full repair (`TOWER_POWER_REPAIR` each). The plan already assumes
    /// every tower at full power on one member; the margin covers what the atlas's tower count
    /// cannot show, such as a power creep's `PWR_OPERATE_TOWER` or the hostile creeps' damage. The
    /// default, 125, is a guess. The combat simulation (`offense::sim`, P10.5, ADR-057) applies it
    /// to every tower's attack and repair as well. Unit: percent. Safe range 100 to 300.
    pub fire_margin_pct: u32,
    /// The most a sortie may expect to lose, as a share of the value it expects to destroy
    /// (`offense::sim::judge`, P10.5, ADR-057, the user's "Loss against value"): the energy of the
    /// members the combat simulation loses (their spawns' and boosts') against the build cost of
    /// the structures it destroys, under the worst split of the target's towers between fire and
    /// repair. A sortie that destroys nothing aborts whatever this says. The default, 25, is a guess:
    /// the target's owner loses at least four times the energy the sortie does. 0 aborts on any
    /// expected death. Unit: percent. Safe range 0 to 1000.
    pub abort_loss_pct: u32,
    /// The most sorties out at once, the bot over (P10.6, ADR-058). The default, 1, keeps the first
    /// live sorties to one squad; the budgets already cap what more would spend. 0 launches none.
    /// Unit: sorties. Safe range 0 to 4.
    pub max_sorties: u32,
    /// The ticks between launch attempts (P10.6): each walks the ranking, plans, checks the stock,
    /// and judges from the atlas until a target goes. The default is `offense.score_ticks`', so
    /// each ranking is tried about once. Unit: ticks. Safe range 1 to 10000.
    pub launch_ticks: u32,
    /// The CPU a member is expected to add a tick, for the launch's CPU check
    /// (`OffenseBudget::check`, ADR-053): two intents (a move and an attack or heal) at
    /// `INTENT_CPU_COST`, and 0.1 CPU for its reads and plan, a guess. Unit: hundredths of a CPU a
    /// tick. Safe range 1 to 2000.
    pub member_cpu: u32,
    /// How many steps before the target room's edge, on the launch's path, the rally tile lies
    /// (P10.6, ADR-058): the members gather there, in the last room before the target, where the
    /// target's towers cannot reach (a tower acts in its own room). The default, 5, is a guess
    /// that leaves room for four members to gather. Unit: tiles. Safe range 1 to 40.
    pub rally_steps: u32,
    /// How near the rally tile every member must stand before the squad goes in together. The
    /// default is `CREEP_RANGED_ACTION_RANGE`, so a healer reaches every member with `rangedHeal`
    /// while they wait. Unit: tiles. Safe range 1 to 10.
    pub rally_range: u32,
    /// The most ticks a sortie stages, from its launch, before it aborts (P10.6): the members
    /// spawn one after another at the lowest priority. A quad of `MAX_CREEP_SIZE`-part bodies
    /// takes `4 × MAX_CREEP_SIZE × CREEP_SPAWN_TIME` (600) ticks on one spawn; the default adds 400
    /// for the waits for energy, a guess. Unit: ticks. Safe range 100 to `CREEP_LIFE_TIME`.
    pub stage_ticks: u32,
    /// The most ticks the boost phase takes before the sortie aborts (P10.6): the terminals' sends,
    /// the lab hauler's loads and the members' visits to the labs. The default, 500, is a guess.
    /// Unit: ticks. Safe range 50 to `CREEP_LIFE_TIME`.
    pub boost_ticks: u32,
    /// The ticks between two verdicts on a squad in its target room (P10.6, ADR-058); a tower count
    /// change, a death or an objective down judges at once. The default, 20, is a guess. Unit:
    /// ticks. Safe range 1 to `CREEP_LIFE_TIME`.
    pub judge_ticks: u32,
    /// The most defenses the in-room verdict plays a tick (`offense::sim::Judging`, P10.6): a
    /// quad's play took about 0.3 ms natively against 3 towers (ADR-057's bench), so the default,
    /// 4, keeps a tick's judging near a few CPU on the server, a guess. Unit: plays a tick. Safe
    /// range 1 to 200.
    pub judge_plays: u32,
    /// The ticks between two whole reads of a sortie's target room (P10.6, ADR-058): every
    /// structure's hits and the towers' energy; between them only the struck structure's hits are
    /// read, and a whole read follows the fall of a struck structure. The default, 10, is a guess.
    /// Unit: ticks. Safe range 1 to 100.
    pub read_ticks: u32,
}

/// The MMO's offense budgets.
pub const OFFENSE_MMO: OffenseConfig = OffenseConfig {
    enabled: true,
    min_level: 6,
    income_pct: OFFENSE_INCOME_PCT,
    cpu_pct: 25,
    launch_cpu_pct: 80,
    bucket_min: 5_000,
    cpu_mean_loops: CREEP_LIFE_TIME,
    max_distance: 5,
    base_cost: OFFENSE_BASE_COST,
    distance_cost: 2 * OFFENSE_BASE_COST * ROOM_SIZE as u32 / CREEP_LIFE_TIME,
    rampart_hits: rampart_hits_max(3),
    creep_cost: 1_000,
    score_ticks: 100,
    rotate_margin: OFFENSE_ROTATE_MARGIN,
    group_spread: CREEP_RANGED_ACTION_RANGE as u32,
    fire_margin_pct: 125,
    abort_loss_pct: 25,
    max_sorties: 1,
    launch_ticks: 100,
    member_cpu: OFFENSE_MEMBER_CPU,
    rally_steps: 5,
    rally_range: CREEP_RANGED_ACTION_RANGE as u32,
    stage_ticks: 4 * MAX_CREEP_SIZE * CREEP_SPAWN_TIME + 400,
    boost_ticks: 500,
    judge_ticks: 20,
    judge_plays: 4,
    read_ticks: 10,
};

/// `offense.member_cpu`'s default: two intents at `INTENT_CPU_COST` (V34) and 0.1 CPU for the
/// member's reads and plan. Unit: hundredths of a CPU a tick.
///
/// Uses: rustedscreep_consts::INTENT_CPU_COST.
const OFFENSE_MEMBER_CPU: u32 = (2.0 * INTENT_CPU_COST * 100.0) as u32 + 10;

/// The nuker (ROADMAP P10.7, ADR-059, `offense::nukes`): built at RCL8 only while offense is on,
/// filled from the controller container's overflow and the labs' ghodium, and launched only at a
/// target whose sortie it opens, with a sortie booked for the landing (the user's choices: "Where
/// it opens a room", "Towers, spawns, value", "Labs make it", "Once offense is on").
/// `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NukesConfig {
    /// Launches nukes, while [`OffenseConfig::enabled`] is on too. Off, nothing launches and no
    /// sortie is booked; a nuker that stands is still filled, and a room wants one built only while
    /// offense is on. Unit: flag.
    pub enabled: bool,
    /// The most CARRY parts of the ghodium hauler (the lab hauler's body: a MOVE part for every
    /// `MOVE_POWER / MOVE_COST_ROAD` CARRY parts). 10 carries 500 ghodium, a tenth of
    /// `NUKER_GHODIUM_CAPACITY`. Unit: CARRY parts.
    pub hauler_carry: u32,
    /// A room with an own nuker is read again (its stores and cooldown, the terminal's ghodium)
    /// after this many ticks when nothing is due sooner: it is read on the tick after a hauler's
    /// transfer into the nuker and every tick the Standard tier runs while its ghodium hauler has
    /// work. It is also how long a nuker waits after a refused `launchNuke`. Unit: ticks.
    pub read_ticks: u32,
    /// The ticks between launch attempts while a nuker is ready. Each attempt judges up to 4
    /// targets from the atlas and asks one observer look. Unit: ticks.
    pub launch_ticks: u32,
    /// How long a target the look refused (it does not open, or no look came back) waits before
    /// it is judged again. Unit: ticks.
    pub retry_ticks: u32,
    /// The margin added to a booked sortie's lead (its members' spawn ticks and its walk) before
    /// the landing. Unit: ticks.
    pub lead_ticks: u32,
}

/// Nuker values for the official MMO.
pub const NUKES_MMO: NukesConfig = NukesConfig {
    enabled: true,
    hauler_carry: 10,
    read_ticks: 100,
    launch_ticks: 500,
    retry_ticks: 5_000,
    lead_ticks: 300,
};

/// The siege breaker (ROADMAP P11, SPEC §4b, ADR-061, `offense::breaker`): one creep of TOUGH, WORK
/// and MOVE parts that dismantles the nearest enemy economy structure. P11.1 to P11.4 add the body
/// solver's, the targeting's, the breach's and the survival rules' values, and P11.5 (ADR-065) the
/// launch's cap and cooldown; its energy and bucket gates are the offense budget's (ADR-053,
/// `offense.bucket_min`). `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BreakerConfig {
    /// The most the breaker's walk of its route may take beyond one step a tick, in percent of its
    /// steps: the solver gives it the fewest MOVE parts whose walk (each step's ticks from the
    /// fatigue rules on its road, plain or swamp tile) stays within it (the user's "Route mix with
    /// slack"). 0 asks for one step a tick on every tile, swamp included. Default 25. Unit:
    /// percent. Safe range 0 to 400.
    pub route_slack_pct: u32,
    /// The steps a plan from the atlas (which counts towers but not where they stand) assumes the
    /// breaker walks under every tower's full fire before it reaches its post. Default 10. Unit:
    /// steps. Safe range 0 to 50 (`ROOM_SIZE`).
    pub intel_approach_steps: u32,
    /// How much cheaper another economy structure's way must be before the breaker leaves the
    /// target it has for it (P11.2, ADR-062, the user's "Switch when much cheaper"): it switches
    /// only to one whose way costs at most (100 - this) percent of the current one's, and less. At
    /// its post the current one's way costs only the rampart on it, so an unshielded target is
    /// never left there. Default 25. Unit: percent. Safe range 0 to 100 (0: any cheaper way; 100: only a structure
    /// it can strike from where it stands).
    pub retarget_pct: u32,
    /// The failed steps in a row into one tile after which the breaker goes around it (P11.3,
    /// ADR-063, the user's "Wait, then go around"): a step fails when a creep stands on the tile
    /// and does not move away, which no read of the room's structures shows and the breaker cannot
    /// dismantle. The next whole read then plans with that tile closed, and a way around once
    /// taken holds until the target falls; with no way around within `breaker.detour_steps`, it
    /// keeps the way and waits, stepping into the tile each tick, and the caller's own whole reads
    /// weigh the way around again after as many failed steps more. So a defender in a broken gap
    /// costs at most one whole read the caller did not plan, and a second search on the plans that
    /// weigh or hold a way around. Default 3. Unit: failed steps.
    /// Safe range 1 to 100 (1: around at the first failed step; above about 100 the breaker idles
    /// a large share of its life before it goes around).
    pub stuck_ticks: u32,
    /// The most a way around the tiles the breaker's steps failed into may cost beyond the open way,
    /// the way with no tile closed (P11.3, ADR-063, the user's "Cap in steps"), in plain steps (each
    /// the movement profile's plain cost, `MOVE_COST_PLAIN` by default). Walls can be dismantled, so
    /// closing a tile almost always leaves some way, often through a wall of millions of hits that
    /// would outlast the breaker; past this cap it keeps its way and waits. Every plan checks the
    /// ways around it holds against the same cap and drops them past it. 20 is about 20 ticks at the body
    /// solver's MOVE parts (one plain step a tick, `breaker.route_slack_pct`). Default 20. Unit:
    /// plain steps. Safe range 0 to 200 (0: only a way around that costs no more; 200: four room
    /// widths of plain steps).
    pub detour_steps: u32,
    /// The "no regrets" threshold (P11.4, ADR-064, the user's "Reserve after the kill"): once the
    /// breaker has destroyed a target, it starts the next one only while its TOUGH hits left cover
    /// the next fight's worst fire and, held back, the walk out of the room under every tower's
    /// fire (`offense.fire_margin_pct` included) plus this share of it; otherwise it leaves. The
    /// walk out starts with one tick on the tile it leaves from (the kill tick, whose fire lands
    /// after the strike that fells the target, V278, or a tick spent waiting for its next plan).
    /// The first target is finished as its plan sized it (ADR-061's "Kill, then the rules"). The
    /// default, 25, is a guess: it covers a few steps of the walk out lost to a creep in the way.
    /// Unit: percent of the walk out's TOUGH hits. Safe range 0 to 400 (0: exactly the walk out's
    /// fire as the model counts it, margin included; 400: five times it, leaving after the first
    /// kill but for a short, quiet walk).
    pub no_regrets_pct: u32,
    /// The ticks of strikes in a row that take no hits off what the breaker strikes (no new low and
    /// no fall) after which it leaves as not paying off (P11.4, ADR-064, the user's "Stalled
    /// strikes"). The survival rules already require its dismantle to beat every tower's repair,
    /// so each strike should take hits off; a stall means what the model leaves out, such as a
    /// power creep's `PWR_FORTIFY` on a rampart (V519), creeps repairing, or a rebuild. Default 10.
    /// Unit: ticks of strikes. Safe range 1 to 1500 (`CREEP_LIFE_TIME`; 1: the first strike with
    /// no new low).
    pub payoff_ticks: u32,
    /// The most breakers out at once, the bot over (P11.5, ADR-065, SPEC §4b's "global cap"). It
    /// is counted apart from `offense.max_sorties`, which caps the squads. Breakers launch whenever
    /// `offense.enabled` is on (the user's "On with offense"); 0 launches none, the breakers' own
    /// off switch. Default 1 (SPEC §4b: "one creep at a time"). Unit: breakers. Safe range 0 to 4.
    pub max_active: u32,
    /// The ticks from one breaker's launch to the next one's (P11.5, ADR-065, SPEC §4b's
    /// "configurable cooldown"). The cooldown is heap state: after a global reset it counts from
    /// the reset, as the offense budget treats a reset as its whole share spent (ADR-053). Default
    /// 5000, about three creep lives (`CREEP_LIFE_TIME` 1500), the user's choice; P11.6's
    /// telemetry tunes it. Unit: ticks. Safe range 0 to 100000 (0: a launch whenever the cap and
    /// the gates allow).
    pub cooldown_ticks: u32,
}

/// Breaker values for the official MMO.
pub const BREAKER_MMO: BreakerConfig = BreakerConfig {
    route_slack_pct: 25,
    intel_approach_steps: 10,
    retarget_pct: 25,
    stuck_ticks: 3,
    detour_steps: 20,
    no_regrets_pct: 25,
    payoff_ticks: 10,
    max_active: 1,
    cooldown_ticks: 5_000,
};

/// The debug overlays (ROADMAP P12, SPEC §4c, `visuals`): drawings in the game's room view of the
/// sorties' squads, the siege breakers' targets, and the offense creeps' paths. They are drawn only
/// in a build with rustedscreep-wasm's `visuals` feature, as the Optional job `visuals`; without the
/// feature these values change nothing. `docs/TUNING.md` gives each one's rationale and safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisualsConfig {
    /// Draws the overlays in a `visuals` build. Off, the job draws nothing and makes no JS call.
    /// Default on, since a build carries the feature only when the user asks for it. Unit: flag.
    pub enabled: bool,
    /// The most tiles of an offense creep's path drawn ahead of it, traced on the flow field (each
    /// tile's path cost to the goal) its last move request used. 0 draws no path. Default 20.
    /// Unit: tiles. Safe range 0 to 100.
    pub path_tiles: u32,
}

/// The MMO's overlay settings.
pub const VISUALS_MMO: VisualsConfig = VisualsConfig {
    enabled: true,
    path_tiles: 20,
};

/// `offense.rotate_margin`'s default: one tower's attack at its longest range (V239), 150. Unit:
/// hit points.
///
/// Uses: rustedscreep_consts::{TOWER_POWER_ATTACK, TOWER_FALLOFF}.
const OFFENSE_ROTATE_MARGIN: u32 = (TOWER_POWER_ATTACK as f64 * (1.0 - TOWER_FALLOFF)) as u32;

/// `offense.income_pct`'s default (ADR-053). Unit: percent.
const OFFENSE_INCOME_PCT: u32 = 25;

/// `offense.base_cost`'s default: a two-source home's yield per creep life at the default
/// `offense.income_pct`. An override of `offense.income_pct` does not move it.
///
/// Uses: rustedscreep_consts::{SOURCE_ENERGY_CAPACITY, ENERGY_REGEN_TIME, CREEP_LIFE_TIME}.
const OFFENSE_BASE_COST: u32 =
    2 * SOURCE_ENERGY_CAPACITY / ENERGY_REGEN_TIME * CREEP_LIFE_TIME * OFFENSE_INCOME_PCT / 100;

/// Every subsystem's thresholds: one server profile's values, or those values with the runtime
/// overrides applied ([`overrides::Store::config`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub loader: LoaderConfig,
    pub scheduler: SchedulerConfig,
    pub profiler: ProfilerConfig,
    pub persist: PersistConfig,
    pub log: LogConfig,
    pub cache: CacheConfig,
    pub movement: MovementConfig,
    pub spawn: SpawnConfig,
    pub opening: OpeningConfig,
    pub mining: MiningConfig,
    pub links: LinkConfig,
    pub repair: RepairConfig,
    pub hauling: HaulingConfig,
    pub upgrading: UpgradingConfig,
    pub planner: PlannerConfig,
    pub remote: RemoteConfig,
    pub sign: SignConfig,
    pub scout: ScoutConfig,
    pub claim: ClaimConfig,
    pub defense: DefenseConfig,
    pub upkeep: UpkeepConfig,
    pub minerals: MineralsConfig,
    pub labs: LabsConfig,
    pub factory: FactoryConfig,
    pub terminals: TerminalsConfig,
    pub market: MarketConfig,
    pub power: PowerConfig,
    pub power_creeps: PowerCreepsConfig,
    pub pixels: PixelsConfig,
    pub offense: OffenseConfig,
    pub nukes: NukesConfig,
    pub breaker: BreakerConfig,
    pub visuals: VisualsConfig,
}

/// A server profile: a name and its values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    pub name: &'static str,
    pub config: Config,
}

/// The official MMO's profile (the core track's only one).
pub const MMO: Profile = Profile {
    name: "mmo",
    config: Config {
        loader: LOADER_MMO,
        scheduler: SCHEDULER_MMO,
        profiler: PROFILER_MMO,
        persist: PERSIST_MMO,
        log: LOG_MMO,
        cache: CACHE_MMO,
        movement: MOVEMENT_MMO,
        spawn: SPAWN_MMO,
        opening: OPENING_MMO,
        mining: MINING_MMO,
        links: LINK_MMO,
        repair: REPAIR_MMO,
        hauling: HAULING_MMO,
        upgrading: UPGRADING_MMO,
        planner: PLANNER_MMO,
        remote: REMOTE_MMO,
        sign: SIGN_MMO,
        scout: SCOUT_MMO,
        claim: CLAIM_MMO,
        defense: DEFENSE_MMO,
        upkeep: UPKEEP_MMO,
        minerals: MINERALS_MMO,
        labs: LABS_MMO,
        factory: FACTORY_MMO,
        terminals: TERMINALS_MMO,
        market: MARKET_MMO,
        power: POWER_MMO,
        power_creeps: POWER_CREEPS_MMO,
        pixels: PIXELS_MMO,
        offense: OFFENSE_MMO,
        nukes: NUKES_MMO,
        breaker: BREAKER_MMO,
        visuals: VISUALS_MMO,
    },
};

/// Every profile, [`MMO`] first. TUNING.md's default column holds `MMO`'s values, and its profile
/// column names each other profile whose value differs (the doc-sync test checks both).
pub static PROFILES: [Profile; 1] = [MMO];

impl Profile {
    /// The profile named `name`.
    pub fn by_name(name: &str) -> Option<&'static Self> {
        PROFILES.iter().find(|p| p.name == name)
    }
}

/// A value as the field table reads and writes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Value {
    Number(u32),
    Flag(bool),
    Level(LogLevel),
    Recovery(RecoveryMode),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Number(n) => write!(f, "{n}"),
            Self::Flag(b) => f.write_str(if b { "true" } else { "false" }),
            Self::Level(l) => f.write_str(l.as_str()),
            Self::Recovery(r) => f.write_str(r.as_str()),
        }
    }
}

/// What a field holds, with its safe range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A whole number from `min` to `max` inclusive; a runtime override outside is clamped.
    Number { min: u32, max: u32 },
    /// `true` or `false`.
    Flag,
    /// Any [`LogLevel`] (warn to trace).
    Level,
    /// Any [`RecoveryMode`].
    Recovery,
}

impl fmt::Display for Kind {
    /// The safe range as TUNING.md's safe-range column starts: `5 to 50`, `true or false`, ...
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Number { min, max } => write!(f, "{min} to {max}"),
            Self::Flag => f.write_str("true or false"),
            Self::Level => f.write_str("warn, info, debug or trace"),
            Self::Recovery => f.write_str("halt or reinstantiate"),
        }
    }
}

/// One config field: how to find, check, read and change it.
pub struct Field {
    /// The runtime key, `group.field` (for example `scheduler.tick_reserve_pct`).
    pub key: &'static str,
    /// The field's name in TUNING.md (for example `SchedulerConfig::tick_reserve_pct`).
    pub tuning: &'static str,
    /// What it holds and its safe range.
    pub kind: Kind,
    /// Whether a runtime override may change it. The loader's values are built into the bundle; the
    /// profiler's and the segment ids are fixed for a global (a changed window length would split a
    /// statistics window, a changed id would orphan its segment); a gate's target is read by no tick.
    pub runtime: bool,
    /// Reads the field.
    pub get: fn(&Config) -> Value,
    /// Writes the field; false when the value is the wrong kind or does not fit the field's type
    /// (nothing is written then). It does not check the safe range.
    pub set: fn(&mut Config, Value) -> bool,
}

impl Field {
    /// Whether `value` is this field's kind and inside its safe range.
    pub fn accepts(&self, value: Value) -> bool {
        match (self.kind, value) {
            (Kind::Number { min, max }, Value::Number(n)) => (min..=max).contains(&n),
            (Kind::Flag, Value::Flag(_))
            | (Kind::Level, Value::Level(_))
            | (Kind::Recovery, Value::Recovery(_)) => true,
            _ => false,
        }
    }
}

/// The integer types config fields use, so one macro serves them all.
trait Num: Copy {
    fn widen(self) -> u32;
    fn narrow(n: u32) -> Option<Self>;
}

impl Num for u32 {
    fn widen(self) -> u32 {
        self
    }
    fn narrow(n: u32) -> Option<Self> {
        Some(n)
    }
}

impl Num for u8 {
    fn widen(self) -> u32 {
        u32::from(self)
    }
    fn narrow(n: u32) -> Option<Self> {
        u8::try_from(n).ok()
    }
}

macro_rules! number {
    ($group:ident, $strukt:literal, $name:ident, $min:expr, $max:expr, $runtime:expr) => {
        Field {
            key: concat!(stringify!($group), ".", stringify!($name)),
            tuning: concat!($strukt, "::", stringify!($name)),
            kind: Kind::Number {
                min: $min,
                max: $max,
            },
            runtime: $runtime,
            get: |c| Value::Number(Num::widen(c.$group.$name)),
            set: |c, v| match v {
                Value::Number(n) => match Num::narrow(n) {
                    Some(n) => {
                        c.$group.$name = n;
                        true
                    }
                    None => false,
                },
                _ => false,
            },
        }
    };
}

macro_rules! flag {
    ($group:ident, $strukt:literal, $name:ident, $runtime:expr) => {
        Field {
            key: concat!(stringify!($group), ".", stringify!($name)),
            tuning: concat!($strukt, "::", stringify!($name)),
            kind: Kind::Flag,
            runtime: $runtime,
            get: |c| Value::Flag(c.$group.$name),
            set: |c, v| match v {
                Value::Flag(b) => {
                    c.$group.$name = b;
                    true
                }
                _ => false,
            },
        }
    };
}

/// Fields in [`FIELDS`].
pub const FIELD_COUNT: usize = 282;

/// Every config field, in TUNING.md's order, with its safe range: the code constants that runtime
/// overrides are clamped to and that TUNING.md's safe-range column must start with. Where a range
/// also depends on another field, [`RULES`] states it.
///
/// Uses: rustedscreep_consts::{CPU_BUCKET_MAX (10000), extra::MEMORY_SEGMENT_COUNT (100),
/// MEMORY_SEGMENT_ACTIVE_LIMIT (10), extra::MEMORY_SEGMENT_SAVE_LIMIT (10), LINK_CAPACITY (800),
/// MAX_CONSTRUCTION_SITES (100)}
/// for the bounds named after them; the config tests check each one against its constant.
pub static FIELDS: [Field; FIELD_COUNT] = [
    number!(loader, "LoaderConfig", boot_bucket_min, 0, 10_000, false),
    flag!(loader, "LoaderConfig", boot_split_ticks, false),
    Field {
        key: "loader.recovery_mode",
        tuning: "LoaderConfig::recovery_mode",
        kind: Kind::Recovery,
        runtime: false,
        get: |c| Value::Recovery(c.loader.recovery_mode),
        set: |c, v| match v {
            Value::Recovery(r) => {
                c.loader.recovery_mode = r;
                true
            }
            _ => false,
        },
    },
    number!(
        loader,
        "LoaderConfig",
        backoff_window_ticks,
        100,
        20_000,
        false
    ),
    number!(loader, "LoaderConfig", backoff_incidents, 1, 20, false),
    number!(loader, "LoaderConfig", backoff_base_ticks, 1, 20_000, false),
    number!(loader, "LoaderConfig", backoff_max_ticks, 1, 20_000, false),
    number!(loader, "LoaderConfig", notify_group_minutes, 0, 1440, false),
    number!(loader, "LoaderConfig", trap_test_max, 10, 100, false),
    number!(scheduler, "SchedulerConfig", tick_reserve_pct, 5, 50, true),
    number!(
        scheduler,
        "SchedulerConfig",
        standard_bucket_min,
        CPU_TICK_LIMIT_MAX,
        10_000,
        true
    ),
    number!(
        scheduler,
        "SchedulerConfig",
        optional_bucket_min,
        CPU_TICK_LIMIT_MAX,
        10_000,
        true
    ),
    number!(
        scheduler,
        "SchedulerConfig",
        bucket_target,
        CPU_TICK_LIMIT_MAX,
        10_000,
        true
    ),
    number!(
        scheduler,
        "SchedulerConfig",
        surplus_spread_ticks,
        10,
        10_000,
        true
    ),
    number!(
        scheduler,
        "SchedulerConfig",
        optional_warmup_loops,
        1,
        100,
        true
    ),
    number!(
        scheduler,
        "SchedulerConfig",
        max_units_per_sample,
        1,
        256,
        true
    ),
    number!(
        scheduler,
        "SchedulerConfig",
        bad_samples_to_break,
        1,
        8,
        true
    ),
    number!(
        scheduler,
        "SchedulerConfig",
        fault_reports_per_window,
        1,
        100,
        true
    ),
    number!(
        scheduler,
        "SchedulerConfig",
        fault_window_ticks,
        10,
        10_000,
        true
    ),
    number!(
        profiler,
        "ProfilerConfig",
        window_loops,
        1000,
        10_000,
        false
    ),
    number!(profiler, "ProfilerConfig", history_windows, 1, 32, false),
    number!(profiler, "ProfilerConfig", stats_segment, 0, 99, false),
    number!(persist, "PersistConfig", max_active_segments, 1, 9, true),
    number!(persist, "PersistConfig", load_retries, 1, 20, true),
    number!(persist, "PersistConfig", max_writes_per_tick, 1, 10, true),
    number!(persist, "PersistConfig", self_test_segment, 0, 99, false),
    number!(persist, "PersistConfig", config_segment, 0, 99, false),
    number!(persist, "PersistConfig", planner_segment, 0, 99, false),
    number!(persist, "PersistConfig", sign_segment, 0, 99, false),
    number!(persist, "PersistConfig", atlas_segment, 0, 99, false),
    number!(persist, "PersistConfig", allies_segment, 0, 99, false),
    number!(persist, "PersistConfig", telemetry_segment, 0, 99, false),
    Field {
        key: "log.level",
        tuning: "LogConfig::level",
        kind: Kind::Level,
        runtime: true,
        get: |c| Value::Level(c.log.level),
        set: |c, v| match v {
            Value::Level(l) => {
                c.log.level = l;
                true
            }
            _ => false,
        },
    },
    number!(log, "LogConfig", skip_window_ticks, 10, 10_000, true),
    number!(
        log,
        "LogConfig",
        consts_findings,
        0,
        crate::consts_check::MAX_FINDINGS as u32,
        true
    ),
    flag!(cache, "CacheConfig", structure_static, true),
    flag!(cache, "CacheConfig", movement_grid, true),
    flag!(cache, "CacheConfig", flow_fields, true),
    number!(cache, "CacheConfig", naive_max_ticks, 1, 10_000, true),
    number!(cache, "CacheConfig", naive_stop_bucket, 0, 10_000, true),
    number!(movement, "MovementConfig", road_cost, 1, 25, true),
    number!(movement, "MovementConfig", plain_cost, 1, 25, true),
    number!(movement, "MovementConfig", swamp_cost, 1, 25, true),
    number!(
        movement,
        "MovementConfig",
        scan_interval_ticks,
        1,
        1000,
        true
    ),
    number!(movement, "MovementConfig", rescan_min_ticks, 1, 1000, true),
    number!(movement, "MovementConfig", field_cache_size, 1, 256, true),
    number!(
        movement,
        "MovementConfig",
        field_idle_ticks,
        1,
        10_000,
        true
    ),
    number!(movement, "MovementConfig", stuck_ticks, 1, 20, true),
    number!(
        movement,
        "MovementConfig",
        detour_max_pops,
        100,
        20_000,
        true
    ),
    number!(movement, "MovementConfig", shove_depth, 0, 3, true),
    number!(movement, "MovementConfig", shove_claims, 16, 4096, true),
    number!(
        movement,
        "MovementConfig",
        immobile_retry_ticks,
        1,
        1000,
        true
    ),
    number!(movement, "MovementConfig", suspect_ticks, 1, 1000, true),
    number!(movement, "MovementConfig", route_max_ops, 500, 50_000, true),
    number!(movement, "MovementConfig", route_max_rooms, 2, 64, true),
    number!(
        movement,
        "MovementConfig",
        route_ttl_ticks,
        100,
        20_000,
        true
    ),
    number!(movement, "MovementConfig", route_retry_ticks, 1, 5000, true),
    number!(movement, "MovementConfig", route_cache_size, 4, 1024, true),
    number!(spawn, "SpawnConfig", hold_ticks, 1, 1500, true),
    number!(spawn, "SpawnConfig", help_range, 0, 10, true),
    flag!(spawn, "SpawnConfig", replace, true),
    number!(spawn, "SpawnConfig", replace_margin_ticks, 0, 300, true),
    flag!(spawn, "SpawnConfig", refill_from_stores, true),
    number!(opening, "OpeningConfig", max_workers, 1, 50, true),
    number!(opening, "OpeningConfig", min_workers, 1, 10, true),
    number!(opening, "OpeningConfig", wait_ticks, 50, 3000, true),
    number!(opening, "OpeningConfig", scavenge_min, 1, 1000, true),
    number!(
        opening,
        "OpeningConfig",
        downgrade_guard_ticks,
        100,
        20_000,
        true
    ),
    number!(opening, "OpeningConfig", min_upgraders, 0, 10, true),
    number!(opening, "OpeningConfig", stall_ticks, 100, 20_000, true),
    flag!(opening, "OpeningConfig", place_extensions, true),
    number!(opening, "OpeningConfig", body_slack_pct, 0, 25, true),
    flag!(mining, "MiningConfig", enabled, true),
    flag!(mining, "MiningConfig", place_containers, true),
    number!(
        mining,
        "MiningConfig",
        harvest_efficiency_pct,
        50,
        100,
        false
    ),
    flag!(links, "LinkConfig", enabled, true),
    flag!(links, "LinkConfig", place_links, true),
    number!(links, "LinkConfig", source_links, 0, 5, true),
    number!(links, "LinkConfig", send_min, 1, LINK_CAPACITY / 2, true),
    number!(links, "LinkConfig", hold_ticks, 1, CREEP_LIFE_TIME, true),
    flag!(repair, "RepairConfig", enabled, true),
    number!(repair, "RepairConfig", start_pct, 10, 99, true),
    number!(repair, "RepairConfig", walk_pct, 5, 99, true),
    flag!(hauling, "HaulingConfig", enabled, true),
    flag!(hauling, "HaulingConfig", place_container, true),
    number!(hauling, "HaulingConfig", container_level, 1, 8, true),
    number!(hauling, "HaulingConfig", max_per_source, 1, 10, true),
    number!(hauling, "HaulingConfig", margin_pct, 0, 100, true),
    number!(
        hauling,
        "HaulingConfig",
        tower_refill_min,
        1,
        TOWER_CAPACITY,
        true
    ),
    number!(hauling, "HaulingConfig", stray_min, 1, 1000, true),
    number!(hauling, "HaulingConfig", stray_wait_ticks, 0, 1500, true),
    flag!(upgrading, "UpgradingConfig", enabled, true),
    number!(upgrading, "UpgradingConfig", free_tiles, 0, 8, true),
    number!(upgrading, "UpgradingConfig", worker_repeats, 1, 16, true),
    number!(
        upgrading,
        "UpgradingConfig",
        crew_grace_ticks,
        1,
        CREEP_LIFE_TIME,
        true
    ),
    flag!(planner, "PlannerConfig", enabled, true),
    flag!(planner, "PlannerConfig", replace, true),
    flag!(planner, "PlannerConfig", storage, true),
    flag!(planner, "PlannerConfig", towers, true),
    flag!(planner, "PlannerConfig", ramparts, true),
    flag!(planner, "PlannerConfig", late, true),
    flag!(planner, "PlannerConfig", observer, true),
    flag!(planner, "PlannerConfig", minerals, true),
    flag!(planner, "PlannerConfig", labs, true),
    flag!(planner, "PlannerConfig", factory, true),
    flag!(planner, "PlannerConfig", power, true),
    number!(
        planner,
        "PlannerConfig",
        max_sites,
        1,
        MAX_CONSTRUCTION_SITES,
        true
    ),
    number!(planner, "PlannerConfig", verify_ticks, 10, 10_000, true),
    number!(planner, "PlannerConfig", hub_clearance, 2, 5, false),
    number!(planner, "PlannerConfig", exposed_penalty, 0, 50, false),
    flag!(remote, "RemoteConfig", enabled, true),
    number!(remote, "RemoteConfig", max_rooms, 1, 8, true),
    number!(remote, "RemoteConfig", min_level, 1, 8, true),
    number!(remote, "RemoteConfig", spawn_permille, 0, 1000, true),
    number!(
        remote,
        "RemoteConfig",
        max_sites,
        1,
        MAX_CONSTRUCTION_SITES,
        true
    ),
    number!(remote, "RemoteConfig", container_repair_pct, 1, 99, true),
    number!(remote, "RemoteConfig", road_read_ticks, 1, 100, true),
    number!(
        remote,
        "RemoteConfig",
        rescout_ticks,
        CREEP_LIFE_TIME,
        1_500_000,
        true
    ),
    number!(
        remote,
        "RemoteConfig",
        evacuate_ticks,
        1,
        CREEP_LIFE_TIME * 10,
        true
    ),
    number!(
        remote,
        "RemoteConfig",
        abandon_ticks,
        CREEP_LIFE_TIME,
        1_500_000,
        true
    ),
    number!(remote, "RemoteConfig", contest_threats, 1, 100, true),
    number!(
        remote,
        "RemoteConfig",
        audit_ticks,
        CREEP_LIFE_TIME,
        150_000,
        true
    ),
    number!(remote, "RemoteConfig", creep_ucpu, 0, 1_000_000, true),
    number!(
        remote,
        "RemoteConfig",
        horizon_ticks,
        CREEP_LIFE_TIME,
        1_500_000,
        true
    ),
    number!(remote, "RemoteConfig", slack_pct, 0, 25, true),
    flag!(sign, "SignConfig", enabled, true),
    number!(sign, "SignConfig", min_level, 1, 8, true),
    number!(sign, "SignConfig", max_distance, 1, 64, true),
    number!(
        sign,
        "SignConfig",
        recheck_ticks,
        CREEP_LIFE_TIME,
        10_000_000,
        true
    ),
    number!(
        sign,
        "SignConfig",
        retry_ticks,
        CREEP_LIFE_TIME,
        10_000_000,
        true
    ),
    number!(sign, "SignConfig", max_deaths, 1, 10, true),
    number!(sign, "SignConfig", max_overwrites, 1, 10, true),
    number!(sign, "SignConfig", damage_margin_pct, 0, 200, true),
    number!(
        sign,
        "SignConfig",
        life_margin_ticks,
        0,
        CREEP_LIFE_TIME / 2,
        true
    ),
    number!(sign, "SignConfig", route_max_ops, 1000, 100_000, true),
    number!(sign, "SignConfig", route_max_rooms, 1, 64, true),
    number!(sign, "SignConfig", save_ticks, 1, 10_000, true),
    flag!(scout, "ScoutConfig", enabled, true),
    flag!(scout, "ScoutConfig", observers, true),
    number!(scout, "ScoutConfig", min_level, 1, 8, true),
    number!(scout, "ScoutConfig", max_distance, 1, 20, true),
    number!(
        scout,
        "ScoutConfig",
        refresh_ticks,
        CREEP_LIFE_TIME,
        10_000_000,
        true
    ),
    number!(scout, "ScoutConfig", max_reads, 1, 20, true),
    number!(
        scout,
        "ScoutConfig",
        life_margin_ticks,
        0,
        CREEP_LIFE_TIME / 2,
        true
    ),
    number!(scout, "ScoutConfig", route_max_ops, 1000, 100_000, true),
    number!(scout, "ScoutConfig", route_max_rooms, 1, 64, true),
    number!(scout, "ScoutConfig", save_ticks, 1, 10_000, true),
    flag!(claim, "ClaimConfig", enabled, true),
    number!(claim, "ClaimConfig", min_sources, 1, 4, true),
    number!(claim, "ClaimConfig", max_distance, 1, 20, true),
    number!(claim, "ClaimConfig", remote_pct, 0, 100, true),
    number!(claim, "ClaimConfig", distance_cost, 0, 20_000, true),
    number!(claim, "ClaimConfig", threat_range, 0, 5, true),
    number!(claim, "ClaimConfig", foreign_cost, 0, 100_000, true),
    number!(claim, "ClaimConfig", plan_count, 1, 10, true),
    number!(claim, "ClaimConfig", score_ticks, 10, 100_000, true),
    flag!(claim, "ClaimConfig", claimers, true),
    number!(claim, "ClaimConfig", min_home_level, 1, 8, true),
    number!(claim, "ClaimConfig", retry_ticks, 100, 100_000, true),
    number!(claim, "ClaimConfig", cpu_pct, 10, 100, true),
    number!(claim, "ClaimConfig", cpu_mean_loops, 1, 100_000, true),
    number!(
        defense,
        "DefenseConfig",
        threat_end_ticks,
        1,
        CREEP_LIFE_TIME,
        true
    ),
    number!(defense, "DefenseConfig", threat_log_ticks, 1, 10_000, true),
    number!(
        defense,
        "DefenseConfig",
        max_kill_ticks,
        1,
        CREEP_LIFE_TIME / 3,
        true
    ),
    number!(
        defense,
        "DefenseConfig",
        heal_reserve,
        0,
        TOWER_CAPACITY,
        true
    ),
    number!(defense, "DefenseConfig", miss_ticks, 1, 100, true),
    flag!(defense, "DefenseConfig", safe_mode, true),
    number!(defense, "DefenseConfig", safe_mode_lead, 1, 10, true),
    number!(defense, "DefenseConfig", safe_mode_calls, 1, 10, true),
    flag!(defense, "DefenseConfig", defenders, true),
    number!(defense, "DefenseConfig", max_defenders, 1, 10, true),
    flag!(defense, "DefenseConfig", remote_defenders, true),
    number!(defense, "DefenseConfig", max_remote_defenders, 1, 5, true),
    number!(defense, "DefenseConfig", remote_loss_pct, 10, 50, true),
    flag!(upkeep, "UpkeepConfig", enabled, true),
    number!(
        upkeep,
        "UpkeepConfig",
        read_ticks,
        10,
        RAMPART_DECAY_TIME - 1,
        true
    ),
    number!(upkeep, "UpkeepConfig", road_start_pct, 5, 99, true),
    number!(upkeep, "UpkeepConfig", road_urgent_pct, 1, 99, true),
    number!(upkeep, "UpkeepConfig", rampart_permille, 1, 1000, true),
    number!(upkeep, "UpkeepConfig", rampart_start_pct, 10, 99, true),
    number!(
        upkeep,
        "UpkeepConfig",
        rampart_floor,
        RAMPART_DECAY_AMOUNT + 1,
        RAMPART_HITS_MAX_RCL2,
        true
    ),
    number!(
        upkeep,
        "UpkeepConfig",
        rampart_refill,
        RAMPART_DECAY_AMOUNT + 1,
        RAMPART_HITS_MAX_RCL2,
        true
    ),
    flag!(minerals, "MineralsConfig", enabled, true),
    number!(
        minerals,
        "MineralsConfig",
        stock_max,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    number!(
        minerals,
        "MineralsConfig",
        free_min,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    number!(
        minerals,
        "MineralsConfig",
        max_work,
        1,
        MAX_CREEP_SIZE - 1,
        true
    ),
    number!(minerals, "MineralsConfig", read_ticks, 1, 10_000, true),
    flag!(labs, "LabsConfig", enabled, true),
    number!(labs, "LabsConfig", goal_xgho2, 0, TERMINAL_CAPACITY, true),
    number!(labs, "LabsConfig", goal_xzh2o, 0, TERMINAL_CAPACITY, true),
    number!(labs, "LabsConfig", goal_xzho2, 0, TERMINAL_CAPACITY, true),
    number!(labs, "LabsConfig", goal_xlho2, 0, TERMINAL_CAPACITY, true),
    number!(labs, "LabsConfig", goal_xkho2, 0, TERMINAL_CAPACITY, true),
    number!(labs, "LabsConfig", goal_xuh2o, 0, TERMINAL_CAPACITY, true),
    number!(labs, "LabsConfig", goal_xgh2o, 0, TERMINAL_CAPACITY, true),
    number!(
        labs,
        "LabsConfig",
        batch_min,
        LAB_REACTION_AMOUNT,
        LAB_MINERAL_CAPACITY,
        true
    ),
    number!(
        labs,
        "LabsConfig",
        hauler_carry,
        1,
        MAX_CREEP_SIZE - 1,
        true
    ),
    number!(labs, "LabsConfig", read_ticks, 1, 10_000, true),
    flag!(factory, "FactoryConfig", enabled, true),
    number!(
        factory,
        "FactoryConfig",
        mineral_keep,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    number!(
        factory,
        "FactoryConfig",
        bar_max,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    number!(
        factory,
        "FactoryConfig",
        energy_keep,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    number!(
        factory,
        "FactoryConfig",
        energy_per_life,
        1,
        1_000_000,
        true
    ),
    number!(
        factory,
        "FactoryConfig",
        hauler_carry,
        1,
        MAX_CREEP_SIZE - 1,
        true
    ),
    number!(factory, "FactoryConfig", read_ticks, 1, 10_000, true),
    flag!(terminals, "TerminalsConfig", enabled, true),
    number!(
        terminals,
        "TerminalsConfig",
        mineral_keep,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    number!(
        terminals,
        "TerminalsConfig",
        send_min,
        1,
        TERMINAL_CAPACITY,
        true
    ),
    number!(
        terminals,
        "TerminalsConfig",
        energy_keep,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    number!(terminals, "TerminalsConfig", max_range, 1, 255, true),
    number!(terminals, "TerminalsConfig", read_ticks, 1, 10_000, true),
    flag!(market, "MarketConfig", enabled, true),
    number!(
        market,
        "MarketConfig",
        scan_ticks,
        TERMINAL_COOLDOWN,
        10_000,
        true
    ),
    number!(market, "MarketConfig", scan_orders, 1, 256, true),
    number!(
        market,
        "MarketConfig",
        min_amount,
        1,
        TERMINAL_CAPACITY,
        true
    ),
    number!(
        market,
        "MarketConfig",
        max_amount,
        1,
        TERMINAL_CAPACITY,
        true
    ),
    number!(market, "MarketConfig", buy_max_milli, 0, 1_000_000, true),
    number!(market, "MarketConfig", sell_min_milli, 0, 1_000_000, true),
    number!(market, "MarketConfig", credit_floor, 0, 1_000_000_000, true),
    number!(
        market,
        "MarketConfig",
        energy_keep,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    number!(
        market,
        "MarketConfig",
        buy_target,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    flag!(market, "MarketConfig", buy_needed, true),
    number!(
        market,
        "MarketConfig",
        sell_keep,
        0,
        TERMINAL_CAPACITY,
        true
    ),
    number!(market, "MarketConfig", commodity_pct, 0, 1_000, true),
    flag!(power, "PowerConfig", enabled, true),
    number!(power, "PowerConfig", build_min, 1, TERMINAL_CAPACITY, true),
    number!(
        power,
        "PowerConfig",
        hauler_carry,
        1,
        MAX_CREEP_SIZE - 1,
        true
    ),
    number!(power, "PowerConfig", read_ticks, 1, 10_000, true),
    flag!(power_creeps, "PowerCreepsConfig", enabled, true),
    flag!(power_creeps, "PowerCreepsConfig", upgrade, true),
    number!(
        power_creeps,
        "PowerCreepsConfig",
        read_ticks,
        1,
        10_000,
        true
    ),
    number!(
        power_creeps,
        "PowerCreepsConfig",
        renew_ticks,
        1,
        POWER_CREEP_LIFE_TIME - 1,
        true
    ),
    number!(
        power_creeps,
        "PowerCreepsConfig",
        ops_keep,
        0,
        OPERATOR_STORE_MAX,
        true
    ),
    number!(
        power_creeps,
        "PowerCreepsConfig",
        tower_reserve,
        0,
        OPERATOR_STORE_MAX,
        true
    ),
    number!(
        power_creeps,
        "PowerCreepsConfig",
        extension_pct,
        1,
        100,
        true
    ),
    flag!(pixels, "PixelsConfig", enabled, true),
    number!(
        pixels,
        "PixelsConfig",
        bucket_min,
        extra::PIXEL_CPU_COST_UPGRADED,
        CPU_BUCKET_MAX,
        true
    ),
    number!(pixels, "PixelsConfig", settle_ticks, 1, 1_000, true),
    flag!(offense, "OffenseConfig", enabled, true),
    number!(offense, "OffenseConfig", min_level, 1, 8, true),
    number!(offense, "OffenseConfig", income_pct, 1, 100, true),
    number!(offense, "OffenseConfig", cpu_pct, 1, 100, true),
    number!(offense, "OffenseConfig", launch_cpu_pct, 1, 100, true),
    number!(
        offense,
        "OffenseConfig",
        bucket_min,
        0,
        CPU_BUCKET_MAX,
        true
    ),
    number!(offense, "OffenseConfig", cpu_mean_loops, 1, 100_000, true),
    number!(
        offense,
        "OffenseConfig",
        max_distance,
        1,
        OBSERVER_RANGE,
        true
    ),
    number!(offense, "OffenseConfig", base_cost, 1, 1_000_000, true),
    number!(offense, "OffenseConfig", distance_cost, 0, 100_000, true),
    number!(
        offense,
        "OffenseConfig",
        rampart_hits,
        1,
        rampart_hits_max(8),
        true
    ),
    number!(offense, "OffenseConfig", creep_cost, 0, 100_000, true),
    number!(offense, "OffenseConfig", score_ticks, 1, 10_000, true),
    number!(offense, "OffenseConfig", rotate_margin, 0, 100_000, true),
    number!(offense, "OffenseConfig", group_spread, 1, 100, true),
    number!(offense, "OffenseConfig", fire_margin_pct, 100, 300, true),
    number!(offense, "OffenseConfig", abort_loss_pct, 0, 1_000, true),
    number!(offense, "OffenseConfig", max_sorties, 0, 4, true),
    number!(offense, "OffenseConfig", launch_ticks, 1, 10_000, true),
    number!(offense, "OffenseConfig", member_cpu, 1, 2_000, true),
    number!(offense, "OffenseConfig", rally_steps, 1, 40, true),
    number!(offense, "OffenseConfig", rally_range, 1, 10, true),
    number!(
        offense,
        "OffenseConfig",
        stage_ticks,
        100,
        CREEP_LIFE_TIME,
        true
    ),
    number!(
        offense,
        "OffenseConfig",
        boost_ticks,
        50,
        CREEP_LIFE_TIME,
        true
    ),
    number!(
        offense,
        "OffenseConfig",
        judge_ticks,
        1,
        CREEP_LIFE_TIME,
        true
    ),
    number!(offense, "OffenseConfig", judge_plays, 1, 200, true),
    number!(offense, "OffenseConfig", read_ticks, 1, 100, true),
    flag!(nukes, "NukesConfig", enabled, true),
    number!(
        nukes,
        "NukesConfig",
        hauler_carry,
        1,
        MAX_CREEP_SIZE - 1,
        true
    ),
    number!(nukes, "NukesConfig", read_ticks, 1, 10_000, true),
    number!(nukes, "NukesConfig", launch_ticks, 1, NUKER_COOLDOWN, true),
    number!(nukes, "NukesConfig", retry_ticks, 1, NUKE_LAND_TIME, true),
    number!(nukes, "NukesConfig", lead_ticks, 0, CREEP_LIFE_TIME, true),
    number!(breaker, "BreakerConfig", route_slack_pct, 0, 400, true),
    number!(
        breaker,
        "BreakerConfig",
        intel_approach_steps,
        0,
        ROOM_SIZE as u32,
        true
    ),
    number!(breaker, "BreakerConfig", retarget_pct, 0, 100, true),
    number!(breaker, "BreakerConfig", stuck_ticks, 1, 100, true),
    number!(breaker, "BreakerConfig", detour_steps, 0, 200, true),
    number!(breaker, "BreakerConfig", no_regrets_pct, 0, 400, true),
    number!(
        breaker,
        "BreakerConfig",
        payoff_ticks,
        1,
        CREEP_LIFE_TIME,
        true
    ),
    number!(breaker, "BreakerConfig", max_active, 0, 4, true),
    number!(breaker, "BreakerConfig", cooldown_ticks, 0, 100_000, true),
    flag!(visuals, "VisualsConfig", enabled, true),
    number!(visuals, "VisualsConfig", path_tiles, 0, 100, true),
];

/// The largest store an operator can have: `POWER_CREEP_STORE_PER_LEVEL × (POWER_CREEP_MAX_LEVEL +
/// 1)` (V469), the bound of its ops fields. Unit: units.
///
/// Uses: rustedscreep_consts::extra::POWER_CREEP_STORE_PER_LEVEL, POWER_CREEP_MAX_LEVEL.
const OPERATOR_STORE_MAX: u32 = extra::POWER_CREEP_STORE_PER_LEVEL * (POWER_CREEP_MAX_LEVEL + 1);

/// The field with runtime key `key`, and its index in [`FIELDS`].
pub fn field(key: &str) -> Option<(usize, &'static Field)> {
    FIELDS.iter().enumerate().find(|(_, f)| f.key == key)
}

/// A constraint between two fields that their ranges cannot state.
pub struct Rule {
    /// The runtime keys of both fields.
    pub keys: [&'static str; 2],
    /// The constraint as people read it.
    pub text: &'static str,
    /// Whether `Config` satisfies it.
    pub holds: fn(&Config) -> bool,
}

/// Every cross-field constraint. Every profile satisfies all of them (the config test checks it), and
/// runtime overrides that break one are refused ([`overrides`]). TUNING.md's safe-range cell of each
/// field in a rule names the other field (the doc-sync test checks it).
///
/// Uses: rustedscreep_consts::CPU_TICK_LIMIT_MAX. Standard's gate is at least the boot gate plus
/// `CPU_TICK_LIMIT_MAX`: Standard switches on from the bucket at the start of the tick, and one tick
/// is billed about tickLimit at most (the scheduler stops every tier at the ceiling and the reserve
/// covers the rest), so a Standard tick leaves the bucket at or above the boot gate (TUNING.md).
pub static RULES: [Rule; 36] = [
    Rule {
        keys: ["loader.backoff_base_ticks", "loader.backoff_max_ticks"],
        text: "loader.backoff_base_ticks must be at most loader.backoff_max_ticks",
        holds: |c| c.loader.backoff_base_ticks <= c.loader.backoff_max_ticks,
    },
    Rule {
        keys: ["loader.boot_bucket_min", "scheduler.standard_bucket_min"],
        text: "scheduler.standard_bucket_min must be at least loader.boot_bucket_min + CPU_TICK_LIMIT_MAX",
        holds: |c| {
            c.scheduler.standard_bucket_min
                >= c.loader.boot_bucket_min.saturating_add(CPU_TICK_LIMIT_MAX)
        },
    },
    Rule {
        keys: [
            "scheduler.standard_bucket_min",
            "scheduler.optional_bucket_min",
        ],
        text: "scheduler.standard_bucket_min must be at most scheduler.optional_bucket_min",
        holds: |c| c.scheduler.standard_bucket_min <= c.scheduler.optional_bucket_min,
    },
    Rule {
        keys: ["scheduler.optional_bucket_min", "scheduler.bucket_target"],
        text: "scheduler.optional_bucket_min must be at most scheduler.bucket_target",
        holds: |c| c.scheduler.optional_bucket_min <= c.scheduler.bucket_target,
    },
    Rule {
        keys: ["profiler.stats_segment", "persist.self_test_segment"],
        text: "profiler.stats_segment and persist.self_test_segment must differ",
        holds: |c| c.profiler.stats_segment != c.persist.self_test_segment,
    },
    Rule {
        keys: ["profiler.stats_segment", "persist.config_segment"],
        text: "profiler.stats_segment and persist.config_segment must differ",
        holds: |c| c.profiler.stats_segment != c.persist.config_segment,
    },
    Rule {
        keys: ["opening.min_workers", "opening.max_workers"],
        text: "opening.min_workers must be at most opening.max_workers",
        holds: |c| c.opening.min_workers <= c.opening.max_workers,
    },
    Rule {
        keys: ["persist.self_test_segment", "persist.config_segment"],
        text: "persist.self_test_segment and persist.config_segment must differ",
        holds: |c| c.persist.self_test_segment != c.persist.config_segment,
    },
    Rule {
        keys: ["persist.planner_segment", "profiler.stats_segment"],
        text: "persist.planner_segment and profiler.stats_segment must differ",
        holds: |c| c.persist.planner_segment != c.profiler.stats_segment,
    },
    Rule {
        keys: ["persist.planner_segment", "persist.self_test_segment"],
        text: "persist.planner_segment and persist.self_test_segment must differ",
        holds: |c| c.persist.planner_segment != c.persist.self_test_segment,
    },
    Rule {
        keys: ["persist.planner_segment", "persist.config_segment"],
        text: "persist.planner_segment and persist.config_segment must differ",
        holds: |c| c.persist.planner_segment != c.persist.config_segment,
    },
    Rule {
        keys: ["persist.sign_segment", "profiler.stats_segment"],
        text: "persist.sign_segment and profiler.stats_segment must differ",
        holds: |c| c.persist.sign_segment != c.profiler.stats_segment,
    },
    Rule {
        keys: ["persist.sign_segment", "persist.self_test_segment"],
        text: "persist.sign_segment and persist.self_test_segment must differ",
        holds: |c| c.persist.sign_segment != c.persist.self_test_segment,
    },
    Rule {
        keys: ["persist.sign_segment", "persist.config_segment"],
        text: "persist.sign_segment and persist.config_segment must differ",
        holds: |c| c.persist.sign_segment != c.persist.config_segment,
    },
    Rule {
        keys: ["persist.sign_segment", "persist.planner_segment"],
        text: "persist.sign_segment and persist.planner_segment must differ",
        holds: |c| c.persist.sign_segment != c.persist.planner_segment,
    },
    Rule {
        keys: ["persist.atlas_segment", "profiler.stats_segment"],
        text: "persist.atlas_segment and profiler.stats_segment must differ",
        holds: |c| c.persist.atlas_segment != c.profiler.stats_segment,
    },
    Rule {
        keys: ["persist.atlas_segment", "persist.self_test_segment"],
        text: "persist.atlas_segment and persist.self_test_segment must differ",
        holds: |c| c.persist.atlas_segment != c.persist.self_test_segment,
    },
    Rule {
        keys: ["persist.atlas_segment", "persist.config_segment"],
        text: "persist.atlas_segment and persist.config_segment must differ",
        holds: |c| c.persist.atlas_segment != c.persist.config_segment,
    },
    Rule {
        keys: ["persist.atlas_segment", "persist.planner_segment"],
        text: "persist.atlas_segment and persist.planner_segment must differ",
        holds: |c| c.persist.atlas_segment != c.persist.planner_segment,
    },
    Rule {
        keys: ["persist.atlas_segment", "persist.sign_segment"],
        text: "persist.atlas_segment and persist.sign_segment must differ",
        holds: |c| c.persist.atlas_segment != c.persist.sign_segment,
    },
    Rule {
        keys: ["persist.allies_segment", "profiler.stats_segment"],
        text: "persist.allies_segment and profiler.stats_segment must differ",
        holds: |c| c.persist.allies_segment != c.profiler.stats_segment,
    },
    Rule {
        keys: ["persist.allies_segment", "persist.self_test_segment"],
        text: "persist.allies_segment and persist.self_test_segment must differ",
        holds: |c| c.persist.allies_segment != c.persist.self_test_segment,
    },
    Rule {
        keys: ["persist.allies_segment", "persist.config_segment"],
        text: "persist.allies_segment and persist.config_segment must differ",
        holds: |c| c.persist.allies_segment != c.persist.config_segment,
    },
    Rule {
        keys: ["persist.allies_segment", "persist.planner_segment"],
        text: "persist.allies_segment and persist.planner_segment must differ",
        holds: |c| c.persist.allies_segment != c.persist.planner_segment,
    },
    Rule {
        keys: ["persist.allies_segment", "persist.sign_segment"],
        text: "persist.allies_segment and persist.sign_segment must differ",
        holds: |c| c.persist.allies_segment != c.persist.sign_segment,
    },
    Rule {
        keys: ["persist.allies_segment", "persist.atlas_segment"],
        text: "persist.allies_segment and persist.atlas_segment must differ",
        holds: |c| c.persist.allies_segment != c.persist.atlas_segment,
    },
    Rule {
        keys: ["persist.telemetry_segment", "profiler.stats_segment"],
        text: "persist.telemetry_segment and profiler.stats_segment must differ",
        holds: |c| c.persist.telemetry_segment != c.profiler.stats_segment,
    },
    Rule {
        keys: ["persist.telemetry_segment", "persist.self_test_segment"],
        text: "persist.telemetry_segment and persist.self_test_segment must differ",
        holds: |c| c.persist.telemetry_segment != c.persist.self_test_segment,
    },
    Rule {
        keys: ["persist.telemetry_segment", "persist.config_segment"],
        text: "persist.telemetry_segment and persist.config_segment must differ",
        holds: |c| c.persist.telemetry_segment != c.persist.config_segment,
    },
    Rule {
        keys: ["persist.telemetry_segment", "persist.planner_segment"],
        text: "persist.telemetry_segment and persist.planner_segment must differ",
        holds: |c| c.persist.telemetry_segment != c.persist.planner_segment,
    },
    Rule {
        keys: ["persist.telemetry_segment", "persist.sign_segment"],
        text: "persist.telemetry_segment and persist.sign_segment must differ",
        holds: |c| c.persist.telemetry_segment != c.persist.sign_segment,
    },
    Rule {
        keys: ["persist.telemetry_segment", "persist.atlas_segment"],
        text: "persist.telemetry_segment and persist.atlas_segment must differ",
        holds: |c| c.persist.telemetry_segment != c.persist.atlas_segment,
    },
    Rule {
        keys: ["persist.telemetry_segment", "persist.allies_segment"],
        text: "persist.telemetry_segment and persist.allies_segment must differ",
        holds: |c| c.persist.telemetry_segment != c.persist.allies_segment,
    },
    Rule {
        keys: ["repair.walk_pct", "repair.start_pct"],
        text: "repair.walk_pct must be at most repair.start_pct",
        holds: |c| c.repair.walk_pct <= c.repair.start_pct,
    },
    Rule {
        keys: ["upkeep.road_urgent_pct", "upkeep.road_start_pct"],
        text: "upkeep.road_urgent_pct must be at most upkeep.road_start_pct",
        holds: |c| c.upkeep.road_urgent_pct <= c.upkeep.road_start_pct,
    },
    Rule {
        keys: ["upkeep.rampart_floor", "upkeep.rampart_refill"],
        text: "upkeep.rampart_floor must be at most upkeep.rampart_refill",
        holds: |c| c.upkeep.rampart_floor <= c.upkeep.rampart_refill,
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use rustedscreep_consts::extra::{MEMORY_SEGMENT_COUNT, MEMORY_SEGMENT_SAVE_LIMIT};
    use rustedscreep_consts::{CPU_BUCKET_MAX, MEMORY_SEGMENT_ACTIVE_LIMIT, StructureType};

    const TUNING: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/TUNING.md"));

    /// TUNING.md's rows of the field table, keyed by their first cell, with the seven cells of each.
    fn tuning_rows() -> Vec<(String, Vec<String>)> {
        TUNING
            .lines()
            .filter(|l| l.starts_with("| `") && l.contains("::"))
            .map(|l| {
                let cells: Vec<String> = l
                    .trim()
                    .trim_matches('|')
                    .split(" | ")
                    .map(|c| c.trim().to_string())
                    .collect();
                (cells.first().cloned().unwrap_or_default(), cells)
            })
            .collect()
    }

    fn by_key(key: &str) -> &'static Field {
        field(key).map(|(_, f)| f).expect("known key")
    }

    /// The runtime keys of one group's fields, in table order.
    fn group_keys(group: &str) -> Vec<&'static str> {
        FIELDS
            .iter()
            .filter(|f| f.key.split('.').next() == Some(group))
            .map(|f| f.key)
            .collect()
    }

    /// Exhaustive: adding a field to a config struct without a FIELDS entry fails this test, and the
    /// destructuring below stops compiling until the field is listed here.
    #[test]
    fn fields_cover_every_struct_field_once() {
        let LoaderConfig {
            boot_bucket_min: _,
            boot_split_ticks: _,
            recovery_mode: _,
            backoff_window_ticks: _,
            backoff_incidents: _,
            backoff_base_ticks: _,
            backoff_max_ticks: _,
            notify_group_minutes: _,
            trap_test_max: _,
        } = LOADER_MMO;
        let SchedulerConfig {
            tick_reserve_pct: _,
            standard_bucket_min: _,
            optional_bucket_min: _,
            bucket_target: _,
            surplus_spread_ticks: _,
            optional_warmup_loops: _,
            max_units_per_sample: _,
            bad_samples_to_break: _,
            fault_reports_per_window: _,
            fault_window_ticks: _,
        } = SCHEDULER_MMO;
        let ProfilerConfig {
            window_loops: _,
            history_windows: _,
            stats_segment: _,
        } = PROFILER_MMO;
        let PersistConfig {
            max_active_segments: _,
            load_retries: _,
            max_writes_per_tick: _,
            self_test_segment: _,
            config_segment: _,
            planner_segment: _,
            sign_segment: _,
            atlas_segment: _,
            allies_segment: _,
            telemetry_segment: _,
        } = PERSIST_MMO;
        let LogConfig {
            level: _,
            skip_window_ticks: _,
            consts_findings: _,
        } = LOG_MMO;
        let CacheConfig {
            structure_static: _,
            movement_grid: _,
            flow_fields: _,
            naive_max_ticks: _,
            naive_stop_bucket: _,
        } = CACHE_MMO;
        let MovementConfig {
            road_cost: _,
            plain_cost: _,
            swamp_cost: _,
            scan_interval_ticks: _,
            rescan_min_ticks: _,
            field_cache_size: _,
            field_idle_ticks: _,
            stuck_ticks: _,
            detour_max_pops: _,
            shove_depth: _,
            shove_claims: _,
            immobile_retry_ticks: _,
            suspect_ticks: _,
            route_max_ops: _,
            route_max_rooms: _,
            route_ttl_ticks: _,
            route_retry_ticks: _,
            route_cache_size: _,
        } = MOVEMENT_MMO;
        let Config {
            loader: _,
            scheduler: _,
            profiler: _,
            persist: _,
            log: _,
            cache: _,
            movement: _,
            spawn: _,
            opening: _,
            mining: _,
            links: _,
            repair: _,
            hauling: _,
            upgrading: _,
            planner: _,
            remote: _,
            sign: _,
            scout: _,
            claim: _,
            defense: _,
            upkeep: _,
            minerals: _,
            labs: _,
            factory: _,
            terminals: _,
            market: _,
            power: _,
            power_creeps: _,
            pixels: _,
            offense: _,
            nukes: _,
            breaker: _,
            visuals: _,
        } = MMO.config;
        let SpawnConfig {
            hold_ticks: _,
            help_range: _,
            replace: _,
            replace_margin_ticks: _,
            refill_from_stores: _,
        } = SPAWN_MMO;
        let OpeningConfig {
            max_workers: _,
            min_workers: _,
            wait_ticks: _,
            scavenge_min: _,
            downgrade_guard_ticks: _,
            min_upgraders: _,
            stall_ticks: _,
            place_extensions: _,
            body_slack_pct: _,
        } = OPENING_MMO;
        let MiningConfig {
            enabled: _,
            place_containers: _,
            harvest_efficiency_pct: _,
        } = MINING_MMO;
        let LinkConfig {
            enabled: _,
            place_links: _,
            source_links: _,
            send_min: _,
            hold_ticks: _,
        } = LINK_MMO;
        let RepairConfig {
            enabled: _,
            start_pct: _,
            walk_pct: _,
        } = REPAIR_MMO;
        let HaulingConfig {
            enabled: _,
            place_container: _,
            container_level: _,
            max_per_source: _,
            margin_pct: _,
            tower_refill_min: _,
            stray_min: _,
            stray_wait_ticks: _,
        } = HAULING_MMO;
        let UpgradingConfig {
            enabled: _,
            free_tiles: _,
            worker_repeats: _,
            crew_grace_ticks: _,
        } = UPGRADING_MMO;
        let PlannerConfig {
            enabled: _,
            replace: _,
            storage: _,
            towers: _,
            ramparts: _,
            late: _,
            observer: _,
            minerals: _,
            labs: _,
            factory: _,
            power: _,
            max_sites: _,
            verify_ticks: _,
            hub_clearance: _,
            exposed_penalty: _,
        } = PLANNER_MMO;
        let RemoteConfig {
            enabled: _,
            max_rooms: _,
            min_level: _,
            spawn_permille: _,
            max_sites: _,
            container_repair_pct: _,
            road_read_ticks: _,
            rescout_ticks: _,
            evacuate_ticks: _,
            abandon_ticks: _,
            contest_threats: _,
            audit_ticks: _,
            creep_ucpu: _,
            horizon_ticks: _,
            slack_pct: _,
        } = REMOTE_MMO;
        let SignConfig {
            enabled: _,
            min_level: _,
            max_distance: _,
            recheck_ticks: _,
            retry_ticks: _,
            max_deaths: _,
            max_overwrites: _,
            damage_margin_pct: _,
            life_margin_ticks: _,
            route_max_ops: _,
            route_max_rooms: _,
            save_ticks: _,
        } = SIGN_MMO;
        let ScoutConfig {
            enabled: _,
            observers: _,
            min_level: _,
            max_distance: _,
            refresh_ticks: _,
            max_reads: _,
            life_margin_ticks: _,
            route_max_ops: _,
            route_max_rooms: _,
            save_ticks: _,
        } = SCOUT_MMO;
        let ClaimConfig {
            enabled: _,
            min_sources: _,
            max_distance: _,
            remote_pct: _,
            distance_cost: _,
            threat_range: _,
            foreign_cost: _,
            plan_count: _,
            score_ticks: _,
            claimers: _,
            min_home_level: _,
            retry_ticks: _,
            cpu_pct: _,
            cpu_mean_loops: _,
        } = CLAIM_MMO;
        let DefenseConfig {
            threat_end_ticks: _,
            threat_log_ticks: _,
            max_kill_ticks: _,
            heal_reserve: _,
            miss_ticks: _,
            safe_mode: _,
            safe_mode_lead: _,
            safe_mode_calls: _,
            defenders: _,
            max_defenders: _,
            remote_defenders: _,
            max_remote_defenders: _,
            remote_loss_pct: _,
        } = DEFENSE_MMO;
        let UpkeepConfig {
            enabled: _,
            read_ticks: _,
            road_start_pct: _,
            road_urgent_pct: _,
            rampart_permille: _,
            rampart_start_pct: _,
            rampart_floor: _,
            rampart_refill: _,
        } = UPKEEP_MMO;
        let MineralsConfig {
            enabled: _,
            stock_max: _,
            free_min: _,
            max_work: _,
            read_ticks: _,
        } = MINERALS_MMO;
        let LabsConfig {
            enabled: _,
            goal_xgho2: _,
            goal_xzh2o: _,
            goal_xzho2: _,
            goal_xlho2: _,
            goal_xkho2: _,
            goal_xuh2o: _,
            goal_xgh2o: _,
            batch_min: _,
            hauler_carry: _,
            read_ticks: _,
        } = LABS_MMO;
        let FactoryConfig {
            enabled: _,
            mineral_keep: _,
            bar_max: _,
            energy_keep: _,
            energy_per_life: _,
            hauler_carry: _,
            read_ticks: _,
        } = FACTORY_MMO;
        let TerminalsConfig {
            enabled: _,
            mineral_keep: _,
            send_min: _,
            energy_keep: _,
            max_range: _,
            read_ticks: _,
        } = TERMINALS_MMO;
        let MarketConfig {
            enabled: _,
            scan_ticks: _,
            scan_orders: _,
            min_amount: _,
            max_amount: _,
            buy_max_milli: _,
            sell_min_milli: _,
            credit_floor: _,
            energy_keep: _,
            buy_target: _,
            buy_needed: _,
            sell_keep: _,
            commodity_pct: _,
        } = MARKET_MMO;
        let PowerConfig {
            enabled: _,
            build_min: _,
            hauler_carry: _,
            read_ticks: _,
        } = POWER_MMO;
        let PowerCreepsConfig {
            enabled: _,
            upgrade: _,
            read_ticks: _,
            renew_ticks: _,
            ops_keep: _,
            tower_reserve: _,
            extension_pct: _,
        } = POWER_CREEPS_MMO;
        let PixelsConfig {
            enabled: _,
            bucket_min: _,
            settle_ticks: _,
        } = PIXELS_MMO;
        let OffenseConfig {
            enabled: _,
            min_level: _,
            income_pct: _,
            cpu_pct: _,
            launch_cpu_pct: _,
            bucket_min: _,
            cpu_mean_loops: _,
            max_distance: _,
            base_cost: _,
            distance_cost: _,
            rampart_hits: _,
            creep_cost: _,
            score_ticks: _,
            rotate_margin: _,
            group_spread: _,
            fire_margin_pct: _,
            abort_loss_pct: _,
            max_sorties: _,
            launch_ticks: _,
            member_cpu: _,
            rally_steps: _,
            rally_range: _,
            stage_ticks: _,
            boost_ticks: _,
            judge_ticks: _,
            judge_plays: _,
            read_ticks: _,
        } = OFFENSE_MMO;
        let NukesConfig {
            enabled: _,
            hauler_carry: _,
            read_ticks: _,
            launch_ticks: _,
            retry_ticks: _,
            lead_ticks: _,
        } = NUKES_MMO;
        let BreakerConfig {
            route_slack_pct: _,
            intel_approach_steps: _,
            retarget_pct: _,
            stuck_ticks: _,
            detour_steps: _,
            no_regrets_pct: _,
            payoff_ticks: _,
            max_active: _,
            cooldown_ticks: _,
        } = BREAKER_MMO;
        let VisualsConfig {
            enabled: _,
            path_tiles: _,
        } = VISUALS_MMO;
        let expected: [(&str, &[&str]); 33] = [
            (
                "loader",
                &[
                    "boot_bucket_min",
                    "boot_split_ticks",
                    "recovery_mode",
                    "backoff_window_ticks",
                    "backoff_incidents",
                    "backoff_base_ticks",
                    "backoff_max_ticks",
                    "notify_group_minutes",
                    "trap_test_max",
                ],
            ),
            (
                "scheduler",
                &[
                    "tick_reserve_pct",
                    "standard_bucket_min",
                    "optional_bucket_min",
                    "bucket_target",
                    "surplus_spread_ticks",
                    "optional_warmup_loops",
                    "max_units_per_sample",
                    "bad_samples_to_break",
                    "fault_reports_per_window",
                    "fault_window_ticks",
                ],
            ),
            (
                "profiler",
                &["window_loops", "history_windows", "stats_segment"],
            ),
            (
                "persist",
                &[
                    "max_active_segments",
                    "load_retries",
                    "max_writes_per_tick",
                    "self_test_segment",
                    "config_segment",
                    "planner_segment",
                    "sign_segment",
                    "atlas_segment",
                    "allies_segment",
                    "telemetry_segment",
                ],
            ),
            ("log", &["level", "skip_window_ticks", "consts_findings"]),
            (
                "cache",
                &[
                    "structure_static",
                    "movement_grid",
                    "flow_fields",
                    "naive_max_ticks",
                    "naive_stop_bucket",
                ],
            ),
            (
                "movement",
                &[
                    "road_cost",
                    "plain_cost",
                    "swamp_cost",
                    "scan_interval_ticks",
                    "rescan_min_ticks",
                    "field_cache_size",
                    "field_idle_ticks",
                    "stuck_ticks",
                    "detour_max_pops",
                    "shove_depth",
                    "shove_claims",
                    "immobile_retry_ticks",
                    "suspect_ticks",
                    "route_max_ops",
                    "route_max_rooms",
                    "route_ttl_ticks",
                    "route_retry_ticks",
                    "route_cache_size",
                ],
            ),
            (
                "spawn",
                &[
                    "hold_ticks",
                    "help_range",
                    "replace",
                    "replace_margin_ticks",
                    "refill_from_stores",
                ],
            ),
            (
                "opening",
                &[
                    "max_workers",
                    "min_workers",
                    "wait_ticks",
                    "scavenge_min",
                    "downgrade_guard_ticks",
                    "min_upgraders",
                    "stall_ticks",
                    "place_extensions",
                    "body_slack_pct",
                ],
            ),
            (
                "mining",
                &["enabled", "place_containers", "harvest_efficiency_pct"],
            ),
            (
                "links",
                &[
                    "enabled",
                    "place_links",
                    "source_links",
                    "send_min",
                    "hold_ticks",
                ],
            ),
            ("repair", &["enabled", "start_pct", "walk_pct"]),
            (
                "hauling",
                &[
                    "enabled",
                    "place_container",
                    "container_level",
                    "max_per_source",
                    "margin_pct",
                    "tower_refill_min",
                    "stray_min",
                    "stray_wait_ticks",
                ],
            ),
            (
                "upgrading",
                &[
                    "enabled",
                    "free_tiles",
                    "worker_repeats",
                    "crew_grace_ticks",
                ],
            ),
            (
                "planner",
                &[
                    "enabled",
                    "replace",
                    "storage",
                    "towers",
                    "ramparts",
                    "late",
                    "observer",
                    "minerals",
                    "labs",
                    "factory",
                    "power",
                    "max_sites",
                    "verify_ticks",
                    "hub_clearance",
                    "exposed_penalty",
                ],
            ),
            (
                "remote",
                &[
                    "enabled",
                    "max_rooms",
                    "min_level",
                    "spawn_permille",
                    "max_sites",
                    "container_repair_pct",
                    "road_read_ticks",
                    "rescout_ticks",
                    "evacuate_ticks",
                    "abandon_ticks",
                    "contest_threats",
                    "audit_ticks",
                    "creep_ucpu",
                    "horizon_ticks",
                    "slack_pct",
                ],
            ),
            (
                "sign",
                &[
                    "enabled",
                    "min_level",
                    "max_distance",
                    "recheck_ticks",
                    "retry_ticks",
                    "max_deaths",
                    "max_overwrites",
                    "damage_margin_pct",
                    "life_margin_ticks",
                    "route_max_ops",
                    "route_max_rooms",
                    "save_ticks",
                ],
            ),
            (
                "scout",
                &[
                    "enabled",
                    "observers",
                    "min_level",
                    "max_distance",
                    "refresh_ticks",
                    "max_reads",
                    "life_margin_ticks",
                    "route_max_ops",
                    "route_max_rooms",
                    "save_ticks",
                ],
            ),
            (
                "claim",
                &[
                    "enabled",
                    "min_sources",
                    "max_distance",
                    "remote_pct",
                    "distance_cost",
                    "threat_range",
                    "foreign_cost",
                    "plan_count",
                    "score_ticks",
                    "claimers",
                    "min_home_level",
                    "retry_ticks",
                    "cpu_pct",
                    "cpu_mean_loops",
                ],
            ),
            (
                "defense",
                &[
                    "threat_end_ticks",
                    "threat_log_ticks",
                    "max_kill_ticks",
                    "heal_reserve",
                    "miss_ticks",
                    "safe_mode",
                    "safe_mode_lead",
                    "safe_mode_calls",
                    "defenders",
                    "max_defenders",
                    "remote_defenders",
                    "max_remote_defenders",
                    "remote_loss_pct",
                ],
            ),
            (
                "upkeep",
                &[
                    "enabled",
                    "read_ticks",
                    "road_start_pct",
                    "road_urgent_pct",
                    "rampart_permille",
                    "rampart_start_pct",
                    "rampart_floor",
                    "rampart_refill",
                ],
            ),
            (
                "minerals",
                &["enabled", "stock_max", "free_min", "max_work", "read_ticks"],
            ),
            (
                "labs",
                &[
                    "enabled",
                    "goal_xgho2",
                    "goal_xzh2o",
                    "goal_xzho2",
                    "goal_xlho2",
                    "goal_xkho2",
                    "goal_xuh2o",
                    "goal_xgh2o",
                    "batch_min",
                    "hauler_carry",
                    "read_ticks",
                ],
            ),
            (
                "factory",
                &[
                    "enabled",
                    "mineral_keep",
                    "bar_max",
                    "energy_keep",
                    "energy_per_life",
                    "hauler_carry",
                    "read_ticks",
                ],
            ),
            (
                "terminals",
                &[
                    "enabled",
                    "mineral_keep",
                    "send_min",
                    "energy_keep",
                    "max_range",
                    "read_ticks",
                ],
            ),
            (
                "market",
                &[
                    "enabled",
                    "scan_ticks",
                    "scan_orders",
                    "min_amount",
                    "max_amount",
                    "buy_max_milli",
                    "sell_min_milli",
                    "credit_floor",
                    "energy_keep",
                    "buy_target",
                    "buy_needed",
                    "sell_keep",
                    "commodity_pct",
                ],
            ),
            (
                "power",
                &["enabled", "build_min", "hauler_carry", "read_ticks"],
            ),
            (
                "power_creeps",
                &[
                    "enabled",
                    "upgrade",
                    "read_ticks",
                    "renew_ticks",
                    "ops_keep",
                    "tower_reserve",
                    "extension_pct",
                ],
            ),
            ("pixels", &["enabled", "bucket_min", "settle_ticks"]),
            (
                "offense",
                &[
                    "enabled",
                    "min_level",
                    "income_pct",
                    "cpu_pct",
                    "launch_cpu_pct",
                    "bucket_min",
                    "cpu_mean_loops",
                    "max_distance",
                    "base_cost",
                    "distance_cost",
                    "rampart_hits",
                    "creep_cost",
                    "score_ticks",
                    "rotate_margin",
                    "group_spread",
                    "fire_margin_pct",
                    "abort_loss_pct",
                    "max_sorties",
                    "launch_ticks",
                    "member_cpu",
                    "rally_steps",
                    "rally_range",
                    "stage_ticks",
                    "boost_ticks",
                    "judge_ticks",
                    "judge_plays",
                    "read_ticks",
                ],
            ),
            (
                "nukes",
                &[
                    "enabled",
                    "hauler_carry",
                    "read_ticks",
                    "launch_ticks",
                    "retry_ticks",
                    "lead_ticks",
                ],
            ),
            (
                "breaker",
                &[
                    "route_slack_pct",
                    "intel_approach_steps",
                    "retarget_pct",
                    "stuck_ticks",
                    "detour_steps",
                    "no_regrets_pct",
                    "payoff_ticks",
                    "max_active",
                    "cooldown_ticks",
                ],
            ),
            ("visuals", &["enabled", "path_tiles"]),
        ];
        let mut total = 0;
        for (group, names) in expected {
            let want: Vec<String> = names.iter().map(|n| format!("{group}.{n}")).collect();
            assert_eq!(group_keys(group), want, "FIELDS for {group}");
            total += names.len();
        }
        assert_eq!(total, FIELD_COUNT, "FIELDS holds only these groups");
    }

    /// Every getter reads its own field and every setter writes only its own field.
    #[test]
    fn getters_and_setters_touch_their_own_field() {
        let base = MMO.config;
        for (i, f) in FIELDS.iter().enumerate() {
            let other = match (f.get)(&base) {
                Value::Number(n) => Value::Number(if n == 0 { 1 } else { n - 1 }),
                Value::Flag(b) => Value::Flag(!b),
                Value::Level(l) => Value::Level(if l == LogLevel::Warn {
                    LogLevel::Trace
                } else {
                    LogLevel::Warn
                }),
                Value::Recovery(r) => Value::Recovery(if r == RecoveryMode::Halt {
                    RecoveryMode::Reinstantiate
                } else {
                    RecoveryMode::Halt
                }),
            };
            let mut c = base;
            assert!((f.set)(&mut c, other), "{}", f.key);
            assert_eq!((f.get)(&c), other, "{}", f.key);
            for (j, g) in FIELDS.iter().enumerate() {
                if j != i {
                    assert_eq!((g.get)(&c), (g.get)(&base), "{} changed {}", f.key, g.key);
                }
            }
            // A value of another kind is refused and writes nothing.
            let wrong = match other {
                Value::Number(_) => Value::Flag(true),
                _ => Value::Number(1),
            };
            let mut d = base;
            assert!(!(f.set)(&mut d, wrong), "{}", f.key);
            assert_eq!(d, base, "{}", f.key);
        }
        // A number that does not fit a u8 field is refused.
        let mut c = base;
        assert!(!(by_key("persist.load_retries").set)(
            &mut c,
            Value::Number(256)
        ));
        assert_eq!(c, base);
    }

    /// Uses: rustedscreep_consts::{CPU_BUCKET_MAX, CPU_TICK_LIMIT_MAX, MEMORY_SEGMENT_ACTIVE_LIMIT,
    /// extra::MEMORY_SEGMENT_COUNT, extra::MEMORY_SEGMENT_SAVE_LIMIT}. The safe ranges that come from
    /// a constant equal it: bucket values reach `CPU_BUCKET_MAX`, the Standard-and-up gates start at
    /// `CPU_TICK_LIMIT_MAX`, segment ids end one below `MEMORY_SEGMENT_COUNT`, the active cap leaves
    /// one save key free and stays within the API's active limit, and writes fit the save cap.
    #[test]
    fn ranges_match_their_constants() {
        let range = |key| match by_key(key).kind {
            Kind::Number { min, max } => (min, max),
            _ => panic!("{key} is not a number"),
        };
        assert_eq!(range("loader.boot_bucket_min"), (0, CPU_BUCKET_MAX));
        assert_eq!(range("cache.naive_stop_bucket"), (0, CPU_BUCKET_MAX));
        // Above half a link, a send needs a sender and a receiver that are both nearly at the end
        // of their store at once (the native scenario stalls at `LINK_CAPACITY`).
        assert_eq!(range("links.send_min"), (1, LINK_CAPACITY / 2));
        // A room can hold no more sites than the player's whole limit (V200).
        assert_eq!(range("planner.max_sites"), (1, MAX_CONSTRUCTION_SITES));
        // Every link the top level allows but the controller link.
        assert_eq!(
            range("links.source_links"),
            (0, StructureType::Link.controller_structures(8) - 1)
        );
        for key in [
            "scheduler.standard_bucket_min",
            "scheduler.optional_bucket_min",
            "scheduler.bucket_target",
        ] {
            assert_eq!(range(key), (CPU_TICK_LIMIT_MAX, CPU_BUCKET_MAX), "{key}");
        }
        for key in [
            "profiler.stats_segment",
            "persist.self_test_segment",
            "persist.config_segment",
            "persist.planner_segment",
        ] {
            assert_eq!(
                range(key),
                (0, u32::from(MEMORY_SEGMENT_COUNT) - 1),
                "{key}"
            );
        }
        let (_, active) = range("persist.max_active_segments");
        assert_eq!(active, MEMORY_SEGMENT_SAVE_LIMIT - 1);
        assert!(active <= MEMORY_SEGMENT_ACTIVE_LIMIT);
        assert_eq!(
            range("persist.max_writes_per_tick").1,
            MEMORY_SEGMENT_SAVE_LIMIT
        );
        // Every number range is non-empty and every u8 field's range fits a u8.
        for f in &FIELDS {
            if let Kind::Number { min, max } = f.kind {
                assert!(min <= max, "{}", f.key);
                let mut c = MMO.config;
                assert!((f.set)(&mut c, Value::Number(max)), "{} max fits", f.key);
            }
        }
    }

    /// Every profile's values lie in their safe ranges and satisfy every rule; every rule names two
    /// known fields.
    #[test]
    fn every_profile_is_within_ranges_and_rules() {
        for p in &PROFILES {
            for f in &FIELDS {
                assert!(f.accepts((f.get)(&p.config)), "{}: {}", p.name, f.key);
            }
            for r in &RULES {
                assert!((r.holds)(&p.config), "{}: {}", p.name, r.text);
            }
        }
        for r in &RULES {
            for key in r.keys {
                assert!(field(key).is_some(), "rule key {key}");
            }
        }
        assert_eq!(PROFILES.first().map(|p| p.name), Some("mmo"));
        assert_eq!(Profile::by_name("mmo"), Some(&MMO));
        assert_eq!(Profile::by_name("nope"), None);
    }

    /// docs/TUNING.md mirrors FIELDS row for row (CLAUDE.md): each field has exactly one row, whose
    /// default is `MMO`'s value, whose safe range starts with the code's range (then the end of the
    /// cell, or prose after ", ", "; " or " ("), names the other field of each rule it is in, whose
    /// runtime-key cell is the key or `none`, and whose profile cell names each other profile with a
    /// different value (`none` when there is none). No row names a field that does not exist.
    #[test]
    fn tuning_md_mirrors_the_field_table() {
        let rows = tuning_rows();
        for (name, cells) in &rows {
            assert!(
                FIELDS.iter().any(|f| *name == format!("`{}`", f.tuning)),
                "TUNING.md row {name} has no field"
            );
            assert_eq!(cells.len(), 7, "TUNING.md row {name} has 7 cells");
        }
        for f in &FIELDS {
            let name = format!("`{}`", f.tuning);
            let matching: Vec<&Vec<String>> = rows
                .iter()
                .filter(|(n, _)| *n == name)
                .map(|(_, c)| c)
                .collect();
            assert_eq!(matching.len(), 1, "TUNING.md needs one row for {name}");
            let cells = matching.first().expect("one row");
            let cell = |i: usize| cells.get(i).map(String::as_str).unwrap_or_default();
            assert_eq!(cell(1), (f.get)(&MMO.config).to_string(), "{name} default");
            let range = f.kind.to_string();
            let safe = cell(4);
            let rest = safe
                .strip_prefix(range.as_str())
                .unwrap_or_else(|| panic!("{name} safe range must start with {range}: {safe}"));
            assert!(
                rest.is_empty()
                    || rest.starts_with(", ")
                    || rest.starts_with("; ")
                    || rest.starts_with(" ("),
                "{name} safe range: {safe}"
            );
            for r in RULES.iter().filter(|r| r.keys.contains(&f.key)) {
                for other in r.keys.iter().filter(|&&k| k != f.key) {
                    let other = format!("`{}`", by_key(other).tuning);
                    assert!(safe.contains(&other), "{name} safe range must name {other}");
                }
            }
            let key = if f.runtime {
                format!("`{}`", f.key)
            } else {
                String::from("none")
            };
            assert_eq!(cell(5), key, "{name} runtime key");
            let differing: Vec<String> = PROFILES
                .iter()
                .skip(1)
                .filter(|p| (f.get)(&p.config) != (f.get)(&MMO.config))
                .map(|p| format!("{}: {}", p.name, (f.get)(&p.config)))
                .collect();
            let profiles = if differing.is_empty() {
                String::from("none")
            } else {
                differing.join(", ")
            };
            assert_eq!(cell(6), profiles, "{name} profile overrides");
        }
    }

    /// Uses: rustedscreep_consts::{CPU_BUCKET_MAX, CPU_TICK_LIMIT_MAX}, LOADER_MMO.boot_bucket_min.
    /// The bucket gates are ordered and reachable, and every divisor and count is at least 1.
    ///
    /// Standard's gate is at least the boot gate plus `CPU_TICK_LIMIT_MAX`: Standard switches on from
    /// the bucket at the start of the tick, and one tick is billed about tickLimit at most (the
    /// scheduler stops every tier at the ceiling and the reserve covers the rest) while it refills
    /// `limit`, which is at least 0 (V37). So a Standard tick leaves the bucket at or above the boot
    /// gate, and a global reset in a CPU deficit can still boot at once. At the MMO's limit of 20 the
    /// refill also covers the up to 1 CPU of ceil billing (V106).
    #[test]
    fn scheduler_values_are_coherent() {
        let c = SCHEDULER_MMO;
        assert!((5..=50).contains(&c.tick_reserve_pct));
        assert!(
            c.standard_bucket_min >= LOADER_MMO.boot_bucket_min + CPU_TICK_LIMIT_MAX,
            "one Standard tick must not cross the loader's boot gate"
        );
        assert!(c.standard_bucket_min <= c.optional_bucket_min);
        assert!(c.optional_bucket_min <= c.bucket_target);
        assert!(c.bucket_target <= CPU_BUCKET_MAX);
        assert!(c.surplus_spread_ticks >= 1);
        assert!(
            c.optional_warmup_loops >= 1,
            "the first tick after a reset must not run Optional work (wasm-bot rule)"
        );
        assert!(c.max_units_per_sample >= 1);
        assert!(c.bad_samples_to_break >= 1);
        assert!(c.fault_reports_per_window >= 1 && c.fault_window_ticks >= 1);
        // The overridable ranges keep these properties: every lower bound is at least 1 where a
        // value divides or counts, and the warm-up cannot be overridden to 0.
        for key in [
            "scheduler.surplus_spread_ticks",
            "scheduler.optional_warmup_loops",
            "scheduler.max_units_per_sample",
            "scheduler.bad_samples_to_break",
            "scheduler.fault_reports_per_window",
            "scheduler.fault_window_ticks",
        ] {
            assert!(
                matches!(by_key(key).kind, Kind::Number { min, .. } if min >= 1),
                "{key}"
            );
        }
    }

    /// Uses: rustedscreep_consts::CPU_TICK_LIMIT_MAX. tickLimit = min(CPU_TICK_LIMIT_MAX, bucket + limit)
    /// (V37), and the free-tier limit is 20 (V35). The first boot tick (require, decode, CRC-32,
    /// compile) runs outside the loader's `running` flag, so a kill there is no incident: the gate gives
    /// that tick the full tickLimit, and any higher gate would only defer the boot (V150).
    #[test]
    fn boot_gate_is_the_lowest_bucket_with_the_full_tick_limit() {
        let limit = 20;
        let tick_limit = |bucket: u32| CPU_TICK_LIMIT_MAX.min(bucket + limit);
        let gate = LOADER_MMO.boot_bucket_min;
        assert_eq!(tick_limit(gate), CPU_TICK_LIMIT_MAX);
        assert!(tick_limit(gate - 1) < CPU_TICK_LIMIT_MAX);
    }

    /// Uses: rustedscreep_consts::CPU_BUCKET_MAX. A boot gate above the bucket's maximum would never open.
    #[test]
    fn loader_values_are_coherent() {
        let c = LOADER_MMO;
        assert!(c.boot_bucket_min <= CPU_BUCKET_MAX);
        assert!(c.backoff_incidents >= 1);
        assert!(c.backoff_base_ticks >= 1 && c.backoff_base_ticks <= c.backoff_max_ticks);
        assert!(
            c.trap_test_max >= 10,
            "the P1 gate forces 10 traps in a row"
        );
        assert!(
            FIELDS
                .iter()
                .filter(|f| f.key.starts_with("loader."))
                .all(|f| !f.runtime),
            "the loader's values are built into the bundle"
        );
    }

    /// Uses: rustedscreep_consts::extra::MEMORY_SEGMENT_COUNT. The window meets the ROADMAP's
    /// evidence rule (mean and p95 over at least 1000 ticks), the history keeps at least one window,
    /// and the segment id exists. The segment's worst-case length is checked in the profiler's tests.
    #[test]
    fn profiler_values_are_coherent() {
        let c = PROFILER_MMO;
        assert!(
            (1000..=10_000).contains(&c.window_loops),
            "ROADMAP: CPU numbers are mean and p95 over at least 1000 ticks"
        );
        assert!((1..=32).contains(&c.history_windows));
        assert!(c.stats_segment < MEMORY_SEGMENT_COUNT);
    }

    /// Uses: PROFILER_MMO.window_loops, SCHEDULER_MMO (the Optional budget, `Budget::compute`),
    /// rustedscreep_consts::CPU_TICK_LIMIT_MAX (ADR-022). Every profile runs with every cache on
    /// (only an override turns one off, which the naive guard can remove); the `mmo` naive span
    /// fills one profiler window; at its stop bucket, at the free tier's limit of 20 (V35) and after
    /// the warm-up, the Optional tier still runs, so a span ends before Optional work stops.
    #[test]
    fn cache_values_are_coherent() {
        for p in &PROFILES {
            assert!(
                !p.config.cache.naive(),
                "{}: a profile keeps every cache on",
                p.name
            );
        }
        let c = CACHE_MMO;
        assert_eq!(c.naive_max_ticks, PROFILER_MMO.window_loops);
        let limit = 20;
        let ctx = crate::snapshot::TickContext::from_raw(
            1,
            limit,
            f64::from(CPU_TICK_LIMIT_MAX.min(c.naive_stop_bucket + limit)),
            i32::try_from(c.naive_stop_bucket).expect("fits"),
        );
        let budget = crate::scheduler::Budget::compute(
            &ctx,
            &SCHEDULER_MMO,
            SCHEDULER_MMO.optional_warmup_loops,
        );
        assert!(budget.allows(crate::scheduler::Tier::Optional));
        for (s, m, f) in [
            (false, true, true),
            (true, false, true),
            (true, true, false),
            (false, false, false),
        ] {
            let c = CacheConfig {
                structure_static: s,
                movement_grid: m,
                flow_fields: f,
                ..CACHE_MMO
            };
            assert!(c.naive(), "{s} {m} {f}");
        }
    }

    /// Uses: rustedscreep_consts::{MEMORY_SEGMENT_ACTIVE_LIMIT, extra::MEMORY_SEGMENT_SAVE_LIMIT,
    /// extra::MEMORY_SEGMENT_COUNT}. The active cap leaves a save key for the profiler's segment, the
    /// manager can write, retries and writes are at least 1, and the self-test and config segments
    /// exist and differ from each other and from the profiler's.
    #[test]
    fn persist_values_are_coherent() {
        let c = PERSIST_MMO;
        assert!(c.max_active_segments >= 1);
        assert!(u32::from(c.max_active_segments) <= MEMORY_SEGMENT_ACTIVE_LIMIT);
        assert!(
            u32::from(c.max_active_segments) < MEMORY_SEGMENT_SAVE_LIMIT,
            "one save key stays free for the profiler's segment"
        );
        assert!((1..=20).contains(&c.load_retries));
        assert!((1..=MEMORY_SEGMENT_SAVE_LIMIT).contains(&u32::from(c.max_writes_per_tick)));
        assert!(c.self_test_segment < MEMORY_SEGMENT_COUNT);
        assert!(c.config_segment < MEMORY_SEGMENT_COUNT);
        assert_ne!(c.self_test_segment, PROFILER_MMO.stats_segment);
        assert_ne!(c.config_segment, PROFILER_MMO.stats_segment);
        assert_ne!(c.config_segment, c.self_test_segment);
    }

    /// Uses: MOVE_COST_ROAD, MOVE_COST_PLAIN, MOVE_COST_SWAMP, ROOM_AREA. The default costs are
    /// the engine's fatigue rates (V54, V154) and fit a `u8`; the highest cost allowed keeps every
    /// in-room distance below the flow field's `u16` "unreached" value; a detour may pop at least
    /// one entry per tile.
    #[test]
    fn movement_values_are_coherent() {
        let c = MOVEMENT_MMO;
        assert_eq!(u32::from(c.road_cost), MOVE_COST_ROAD);
        assert_eq!(u32::from(c.plain_cost), MOVE_COST_PLAIN);
        assert_eq!(u32::from(c.swamp_cost), MOVE_COST_SWAMP);
        let max_cost = match by_key("movement.swamp_cost").kind {
            Kind::Number { max, .. } => max,
            _ => unreachable!("a number"),
        };
        for key in ["movement.road_cost", "movement.plain_cost"] {
            assert_eq!(
                by_key(key).kind,
                by_key("movement.swamp_cost").kind,
                "{key}"
            );
        }
        let area = u32::try_from(rustedscreep_consts::ROOM_AREA).expect("fits");
        assert!(
            (area - 1) * max_cost < u32::from(u16::MAX),
            "a field's distance fits below UNREACHED"
        );
        assert!(c.rescan_min_ticks <= c.scan_interval_ticks);
        assert!(c.stuck_ticks >= 1 && c.field_cache_size >= 1);
        assert!(
            c.detour_max_pops >= area / 2,
            "a detour can cover a good part of a room"
        );
        assert!(c.shove_depth <= 3, "the chain search grows as 8^depth");
        // At the default depth the whole chain search fits the claim budget, so the budget only
        // binds at a deeper setting: a claim at depth d may relocate its occupant to 8 tiles, each a
        // claim at depth d - 1, so claims(d) = 1 + 8 claims(d - 1) = (8^(d+1) - 1) / 7, and a mover
        // tries 3 steps.
        let full = 3 * (8u32.pow(u32::from(c.shove_depth) + 1) - 1) / 7;
        assert_eq!(full, 219, "depth 2");
        assert!(c.shove_claims >= full, "{} < {full}", c.shove_claims);
        // PathFinder's own limits (V163): maxRooms is clamped to 64, and fewer than 2 rooms is no
        // inter-room route. A route lasts about one traveller's life.
        let rooms = match by_key("movement.route_max_rooms").kind {
            Kind::Number { min, max } => (min, max),
            _ => unreachable!("a number"),
        };
        assert_eq!(rooms, (2, 64));
        assert_eq!(c.route_ttl_ticks, CREEP_LIFE_TIME);
        assert!(c.route_retry_ticks <= c.route_ttl_ticks);
    }

    #[test]
    fn log_levels_round_trip_in_order() {
        for (i, l) in LogLevel::ALL.into_iter().enumerate() {
            assert_eq!(LogLevel::parse(l.as_str()), Some(l));
            if let Some(&next) = LogLevel::ALL.get(i + 1) {
                assert!(l < next, "ALL runs from the most important level");
            }
        }
        assert_eq!(LogLevel::parse("off"), None);
        assert_eq!(LogLevel::parse("error"), None, "warnings always print");
        assert_eq!(LogLevel::parse("Info"), None);
    }

    #[test]
    fn json_has_every_field_once() {
        let json = LOADER_MMO.to_json();
        for key in [
            "bootBucketMin",
            "bootSplitTicks",
            "recoveryMode",
            "backoffWindowTicks",
            "backoffIncidents",
            "backoffBaseTicks",
            "backoffMaxTicks",
            "notifyGroupMinutes",
            "trapTestMax",
        ] {
            assert_eq!(
                json.matches(&format!("\"{key}\":")).count(),
                1,
                "{key} in {json}"
            );
        }
        assert!(json.contains("\"recoveryMode\":\"halt\""));
    }
}
