// A sortie's boost phase end to end in the Screeps-like sandbox (js/tools/smoke.mjs), with the plain build in dist/
// (crates/rustedscreep-wasm/src/offense.rs `issue_sorties` and the sorties' summary, lib.rs's `forget_body` after an
// accepted `boostCreep`, and snapshot.rs's member reads, over rustedscreep-core `offense::sorties` and
// `economy::labs`; ROADMAP P10.6, ADR-058 and its amendments 1 and 2: the boosts' energy is drawn from the sortie's
// grant, LAB_BOOST_ENERGY for each boosted part, counted from each member's body as read, and each lab's load and the
// stock check are sized to the parts still to boost, with the lab hauler's cargo counted). It is the first sandbox run that
// launches a sortie (a squad's attack on a target room): the launch, the members' spawn, the lab hauler's fills, the
// labs' `boostCreep` calls, and the move to the approach. The plan, the grant, and the phase rules are tested natively
// (offense/boosts_tests.rs and the sorties' tests); this run checks what crosses the wasm boundary: the reads, the
// calls, the log lines, and the console summary.
//
// The world: W1N1 owned at LEVEL, the first level that allows 3 labs (CONTROLLER_STRUCTURES.lab), which is also
// `offense.min_level`. It is an open plain room with walls on its border ring, except for an exit on its west edge
// onto W2N1, and on a source's neighbors, except for its mining tile. It has one spawn, the controller, a terminal,
// and 3 labs on the tiles where the planner's lab stamp puts its first three (as lab-sim.mjs lays them). The source is
// mined and linked as in nuke-sim.mjs (a container on the mining tile, a source link next to it, a controller link at
// range 2 of the controller, and a miner named by the bot standing on the tile, its calls accepted and not modeled),
// so the upgraders' plan counts a yield and offense's budget gives W1N1 an allowance. An idle worker named by the bot
// stands next to the controller. Neither standing creep shows a `ticksToLive` (a creep shows none until the processor
// has seen it out of the spawn, V198), so no replacement is ordered during the run. In run A the terminal holds STOCK:
// energy and STOCK_EACH units of every compound that boosts TOUGH, ATTACK, HEAL, or MOVE parts, and no base mineral,
// so no reaction job can start. Run B is the same world with a terminal that holds exactly what run A's plan uses: each
// load's units of its compound and the loads' energy, so the boost phase ends with the terminal and the labs empty
// (ADR-058 amendment 2: a load sized to the whole plan, or a stock check that missed the hauler's cargo, aborts it
// as short). Run B must make run A's plan.
//
// The config record (segment 97) holds BASE_CONFIG: one worker at most; the interim sites, the upgraders, the
// planner, remote mining, the signer, claims, minerals, the factory, terminal balancing, the market, and power off; the
// labs on, so the terminal's stock is read on their cadence (off, it is read only while a lab hauler carries
// something, and the plan would see no stock), with every target's goal 0 and `labs.read_ticks` READ_TICKS; offense
// on (its default) with `offense.income_pct` 100, `offense.cpu_mean_loops` MEAN_LOOPS (so the base load's mean is
// ready long before the budget opens), and `offense.launch_ticks` LAUNCH_TICKS. The record loads on the global's
// second loop. Segment 94 holds an atlas (schema 2) of W1N1's eight neighbors, all seen just before the run:
// W2N1 is Bob's at TARGET_LEVEL with one tower, one spawn, a source, no rampart, and no safe mode charge, and the other
// seven have no controller. W2N1 has one tower because at LEVEL's 3 labs every plan that holds against two needs a
// fourth compound ("no plan: too few labs"). ADR-053 opens a home's budget one creep life after offense first sees it
// (OPENS), so the launch comes near OPENS and the run lasts about OPENS + 360 loops.
//
// The harness plays the engine's part as far as the bot can see it:
// - `PathFinder.search` is route-sim.mjs's model of the native search (V163 to V166, as sign-sim.mjs copies it), with
//   both rooms' terrain; `Game.map.getRoomStatus` answers 'normal' for every room;
// - `spawnCreep(body, name)` makes the runtime's checks in V171's order and its `Memory.creeps[name]` write (V181).
//   The processor (V173) turns an order for a member's name (`a…` or `b…` for W1N1 and W2N1) or the lab hauler's
//   (`l…`) into a creep in `Game.creeps` with `spawning` true (V101) for CREEP_SPAWN_TIME × parts loops with the spawn
//   busy. Then the creep stands on the first free tile around the spawn in direction order (V174), with no
//   `ticksToLive` on its first loop out and a life of CREEP_LIFE_TIME from the next (V170, V198). Any other order
//   (the opening's workers before the record loads) is dropped;
// - a creep's `body` getter counts its reads; its `move`, `withdraw`, and `transfer` make the game side's checks
//   (V108, V399 and V400, with V411's one mineral a lab) and record the intent; the processor moves what fits, then
//   the moves resolve like the engine (V51, V52), with fatigue (V54, V55); every other creep call is recorded;
// - a lab shows `mineralType`, `cooldown` 0, and a `store` of LAB_ENERGY_CAPACITY energy and LAB_MINERAL_CAPACITY of
//   one mineral. `boostCreep(creep, count)` makes V290's and V530's checks (a creep that is not spawning, range 1, one
//   part's mineral and energy, a part the mineral boosts) and records the intent; a second call by the same lab in a
//   tick replaces the first (V531). The processor (V527 to V529) checks again, then boosts the parts the mineral fits
//   in the engine's order (TOUGH from the front of the body, every other part from the back), one part a pass while
//   the lab holds LAB_BOOST_MINERAL of the mineral and LAB_BOOST_ENERGY, taking both for each part.
//
// It checks:
// 1. one launch, from W1N1 at W2N1, with its line as the glue logs it: the duo (one attacker and one healer) of
//    `rustedscreep.boosts()`'s plan on the loop before OPENS, with one or more loads, each of parts × LAB_BOOST_MINERAL
//    units and parts × LAB_BOOST_ENERGY energy of a compound that BOOSTS lists for its part type, as many parts as the
//    duo's bodies have of that type, within one lab's capacity, and no more loads than labs. The launch's energy is
//    the members' body costs plus every load's energy, with the plan's compounds and ticks at the post; it comes
//    between OPENS and OPENS + LAUNCH_TICKS, with one route search on that loop, from the spawn to W2N1's controller,
//    complete;
// 2. the members' orders after the launch, the attacker's first: names `a…` and `b…` for W1N1 and W2N1 with the
//    serial of the order's tick (spawning::name), bodies of plain part names (unboosted) as the plan gives them, and
//    each order's spawn line; no other order once the record has loaded but the lab hauler's;
// 3. the labs' fills: one lab hauler order, `l…` for W1N1, of HAULER_CARRY CARRY parts and a MOVE part for every
//    MOVE_POWER / MOVE_COST_ROAD of them, within CAPACITY, made once the sortie boosts. The hauler's calls take a
//    load's compound or energy from the terminal and put each compound only into its load's lab and energy only into
//    a load's lab; after the boost phase it may take a compound back out of a lab to the terminal. Nothing is lost:
//    each resource's start stock is in the terminal, a lab, or a creep's store, or was spent at LAB_BOOST_MINERAL
//    (of a compound) or LAB_BOOST_ENERGY (of energy) for each boosted part;
// 4. the `boostCreep` calls: only in the boost phase, with one argument (no count), each by a load's lab on a member
//    next to it that has unboosted parts of the load's type, at most one call a lab a loop, one call for each member
//    and load of its part types, all OK. Each boosts all of the member's parts of that type at once (so the lab held
//    the member's share), and at the end every planned part carries its load's compound and no other part a boost;
// 5. each member's `body` read once on its first loop out of the spawn and once on the loop after each OK
//    `boostCreep` on it, and on no other loop;
// 6. `rustedscreep.sorties()` on every loop from the launch: the duo's phase and its ticks in it, the members out, and
//    `charged C (M left)`, with C the launch's energy and M = C − the body cost of every member out − LAB_BOOST_ENERGY
//    × the parts boosted on the loops before. So M falls by LAB_BOOST_ENERGY × parts on the loop after each boost and
//    at no other time, and once every planned boost is made it is C − the bodies − LAB_BOOST_ENERGY × every planned
//    part;
// 7. the stage to boost line once, on the first loop both members are out of the spawn, and the boost to approach
//    line once, on the loop after the last boost (the loop the body read shows every planned boost);
// 8. every creep call returns OK; no fault, error or trap line; no model error; no construction site; no
//    `Memory.creeps` entry kept after a loop (ADR-018); no halt; one global;
// 9. no refill (ADR-058 amendment 2): before the approach, each load's lab takes in at most its load's units of the
//    compound and its load's energy (the labs start empty), so a lab is not filled again for parts a member has
//    already had boosted.
// Each run makes all nine checks. npm run check runs it (row 38); standalone: node js/tools/boost-sim.mjs [dir]. It
// takes about 2 seconds.
import { join } from 'node:path';
import { ROOT, fail, isMain } from './lib/common.mjs';
import { crc32 } from './lib/crc32.mjs';
import { findFiltered, makeStore, packPos } from './lib/world.mjs';
import { ATLAS_SEGMENT, CONFIG_SEGMENT, ENGINE_CONSTANTS, commandResults, configRecord, simulate } from './smoke.mjs';

/** @screeps/common 2.16.0, the fixture the sandbox puts on the global (smoke.mjs ENGINE_CONSTANTS). */
const C = Object.fromEntries(ENGINE_CONSTANTS.map(([name, json]) => [name, JSON.parse(json)]));
/** The engine's offsetsByDirection (V155). */
const OFFSETS = [null, [0, -1], [1, -1], [1, 0], [1, 1], [0, 1], [-1, 1], [-1, 0], [-1, -1]];
const HOME = 'W1N1';
const TARGET = 'W2N1';
const USER = 'bot';
const BOB = 'Bob';
const T0 = 50000000;
const LEVELS = [1, 2, 3, 4, 5, 6, 7, 8];
/** The first level that allows 3 labs (CONTROLLER_STRUCTURES.lab), OFFENSE_MMO.min_level. */
const LEVEL = LEVELS.find((l) => C.CONTROLLER_STRUCTURES.lab[l] >= 3);
const LAB_COUNT = C.CONTROLLER_STRUCTURES.lab[LEVEL];
/** What the room reports as its energy capacity at LEVEL (the spawns' and extensions' at that level). */
const CAPACITY = C.CONTROLLER_STRUCTURES.spawn[LEVEL] * C.SPAWN_ENERGY_CAPACITY
  + C.CONTROLLER_STRUCTURES.extension[LEVEL] * C.EXTENSION_ENERGY_CAPACITY[LEVEL];
/** Bob's level: the first that allows his one tower. */
const TARGET_LEVEL = LEVELS.find((l) => C.CONTROLLER_STRUCTURES.tower[l] >= 1);
const SPAWN = { x: 25, y: 32 };
const SOURCE = { x: 15, y: 25 };
const MINE = { x: 16, y: 25 };
const SOURCE_LINK = { x: 17, y: 24 };
const CONTROLLER = { x: 35, y: 25 };
const CONTROLLER_LINK = { x: 33, y: 25 };
const WORKER_AT = { x: 34, y: 24 };
const TERMINAL = { x: 30, y: 24 };
/** The planner's lab stamp (rustedscreep-core planner::bunker::LABS) laid at STAMP, as lab-sim.mjs lays it: its two
 * source labs, then the others by tile index, the first LAB_COUNT. */
const STAMP = { x: 24, y: 20 };
const LAB_STAMP = ['rll.', 'lrsl', 'lsrl', '.llr'];
const LABS = (() => {
  const all = [];
  LAB_STAMP.forEach((row, dy) => [...row].forEach((c, dx) => {
    if (c === 's' || c === 'l') all.push({ x: STAMP.x + dx, y: STAMP.y + dy, source: c === 's' });
  }));
  all.sort((a, b) => Number(b.source) - Number(a.source) || (a.y * 50 + a.x) - (b.y * 50 + b.x));
  return all.slice(0, LAB_COUNT);
})();
/** The tiles of the shared edge that are not walls: W1N1's west edge and W2N1's east edge. */
const EXIT = { from: 20, to: 30 };
const BOB_CONTROLLER = { x: 10, y: 10 };
const BOB_SOURCE = { x: 10, y: 40 };
const SEEN = T0 - 10;
/** economy::sizing::miner_work (link-sim.mjs). */
const MINER_WORK = Math.ceil(C.SOURCE_ENERGY_CAPACITY / (C.ENERGY_REGEN_TIME * C.HARVEST_POWER));
const MINER_BODY = [...Array(MINER_WORK).fill('work'), 'carry', 'move', 'move', 'move'];
const WORKER_BODY = [...Array(4).fill('work'), ...Array(4).fill('carry'), ...Array(4).fill('move')];
/** The fatigue a MOVE part removes a tick, and a plain tile's and a road's fatigue a part (screeps-game-api 0.23.5
 * extra.rs: MOVE_POWER, MOVE_COST_PLAIN, MOVE_COST_ROAD; no engine global, V54, V55). */
const MOVE_POWER = 2;
const MOVE_COST_PLAIN = 2;
const MOVE_COST_ROAD = 1;
/** LABS_MMO.hauler_carry (crates/rustedscreep-core/src/config.rs). */
const HAULER_CARRY = 10;
const READ_TICKS = 10;
const LAUNCH_TICKS = 10;
const MEAN_LOOPS = 100;
/** The loop the config record loads on (the global's second). */
const RECORD_AT = 2;
/** The loop ADR-053 opens W1N1's budget on: one creep life after offense first sees it, on the boot loop. */
const OPENS = 1 + C.CREEP_LIFE_TIME;
/** Loops run after the move to the approach, and the most loops the run may take. */
const LINGER = 5;
const RUN = OPENS + 700;
/** The boost compounds of the duo's part types, each of them STOCK_EACH units in the terminal, and energy. */
const STOCK_EACH = 3000;
const STOCK = {
  energy: 20000,
  ...Object.fromEntries(['tough', 'attack', 'heal', 'move'].flatMap((p) => Object.keys(C.BOOSTS[p])).map((k) => [k, STOCK_EACH])),
};
const SORTIES = 'rustedscreep.sorties()';
const BOOSTS = 'rustedscreep.boosts()';
const OFFENSE = 'rustedscreep.offense()';
/** The overrides, in the config's field order (config::FIELDS). */
const BASE_CONFIG = [
  'opening.max_workers=1',
  'opening.min_workers=1',
  'opening.place_extensions=false',
  'mining.place_containers=false',
  'links.place_links=false',
  'hauling.place_container=false',
  'upgrading.enabled=false',
  'planner.enabled=false',
  'remote.enabled=false',
  'sign.enabled=false',
  'scout.max_distance=1',
  'claim.enabled=false',
  'minerals.enabled=false',
  'labs.goal_xgho2=0',
  'labs.goal_xzh2o=0',
  'labs.goal_xzho2=0',
  'labs.goal_xlho2=0',
  'labs.goal_xkho2=0',
  'labs.goal_xuh2o=0',
  'labs.goal_xgh2o=0',
  `labs.read_ticks=${READ_TICKS}`,
  'factory.enabled=false',
  'terminals.enabled=false',
  'market.enabled=false',
  'power.enabled=false',
  'offense.income_pct=100',
  `offense.cpu_mean_loops=${MEAN_LOOPS}`,
  `offense.launch_ticks=${LAUNCH_TICKS}`,
];
/** The letters `rustedscreep.boosts()` writes for each part type. */
const LETTERS = { T: 'tough', A: 'attack', R: 'ranged_attack', H: 'heal', W: 'work', C: 'carry', M: 'move', K: 'claim' };

const id = (n) => `5bbcaa9099f9b0a0f7f4e${n.toString(16).padStart(3, '0')}`;
const pos = (room, x, y) => ({ x, y, roomName: room, __packedPos: packPos(room, x, y) });
const range = (a, b) => Math.max(Math.abs(a.x - b.x), Math.abs(a.y - b.y));
const count = (body, part) => body.filter((p) => (p.type ?? p) === part).length;
const cost = (body) => body.reduce((s, p) => s + C.BODYPART_COST[p.type ?? p], 0);
const used = (store) => Object.values(store).reduce((s, v) => s + v, 0);
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
/** A store's mineral: its first key other than energy with an amount (V527). */
const mineralOf = (store) => Object.keys(store).find((k) => k !== 'energy' && store[k] > 0);
/** The part type a compound boosts (BOOSTS). */
const partOf = (compound) => Object.keys(C.BOOSTS).find((p) => C.BOOSTS[p][compound]);
/** A bot name (crates/rustedscreep-core/src/spawning/name.rs): role code, home room, a remote room for a member, `-`,
 * and base 36 of the order's tick shifted by 8 bits, plus the order's index in the tick (0 here). */
const botName = (role, time, remote = '') => `${role}${HOME}${remote}-${(BigInt(time) << 8n).toString(36)}`;
const MINER = botName('m', T0 - 2000);
const WORKER = botName('w', T0 - 1000);
const isMember = (name) => typeof name === 'string' && /^[ab]/.test(name) && name.startsWith(`${name[0]}${HOME}${TARGET}-`);
const isHauler = (name) => typeof name === 'string' && name.startsWith(`l${HOME}-`);

function roomXY(name) {
  const m = /^([WE])(\d+)([NS])(\d+)$/.exec(name);
  const x = m[1] === 'W' ? -Number(m[2]) - 1 : Number(m[2]);
  const y = m[3] === 'N' ? -Number(m[4]) - 1 : Number(m[4]);
  return [x, y];
}
const roomAt = (x, y) => `${x < 0 ? 'W' : 'E'}${x < 0 ? -x - 1 : x}${y < 0 ? 'N' : 'S'}${y < 0 ? -y - 1 : y}`;
const packedRoom = (name) => { const [x, y] = roomXY(name); return ((x + 128) << 8) | (y + 128); };
const unpack = (p) => {
  const v = p >>> 0;
  return { x: (v >>> 8) & 0xff, y: v & 0xff, roomName: roomAt(((v >>> 24) & 0xff) - 128, ((v >>> 16) & 0xff) - 128) };
};
const NEIGHBORS = (() => {
  const [hx, hy] = roomXY(HOME);
  const out = [];
  for (let dx = -1; dx <= 1; dx++) for (let dy = -1; dy <= 1; dy++) if (dx || dy) out.push(roomAt(hx + dx, hy + dy));
  return out;
})();

/** A persisted record's frame (crates/rustedscreep-core/src/persist.rs), as nuke-sim.mjs writes it. */
function frame(kind, schema, payload, written = 0) {
  const head = Buffer.alloc(12);
  head.writeUInt16LE(kind, 0);
  head.writeUInt16LE(schema, 2);
  head.writeUInt32LE(written >>> 0, 4);
  head.writeUInt32LE(payload.length, 8);
  const crc = Buffer.alloc(4);
  crc.writeUInt32LE(crc32(Buffer.concat([head, payload])), 0);
  return `rs1b${Buffer.concat([head, crc, payload]).toString('base64').replace(/=+$/, '')}`;
}

/** The atlas (frame kind 5, schema 2; crates/rustedscreep-core/src/expansion/atlas.rs `write_entry`): W1N1's eight
 * neighbors in packed order, W2N1 Bob's with one tower, the others with no controller, then the players' names. */
function atlas() {
  const parts = [];
  const u8 = (v) => parts.push(Buffer.from([v]));
  const u16 = (v) => { const b = Buffer.alloc(2); b.writeUInt16LE(v); parts.push(b); };
  const u32 = (v) => { const b = Buffer.alloc(4); b.writeUInt32LE(v >>> 0); parts.push(b); };
  const tile = (p) => p.x * 50 + p.y;
  const rooms = [...NEIGHBORS].sort((a, b) => packedRoom(a) - packedRoom(b));
  u16(rooms.length);
  for (const r of rooms) {
    const bob = r === TARGET;
    // room, seen, flags (known), status (normal), owner (another player's) and level, controller tile; no reservation,
    // no safe mode
    u16(packedRoom(r)); u32(SEEN); u8(1); u8(0); u8(bob ? 3 : 0); u8(bob ? TARGET_LEVEL : 0); u16(bob ? tile(BOB_CONTROLLER) : 65535);
    u8(0); u32(0); u32(0);
    if (bob) { u8(1); u16(tile(BOB_SOURCE)); } else u8(0);
    // no mineral
    u8(0); u16(65535); u8(0);
    // towers, spawns, lairs, core (none), hostiles, user (Bob is 0), ramparts, safe mode charges, blocked until,
    // downgrade at
    u8(bob ? 1 : 0); u8(bob ? 1 : 0); u8(0); u8(255); u8(0); u16(bob ? 0 : 65535); u8(0); u8(0); u32(0); u32(0);
  }
  u16(1); u8(BOB.length); parts.push(Buffer.from(BOB, 'utf8'));
  return frame(5, 2, Buffer.concat(parts), SEEN);
}

/** Row-major terrain (V156): walls on the border ring but the shared exit on the `open` edge ('west' or 'east'), and,
 * with `withSource`, on the source's neighbors but its mining tile. */
function terrain(open, withSource) {
  const raw = new Uint8Array(2500);
  for (let y = 0; y < 50; y++) {
    for (let x = 0; x < 50; x++) {
      if (!(x === 0 || y === 0 || x === 49 || y === 49)) continue;
      const exit = y >= EXIT.from && y <= EXIT.to && ((open === 'west' && x === 0) || (open === 'east' && x === 49));
      if (!exit) raw[y * 50 + x] = C.TERRAIN_MASK_WALL;
    }
  }
  if (withSource) {
    for (const [dx, dy] of OFFSETS.slice(1)) {
      const x = SOURCE.x + dx;
      const y = SOURCE.y + dy;
      if (x !== MINE.x || y !== MINE.y) raw[y * 50 + x] = C.TERRAIN_MASK_WALL;
    }
  }
  return raw;
}
const HOME_RAW = terrain('west', true);
const TERRAIN = { [HOME]: HOME_RAW, [TARGET]: terrain('east', false) };
const isWall = (x, y) => (HOME_RAW[y * 50 + x] & C.TERRAIN_MASK_WALL) !== 0;

function isObstacle(x, y) {
  if (isWall(x, y)) return 'wall';
  const blocks = [SPAWN, SOURCE, SOURCE_LINK, CONTROLLER, CONTROLLER_LINK, TERMINAL, ...LABS];
  return blocks.some((b) => b.x === x && b.y === y) ? 'obstacle' : null;
}

/** The engine's RoomPosition, as far as the crate and a PathFinder call would use it (V103; copied from
 * sign-sim.mjs). */
function definePositions(context) {
  class RoomPosition {
    constructor(x, y, roomName) { this.__packedPos = packPos(roomName, x, y); }
    get x() { return unpack(this.__packedPos).x; }
    get y() { return unpack(this.__packedPos).y; }
    get roomName() { return unpack(this.__packedPos).roomName; }
  }
  context.RoomPosition = RoomPosition;
  return RoomPosition;
}

/**
 * A model of the native PathFinder, copied from sign-sim.mjs's makePathFinder (itself route-sim.mjs's model; driver
 * lib/path-finder.js and native/src/pf.cc; V163 to V166): the driver's option defaults and clamps; a room is indexed
 * once per search, its terrain checked first (a room without terrain throws 'Could not load terrain data') and then
 * roomCallback asked (false blocks it, an object with a 2500-byte `_bits` is its matrix, anything else leaves the
 * terrain); a matrix byte other than 0 is the cost (255 an obstacle), 0 the terrain (walls obstacles); moves from an
 * edge tile go straight across or back in, never along it; A* by world Chebyshev range, one op per expansion; the path
 * leaves the origin out. Each search is recorded in `state.searches`.
 */
function makePathFinder(state, RoomPosition) {
  class CostMatrix {
    constructor() { this._bits = new Uint8Array(2500); }
    set(x, y, v) { this._bits[x * 50 + y] = Math.min(Math.max(0, v), 255); }
    get(x, y) { return this._bits[x * 50 + y]; }
  }
  function search(origin, goal, options = {}) {
    const plainCost = Math.min(254, Math.max(1, (options.plainCost | 0) || 1));
    const swampCost = Math.min(254, Math.max(1, (options.swampCost | 0) || 5));
    const maxOps = Math.max(1, (options.maxOps | 0) || 2000);
    const maxRooms = Math.min(64, Math.max(1, (options.maxRooms | 0) || 16));
    const from = unpack(origin.__packedPos);
    const to = unpack(goal.pos.__packedPos);
    const rng = Math.max(0, goal.range | 0);
    const record = { offset: state.offset, from, to, range: rng, incomplete: null };
    state.searches.push(record);
    const table = new Map();
    const blockedRooms = new Set();
    const room = (name) => {
      if (table.has(name)) return table.get(name);
      if (blockedRooms.has(name) || table.size >= maxRooms) return null;
      if (!TERRAIN[name]) throw new Error('Could not load terrain data');
      const ret = typeof options.roomCallback === 'function' ? options.roomCallback(name) : undefined;
      if (ret === false) {
        blockedRooms.add(name);
        return null;
      }
      const info = { raw: TERRAIN[name], bits: ret && ret._bits && ret._bits.length === 2500 ? ret._bits : null };
      table.set(name, info);
      return info;
    };
    const world = (p) => { const [rx, ry] = roomXY(p.roomName); return [rx * 50 + p.x, ry * 50 + p.y]; };
    const local = (wx, wy) => ({ x: ((wx % 50) + 50) % 50, y: ((wy % 50) + 50) % 50, roomName: roomAt(Math.floor(wx / 50), Math.floor(wy / 50)) });
    const look = (wx, wy) => {
      const p = local(wx, wy);
      const info = room(p.roomName);
      if (!info) return Infinity;
      const v = info.bits ? info.bits[p.x * 50 + p.y] : 0;
      if (v === 255) return Infinity;
      if (v !== 0) return v;
      const t = info.raw[p.y * 50 + p.x];
      if (t & C.TERRAIN_MASK_WALL) return Infinity;
      return t & C.TERRAIN_MASK_SWAMP ? swampCost : plainCost;
    };
    const [gx, gy] = world(to);
    const h = (wx, wy) => Math.max(0, Math.max(Math.abs(wx - gx), Math.abs(wy - gy)) - rng);
    const weight = Math.min(9, Math.max(1, options.heuristicWeight || 1.2));
    const [ox, oy] = world(from);
    if (h(ox, oy) === 0) {
      record.incomplete = false;
      return { path: [], ops: 0, cost: 0, incomplete: false };
    }
    room(from.roomName);
    const key = (x, y) => `${x},${y}`;
    const g = new Map([[key(ox, oy), 0]]);
    const parent = new Map();
    const open = [[weight * h(ox, oy), 0, ox, oy]];
    let ops = 0;
    let best = [h(ox, oy), ox, oy];
    while (open.length && ops < maxOps) {
      open.sort((a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2] || a[3] - b[3]);
      const [, c, x, y] = open.shift();
      if (c > g.get(key(x, y))) continue;
      ops += 1;
      if (h(x, y) < best[0]) best = [h(x, y), x, y];
      if (h(x, y) === 0) break;
      const lx = ((x % 50) + 50) % 50;
      const ly = ((y % 50) + 50) % 50;
      for (let d = 1; d <= 8; d++) {
        const [dx, dy] = OFFSETS[d];
        if (lx === 0 || lx === 49) {
          const across = (lx === 0 && dx === -1) || (lx === 49 && dx === 1);
          if ((across && dy !== 0) || dx === 0) continue;
        } else if (ly === 0 || ly === 49) {
          const across = (ly === 0 && dy === -1) || (ly === 49 && dy === 1);
          if ((across && dx !== 0) || dy === 0) continue;
        }
        const nx = x + dx;
        const ny = y + dy;
        const step = look(nx, ny);
        if (step === Infinity) continue;
        const next = c + step;
        if (next < (g.get(key(nx, ny)) ?? Infinity)) {
          g.set(key(nx, ny), next);
          parent.set(key(nx, ny), [x, y]);
          open.push([next + weight * h(nx, ny), next, nx, ny]);
        }
      }
    }
    const path = [];
    let [, x, y] = best;
    while (x !== ox || y !== oy) {
      const p = local(x, y);
      path.push(new RoomPosition(p.x, p.y, p.roomName));
      [x, y] = parent.get(key(x, y));
    }
    path.reverse();
    record.incomplete = best[0] !== 0;
    return { path, ops, cost: g.get(key(best[1], best[2])), incomplete: best[0] !== 0 };
  }
  return { CostMatrix, search };
}

function makeWorld(stock) {
  return {
    /** The terminal's stock at the start. */
    stock,
    /** The labs: { id, x, y, store, boost (this tick's boostCreep intent) }. */
    labs: LABS.map((l, k) => ({ id: id(10 + k), x: l.x, y: l.y, store: {}, boost: null })),
    terminal: { id: id(6), ...TERMINAL, store: { ...stock } },
    /** What each processed transfer moved: { offset, to, resource, amount }. */
    moved: [],
    /** The spawn's busy state ({ name, left }). */
    spawn: { id: id(2), name: 'Spawn1', ...SPAWN, busy: null },
    /** Creeps the harness spawned: { id, name, body [{ type, boost }], x, y, store, fatigue, spawning (loops left),
     * ageTime, orderedAt, outAt (the first loop out of the spawn) }. */
    creeps: [],
    intents: new Map(),
    nextId: 40,
    offset: 0,
    calls: [],
    boostCalls: [],
    boosts: [],
    spawnCalls: [],
    siteCalls: [],
    searches: [],
    /** Per loop: { body: { [name]: reads } }. */
    reads: [],
    errors: [],
    context: null,
    RoomPosition: null,
  };
}

function intentsOf(state, objectId) {
  if (!state.intents.has(objectId)) state.intents.set(objectId, {});
  return state.intents.get(objectId);
}

/** A lab's room for `resource` (V411): a lab holding another mineral takes none. */
function labRoom(lab, resource) {
  if (resource === 'energy') return C.LAB_ENERGY_CAPACITY - (lab.store.energy ?? 0);
  const held = mineralOf(lab.store);
  if (held && held !== resource) return 0;
  return C.LAB_MINERAL_CAPACITY - (lab.store[resource] ?? 0);
}

/** The parts of `body` a lab holding `mineral` boosts, in the engine's order (V527). */
function eligible(body, mineral) {
  const list = body.filter((p) => !p.boost && C.BOOSTS[p.type]?.[mineral]);
  return list.length && list[0].type === 'tough' ? list : list.reverse();
}

/** The fatigue a creep's MOVE parts remove a tick: MOVE_POWER a part, times its boost's `fatigue` (V55). */
function moveRate(c) {
  return c.body.filter((p) => p.type === 'move').reduce((s, p) => s + MOVE_POWER * (p.boost ? C.BOOSTS.move[p.boost].fatigue : 1), 0);
}

function creepObject(state, c, offset, objects, reads) {
  const time = T0 + offset;
  const capacity = C.CARRY_CAPACITY * count(c.body, 'carry');
  const record = (method, target, args, result) => {
    state.calls.push({ offset, actor: c.name, method, target: target?.id ?? null, args, argCount: args.length, result });
    return result;
  };
  const near = (t) => t?.pos && t.pos.roomName === HOME && range(c, t.pos) <= 1;
  const self = {
    id: c.id, name: c.name, my: true, spawning: c.spawning > 0, fatigue: c.fatigue, owner: { username: USER }, pos: pos(HOME, c.x, c.y),
    get body() {
      reads.body[c.name] = (reads.body[c.name] ?? 0) + 1;
      return c.body.map((p) => (p.boost ? { type: p.type, hits: 100, boost: p.boost } : { type: p.type, hits: 100 }));
    },
    hits: 100 * c.body.length, hitsMax: 100 * c.body.length,
    store: makeStore(c.store, { capacity }),
    // V198: none while spawning or before the processor has seen the creep out of the spawn.
    ticksToLive: c.ageTime === null ? undefined : c.ageTime - time,
    move(...args) {
      const d = +args[0];
      if (c.spawning > 0) return record('move', null, args, C.ERR_BUSY);
      if (c.fatigue > 0) return record('move', null, args, C.ERR_TIRED);
      if (!count(c.body, 'move')) return record('move', null, args, C.ERR_NO_BODYPART);
      if (!Number.isInteger(d) || d < 1 || d > 8) return record('move', null, args, C.ERR_INVALID_ARGS);
      intentsOf(state, c.id).move = d;
      return record('move', null, args, C.OK);
    },
    withdraw(...args) {
      const [target, resource, amount] = args;
      const rest = args.slice(1);
      if (c.spawning > 0) return record('withdraw', target, rest, C.ERR_BUSY);
      if (amount < 0 || !C.RESOURCES_ALL.includes(resource)) return record('withdraw', target, rest, C.ERR_INVALID_ARGS);
      const from = objects.storeOf(target);
      if (!from) return record('withdraw', target, rest, C.ERR_INVALID_TARGET);
      if (!near(target)) return record('withdraw', target, rest, C.ERR_NOT_IN_RANGE);
      const free = capacity - used(c.store);
      if (free <= 0) return record('withdraw', target, rest, C.ERR_FULL);
      const n = amount || Math.min(free, from[resource] ?? 0);
      if (!n || (from[resource] ?? 0) < n) return record('withdraw', target, rest, C.ERR_NOT_ENOUGH_RESOURCES);
      if (n > free) return record('withdraw', target, rest, C.ERR_FULL);
      intentsOf(state, c.id).withdraw = { id: target.id, resource, amount: n };
      return record('withdraw', target, rest, C.OK);
    },
    transfer(...args) {
      const [target, resource, amount] = args;
      const rest = args.slice(1);
      if (c.spawning > 0) return record('transfer', target, rest, C.ERR_BUSY);
      if (amount < 0 || !C.RESOURCES_ALL.includes(resource)) return record('transfer', target, rest, C.ERR_INVALID_ARGS);
      if (!target?.id || !objects.storeOf(target)) return record('transfer', target, rest, C.ERR_INVALID_TARGET);
      const room = objects.roomFor(target, resource);
      if (room <= 0 && resource !== 'energy' && target.structureType === 'lab') return record('transfer', target, rest, C.ERR_INVALID_TARGET);
      if (!near(target)) return record('transfer', target, rest, C.ERR_NOT_IN_RANGE);
      if (!c.store[resource]) return record('transfer', target, rest, C.ERR_NOT_ENOUGH_RESOURCES);
      if (room <= 0) return record('transfer', target, rest, C.ERR_FULL);
      const n = amount || Math.min(c.store[resource], room);
      if (c.store[resource] < n) return record('transfer', target, rest, C.ERR_NOT_ENOUGH_RESOURCES);
      if (n > room) return record('transfer', target, rest, C.ERR_FULL);
      intentsOf(state, c.id).transfer = { id: target.id, resource, amount: n };
      return record('transfer', target, rest, C.OK);
    },
  };
  for (const m of ['say', 'drop', 'pickup', 'heal', 'rangedHeal', 'rangedAttack', 'rangedMassAttack', 'attack', 'dismantle', 'repair',
    'build', 'harvest', 'upgradeController', 'pull', 'suicide']) {
    self[m] = (...args) => record(m, args[0], args.slice(1), C.OK);
  }
  return self;
}

/** A creep named by the bot that stands still: no `ticksToLive` (V198), its calls accepted and not modeled. */
function standing(cid, name, at, body) {
  const quiet = Object.fromEntries(['move', 'harvest', 'transfer', 'withdraw', 'say', 'drop', 'pickup', 'repair', 'build', 'upgradeController']
    .map((m) => [m, () => C.OK]));
  return {
    id: cid, name, my: true, spawning: false, owner: { username: USER }, pos: pos(HOME, at.x, at.y), fatigue: 0,
    body: body.map((type) => ({ type, hits: 100 })), hits: 100 * body.length, hitsMax: 100 * body.length,
    store: makeStore({}, { capacity: C.CARRY_CAPACITY * count(body, 'carry') }), ticksToLive: undefined, ...quiet,
  };
}

function sceneFor(state, offset) {
  state.offset = offset;
  state.intents.clear();
  for (const l of state.labs) l.boost = null;
  const reads = (state.reads[offset] = { body: {} });
  const controller = {
    id: id(1), structureType: 'controller', my: true, owner: { username: USER }, level: LEVEL, pos: pos(HOME, CONTROLLER.x, CONTROLLER.y),
    progress: 0, progressTotal: C.CONTROLLER_LEVELS[LEVEL], ticksToDowngrade: C.CONTROLLER_DOWNGRADE[LEVEL], safeModeAvailable: 0,
  };
  const sp = state.spawn;
  const created = new Set();
  const spawn = {
    id: sp.id, name: sp.name, structureType: 'spawn', my: true, owner: { username: USER }, pos: pos(HOME, sp.x, sp.y),
    hits: C.SPAWN_HITS, hitsMax: C.SPAWN_HITS,
    spawning: sp.busy === null ? null : { name: sp.busy.name, remainingTime: sp.busy.left },
    store: makeStore({ energy: C.SPAWN_ENERGY_CAPACITY }, { resourceCapacity: { energy: C.SPAWN_ENERGY_CAPACITY } }),
    // V171's checks in order, then V181's Memory write.
    spawnCreep(...args) {
      const [body, name, opts = {}] = args;
      const call = { offset, args: args.length, body: Array.isArray(body) ? [...body] : body, name, result: null };
      state.spawnCalls.push(call);
      call.result = (() => {
        if (!name || typeof opts !== 'object' || String(name).length > 100) return C.ERR_INVALID_ARGS;
        if (state.creeps.some((c) => c.name === name) || [MINER, WORKER].includes(name) || created.has(name)) return C.ERR_NAME_EXISTS;
        if (!Array.isArray(body) || !body.length || body.length > C.MAX_CREEP_SIZE || body.some((p) => !C.BODYPARTS_ALL.includes(p))) return C.ERR_INVALID_ARGS;
        if (sp.busy !== null) return C.ERR_BUSY;
        if (CAPACITY < cost(body)) return C.ERR_NOT_ENOUGH_ENERGY;
        if (opts.dryRun) return C.OK;
        created.add(name);
        const mem = state.context.Memory;
        if (mem.creeps === undefined) mem.creeps = {};
        if (mem.creeps && typeof mem.creeps === 'object') mem.creeps[name] = opts.memory || mem.creeps[name] || {};
        call.accepted = true;
        return C.OK;
      })();
      return call.result;
    },
  };
  const link = (n, at) => ({
    id: id(n), structureType: 'link', my: true, owner: { username: USER }, pos: pos(HOME, at.x, at.y), hits: C.LINK_HITS, hitsMax: C.LINK_HITS,
    store: makeStore({ energy: C.LINK_CAPACITY / 2 }, { resourceCapacity: { energy: C.LINK_CAPACITY } }), cooldown: 0,
    transferEnergy: () => C.OK,
  });
  const container = {
    id: id(5), structureType: 'container', pos: pos(HOME, MINE.x, MINE.y), hits: C.CONTAINER_HITS, hitsMax: C.CONTAINER_HITS,
    store: makeStore({}, { capacity: C.CONTAINER_CAPACITY }),
  };
  const tm = state.terminal;
  const terminal = {
    id: tm.id, structureType: 'terminal', my: true, owner: { username: USER }, pos: pos(HOME, tm.x, tm.y),
    hits: C.TERMINAL_HITS, hitsMax: C.TERMINAL_HITS, cooldown: 0,
    store: makeStore(tm.store, { capacity: C.TERMINAL_CAPACITY }),
    send: (...args) => { state.errors.push(`offset ${offset}: terminal send ${JSON.stringify(args)}`); return C.OK; },
  };
  const labObjects = state.labs.map((l) => {
    const kind = mineralOf(l.store);
    return {
      id: l.id, structureType: 'lab', my: true, owner: { username: USER }, pos: pos(HOME, l.x, l.y), hits: C.LAB_HITS, hitsMax: C.LAB_HITS,
      mineralType: kind, cooldown: 0,
      store: makeStore(l.store, {
        capacity: C.LAB_ENERGY_CAPACITY + C.LAB_MINERAL_CAPACITY,
        resourceCapacity: kind ? { energy: C.LAB_ENERGY_CAPACITY, [kind]: C.LAB_MINERAL_CAPACITY } : { energy: C.LAB_ENERGY_CAPACITY },
      }),
      // V290's checks in order (the lab is the bot's, at a level that allows it), with V530's, then V531's one intent
      // a lab: a later call replaces an earlier one.
      boostCreep(...args) {
        const [target, partsCount] = args;
        const c = state.creeps.find((x) => x.id === target?.id);
        const call = { offset, lab: l.id, creep: c?.name ?? null, argCount: args.length, result: null };
        state.boostCalls.push(call);
        call.result = (() => {
          if (!c || c.spawning > 0) return C.ERR_INVALID_TARGET;
          if (range(c, l) > 1) return C.ERR_NOT_IN_RANGE;
          const mineral = mineralOf(l.store);
          if ((l.store.energy ?? 0) < C.LAB_BOOST_ENERGY || !mineral || l.store[mineral] < C.LAB_BOOST_MINERAL) return C.ERR_NOT_ENOUGH_RESOURCES;
          const n = eligible(c.body, mineral).length;
          if (!n || (partsCount && partsCount > n)) return C.ERR_NOT_FOUND;
          l.boost = { creep: c, partsCount };
          return C.OK;
        })();
        return call.result;
      },
    };
  });
  const objects = {
    storeOf: (o) => (o?.id === tm.id ? tm.store : state.labs.find((l) => l.id === o?.id)?.store ?? null),
    roomFor: (o, res) => {
      if (o?.id === tm.id) return C.TERMINAL_CAPACITY - used(tm.store);
      const lab = state.labs.find((l) => l.id === o?.id);
      return lab ? labRoom(lab, res) : 0;
    },
  };
  const source = { id: id(8), pos: pos(HOME, SOURCE.x, SOURCE.y), energy: C.SOURCE_ENERGY_CAPACITY, energyCapacity: C.SOURCE_ENERGY_CAPACITY, ticksToRegeneration: 0 };
  const creeps = [
    standing(id(9), MINER, MINE, MINER_BODY),
    standing(id(10), WORKER, WORKER_AT, WORKER_BODY),
    ...state.creeps.map((c) => creepObject(state, c, offset, objects, reads)),
  ];
  const owned = [controller, spawn, link(3, SOURCE_LINK), link(4, CONTROLLER_LINK), terminal, ...labObjects];
  const lists = {
    [C.FIND_SOURCES]: [source], [C.FIND_STRUCTURES]: [...owned, container], [C.FIND_MY_STRUCTURES]: owned,
    [C.FIND_MY_SPAWNS]: [spawn], [C.FIND_CREEPS]: creeps, [C.FIND_MY_CREEPS]: creeps,
  };
  const home = {
    name: HOME, controller, energyAvailable: CAPACITY, energyCapacityAvailable: CAPACITY,
    find: (type, opts) => findFiltered(lists[type] ?? [], opts),
    getTerrain: () => ({ getRawBuffer: () => HOME_RAW.slice() }),
    createConstructionSite(...args) { state.siteCalls.push({ offset, args }); return C.OK; },
  };
  const byId = Object.fromEntries([...owned, container, source, ...creeps].map((o) => [o.id, o]));
  return {
    creeps: Object.fromEntries(creeps.map((c) => [c.name, c])),
    rooms: { [HOME]: home },
    structures: Object.fromEntries(owned.map((s) => [s.id, s])),
    getObjectById: (oid) => byId[oid] ?? null,
    map: { getRoomStatus: () => ({ status: 'normal', timestamp: null }) },
  };
}

/** The processor after loop `offset`: the boosts (V527 to V529), the creeps' withdraws and transfers, the moves, the
 * fatigue, each creep's life clock (V170, V198), and the spawn (V173, V174). */
function advance(state, offset) {
  for (const l of state.labs) {
    if (!l.boost) continue;
    const { creep: c, partsCount } = l.boost;
    const mineral = mineralOf(l.store);
    if (!mineral || (l.store[mineral] ?? 0) < C.LAB_BOOST_MINERAL || (l.store.energy ?? 0) < C.LAB_BOOST_ENERGY
      || c.spawning > 0 || range(c, l) > 1 || !state.creeps.includes(c)) {
      state.errors.push(`offset ${offset}: the processor drops ${l.id}'s boostCreep on ${c.name}`);
      continue;
    }
    const all = eligible(c.body, mineral);
    const list = partsCount ? all.slice(0, partsCount) : all;
    let n = 0;
    for (const p of list) {
      if ((l.store[mineral] ?? 0) < C.LAB_BOOST_MINERAL || (l.store.energy ?? 0) < C.LAB_BOOST_ENERGY) break;
      p.boost = mineral;
      l.store[mineral] -= C.LAB_BOOST_MINERAL;
      l.store.energy -= C.LAB_BOOST_ENERGY;
      n += 1;
    }
    if (!l.store[mineral]) delete l.store[mineral];
    if (!l.store.energy) delete l.store.energy;
    state.boosts.push({ offset, lab: l.id, creep: c.name, mineral, parts: n, eligible: all.length, type: all[0]?.type });
  }
  const holder = (targetId) => {
    if (targetId === state.terminal.id) return [state.terminal, () => C.TERMINAL_CAPACITY - used(state.terminal.store)];
    const lab = state.labs.find((l) => l.id === targetId);
    return lab ? [lab, (res) => labRoom(lab, res)] : [null, () => 0];
  };
  for (const c of state.creeps) {
    const i = state.intents.get(c.id);
    if (!i) continue;
    const capacity = C.CARRY_CAPACITY * count(c.body, 'carry');
    if (i.transfer) {
      const [to, room] = holder(i.transfer.id);
      const r = i.transfer.resource;
      const n = Math.min(i.transfer.amount, c.store[r] ?? 0, room(r));
      if (n <= 0) state.errors.push(`offset ${offset}: ${c.name}'s transfer of ${r} into ${i.transfer.id} moves nothing`);
      to.store[r] = (to.store[r] ?? 0) + n;
      c.store[r] -= n;
      if (!c.store[r]) delete c.store[r];
      state.moved.push({ offset, to: i.transfer.id, resource: r, amount: n });
    }
    if (i.withdraw) {
      const [from] = holder(i.withdraw.id);
      const r = i.withdraw.resource;
      const n = Math.min(i.withdraw.amount, capacity - used(c.store), from.store[r] ?? 0);
      from.store[r] -= n;
      if (!from.store[r]) delete from.store[r];
      c.store[r] = (c.store[r] ?? 0) + n;
    }
  }
  applyMoves(state, offset);
  for (const c of state.creeps) c.fatigue = Math.max(0, c.fatigue - moveRate(c));
  // V198: the processor sets the life clock on a creep's first tick out of the spawn.
  for (const c of state.creeps) if (c.spawning === 0 && c.ageTime === null) c.ageTime = T0 + offset + C.CREEP_LIFE_TIME;
  for (const c of state.creeps) if (c.spawning > 0) c.spawning -= 1;
  const sp = state.spawn;
  if (sp.busy !== null) {
    sp.busy.left -= 1;
    if (sp.busy.left <= 0) {
      const c = state.creeps.find((x) => x.name === sp.busy.name);
      const free = OFFSETS.slice(1).map(([dx, dy]) => ({ x: sp.x + dx, y: sp.y + dy }))
        .find((t) => !isObstacle(t.x, t.y) && !state.creeps.some((o) => o !== c && o.x === t.x && o.y === t.y));
      if (c && free) {
        c.x = free.x;
        c.y = free.y;
        c.outAt = offset + 1;
      } else {
        state.errors.push(`offset ${offset}: no free tile around the spawn for ${sp.busy.name}`);
      }
      sp.busy = null;
    }
  }
  for (const call of state.spawnCalls.filter((x) => x.offset === offset && x.accepted)) {
    if (!isMember(call.name) && !isHauler(call.name)) continue;
    const ticks = C.CREEP_SPAWN_TIME * call.body.length;
    state.creeps.push({
      id: id(state.nextId++), name: call.name, body: call.body.map((type) => ({ type })), x: sp.x, y: sp.y, store: {}, fatigue: 0,
      spawning: ticks, ageTime: null, orderedAt: offset, outAt: null,
    });
    sp.busy = { name: call.name, left: ticks };
  }
}

/** The moves as the engine resolves them (V51, V52): a move onto a wall, an obstacle, an edge tile, a tile another
 * creep moves to, or a creep that stays fails (a model error: the bot's moves never conflict here), and a failed move
 * keeps its creep in place for the others; then fatigue (V54): non-MOVE non-CARRY parts and the load's weight, times
 * MOVE_COST_PLAIN (no roads). */
function applyMoves(state, offset) {
  const moves = new Map();
  for (const c of state.creeps) {
    const d = state.intents.get(c.id)?.move;
    if (d === undefined) continue;
    const [dx, dy] = OFFSETS[d];
    moves.set(c, { x: c.x + dx, y: c.y + dy });
  }
  const stand = [MINE, WORKER_AT];
  let changed = true;
  while (changed) {
    changed = false;
    for (const [c, d] of moves) {
      const others = [...moves].filter(([o, e]) => o !== c && e.x === d.x && e.y === d.y);
      const stays = stand.some((s) => s.x === d.x && s.y === d.y)
        || state.creeps.some((o) => o !== c && o.x === d.x && o.y === d.y && !moves.has(o));
      const edge = d.x <= 0 || d.y <= 0 || d.x >= 49 || d.y >= 49 ? 'an edge tile' : null;
      const why = edge ?? isObstacle(d.x, d.y) ?? (others.length ? `${others[0][0].name} moves there too` : stays ? 'a creep stays there' : null);
      if (why) {
        state.errors.push(`offset ${offset}: ${c.name}'s move to (${d.x}, ${d.y}) fails (${why})`);
        moves.delete(c);
        changed = true;
      }
    }
  }
  for (const [c, d] of moves) {
    c.x = d.x;
    c.y = d.y;
    const weight = c.body.filter((p) => p.type !== 'move' && p.type !== 'carry').length + Math.ceil(used(c.store) / C.CARRY_CAPACITY);
    c.fatigue += weight * MOVE_COST_PLAIN;
  }
}

/** The bot's and the loader's own lines: the log less the console commands and their results. */
const ownLines = (world) => world.logs.filter((l, i) => !l.startsWith('> ') && !(i > 0 && world.logs[i - 1].startsWith('> ')));
const LAUNCH_PREFIX = `rustedscreep offense: ${HOME} launches a `;
const phaseLine = (from, to) => `rustedscreep offense: the sortie of ${HOME} at ${TARGET}: ${from} to ${to}`;
const TO_BOOST = phaseLine('stage', 'boost');
const TO_APPROACH = phaseLine('boost', 'approach');

/** The duo `rustedscreep.boosts()` plans: each role's parts by type, the loads, and the ticks at the post. */
function parsePlan(text) {
  const shape = /\| duo: 1 attackers ((?:[A-Z]\d+ ?)+), 1 healers ((?:[A-Z]\d+ ?)+) \|/.exec(text);
  const boosts = /\| boosts (.+?) \| a tick:/.exec(text);
  const ticks = /\| sim, (\d+) ticks at the post: go;/.exec(text);
  if (!shape || !boosts || !ticks) return null;
  const body = (s) => s.trim().split(' ').map((t) => [LETTERS[t[0]], Number(t.slice(1))]);
  const load = /(\w+) (\d+) parts \((\d+) units, (\d+) energy\)(?:, |$)/g;
  const loads = [...boosts[1].matchAll(load)]
    .map((m) => ({ compound: m[1], parts: Number(m[2]), units: Number(m[3]), energy: Number(m[4]), part: partOf(m[1]) }));
  if (boosts[1].replace(load, '') !== '') return null;
  return { attacker: body(shape[1]), healer: body(shape[2]), loads, ticks: Number(ticks[1]) };
}
/** A planned body's part names in the plan's order. */
const partsOf = (spec) => spec.flatMap(([type, n]) => Array(n).fill(type));

/** The spawn orders after the record loaded, with a problem for an order before it that is not a worker's. */
function ordersAfterRecord(state, problems) {
  for (const c of state.spawnCalls.filter((x) => x.offset <= RECORD_AT)) {
    if (!String(c.name).startsWith(`w${HOME}-`)) problems.push(`offset ${c.offset}: spawnCreep ${JSON.stringify(c)} before the record`);
  }
  return state.spawnCalls.filter((x) => x.offset > RECORD_AT);
}

/** Runs the world until the move to the approach (and LINGER loops more), or RUN loops. */
function run(dir, state) {
  const memoryEntries = [];
  const lines = [];
  const sortiesAt = [];
  let mark = 0;
  let launchedAt = null;
  let approachAt = null;
  const world = simulate(dir, {
    ticks: RUN,
    setup: (context, w) => {
      w.segments[CONFIG_SEGMENT] ??= configRecord(BASE_CONFIG);
      w.segments[ATLAS_SEGMENT] ??= atlas();
      state.context = context;
      state.RoomPosition = definePositions(context);
      context.PathFinder = makePathFinder(state, state.RoomPosition);
    },
    cpuExtra: () => ({ limit: 100, tickLimit: 500 }),
    scene: (offset) => sceneFor(state, offset),
    command: (w) => {
      const offset = w.ticksRun;
      advance(state, offset);
      memoryEntries.push(...Object.keys(state.context.Memory?.creeps ?? {}).map((name) => [offset, name]));
      const fresh = [];
      for (let i = mark; i < w.logs.length; i++) {
        if (w.logs[i].startsWith('> ')) i += 1;
        else fresh.push(w.logs[i]);
      }
      lines[offset] = fresh;
      if (launchedAt === null && fresh.some((l) => l.startsWith(LAUNCH_PREFIX))) launchedAt = offset;
      if (approachAt === null && fresh.includes(TO_APPROACH)) approachAt = offset;
      let cmd = null;
      if (launchedAt !== null) {
        cmd = SORTIES;
        sortiesAt.push(offset);
      } else if (offset === OPENS - 2) {
        cmd = OFFENSE;
      } else if (offset === OPENS - 1) {
        cmd = BOOSTS;
      }
      mark = w.logs.length + (cmd ? 2 : 0);
      return cmd;
    },
    until: (w) => approachAt !== null && w.ticksRun - 1 >= approachAt + LINGER,
  });
  return { world, memoryEntries, lines, sortiesAt, launchedAt, approachAt };
}

/** One run with `stock` in the terminal at the start, labeled `label`: checks 1 to 9. */
function boostRun(dir, stock, label) {
  const started = Date.now();
  const problems = [];
  const state = makeWorld(stock);
  const { world, memoryEntries, lines, sortiesAt, launchedAt, approachAt } = run(dir, state);
  const last = world.ticksRun - 1;
  const loopOf = (line) => lines.findIndex((ls) => ls?.includes(line));
  const timesOf = (line) => lines.reduce((n, ls) => n + (ls ?? []).filter((l) => l === line).length, 0);

  // 8. Clean.
  problems.push(...state.errors.slice(0, 10));
  const bad = ownLines(world).filter((l) => /rustedscreep fault|incident|loader error|\[error\]|trapped|was refused/.test(l));
  problems.push(...bad.map((l) => `log: ${l}`));
  if (world.halts || world.globals !== 1) problems.push(`halts ${world.halts}, globals ${world.globals}`);
  if (state.siteCalls.length) problems.push(`createConstructionSite calls ${JSON.stringify(state.siteCalls.slice(0, 3))}`);
  if (memoryEntries.length) problems.push(`Memory.creeps kept entries after the loop: ${JSON.stringify(memoryEntries.slice(0, 4))}`);
  for (const c of state.calls) if (c.result !== C.OK) problems.push(`offset ${c.offset}: ${c.method} by ${c.actor} returned ${c.result}`);

  const offense = commandResults(world, OFFENSE)[0] ?? '';
  if (launchedAt === null) {
    const sorties = ownLines(world).filter((l) => l.startsWith('rustedscreep offense')).slice(-3);
    problems.push(`no launch in ${world.ticksRun} loops; ${OFFENSE} on loop ${OPENS - 2}: ${offense}; last offense lines: ${JSON.stringify(sorties)}`);
    throw new Error(`boost-sim, ${label}:\n  ${problems.slice(0, 30).join('\n  ')}`);
  }

  // 1. The plan and the launch.
  const planText = commandResults(world, BOOSTS)[0] ?? '';
  const plan = parsePlan(planText);
  if (!plan) throw new Error(`boost-sim, ${label}: no duo plan in ${BOOSTS} on loop ${OPENS - 1}: ${planText}\n  ${problems.join('\n  ')}`);
  const attackerBody = partsOf(plan.attacker);
  const healerBody = partsOf(plan.healer);
  const duo = [...attackerBody, ...healerBody];
  if (!plan.loads.length) problems.push(`the plan has no boost: ${planText}`);
  if (plan.loads.length > LAB_COUNT) problems.push(`the plan has ${plan.loads.length} loads for ${LAB_COUNT} labs`);
  for (const l of plan.loads) {
    if (!l.part || l.parts !== count(duo, l.part) || l.units !== l.parts * C.LAB_BOOST_MINERAL || l.energy !== l.parts * C.LAB_BOOST_ENERGY
      || l.units > C.LAB_MINERAL_CAPACITY || l.energy > C.LAB_ENERGY_CAPACITY) {
      problems.push(`the plan's load ${JSON.stringify(l)} for a duo of ${JSON.stringify(plan)}`);
    }
  }
  const bodiesCost = cost(attackerBody) + cost(healerBody);
  const boostEnergy = plan.loads.reduce((s, l) => s + l.parts * C.LAB_BOOST_ENERGY, 0);
  const charge = bodiesCost + boostEnergy;
  const launch = `${LAUNCH_PREFIX}duo at ${TARGET} (${charge} energy, ${plan.loads.length} compounds, ${plan.ticks} ticks at the post planned)`;
  const launches = ownLines(world).filter((l) => l.startsWith(LAUNCH_PREFIX));
  if (!same(launches, [launch])) problems.push(`launch lines ${JSON.stringify(launches)}, expected ${JSON.stringify([launch])}`);
  if (launchedAt < OPENS || launchedAt > OPENS + LAUNCH_TICKS) problems.push(`the launch on loop ${launchedAt}, expected from ${OPENS} to ${OPENS + LAUNCH_TICKS}`);
  const searches = state.searches.filter((s) => s.offset === launchedAt);
  const way = searches[0];
  if (searches.length !== 1 || way.incomplete !== false || !same(way.from, { ...SPAWN, roomName: HOME })
    || !same(way.to, { ...BOB_CONTROLLER, roomName: TARGET })) {
    problems.push(`route searches on the launch loop ${JSON.stringify(searches)}, expected one from the spawn to ${TARGET}'s controller, complete`);
  }

  // 2. The members' orders, and no other after the record but the lab hauler's.
  const orders = ordersAfterRecord(state, problems);
  const accepted = orders.filter((c) => c.result === C.OK);
  const memberOrders = accepted.filter((c) => isMember(c.name));
  const haulerOrders = accepted.filter((c) => isHauler(c.name));
  for (const c of orders) {
    if (c.result !== C.OK || c.args !== 2 || !(isMember(c.name) || isHauler(c.name))) problems.push(`spawnCreep ${JSON.stringify(c)}`);
  }
  const wantRoles = [['a', attackerBody], ['b', healerBody]];
  if (memberOrders.length !== 2) problems.push(`${memberOrders.length} member orders, expected 2: ${JSON.stringify(memberOrders)}`);
  memberOrders.forEach((c, k) => {
    const [role, body] = wantRoles[k] ?? [];
    const name = botName(role, T0 + c.offset, TARGET);
    if (c.offset <= launchedAt || c.name !== name || !same(c.body, body)) {
      problems.push(`member order ${JSON.stringify({ offset: c.offset, name: c.name, body: c.body.join(',') })}, expected ${name} after loop ${launchedAt} with ${body.join(',')}`);
    }
    const line = `rustedscreep spawn: ${c.name} accepted (${c.body.length} parts, ${cost(c.body)} energy, ${C.CREEP_SPAWN_TIME * c.body.length} ticks)`;
    if (!lines[c.offset]?.includes(line)) problems.push(`offset ${c.offset}: no line "${line}"`);
  });
  const members = memberOrders.map((c) => state.creeps.find((x) => x.name === c.name)).filter(Boolean);
  const bothOut = members.length === 2 ? Math.max(...members.map((m) => m.outAt ?? Infinity)) : null;

  // 7. The phase lines.
  const boostAt = loopOf(TO_BOOST);
  if (timesOf(TO_BOOST) !== 1 || boostAt !== bothOut) problems.push(`"${TO_BOOST}" ${timesOf(TO_BOOST)} times, on loop ${boostAt}; both members out on loop ${bothOut}`);
  if (approachAt === null || timesOf(TO_APPROACH) !== 1) problems.push(`"${TO_APPROACH}" ${timesOf(TO_APPROACH)} times within ${world.ticksRun} loops`);
  const okCalls = state.boostCalls.filter((b) => b.result === C.OK);
  const lastBoost = Math.max(-1, ...okCalls.map((b) => b.offset));
  if (approachAt !== lastBoost + 1) problems.push(`the move to the approach on loop ${approachAt}, expected ${lastBoost + 1}, the loop after the last boost`);

  // 4. The boostCreep calls and the boosts they made.
  const labOf = {};
  for (const b of state.boostCalls) {
    const done = state.boosts.find((x) => x.offset === b.offset && x.lab === b.lab);
    if (b.result !== C.OK || b.argCount !== 1 || !isMember(b.creep) || b.offset < boostAt || (approachAt !== null && b.offset >= approachAt)) {
      problems.push(`boostCreep ${JSON.stringify(b)} (boost phase ${boostAt} to ${approachAt})`);
    }
    if (state.boostCalls.filter((x) => x.offset === b.offset && x.lab === b.lab).length !== 1) problems.push(`offset ${b.offset}: lab ${b.lab} called boostCreep more than once`);
    const load = plan.loads.find((l) => l.compound === done?.mineral);
    if (!done || !load || done.parts !== done.eligible || done.type !== load.part) {
      problems.push(`offset ${b.offset}: the boost ${JSON.stringify(done)} by ${b.lab}, expected all of the member's ${load?.part ?? '?'} parts`);
    }
    if (done) {
      labOf[done.mineral] ??= b.lab;
      if (labOf[done.mineral] !== b.lab) problems.push(`offset ${b.offset}: ${done.mineral} boosted by ${b.lab} and ${labOf[done.mineral]}`);
    }
  }
  const wantPairs = [[attackerBody, 0], [healerBody, 1]].flatMap(([body, k]) => plan.loads.filter((l) => count(body, l.part))
    .map((l) => `${memberOrders[k]?.name} ${l.compound}`)).sort();
  const gotPairs = state.boosts.map((b) => `${b.creep} ${b.mineral}`).sort();
  if (!same(gotPairs, wantPairs)) problems.push(`boosts ${JSON.stringify(gotPairs)}, expected ${JSON.stringify(wantPairs)}`);
  for (const m of members) {
    for (const p of m.body) {
      const load = plan.loads.find((l) => l.part === p.type);
      if ((p.boost ?? null) !== (load?.compound ?? null)) problems.push(`${m.name}'s ${p.type} part carries ${p.boost ?? 'no boost'} at the end`);
    }
  }

  // 3. The lab hauler, its calls and the stock.
  if (haulerOrders.length !== 1) problems.push(`${haulerOrders.length} lab hauler orders, expected 1`);
  const hb = haulerOrders[0]?.body ?? [];
  const carry = count(hb, 'carry');
  const moves = count(hb, 'move');
  if (carry !== HAULER_CARRY || moves !== Math.ceil(carry / (MOVE_POWER / MOVE_COST_ROAD)) || carry + moves !== hb.length || cost(hb) > CAPACITY
    || haulerOrders[0]?.offset < boostAt) {
    problems.push(`the lab hauler's order ${JSON.stringify(haulerOrders[0])} (the boost phase from loop ${boostAt})`);
  }
  const compounds = new Set(plan.loads.map((l) => l.compound));
  const loadLabs = new Set(Object.values(labOf));
  const deliveries = [];
  for (const c of state.calls) {
    if (isMember(c.actor)) {
      if (c.method !== 'move' && !(c.method === 'heal' && approachAt !== null && c.offset >= approachAt)) problems.push(`offset ${c.offset}: ${c.actor} calls ${c.method}`);
      continue;
    }
    if (!isHauler(c.actor)) continue;
    const [res] = c.args;
    const after = approachAt !== null && c.offset >= approachAt;
    const fromTerminal = c.method === 'withdraw' && c.target === state.terminal.id && (res === 'energy' || compounds.has(res));
    const intoLab = c.method === 'transfer' && loadLabs.has(c.target) && (res === 'energy' || labOf[res] === c.target);
    const emptying = after && ((c.method === 'withdraw' && loadLabs.has(c.target) && compounds.has(res))
      || (c.method === 'transfer' && c.target === state.terminal.id));
    if (c.method === 'move' ? !Number.isInteger(c.args[0]) : !(fromTerminal || intoLab || emptying)) {
      problems.push(`offset ${c.offset}: the lab hauler's ${c.method} on ${c.target} with ${JSON.stringify(c.args)}`);
    }
    if (c.method === 'transfer' && loadLabs.has(c.target)) deliveries.push([c.offset, res, c.target.slice(-3)]);
  }
  const spent = (r) => state.boosts.reduce((s, b) => s + (r === 'energy' ? b.parts * C.LAB_BOOST_ENERGY : b.mineral === r ? b.parts * C.LAB_BOOST_MINERAL : 0), 0);
  for (const r of new Set([...Object.keys(stock), ...state.labs.flatMap((l) => Object.keys(l.store))])) {
    const held = (state.terminal.store[r] ?? 0) + state.labs.reduce((s, l) => s + (l.store[r] ?? 0), 0)
      + state.creeps.reduce((s, c) => s + (c.store[r] ?? 0), 0);
    if (held + spent(r) !== (stock[r] ?? 0)) problems.push(`${r}: ${held} held and ${spent(r)} spent, of ${stock[r] ?? 0}`);
  }

  // 9. No refill: before the approach, each load's lab gets at most its load of the compound and of energy (the
  // labs start empty), so a lab whose load a member has used is not filled again (ADR-058 amendment 2).
  for (const l of plan.loads) {
    const lab = labOf[l.compound];
    const into = (r) => state.moved.filter((m) => m.to === lab && m.resource === r && (approachAt === null || m.offset < approachAt))
      .reduce((s, m) => s + m.amount, 0);
    if (lab && (into(l.compound) > l.units || into('energy') > l.energy)) {
      problems.push(`${l.compound}'s lab ${lab} got ${into(l.compound)} of it and ${into('energy')} energy before the approach, for a load of ${l.units} and ${l.energy}`);
    }
  }

  // 5. The members' body reads.
  for (const m of members) {
    const after = new Set(okCalls.filter((b) => b.creep === m.name).map((b) => b.offset + 1));
    for (let o = 0; o <= last; o++) {
      const got = state.reads[o]?.body[m.name] ?? 0;
      const want = o === m.outAt || after.has(o) ? 1 : 0;
      if (got !== want) problems.push(`offset ${o}: ${m.name}'s body read ${got} times, expected ${want}`);
    }
  }

  // 6. The sorties' summary on every loop from the launch.
  const summaries = commandResults(world, SORTIES);
  const shape = new RegExp(`\\| ${HOME} at ${TARGET}: duo in (\\w+) for (\\d+) ticks, (\\d) of 2 members, verdict at \\d+: go, charged (\\d+) \\((\\d+) left\\), `);
  const lefts = [];
  sortiesAt.forEach((o, i) => {
    const m = shape.exec(summaries[i] ?? '');
    const out = members.filter((x) => x.orderedAt < o);
    const boosted = state.boosts.filter((b) => b.offset < o).reduce((s, b) => s + b.parts, 0);
    const left = charge - out.reduce((s, x) => s + cost(x.body), 0) - boosted * C.LAB_BOOST_ENERGY;
    const [phase, since] = approachAt !== null && o >= approachAt ? ['approach', approachAt] : boostAt >= 0 && o >= boostAt ? ['boost', boostAt] : ['stage', launchedAt];
    const want = [phase, o - since, out.length, charge, left];
    const got = m ? [m[1], Number(m[2]), Number(m[3]), Number(m[4]), Number(m[5])] : null;
    if (!same(got, want)) problems.push(`offset ${o}: the summary shows ${JSON.stringify(got)}, expected ${JSON.stringify(want)}: ${summaries[i]}`);
    if (m && lefts.at(-1)?.[1] !== Number(m[5])) lefts.push([o, Number(m[5])]);
  });
  const allBoosted = charge - bodiesCost - boostEnergy;
  if (lefts.at(-1)?.[1] !== allBoosted) problems.push(`the last (M left) ${JSON.stringify(lefts.at(-1))}, expected ${allBoosted}`);

  if (problems.length) throw new Error(`boost-sim, ${label}:\n  ${problems.slice(0, 30).join('\n  ')}${problems.length > 30 ? `\n  ... ${problems.length - 30} more` : ''}`);
  return {
    plan, charge, launchedAt, boostAt, approachAt, lefts, deliveries, seconds: (Date.now() - started) / 1000,
    calls: okCalls.map((b) => `${b.offset} ${state.boosts.find((x) => x.offset === b.offset && x.lab === b.lab)?.mineral}>${b.creep[0]}`),
    hauler: `${carry}C${moves}M`, ticks: world.ticksRun,
  };
}

/** Run A with STOCK, then run B with exactly its plan's compounds and the boosts' energy (module docs). */
export function boostSim(dir = join(ROOT, 'dist')) {
  const a = boostRun(dir, STOCK, 'run A');
  const tight = { energy: a.plan.loads.reduce((s, l) => s + l.energy, 0), ...Object.fromEntries(a.plan.loads.map((l) => [l.compound, l.units])) };
  const b = boostRun(dir, tight, 'run B');
  if (!same(b.plan, a.plan)) throw new Error(`boost-sim, run B: the plan ${JSON.stringify(b.plan)}, expected run A's ${JSON.stringify(a.plan)}`);
  return { a, b, tight };
}

const summary = (r) => {
  const loads = r.plan.loads.map((l) => `${l.compound} ${l.parts} ${l.part}`).join(', ');
  return `launched on loop ${r.launchedAt} (${loads}; charged ${r.charge}); stage to boost on loop ${r.boostAt}; `
    + `boosts ${r.calls.join(', ')}; boost to approach on loop ${r.approachAt}; (M left) by loop ${r.lefts.map(([o, m]) => `${o}:${m}`).join(' ')}; `
    + `lab hauler ${r.hauler} filled ${r.deliveries.map(([o, res, lab]) => `${o} ${res}>${lab}`).join(', ')}; ${r.ticks} loops in ${r.seconds.toFixed(1)} s`;
};

if (isMain(import.meta.url)) {
  try {
    const { a, b, tight } = boostSim(process.argv[2]);
    console.log(`boost-sim ok: run A ${summary(a)}`);
    console.log(`boost-sim ok: run B (stock ${JSON.stringify(tight)}) ${summary(b)}`);
  } catch (e) {
    fail(e.message);
  }
}
