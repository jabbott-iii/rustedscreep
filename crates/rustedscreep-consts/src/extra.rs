//! Values that `screeps-game-api` 0.23.5 does not export. Each item cites its source and a
//! "last verified" date; `docs/VERIFICATION_LOG.md` holds the full finding.
//!
//! This module is never glob-re-exported at the crate root, so nothing here can shadow an API
//! constant. Refer to these values as `rustedscreep_consts::extra::NAME`.

/// Number of RawMemory segments. Valid ids are `0..MEMORY_SEGMENT_COUNT` (0 to 99).
///
/// The API exports the size and active-count limits (`MEMORY_SEGMENT_SIZE_LIMIT`,
/// `MEMORY_SEGMENT_ACTIVE_LIMIT`) but not the id range; its segment functions take `u8` ids.
///
/// Source: screeps/driver `lib/runtime/runtime.js` at cf63d8a
/// (<https://github.com/screeps/driver/blob/cf63d8adf902663e2ebddd7f8c5b7baa425dc928/lib/runtime/runtime.js#L129-L146>),
/// VERIFICATION_LOG V41 and V85. Last verified: 2026-11-13.
pub const MEMORY_SEGMENT_COUNT: u8 = 100;

/// Most keys `RawMemory.segments` may hold at the end of a tick. The driver saves every key present
/// then, loaded active segments included even when unchanged, and throws "Cannot save more than 10
/// memory segments on the same tick" above this count, which likely loses the tick (V41, inferred).
/// It is the same literal as `MEMORY_SEGMENT_ACTIVE_LIMIT` but a separate rule, so a segment written
/// without being activated counts here too.
///
/// Source: screeps/driver `lib/runtime/runtime.js` at cf63d8a, the end-of-tick save
/// (<https://github.com/screeps/driver/blob/cf63d8adf902663e2ebddd7f8c5b7baa425dc928/lib/runtime/runtime.js#L250-L268>),
/// VERIFICATION_LOG V85 and V119. Last verified: 2026-11-14.
pub const MEMORY_SEGMENT_SAVE_LIMIT: u32 = 10;

/// Offset of room coordinates in a packed room name or position: a room coordinate `c` (`W`n and
/// `N`n are -n-1, `E`n and `S`n are n) is stored as the byte `c + HALF_WORLD_SIZE`, so room
/// coordinates run over `-HALF_WORLD_SIZE..HALF_WORLD_SIZE`. The API keeps its own copy private.
///
/// Source: screeps-game-api 0.23.5 `src/local.rs` L14-24 (`HALF_WORLD_SIZE`,
/// `VALID_ROOM_NAME_COORDINATES`), the same layout as the engine's `__packedPos` (VERIFICATION_LOG
/// V103, V114). Last verified: 2026-11-14.
pub const HALF_WORLD_SIZE: i32 = 128;

/// Longest creep name `StructureSpawn.spawnCreep` accepts, in UTF-16 code units (`name.length`):
/// a longer one returns `ERR_INVALID_ARGS`. The runtime checks no character set.
///
/// Source: screeps/engine `src/game/structures.js` at a90d26f
/// (<https://github.com/screeps/engine/blob/a90d26fc9eb943147799e65d0bf9d4d0d79a2722/src/game/structures.js#L1065-L1071>),
/// VERIFICATION_LOG V171. Last verified: 2026-11-15.
pub const CREEP_NAME_MAX_LENGTH: usize = 100;

/// Hit points of one creep body part: a creep is created with `100` per part, and its `hits` and
/// `hitsMax` are `body.length * 100`. The engine writes the literal; the API has no constant.
///
/// Source: screeps/engine `src/processor/intents/spawns/create-creep.js` at a90d26f
/// (<https://github.com/screeps/engine/blob/a90d26fc9eb943147799e65d0bf9d4d0d79a2722/src/processor/intents/spawns/create-creep.js#L71>),
/// VERIFICATION_LOG V282. Last verified: 2026-11-22.
pub const BODYPART_HITS: u32 = 100;

/// Engine money units per displayed market credit (V447, V450).
///
/// Source: screeps/engine a90d26f, `src/game/market.js` L21–24 and L196–200.
/// <https://github.com/screeps/engine/blob/a90d26fc9eb943147799e65d0bf9d4d0d79a2722/src/game/market.js#L196-L200>
/// Last verified: 2026-11-26.
pub const MARKET_CREDIT_SCALE: u32 = 1_000;

/// The parts of one `POWER_INFO` entry that the bot reads (P9.7, ADR-050). screeps-game-api
/// 0.23.5 has no `POWER_INFO` (numbers.rs L819, VERIFICATION_LOG V487), so the entries of the
/// powers the bot uses are copied here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerInfo {
    /// The operator level each power level needs before it is learned: index `n` is the level
    /// needed to go from power level `n` to `n + 1` (`upgrade` compares the operator's level with
    /// `level[the power's level]`, V469). Unit: operator levels.
    pub level: [u32; 5],
    /// Ticks between two casts (`cooldownTime = gameTime + cooldown`, V476). Unit: ticks.
    pub cooldown: u32,
    /// The farthest target, as `inRangeTo` measures it (V475); 0 for a power with no target, which
    /// the engine's table leaves out. Unit: tiles.
    pub range: u32,
    /// Ops a cast takes from the operator's store; 0 for a power the table gives none. Unit: ops.
    pub ops: u32,
    /// Ticks an effect lasts on its target; 0 for a power that writes no effect. Unit: ticks.
    pub duration: u32,
    /// The power's effect at power levels 1 to 5, in thousandths for a fraction or a multiplier
    /// (the engine's 0.2 is 200 here, its 1.1 is 1100) and in units for an amount (ops for
    /// PWR_GENERATE_OPS). Unit: as given per power.
    pub effect: [u32; 5],
}

/// `POWER_INFO[PWR_GENERATE_OPS]`: ops added to the operator's store each cast, 1 to 8 by level; no
/// range, no ops, no duration. A cast with a full store drops the excess (V477).
///
/// Source: screeps/common `lib/constants.js` at 2fb779b L855-860
/// (<https://github.com/screeps/common/blob/2fb779b26eef9b4b0f412584f6bd47c897949766/lib/constants.js#L855-L860>),
/// VERIFICATION_LOG V467. Last verified: 2026-11-29.
pub const POWER_INFO_GENERATE_OPS: PowerInfo = PowerInfo {
    level: [0, 2, 7, 14, 22],
    cooldown: 50,
    range: 0,
    ops: 0,
    duration: 0,
    effect: [1, 2, 4, 6, 8],
};

/// `POWER_INFO[PWR_OPERATE_EXTENSION]`: fills the room's extensions at once with up to the
/// effect's share of their total energy capacity (0.2 to 1.0 by level, here in thousandths), from
/// one storage, terminal, factory or container in range; no effect is written (V478).
///
/// Source: screeps/common `lib/constants.js` at 2fb779b L897-904
/// (<https://github.com/screeps/common/blob/2fb779b26eef9b4b0f412584f6bd47c897949766/lib/constants.js#L897-L904>),
/// VERIFICATION_LOG V467. Last verified: 2026-11-29.
pub const POWER_INFO_OPERATE_EXTENSION: PowerInfo = PowerInfo {
    level: [0, 2, 7, 14, 22],
    cooldown: 50,
    range: 3,
    ops: 2,
    duration: 0,
    effect: [200, 400, 600, 800, 1000],
};

/// `POWER_INFO[PWR_OPERATE_TOWER]`: multiplies a tower's attack, heal and repair by 1.1 to 1.5 by
/// level (here in thousandths) for `duration` ticks (V479).
///
/// Source: screeps/common `lib/constants.js` at 2fb779b L870-878
/// (<https://github.com/screeps/common/blob/2fb779b26eef9b4b0f412584f6bd47c897949766/lib/constants.js#L870-L878>),
/// VERIFICATION_LOG V467. Last verified: 2026-11-29.
pub const POWER_INFO_OPERATE_TOWER: PowerInfo = PowerInfo {
    level: [0, 2, 7, 14, 22],
    cooldown: 10,
    range: 3,
    ops: 10,
    duration: 100,
    effect: [1100, 1200, 1300, 1400, 1500],
};

/// Hit points an operator gains per level: it is created with this many (`hitsMax` 1000 at level
/// 0) and each `upgrade` adds as many again, so `hitsMax` is `POWER_CREEP_HITS_PER_LEVEL × (level +
/// 1)`. The engine writes the literal; the API has no constant.
///
/// Source: screeps/engine `src/processor/global-intents/power/createPowerCreep.js` L32 and
/// `upgradePowerCreep.js` L47 at a90d26f
/// (<https://github.com/screeps/engine/blob/a90d26fc9eb943147799e65d0bf9d4d0d79a2722/src/processor/global-intents/power/upgradePowerCreep.js#L46-L47>),
/// VERIFICATION_LOG V468 and V469. Last verified: 2026-11-29.
pub const POWER_CREEP_HITS_PER_LEVEL: u32 = 1_000;

/// Store capacity an operator gains per level, as [`POWER_CREEP_HITS_PER_LEVEL`]: `storeCapacity`
/// is `POWER_CREEP_STORE_PER_LEVEL × (level + 1)`. Unit: resource units.
///
/// Source: screeps/engine `src/processor/global-intents/power/createPowerCreep.js` L34 and
/// `upgradePowerCreep.js` L46 at a90d26f
/// (<https://github.com/screeps/engine/blob/a90d26fc9eb943147799e65d0bf9d4d0d79a2722/src/processor/global-intents/power/upgradePowerCreep.js#L46-L47>),
/// VERIFICATION_LOG V468 and V469. Last verified: 2026-11-29.
pub const POWER_CREEP_STORE_PER_LEVEL: u32 = 100;

/// Longest power creep name the processor keeps: `PowerCreep.create` accepts up to 100 UTF-16 code
/// units on the game side, but the processor cuts the name to this many (`substring(0, 50)`), so a
/// longer name would be renamed silently.
///
/// Source: screeps/engine `src/processor/global-intents/power/createPowerCreep.js` L21 at a90d26f
/// (<https://github.com/screeps/engine/blob/a90d26fc9eb943147799e65d0bf9d4d0d79a2722/src/processor/global-intents/power/createPowerCreep.js#L21>),
/// VERIFICATION_LOG V468. Last verified: 2026-11-29.
pub const POWER_CREEP_NAME_MAX_LENGTH: usize = 50;

/// CPU a pixel takes from the bucket on an account with the Pixelization Deluxe Upgrade: the docs
/// say the cost "is reduced to 9000 CPU" with it (the base cost is the API's `PIXEL_CPU_COST`,
/// 10000). The API has no constant for it, and a bot cannot read whether the account has the
/// upgrade. Unit: CPU.
///
/// Source: docs.screeps.com, `Game.cpu.generatePixel`
/// (<https://docs.screeps.com/api/#Game.cpu.generatePixel>), VERIFICATION_LOG V38 and V493.
/// Last verified: 2026-11-30.
pub const PIXEL_CPU_COST_UPGRADED: u32 = 9_000;
