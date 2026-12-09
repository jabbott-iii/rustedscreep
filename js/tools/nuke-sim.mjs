// The nuker's glue end to end in the Screeps-like sandbox (js/tools/smoke.mjs), with the plain build in dist/
// (crates/rustedscreep-wasm/src/offense.rs, snapshot.rs `read_nuker` and `push_nukes`, and scout.rs's priority looks,
// over rustedscreep-core `offense::nukes`; ROADMAP P10.7, ADR-059: the nuker launches only where it opens a room for a
// sortie, a nuke in flight is rebuilt from the nuker's cooldown after a reset, and a hauler fills its ghodium from the
// terminal). The aim, the covers, the booking and the fill's rules are tested natively (offense/nukes_tests.rs); this
// run checks what crosses the wasm boundary: the reads, the looks, the calls, the log lines and the console summary.
//
// The world: W1N1 owned at LEVEL, the only level CONTROLLER_STRUCTURES allows a nuker: an open plain room with walls on
// its border ring and on a source's neighbors but its mining tile, one spawn, the controller, a terminal, an observer,
// and (from offset BUILT in run C) a nuker. The source is mined and linked as in link-sim.mjs (a container on the
// mining tile, a source link next to it, a controller link at range 2 of the controller, and a miner named by the bot
// standing on the tile, its calls accepted and not modeled), so the upgraders' plan counts a yield and offense's budget
// gives W1N1 an allowance (a launch is judged on the sortie the budget could pay for, ADR-059). An idle worker named by
// the bot stands next to the controller. The config record (segment 97) holds BASE_CONFIG in every run: one worker at
// most, the upgraders, the interim sites, the planner, remote mining, the signer, claims, minerals, the labs, the
// factory, terminal balancing and power off, so once it loads no spawn order is made but the ghodium hauler's (before,
// the opening orders a worker, and other modules read the terminal); scouting stays on (the observer's looks are
// scouting's, `Scouting::set_priority`) with `scout.max_distance` 1, and segment 94 holds an atlas (schema 2) of W1N1's
// eight neighbors, all seen just before the run, so no room is due, no explorer is ordered and the observer looks only
// where the nuke module asks: W2N1 is Bob's at TARGET_LEVEL, with one tower, one spawn, no rampart, and a safe mode
// charge with no block (his safe mode could end a sortie, so the target needs a nuke), and the other seven have no
// controller. The record loads on the global's second loop.
//
// The harness plays the engine's part as far as the bot can see it:
// - the nuker's `store` (a Store over NUKER_ENERGY_CAPACITY energy and NUKER_GHODIUM_CAPACITY ghodium) and `cooldown`
//   (`cooldownTime - Game.time` while ahead, else 0; V559) count their reads, and so does the terminal's `store`;
// - `launchNuke(pos)` makes the game side's checks in V556's order (a RoomPosition, the cooldown, the level, V557's
//   square range, both stores full) and records the intent; the processor (V558) checks again, empties both stores,
//   sets `cooldownTime` to the tick plus NUKER_COOLDOWN, and puts a nuke in the target room with `landTime` the tick
//   plus NUKE_LAND_TIME and `launchRoomName`; a `Nuke` shows `pos`, `launchRoomName` and `timeToLand`
//   (`landTime - Game.time`, V569) to `FIND_NUKES`, and the harness counts each room's FIND_NUKES calls;
// - `observeRoom(name)` makes V358's checks and V359's range and takes the observer's one intent slot (V360); the
//   room is visible on the next tick only (V362): W2N1 as Bob's room (his controller with a safe mode charge, a tower
//   and a spawn two tiles apart, and its nukes), any other room as an empty one;
// - the creeps' `move`, `withdraw` and `transfer` make the game side's checks (V108; V400 and V399, and V560 for the
//   nuker) and record the intent; the processor moves what fits, then the moves resolve like the engine (V51, V52),
//   with fatigue (V54, V55);
// - `spawnCreep(body, name)` makes the runtime's checks in V171's order and its `Memory.creeps[name]` write (V181);
//   the processor (V173) turns an order for a ghodium hauler's name (`q…`) into a creep that spawns for
//   CREEP_SPAWN_TIME × parts loops with the spawn busy, then stands on the first free tile around the spawn in
//   direction order (V174), and drops any other order.
//
// Run A, the launch: `offense.enabled`, `offense.income_pct` 100 and `offense.launch_ticks` 2 (so a sortie is tried
// after the launch) in the record, and a full nuker with no cooldown. It checks:
// 1. the nuker's `store` and `cooldown` read once each on a loop or neither, and the terminal's `store` on exactly
//    those loops: the first loop after the boot loop, every READ_TICKS loops after a read, and the loop after the
//    launch;
// 2. one `observeRoom("W2N1")`, the nuke module's look, the observer's only one;
// 3. W2N1 read on the next loop as an aim needs it: its nukes (one FIND_NUKES), and whole, as a sortie's target room
//    (another player's structures, then the walls and containers through FIND_STRUCTURES's filters, once each); no
//    other room's nukes read;
// 4. one `launchNuke` on that loop, by the nuker, with one argument that is a RoomPosition in W2N1 on the tile the
//    engine's loop finds best (written out here: every tile tried, the most towers, then spawns, then build cost, the
//    first tile in x × 50 + y order on a tie), OK, so the processor launches;
// 5. the launch's line, once, with the landing tick, the tower, the spawn, their build cost, no tower left, and the
//    owner's safe mode barred for the booked sortie; no other nuke line;
// 6. `rustedscreep.nukes()`: the nuker ready before the look, the look asked on the loop before the observer's call
//    (scouting takes the looks the nuke module asked for on the tick before), and on the last loop the flight with
//    the nuker's cooldown and the landing counted from the launch tick; `rustedscreep.sorties()` with the sortie
//    booked for the landing.
// Run B, a reset with a nuke in flight: `offense.enabled` off in the record, an empty nuker whose cooldown shows a
// launch AGO ticks before the run, and a nuke from W1N1 in W2N1 landing NUKE_LAND_TIME after that launch. It checks the
// lost nuke's line once (its landing from the cooldown alone), one `observeRoom("W2N1")` (a search runs with offense
// off), W2N1's nukes read on the next loop and none of its structures (a search reads nothing else), the found line
// once, the nuker's reads on the cadence, `rustedscreep.nukes()` with the flight and its landing, and no `launchNuke`.
// Run C, a nuker built in this global: offense on, and no nuker until offset BUILT, when one stands with an empty
// store and a cooldown of NUKER_COOLDOWN from the tick before (V559). It checks `rustedscreep.nukes()`: "no nuker,
// wants one built" before, the nuker and its cooldown after with no flight; no nuke line (a new nuker's first cooldown
// is no nuke in flight); no nuker read before it stands, then from the loop after it on the cadence; no look and no
// `launchNuke`.
// Run D, the ghodium: `offense.enabled` off in the record, a nuker with full energy and GHODIUM_START ghodium, and the
// terminal holding what the nuker lacks, a hauler's full load and some more. It checks one spawn order, for a ghodium
// hauler named for W1N1, of HAULER_CARRY CARRY parts and a MOVE part for every MOVE_POWER / MOVE_COST_ROAD of them,
// within CAPACITY; the hauler's `withdraw(terminal, "G", amount)` and `transfer(nuker, "G", amount)` next to their
// targets, a full load and then the rest; every hauler call on a loop the room was read; nothing lost (the nuker full
// of ghodium, its energy untouched, the terminal empty, the hauler carrying nothing); and `rustedscreep.nukes()` with
// the nuker ready and one hauler. Every run: every call returns OK, no fault, error or trap line, no model error, no
// construction site, no `Memory.creeps` entry kept after a loop (ADR-018), no halt, one global. npm run check runs it
// (row 36); standalone: node js/tools/nuke-sim.mjs [dir].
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
/** The only level that allows a nuker (CONTROLLER_STRUCTURES.nuker, V562). */
const LEVEL = [1, 2, 3, 4, 5, 6, 7, 8].find((l) => C.CONTROLLER_STRUCTURES.nuker[l] >= 1);
const TARGET_LEVEL = 3;
const G = C.RESOURCE_GHODIUM;
/** What the room reports as its energy capacity at LEVEL (the spawns' and extensions' at that level). */
const CAPACITY = C.CONTROLLER_STRUCTURES.spawn[LEVEL] * C.SPAWN_ENERGY_CAPACITY
  + C.CONTROLLER_STRUCTURES.extension[LEVEL] * C.EXTENSION_ENERGY_CAPACITY[LEVEL];
const SPAWN = { x: 25, y: 32 };
const SOURCE = { x: 15, y: 25 };
const MINE = { x: 16, y: 25 };
const SOURCE_LINK = { x: 17, y: 24 };
const CONTROLLER = { x: 35, y: 25 };
const CONTROLLER_LINK = { x: 33, y: 25 };
const WORKER_AT = { x: 34, y: 24 };
const TERMINAL = { x: 28, y: 20 };
const OBSERVER = { x: 30, y: 16 };
const NUKER = { x: 32, y: 20 };
/** Bob's room: a tower and a spawn two tiles apart, so one landing destroys both. */
const BOB_CONTROLLER = { x: 10, y: 10 };
const BOB_TOWER = { x: 25, y: 25 };
const BOB_SPAWN = { x: 27, y: 27 };
const BOB_SOURCE = { x: 10, y: 40 };
const SEEN = T0 - 10;
/** economy::sizing::miner_work (link-sim.mjs). */
const MINER_WORK = Math.ceil(C.SOURCE_ENERGY_CAPACITY / (C.ENERGY_REGEN_TIME * C.HARVEST_POWER));
const MINER_BODY = [...Array(MINER_WORK).fill('work'), 'carry', 'move', 'move', 'move'];
const WORKER_BODY = [...Array(4).fill('work'), ...Array(4).fill('carry'), ...Array(4).fill('move')];
/** The fatigue a MOVE part removes a tick and a road's fatigue a part (screeps-game-api 0.23.5 extra.rs: MOVE_POWER,
 * MOVE_COST_ROAD; no engine global, V54, V55). */
const MOVE_POWER = 2;
const MOVE_COST_ROAD = 1;
/** NUKES_MMO.hauler_carry (crates/rustedscreep-core/src/config.rs). */
const HAULER_CARRY = 10;
const LOAD = HAULER_CARRY * C.CARRY_CAPACITY;
const READ_TICKS = 6;
const LAUNCH_TICKS = 4;
/** Run B: the launch this many ticks before the run. */
const AGO = 1000;
/** Run C: the offset the new nuker first stands at. */
const BUILT = 12;
/** Run D: the nuker's ghodium at the start; the terminal holds what it lacks, a full load and some more. */
const REST = 200;
const GHODIUM_START = C.NUKER_GHODIUM_CAPACITY - LOAD - REST;
const SUMMARY = 'rustedscreep.nukes()';
const SORTIES = 'rustedscreep.sorties()';
/** The overrides every run starts with, in the config's field order (config::FIELDS). */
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
  'labs.enabled=false',
  'factory.enabled=false',
  'terminals.enabled=false',
  // The market reads the terminal on its own slots (ADR-048 amendment 2's commodity slot every `market.scan_ticks`, at
  // its half), and the runs count the terminal's reads; market-sim checks those reads.
  'market.enabled=false',
  'power.enabled=false',
];
const OFFENSE_ON = ['offense.enabled=true', 'offense.income_pct=100'];
/** Runs B and D keep offense off (on by default since ADR-053 amendment 2): a search runs without it, and a filled
 * nuker must not launch. */
const OFFENSE_OFF = ['offense.enabled=false'];
/** Run A also tries a sortie every other loop (`offense.launch_ticks`), so one is tried after the launch. */
const SORTIE_TRIES = ['offense.launch_ticks=2'];
/** The loop the config record loads in, after that loop's snapshot and spawn plan: before it the profile's values
 * hold (the opening orders a worker, and the terminal is read for the labs). */
const RECORD_AT = 2;
const NUKES = [`nukes.read_ticks=${READ_TICKS}`, `nukes.launch_ticks=${LAUNCH_TICKS}`];

const id = (n) => `5bbcaa9099f9b0a0f7f4e${n.toString(16).padStart(3, '0')}`;
const pos = (room, x, y) => ({ x, y, roomName: room, __packedPos: packPos(room, x, y) });
const range = (a, b) => Math.max(Math.abs(a.x - b.x), Math.abs(a.y - b.y));
const count = (body, part) => body.filter((p) => p === part).length;
const cost = (body) => body.reduce((s, p) => s + C.BODYPART_COST[p], 0);
const used = (store) => Object.values(store).reduce((s, v) => s + v, 0);
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
/** A bot name (crates/rustedscreep-core/src/spawning/name.rs): role code, home room, `-`, base 36 serial. */
const botName = (role, time) => `${role}${HOME}-${(BigInt(time) << 8n).toString(36)}`;
const MINER = botName('m', T0 - 2000);
const WORKER = botName('w', T0 - 1000);
const isHauler = (name) => typeof name === 'string' && name.startsWith(`q${HOME}-`);

/** A room's position in the world's grid (RoomName::packed_repr's halves, V255): W<n> and N<n> are −n − 1. */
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
/** W1N1's eight neighbors: every room within `scout.max_distance` 1 of it. */
const NEIGHBORS = (() => {
  const [hx, hy] = roomXY(HOME);
  const out = [];
  for (let dx = -1; dx <= 1; dx++) for (let dy = -1; dy <= 1; dy++) if (dx || dy) out.push(roomAt(hx + dx, hy + dy));
  return out;
})();

/** The engine's RoomPosition, as far as the crate uses it (V103): screeps-game-api makes one from its prototype and
 * sets `__packedPos` (room_position.rs, `From<Position>`), so the prototype must exist. */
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

/** A persist/frame.rs frame of `kind` and `schema` around `payload` (offense-sim.mjs `frame`). */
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

/**
 * The schema 2 atlas (expansion/atlas.rs `write_entry`, kind 5) of W1N1's neighbors in packed-name order, each known,
 * normal and seen at SEEN: W2N1 Bob's at TARGET_LEVEL with one source, one tower, one spawn, no rampart, one safe
 * mode charge, no block and no downgrade read; the others with no controller, source or mineral.
 */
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
    // room, seen, flags (known), status (normal), owner (3 another player's, 0 none) and level, controller tile
    u16(packedRoom(r)); u32(SEEN); u8(1); u8(0); u8(bob ? 3 : 0); u8(bob ? TARGET_LEVEL : 0); u16(bob ? tile(BOB_CONTROLLER) : 65535);
    // reservation (none) and its end, safe mode until, sources
    u8(0); u32(0); u32(0);
    if (bob) { u8(1); u16(tile(BOB_SOURCE)); } else u8(0);
    // mineral (none), towers, spawns, lairs, core (none), hostiles, user (Bob is 0), ramparts, safe mode charges,
    // blocked until, downgrade at
    u8(0); u16(65535); u8(0);
    u8(bob ? 1 : 0); u8(bob ? 1 : 0); u8(0); u8(255); u8(0); u16(bob ? 0 : 65535); u8(0); u8(bob ? 1 : 0); u32(0); u32(0);
  }
  u16(1); u8(BOB.length); parts.push(Buffer.from(BOB, 'utf8'));
  return frame(5, 2, Buffer.concat(parts), SEEN);
}

/** Row-major terrain (V156): walls on the border ring, and around the source but the mining tile (link-sim.mjs). */
function terrain(withSource) {
  const raw = new Uint8Array(2500);
  for (let y = 0; y < 50; y++) {
    for (let x = 0; x < 50; x++) if (x === 0 || y === 0 || x === 49 || y === 49) raw[y * 50 + x] = C.TERRAIN_MASK_WALL;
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
const HOME_RAW = terrain(true);
const PLAIN_RAW = terrain(false);
const isWall = (x, y) => (HOME_RAW[y * 50 + x] & C.TERRAIN_MASK_WALL) !== 0;

/** Bob's structures as W2N1 shows them, for the engine's landing loop. */
const BOB_STRUCTURES = [
  { type: 'tower', ...BOB_TOWER, hits: C.TOWER_HITS },
  { type: 'spawn', ...BOB_SPAWN, hits: C.SPAWN_HITS },
];

/**
 * The best landing among `structures` as the engine's loop finds it (V566), written out: every tile tried, each
 * structure within 2 of it taking NUKE_DAMAGE[0] at range 0 and NUKE_DAMAGE[2] at 1 and 2, a rampart on its tile
 * taking it first; what falls counted as towers, spawns, then the build cost of every structure but a road, a wall, a
 * rampart and the controller (`Building::objective`), then ramparts; the first tile in x × 50 + y order on a tie.
 */
function bestLanding(structures) {
  let best = null;
  const key = (h) => [h.towers, h.spawns, h.value, h.ramparts];
  const greater = (a, b) => {
    for (let i = 0; i < 4; i++) if (key(a)[i] !== key(b)[i]) return key(a)[i] > key(b)[i];
    return false;
  };
  const damage = (r) => (r === 0 ? C.NUKE_DAMAGE[0] : C.NUKE_DAMAGE[2]);
  for (let x = 0; x < 50; x++) {
    for (let y = 0; y < 50; y++) {
      const hit = { towers: 0, spawns: 0, value: 0, ramparts: 0 };
      for (const s of structures) {
        const r = range(s, { x, y });
        if (r > 2) continue;
        if (s.type === 'rampart') {
          if (s.hits <= damage(r)) hit.ramparts += 1;
          continue;
        }
        const rampart = structures.find((t) => t.type === 'rampart' && t.x === s.x && t.y === s.y);
        const rest = rampart ? damage(r) - rampart.hits : damage(r);
        if (rest <= 0 || s.hits > rest) continue;
        if (s.type === 'tower') hit.towers += 1;
        if (s.type === 'spawn') hit.spawns += 1;
        if (!['road', 'constructedWall', 'controller'].includes(s.type)) hit.value += C.CONSTRUCTION_COST[s.type];
      }
      if ((hit.towers || hit.spawns || hit.value || hit.ramparts) && (best === null || greater(hit, best.hit))) best = { x, y, hit };
    }
  }
  return best;
}

/** Why a creep cannot stand on (x, y) in W1N1, if it cannot (V52): terrain, an obstacle structure, the source. */
function isObstacle(x, y) {
  if (isWall(x, y)) return 'wall';
  const blocks = [SPAWN, SOURCE, SOURCE_LINK, CONTROLLER, CONTROLLER_LINK, TERMINAL, OBSERVER, NUKER];
  return blocks.some((b) => b.x === x && b.y === y) ? 'obstacle' : null;
}

/**
 * A run's world. `nuker`: its store, `cooldownTime` and the offset it first stands at; `terminal`: the terminal's
 * store; `nukes`: the nukes already in flight.
 */
function makeWorld({ nuker, terminal = {}, nukes = [] }) {
  return {
    nuker: { id: id(20), ...NUKER, store: { ...nuker.store }, cooldownTime: nuker.cooldownTime, from: nuker.from ?? 0 },
    terminal: { id: id(6), ...TERMINAL, store: { ...terminal } },
    spawn: { id: id(2), name: 'Spawn1', ...SPAWN, busy: null },
    nukes: nukes.map((k, i) => ({ id: id(60 + i), ...k })),
    creeps: [],
    intents: new Map(),
    observeIntent: null,
    observed: null,
    launchIntent: null,
    nextId: 70,
    calls: [],
    looks: [],
    launches: [],
    spawnCalls: [],
    siteCalls: [],
    /** Per offset: the bot's reads of the nuker, the terminal, each room's FIND_NUKES, and W2N1's structure finds. */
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

/** The nuker's room for `resource` (V559, V560: only energy and ghodium, each to its own capacity). */
function nukerRoom(n, resource) {
  if (resource === C.RESOURCE_ENERGY) return C.NUKER_ENERGY_CAPACITY - (n.store.energy ?? 0);
  if (resource === G) return C.NUKER_GHODIUM_CAPACITY - (n.store[G] ?? 0);
  return 0;
}

/** A ghodium hauler as the engine shows it, with V400's and V399's checks (and V560's for the nuker). */
function haulerObject(state, c, offset, objects) {
  const capacity = C.CARRY_CAPACITY * count(c.body, 'carry');
  const record = (method, target, args, result) => {
    state.calls.push({ offset, actor: c.name, method, target: target?.id ?? null, args, argCount: args.length, result });
    return result;
  };
  const near = (t) => t?.pos && t.pos.roomName === HOME && range(c, t.pos) <= 1;
  const self = {
    id: c.id, name: c.name, my: true, spawning: c.spawning > 0, fatigue: c.fatigue, owner: { username: USER }, pos: pos(HOME, c.x, c.y),
    body: c.body.map((type) => ({ type, hits: 100 })), hits: 100 * c.body.length, hitsMax: 100 * c.body.length,
    store: makeStore(c.store, { capacity }),
    ticksToLive: c.spawning > 0 ? undefined : C.CREEP_LIFE_TIME,
    move(...args) {
      const d = +args[0];
      if (c.spawning > 0) return record('move', null, args, C.ERR_BUSY);
      if (c.fatigue > 0) return record('move', null, args, C.ERR_TIRED);
      if (!Number.isInteger(d) || d < 1 || d > 8) return record('move', null, args, C.ERR_INVALID_ARGS);
      intentsOf(state, c.id).move = d;
      return record('move', null, args, C.OK);
    },
    withdraw(...args) {
      // V400, in its order; a nuker refuses a withdraw (V560), and only the terminal is modeled here.
      const [target, resource, amount] = args;
      const rest = args.slice(1);
      if (c.spawning > 0) return record('withdraw', target, rest, C.ERR_BUSY);
      if (amount < 0 || !C.RESOURCES_ALL.includes(resource)) return record('withdraw', target, rest, C.ERR_INVALID_ARGS);
      if (target?.id !== state.terminal.id) return record('withdraw', target, rest, C.ERR_INVALID_TARGET);
      const from = state.terminal.store;
      if (!from[resource]) return record('withdraw', target, rest, C.ERR_NOT_ENOUGH_RESOURCES);
      if (!near(target)) return record('withdraw', target, rest, C.ERR_NOT_IN_RANGE);
      const free = capacity - used(c.store);
      if (free <= 0) return record('withdraw', target, rest, C.ERR_FULL);
      const n = amount || Math.min(free, from[resource]);
      if (n > free) return record('withdraw', target, rest, C.ERR_FULL);
      if (!n || from[resource] < n) return record('withdraw', target, rest, C.ERR_NOT_ENOUGH_RESOURCES);
      intentsOf(state, c.id).withdraw = { id: target.id, resource, amount: n };
      return record('withdraw', target, rest, C.OK);
    },
    transfer(...args) {
      // V399 and V560, in their order.
      const [target, resource, amount] = args;
      const rest = args.slice(1);
      if (c.spawning > 0) return record('transfer', target, rest, C.ERR_BUSY);
      if (amount < 0 || !C.RESOURCES_ALL.includes(resource)) return record('transfer', target, rest, C.ERR_INVALID_ARGS);
      const room = objects.roomFor(target, resource);
      if (room === null) return record('transfer', target, rest, C.ERR_INVALID_TARGET);
      if (target.id === state.nuker.id && resource !== C.RESOURCE_ENERGY && resource !== G) return record('transfer', target, rest, C.ERR_INVALID_TARGET);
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
  for (const m of ['say', 'drop', 'pickup', 'suicide', 'harvest', 'build', 'repair', 'upgradeController']) {
    self[m] = (...args) => record(m, args[0], args.slice(1), C.OK);
  }
  return self;
}

/** A creep named by the bot that stands where it is; its calls are accepted and not modeled. */
function standing(cid, name, at, body) {
  const quiet = Object.fromEntries(['move', 'harvest', 'transfer', 'withdraw', 'say', 'drop', 'pickup', 'repair', 'build', 'upgradeController']
    .map((m) => [m, () => C.OK]));
  return {
    id: cid, name, my: true, spawning: false, owner: { username: USER }, pos: pos(HOME, at.x, at.y), fatigue: 0,
    body: body.map((type) => ({ type, hits: 100 })), hits: 100 * body.length, hitsMax: 100 * body.length,
    store: makeStore({}, { capacity: C.CARRY_CAPACITY * count(body, 'carry') }), ticksToLive: 1000, ...quiet,
  };
}

function sceneFor(state, offset) {
  const time = T0 + offset;
  state.intents.clear();
  state.launchIntent = null;
  state.observeIntent = null;
  const observed = state.observed;
  state.observed = null;
  const reads = (state.reads[offset] = {
    nukerStore: 0, nukerCooldown: 0, terminalStore: 0, nukeFinds: {}, hostile: 0, walls: 0, containers: 0, observed,
  });

  // W1N1, the home.
  const controller = {
    id: id(1), structureType: 'controller', my: true, owner: { username: USER }, level: LEVEL, pos: pos(HOME, CONTROLLER.x, CONTROLLER.y),
    progress: 0, progressTotal: 0, ticksToDowngrade: C.CONTROLLER_DOWNGRADE[LEVEL], safeModeAvailable: 0,
  };
  const sp = state.spawn;
  const created = new Set();
  const spawn = {
    id: sp.id, name: sp.name, structureType: 'spawn', my: true, owner: { username: USER }, pos: pos(HOME, sp.x, sp.y),
    hits: C.SPAWN_HITS, hitsMax: C.SPAWN_HITS,
    spawning: sp.busy === null ? null : { name: sp.busy.name, remainingTime: sp.busy.left },
    store: makeStore({ energy: C.SPAWN_ENERGY_CAPACITY }, { resourceCapacity: { energy: C.SPAWN_ENERGY_CAPACITY } }),
    spawnCreep(...args) {
      const [body, name, opts = {}] = args;
      const call = { offset, args: args.length, body: Array.isArray(body) ? [...body] : body, name, result: null };
      state.spawnCalls.push(call);
      call.result = (() => {
        // V171, in its order.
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
  const terminalStore = makeStore(tm.store, { capacity: C.TERMINAL_CAPACITY });
  const terminal = {
    id: tm.id, structureType: 'terminal', my: true, owner: { username: USER }, pos: pos(HOME, tm.x, tm.y),
    hits: C.TERMINAL_HITS, hitsMax: C.TERMINAL_HITS, cooldown: 0,
    get store() { reads.terminalStore += 1; return terminalStore; },
  };
  const observer = {
    id: id(7), structureType: 'observer', my: true, owner: { username: USER }, pos: pos(HOME, OBSERVER.x, OBSERVER.y),
    hits: C.OBSERVER_HITS, hitsMax: C.OBSERVER_HITS,
    // V358's checks in order (the observer is the bot's, at a level that allows one), V359's range, then the intent's
    // one slot (V360).
    observeRoom(...args) {
      const [name] = args;
      let result = C.OK;
      if (typeof name !== 'string' || !/^(W|E)\d+(S|N)\d+$/.test(name)) result = C.ERR_INVALID_ARGS;
      else {
        const [tx, ty] = roomXY(name);
        const [x, y] = roomXY(HOME);
        if (Math.abs(tx - x) > C.OBSERVER_RANGE || Math.abs(ty - y) > C.OBSERVER_RANGE) result = C.ERR_NOT_IN_RANGE;
      }
      if (result === C.OK) state.observeIntent = name;
      state.looks.push({ offset, room: name, argCount: args.length, type: typeof name, result });
      return result;
    },
  };
  const owned = [controller, spawn, link(3, SOURCE_LINK), link(4, CONTROLLER_LINK), terminal, observer];
  const n = state.nuker;
  if (offset >= n.from) {
    const nukerStore = makeStore(n.store, { resourceCapacity: { energy: C.NUKER_ENERGY_CAPACITY, [G]: C.NUKER_GHODIUM_CAPACITY } });
    owned.push({
      id: n.id, structureType: 'nuker', my: true, owner: { username: USER }, pos: pos(HOME, n.x, n.y), hits: C.NUKER_HITS, hitsMax: C.NUKER_HITS,
      get store() { reads.nukerStore += 1; return nukerStore; },
      // V559: `cooldownTime - Game.time` while ahead, else 0.
      get cooldown() { reads.nukerCooldown += 1; return Math.max(0, n.cooldownTime - time); },
      // V556's checks in order (the nuker is the bot's, in no novice or respawn area), V557's range.
      launchNuke(...args) {
        const [p] = args;
        const isPosition = p instanceof state.RoomPosition;
        const at = isPosition ? { roomName: p.roomName, x: p.x, y: p.y } : null;
        const call = (result) => {
          state.launches.push({ offset, argCount: args.length, isPosition, at, result });
          return result;
        };
        if (!isPosition) return call(C.ERR_INVALID_ARGS);
        if (Math.max(0, n.cooldownTime - time) > 0) return call(C.ERR_TIRED);
        if (!C.CONTROLLER_STRUCTURES.nuker[LEVEL]) return call(C.ERR_RCL_NOT_ENOUGH);
        const [tx, ty] = roomXY(at.roomName);
        const [x, y] = roomXY(HOME);
        if (Math.abs(tx - x) > C.NUKE_RANGE || Math.abs(ty - y) > C.NUKE_RANGE) return call(C.ERR_NOT_IN_RANGE);
        if ((n.store.energy ?? 0) < C.NUKER_ENERGY_CAPACITY || (n.store[G] ?? 0) < C.NUKER_GHODIUM_CAPACITY) return call(C.ERR_NOT_ENOUGH_RESOURCES);
        state.launchIntent = at;
        return call(C.OK);
      },
    });
  }
  const stands = offset >= n.from;
  const objects = {
    roomFor: (o, resource) => {
      if (o?.id === tm.id) return C.TERMINAL_CAPACITY - used(tm.store);
      if (stands && o?.id === n.id) return nukerRoom(n, resource);
      return null;
    },
  };
  const source = { id: id(8), pos: pos(HOME, SOURCE.x, SOURCE.y), energy: C.SOURCE_ENERGY_CAPACITY, energyCapacity: C.SOURCE_ENERGY_CAPACITY, ticksToRegeneration: 0 };
  const creeps = [
    standing(id(9), MINER, MINE, MINER_BODY),
    standing(id(10), WORKER, WORKER_AT, WORKER_BODY),
    ...state.creeps.map((c) => haulerObject(state, c, offset, objects)),
  ];
  const homeLists = {
    [C.FIND_SOURCES]: [source], [C.FIND_STRUCTURES]: [...owned, container], [C.FIND_MY_STRUCTURES]: owned,
    [C.FIND_MY_SPAWNS]: [spawn], [C.FIND_CREEPS]: creeps, [C.FIND_MY_CREEPS]: creeps,
  };
  const home = {
    name: HOME, controller, energyAvailable: CAPACITY, energyCapacityAvailable: CAPACITY,
    find: (type, opts) => {
      if (type === C.FIND_NUKES) reads.nukeFinds[HOME] = (reads.nukeFinds[HOME] ?? 0) + 1;
      return findFiltered(homeLists[type] ?? [], opts);
    },
    getTerrain: () => ({ getRawBuffer: () => HOME_RAW.slice() }),
    createConstructionSite(...args) { state.siteCalls.push({ offset, args }); return C.OK; },
  };
  const visible = { [HOME]: home };
  // The room an observer looked at last tick (V362): Bob's, or an empty one.
  if (observed === TARGET) visible[TARGET] = bobRoom(state, time, reads);
  else if (observed) {
    visible[observed] = {
      name: observed, controller: undefined, energyAvailable: 0, energyCapacityAvailable: 0,
      find: (type) => {
        if (type === C.FIND_NUKES) reads.nukeFinds[observed] = (reads.nukeFinds[observed] ?? 0) + 1;
        return [];
      },
      getTerrain: () => ({ getRawBuffer: () => PLAIN_RAW.slice() }),
    };
  }
  const byId = Object.fromEntries([...owned, container, source, ...creeps].map((o) => [o.id, o]));
  return {
    creeps: Object.fromEntries(creeps.map((c) => [c.name, c])),
    rooms: visible,
    structures: Object.fromEntries(owned.map((s) => [s.id, s])),
    getObjectById: (oid) => byId[oid] ?? null,
    map: { getRoomStatus: () => ({ status: 'normal', timestamp: null }) },
  };
}

/** Bob's room as an observer shows it: the controller, a tower and a spawn, and the nukes there; `reads` counts the
 * structure finds (a whole read, as a sortie's target room) and FIND_NUKES. */
function bobRoom(state, time, reads) {
  const bob = { username: BOB };
  const controller = {
    id: id(30), structureType: 'controller', my: false, level: TARGET_LEVEL, owner: bob, pos: pos(TARGET, BOB_CONTROLLER.x, BOB_CONTROLLER.y),
    safeMode: undefined, safeModeAvailable: 1, safeModeCooldown: undefined, upgradeBlocked: undefined,
    ticksToDowngrade: C.CONTROLLER_DOWNGRADE[TARGET_LEVEL], reservation: undefined,
  };
  const [tower, spawn] = BOB_STRUCTURES.map((s, k) => ({
    id: id(31 + k), structureType: s.type, my: false, owner: bob, pos: pos(TARGET, s.x, s.y), hits: s.hits, hitsMax: s.hits,
    ...(s.type === 'tower' ? { store: makeStore({ energy: C.TOWER_CAPACITY }, { resourceCapacity: { energy: C.TOWER_CAPACITY } }) } : {}),
  }));
  const source = { id: id(33), pos: pos(TARGET, BOB_SOURCE.x, BOB_SOURCE.y), energy: 0, energyCapacity: C.SOURCE_ENERGY_CAPACITY };
  const all = [controller, tower, spawn];
  const nukes = state.nukes.filter((k) => k.roomName === TARGET).map((k) => ({
    id: k.id, pos: pos(TARGET, k.x, k.y), launchRoomName: k.launchRoomName, timeToLand: k.landTime - time,
  }));
  return {
    name: TARGET, controller, energyAvailable: 0, energyCapacityAvailable: 0,
    find: (type, opts) => {
      if (type === C.FIND_NUKES) {
        reads.nukeFinds[TARGET] = (reads.nukeFinds[TARGET] ?? 0) + 1;
        return [...nukes];
      }
      if (type === C.FIND_HOSTILE_STRUCTURES) {
        if (!opts) reads.hostile += 1;
        return findFiltered(all, opts);
      }
      if (type === C.FIND_STRUCTURES) {
        if (opts?.filter?.structureType === 'constructedWall') reads.walls += 1;
        if (opts?.filter?.structureType === 'container') reads.containers += 1;
        return findFiltered(all, opts);
      }
      if (type === C.FIND_SOURCES) return [source];
      return [];
    },
    getTerrain: () => ({ getRawBuffer: () => PLAIN_RAW.slice() }),
  };
}

/** The processor after loop `offset`: the creeps' intents, moves, the spawn, the launch (V558), the look (V362). */
function advance(state, offset) {
  const time = T0 + offset;
  const n = state.nuker;
  const holder = (targetId) => {
    if (targetId === state.terminal.id) return [state.terminal, () => C.TERMINAL_CAPACITY - used(state.terminal.store)];
    if (targetId === n.id) return [n, (r) => nukerRoom(n, r)];
    return [null, () => 0];
  };
  for (const c of state.creeps) {
    const i = state.intents.get(c.id);
    if (!i) continue;
    const capacity = C.CARRY_CAPACITY * count(c.body, 'carry');
    if (i.transfer) {
      const [to, room] = holder(i.transfer.id);
      if (to && range(c, to) <= 1) {
        const r = i.transfer.resource;
        const k = Math.min(i.transfer.amount, c.store[r] ?? 0, room(r));
        if (k <= 0) state.errors.push(`offset ${offset}: ${c.name}'s transfer of ${r} into ${to.id} finds no room`);
        to.store[r] = (to.store[r] ?? 0) + k;
        c.store[r] -= k;
        if (!c.store[r]) delete c.store[r];
      }
    }
    if (i.withdraw) {
      const [from] = holder(i.withdraw.id);
      if (from && range(c, from) <= 1) {
        const r = i.withdraw.resource;
        const k = Math.min(i.withdraw.amount, capacity - used(c.store), from.store[r] ?? 0);
        from.store[r] -= k;
        if (!from.store[r]) delete from.store[r];
        c.store[r] = (c.store[r] ?? 0) + k;
      }
    }
  }
  applyMoves(state, offset);
  for (const c of state.creeps) c.fatigue = Math.max(0, c.fatigue - MOVE_POWER * count(c.body, 'move'));
  // The spawn (V173, V174): an accepted ghodium hauler order spawns; others are dropped.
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
      }
      sp.busy = null;
    }
  }
  for (const call of state.spawnCalls.filter((x) => x.offset === offset && x.accepted)) {
    if (!isHauler(call.name)) continue;
    const ticks = C.CREEP_SPAWN_TIME * call.body.length;
    state.creeps.push({ id: id(state.nextId++), name: call.name, body: call.body, x: sp.x, y: sp.y, store: {}, fatigue: 0, spawning: ticks });
    sp.busy = { name: call.name, left: ticks };
  }
  // The launch (V558): checked again on the live object.
  if (state.launchIntent) {
    const l = state.launchIntent;
    if ((n.store.energy ?? 0) < C.NUKER_ENERGY_CAPACITY || (n.store[G] ?? 0) < C.NUKER_GHODIUM_CAPACITY || n.cooldownTime > time) {
      state.errors.push(`offset ${offset}: the processor drops a launchNuke`);
    } else {
      n.store = { energy: 0, [G]: 0 };
      n.cooldownTime = time + C.NUKER_COOLDOWN;
      state.nukes.push({ id: id(state.nextId++), roomName: l.roomName, x: l.x, y: l.y, landTime: time + C.NUKE_LAND_TIME, launchRoomName: HOME });
    }
  }
  state.observed = state.observeIntent;
}

/** The engine's move resolution (V51, V52), then fatigue for the creeps that moved (V54). */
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
    const weight = c.body.filter((p) => p !== 'move' && p !== 'carry').length + Math.ceil(used(c.store) / C.CARRY_CAPACITY);
    c.fatigue += weight * 2;
  }
}

/** One run of at most `ticks` loops with `config` in the record; `command(offset)` gives the command after a loop,
 * and `until(offset)` ends the run after the loop at `offset`. */
function run(dir, state, { config, ticks, command = () => null, until = () => false }) {
  const memoryEntries = [];
  const world = simulate(dir, {
    ticks,
    setup: (context, w) => {
      w.segments[CONFIG_SEGMENT] ??= configRecord(config);
      w.segments[ATLAS_SEGMENT] ??= atlas();
      state.context = context;
      state.RoomPosition = definePositions(context);
    },
    cpuExtra: () => ({ limit: 100, tickLimit: 500 }),
    scene: (offset) => sceneFor(state, offset),
    command: (w) => {
      const offset = w.ticksRun;
      advance(state, offset);
      memoryEntries.push(...Object.keys(state.context.Memory?.creeps ?? {}).map((name) => [offset, name]));
      return command(offset);
    },
    until: (w) => until(w.ticksRun - 1),
  });
  return { world, memoryEntries };
}

/** The bot's and the loader's own lines: the log less the console commands and their results. */
const ownLines = (world) => world.logs.filter((l, i) => !l.startsWith('> ') && !(i > 0 && world.logs[i - 1].startsWith('> ')));
const nukeLines = (world) => ownLines(world).filter((l) => l.startsWith('rustedscreep nukes'));

/** The checks every run makes. */
function checkClean(label, state, world, memoryEntries, problems) {
  problems.push(...state.errors.slice(0, 10).map((e) => `${label}: ${e}`));
  const bad = ownLines(world).filter((l) => /rustedscreep fault|incident|loader error|\[error\]|trapped|was refused/.test(l));
  problems.push(...bad.map((l) => `${label}: log: ${l}`));
  if (world.halts || world.globals !== 1) problems.push(`${label}: halts ${world.halts}, globals ${world.globals}`);
  if (state.siteCalls.length) problems.push(`${label}: createConstructionSite calls ${JSON.stringify(state.siteCalls.slice(0, 3))}`);
  if (memoryEntries.length) problems.push(`${label}: Memory.creeps kept entries after the loop: ${JSON.stringify(memoryEntries.slice(0, 4))}`);
  for (const l of state.looks) {
    if (l.result !== C.OK || l.argCount !== 1 || l.type !== 'string') problems.push(`${label}: offset ${l.offset}: observeRoom ${JSON.stringify(l)}`);
  }
  for (const c of state.calls) if (c.result !== C.OK) problems.push(`${label}: offset ${c.offset}: ${c.method} by ${c.actor} returned ${c.result}`);
}

/** The loops the nuker was read on, with a problem for a loop that read only part of it or, once the record has
 * loaded, the terminal apart. */
function nukerReads(label, state, last, problems) {
  const loops = [];
  for (let o = 0; o <= last; o++) {
    const r = state.reads[o];
    const read = r.nukerStore > 0 || r.nukerCooldown > 0;
    if (read && (r.nukerStore !== 1 || r.nukerCooldown !== 1)) problems.push(`${label}: offset ${o}: nuker reads ${JSON.stringify(r)}, expected one of each`);
    if (o > RECORD_AT && r.terminalStore !== (read ? 1 : 0)) problems.push(`${label}: offset ${o}: ${r.terminalStore} terminal store reads, the nuker read: ${read}`);
    if (read) loops.push(o);
  }
  return loops;
}

/** The read loops the cadence gives from `first` to `last`: every READ_TICKS loops after a read, and `extra`. */
function cadence(first, last, extra = []) {
  const loops = [];
  let prev = null;
  for (let o = first; o <= last; o++) {
    if (prev === null || o >= prev + READ_TICKS || extra.includes(o)) {
      loops.push(o);
      prev = o;
    }
  }
  return loops;
}

/** W2N1's reads on each loop against `want(offset)`, and no other room's nukes read. */
function targetReads(label, state, last, want, problems) {
  for (let o = 0; o <= last; o++) {
    const r = state.reads[o];
    const got = { nukes: r.nukeFinds[TARGET] ?? 0, hostile: r.hostile, walls: r.walls, containers: r.containers };
    if (!same(got, want(o))) problems.push(`${label}: offset ${o}: ${TARGET} reads ${JSON.stringify(got)}, expected ${JSON.stringify(want(o))}`);
    const others = Object.keys(r.nukeFinds).filter((k) => k !== TARGET);
    if (others.length) problems.push(`${label}: offset ${o}: FIND_NUKES in ${others.join(', ')}`);
  }
}

const NONE = { nukes: 0, hostile: 0, walls: 0, containers: 0 };

/** The spawn orders after the record loaded, with a problem for an order before it that is not a worker's. */
function ordersAfterRecord(label, state, problems) {
  for (const c of state.spawnCalls.filter((x) => x.offset <= RECORD_AT)) {
    if (!String(c.name).startsWith(`w${HOME}-`)) problems.push(`${label}: offset ${c.offset}: spawnCreep ${JSON.stringify(c)} before the record`);
  }
  return state.spawnCalls.filter((x) => x.offset > RECORD_AT);
}
/** The summary's head for W1N1's nuker with `energy` and `ghodium` held, after the last attempt's refusal if any. */
const nukerHead = (on, energy, ghodium, attempt = null) => `rustedscreep nukes: offense ${on ? 'on' : 'off'} | nukes on`
  + `${attempt ? ` | last attempt: ${attempt}` : ''} | ${HOME}: nuker ${energy}/${C.NUKER_ENERGY_CAPACITY} energy, `
  + `${ghodium}/${C.NUKER_GHODIUM_CAPACITY} ghodium, `;
const OFF = 'offense or nukes off';

/** Run A: the launch. */
function runLaunch(dir, problems) {
  const label = 'run A';
  const state = makeWorld({ nuker: { store: { energy: C.NUKER_ENERGY_CAPACITY, [G]: C.NUKER_GHODIUM_CAPACITY }, cooldownTime: 0 } });
  const TICKS = 24;
  const { world, memoryEntries } = run(dir, state, {
    config: [...BASE_CONFIG, ...OFFENSE_ON, ...SORTIE_TRIES, ...NUKES],
    ticks: TICKS,
    command: (o) => (o === TICKS - 1 ? SORTIES : o >= 1 ? SUMMARY : null),
  });
  checkClean(label, state, world, memoryEntries, problems);
  const last = world.ticksRun - 1;
  // 2. The look: the observer's only one.
  if (state.looks.length !== 1 || state.looks[0].room !== TARGET) {
    problems.push(`${label}: observeRoom calls ${JSON.stringify(state.looks)}, expected one at ${TARGET}`);
  }
  const lookAt = state.looks[0]?.offset ?? -1;
  // 3. W2N1's reads on the next loop only: its nukes and a whole read.
  targetReads(label, state, last, (o) => (o === lookAt + 1 ? { nukes: 1, hostile: 1, walls: 1, containers: 1 } : NONE), problems);
  // 4. The launch: on the loop the room was read, at the engine's best landing.
  const best = bestLanding(BOB_STRUCTURES);
  if (state.launches.length !== 1) problems.push(`${label}: ${state.launches.length} launchNuke calls, expected 1: ${JSON.stringify(state.launches)}`);
  const l = state.launches[0] ?? {};
  if (l.offset !== lookAt + 1 || l.argCount !== 1 || !l.isPosition || l.result !== C.OK
    || !same(l.at, { roomName: TARGET, x: best.x, y: best.y })) {
    problems.push(`${label}: launchNuke ${JSON.stringify(l)}, expected at offset ${lookAt + 1} on ${TARGET} (${best.x}, ${best.y})`);
  }
  const launchTime = T0 + (l.offset ?? 0);
  const lands = launchTime + C.NUKE_LAND_TIME;
  // 1. The nuker's reads: the first loop after the boot loop, the cadence, and the loop after the launch.
  const loops = nukerReads(label, state, last, problems);
  const want = cadence(2, last, [(l.offset ?? -2) + 1]);
  if (!same(loops, want)) problems.push(`${label}: nuker reads at ${JSON.stringify(loops)}, expected ${JSON.stringify(want)}`);
  // 5. The lines.
  const line = `rustedscreep nukes: ${HOME} launches a nuke at ${TARGET} (${best.x}, ${best.y}); it lands at tick ${lands}, destroying `
    + `${best.hit.towers} towers, ${best.hit.spawns} spawns and ${best.hit.value} energy of structures, 0 towers left; `
    + 'its owner\'s safe mode is barred for the sortie booked to arrive';
  if (!same(nukeLines(world), [line])) problems.push(`${label}: nuke lines ${JSON.stringify(nukeLines(world))}, expected ${JSON.stringify([line])}`);
  // 6. The summaries (the one after the loop at offset o is the (o - 1)th): ready before the look; the look asked on
  //    the loop before the observer's call (scouting takes the looks the nuke module asked for on the tick before);
  //    then the flight; and the sortie booked for the landing.
  const summaries = commandResults(world, SUMMARY);
  const ready = `${nukerHead(true, C.NUKER_ENERGY_CAPACITY, C.NUKER_GHODIUM_CAPACITY)}cooldown 0, ready, 0 hauler(s), 0 launched, 0 refused`;
  if (!summaries.slice(0, Math.max(0, lookAt - 2)).includes(ready)) problems.push(`${label}: no summary "${ready}" before the look: ${JSON.stringify(summaries.slice(0, 4))}`);
  const asked = `| looking at ${TARGET} since tick ${T0 + lookAt - 1} |`;
  if (!summaries[lookAt - 2]?.includes(asked)) problems.push(`${label}: the summary on the loop before the look lacks "${asked}": ${summaries[lookAt - 2]}`);
  const now = T0 + last - 1;
  const flight = `${nukerHead(true, 0, 0)}cooldown ${launchTime + C.NUKER_COOLDOWN - now}, 0 hauler(s), 1 launched, 0 refused | in flight `
    + `from ${HOME} to ${TARGET} (${best.x}, ${best.y}), lands at tick ${lands} (in ${lands - now}), 0 towers left, safe mode barred for the booked sortie`;
  if (summaries.at(-1) !== flight) problems.push(`${label}: the last summary\n    ${summaries.at(-1)}\n  expected\n    ${flight}`);
  const sorties = commandResults(world, SORTIES).at(-1) ?? '';
  const booked = `${TARGET}: a sortie booked for the nuke landing at tick ${lands}`;
  if (!sorties.includes(booked)) problems.push(`${label}: the sorties' summary lacks "${booked}": ${sorties}`);
  const orders = ordersAfterRecord(label, state, problems);
  if (orders.length) problems.push(`${label}: spawnCreep calls ${JSON.stringify(orders.slice(0, 3))}`);
  return { lookAt, launchAt: l.offset, tile: `(${best.x}, ${best.y})`, reads: loops.length };
}

/** Run B: a reset with a nuke in flight. */
function runLost(dir, problems) {
  const label = 'run B';
  const launched = T0 - AGO;
  const lands = launched + C.NUKE_LAND_TIME;
  const cooldownTime = launched + C.NUKER_COOLDOWN;
  const state = makeWorld({
    nuker: { store: {}, cooldownTime },
    nukes: [{ roomName: TARGET, ...BOB_TOWER, landTime: lands, launchRoomName: HOME }],
  });
  const TICKS = 16;
  const { world, memoryEntries } = run(dir, state, {
    config: [...BASE_CONFIG, ...OFFENSE_OFF, ...NUKES], ticks: TICKS, command: (o) => (o >= 1 ? SUMMARY : null),
  });
  checkClean(label, state, world, memoryEntries, problems);
  const last = world.ticksRun - 1;
  if (state.looks.length !== 1 || state.looks[0].room !== TARGET) {
    problems.push(`${label}: observeRoom calls ${JSON.stringify(state.looks)}, expected one at ${TARGET}`);
  }
  const lookAt = state.looks[0]?.offset ?? -1;
  // A search reads the room's nukes and none of its structures.
  targetReads(label, state, last, (o) => ({ ...NONE, nukes: o === lookAt + 1 ? 1 : 0 }), problems);
  const loops = nukerReads(label, state, last, problems);
  if (!same(loops, cadence(2, last))) problems.push(`${label}: nuker reads at ${JSON.stringify(loops)}, expected ${JSON.stringify(cadence(2, last))}`);
  const lost = `rustedscreep nukes: the nuker of ${HOME} has a nuke in flight landing at tick ${lands}; looking for its target, `
    + 'and no squad crosses into a target until it is found';
  const found = `rustedscreep nukes: the nuke from ${HOME} landing at tick ${lands} is found in ${TARGET}`;
  if (!same(nukeLines(world), [lost, found])) problems.push(`${label}: nuke lines ${JSON.stringify(nukeLines(world))}, expected ${JSON.stringify([lost, found])}`);
  // The flight found on the nuke's tile, its towers left the atlas's (a search reads no structure, so the cautious
  // side), and Bob's safe mode barred for the booked sortie (he could activate it).
  const now = T0 + last;
  const summary = commandResults(world, SUMMARY).at(-1) ?? '';
  const want = `${nukerHead(false, 0, 0, OFF)}cooldown ${cooldownTime - now}, 0 hauler(s), 0 launched, 0 refused | in flight from ${HOME} `
    + `to ${TARGET} (${BOB_TOWER.x}, ${BOB_TOWER.y}), lands at tick ${lands} (in ${lands - now}), 1 towers left, safe mode barred for the booked sortie`;
  if (summary !== want) problems.push(`${label}: the last summary\n    ${summary}\n  expected\n    ${want}`);
  if (state.launches.length) problems.push(`${label}: launchNuke calls ${JSON.stringify(state.launches)}`);
  const orders = ordersAfterRecord(label, state, problems);
  if (orders.length) problems.push(`${label}: spawnCreep calls ${JSON.stringify(orders.slice(0, 3))}`);
  return { lookAt, summary };
}

/** Run C: a nuker built in this global. */
function runBuilt(dir, problems) {
  const label = 'run C';
  const cooldownTime = T0 + BUILT - 1 + C.NUKER_COOLDOWN;
  const state = makeWorld({ nuker: { store: {}, cooldownTime, from: BUILT } });
  const TICKS = BUILT + 10;
  const { world, memoryEntries } = run(dir, state, {
    config: [...BASE_CONFIG, ...OFFENSE_ON, ...NUKES], ticks: TICKS, command: (o) => (o >= 1 ? SUMMARY : null),
  });
  checkClean(label, state, world, memoryEntries, problems);
  const last = world.ticksRun - 1;
  const summaries = commandResults(world, SUMMARY);
  // The summary after the loop at offset o is the (o - 1)th result.
  const before = summaries[BUILT - 2] ?? '';
  const wants = `rustedscreep nukes: offense on | nukes on | ${HOME}: no nuker, wants one built, 0 hauler(s), 0 launched, 0 refused`;
  if (before !== wants) problems.push(`${label}: the summary before the nuker\n    ${before}\n  expected\n    ${wants}`);
  const now = T0 + last;
  const after = `${nukerHead(true, 0, 0)}cooldown ${cooldownTime - now}, 0 hauler(s), 0 launched, 0 refused`;
  if (summaries.at(-1) !== after) problems.push(`${label}: the last summary\n    ${summaries.at(-1)}\n  expected\n    ${after}`);
  if (nukeLines(world).length) problems.push(`${label}: nuke lines ${JSON.stringify(nukeLines(world))}`);
  const loops = nukerReads(label, state, last, problems);
  if (!same(loops, cadence(BUILT + 1, last))) problems.push(`${label}: nuker reads at ${JSON.stringify(loops)}, expected ${JSON.stringify(cadence(BUILT + 1, last))}`);
  if (state.looks.length) problems.push(`${label}: observeRoom calls ${JSON.stringify(state.looks)}`);
  if (state.launches.length) problems.push(`${label}: launchNuke calls ${JSON.stringify(state.launches)}`);
  const orders = ordersAfterRecord(label, state, problems);
  if (orders.length) problems.push(`${label}: spawnCreep calls ${JSON.stringify(orders.slice(0, 3))}`);
  return { before, after: summaries.at(-1) };
}

/** Run D: the ghodium. */
function runGhodium(dir, problems) {
  const label = 'run D';
  const missing = C.NUKER_GHODIUM_CAPACITY - GHODIUM_START;
  const state = makeWorld({
    nuker: { store: { energy: C.NUKER_ENERGY_CAPACITY, [G]: GHODIUM_START }, cooldownTime: 0 },
    terminal: { [G]: missing },
  });
  const RUN = 200;
  const LINGER = 5;
  let fullAt = null;
  const { world, memoryEntries } = run(dir, state, {
    config: [...BASE_CONFIG, ...OFFENSE_OFF, ...NUKES],
    ticks: RUN,
    command: (o) => {
      const carried = state.creeps.reduce((s, c) => s + used(c.store), 0);
      if (fullAt === null && state.nuker.store[G] === C.NUKER_GHODIUM_CAPACITY && !carried) fullAt = o;
      return o >= 1 ? SUMMARY : null;
    },
    until: (o) => fullAt !== null && o >= fullAt + LINGER,
  });
  checkClean(label, state, world, memoryEntries, problems);
  const last = world.ticksRun - 1;
  if (fullAt === null) problems.push(`${label}: the nuker was not full of ghodium within ${RUN} loops`);
  // The order.
  const orders = ordersAfterRecord(label, state, problems);
  for (const c of orders) {
    if (c.args !== 2 || !Array.isArray(c.body) || !isHauler(c.name)) problems.push(`${label}: spawnCreep ${JSON.stringify(c)}`);
  }
  const accepted = orders.filter((c) => c.result === C.OK);
  if (accepted.length !== 1) problems.push(`${label}: ${accepted.length} accepted ghodium hauler orders, expected 1`);
  const body = accepted[0]?.body ?? [];
  const carry = count(body, 'carry');
  const moves = count(body, 'move');
  if (carry !== HAULER_CARRY || moves !== Math.ceil(carry / (MOVE_POWER / MOVE_COST_ROAD)) || carry + moves !== body.length || cost(body) > CAPACITY) {
    problems.push(`${label}: the hauler's body ${JSON.stringify(body)}`);
  }
  // The calls: a full load, then the rest; each next to its target, on a loop the room was read.
  const loops = nukerReads(label, state, last, problems);
  const byMethod = {};
  const loads = [];
  for (const c of state.calls) {
    byMethod[c.method] = (byMethod[c.method] ?? 0) + 1;
    const ok = (c.method === 'move' && c.argCount === 1 && Number.isInteger(c.args[0]))
      || (c.method === 'withdraw' && c.target === state.terminal.id && c.argCount === 2 && c.args[0] === G && Number.isInteger(c.args[1]))
      || (c.method === 'transfer' && c.target === state.nuker.id && c.argCount === 2 && c.args[0] === G && Number.isInteger(c.args[1]));
    if (!ok || !isHauler(c.actor)) problems.push(`${label}: offset ${c.offset}: unexpected call ${c.method} by ${c.actor} on ${c.target} with ${JSON.stringify(c.args)}`);
    if (c.method !== 'move') loads.push([c.method, c.args[1]]);
    if (!loops.includes(c.offset)) problems.push(`${label}: offset ${c.offset}: ${c.method} on a loop the room was not read`);
  }
  const wantLoads = [['withdraw', LOAD], ['transfer', LOAD], ['withdraw', REST], ['transfer', REST]];
  if (!same(loads, wantLoads)) problems.push(`${label}: loads ${JSON.stringify(loads)}, expected ${JSON.stringify(wantLoads)}`);
  // Nothing lost.
  if (state.nuker.store[G] !== C.NUKER_GHODIUM_CAPACITY) problems.push(`${label}: the nuker holds ${state.nuker.store[G]} ghodium`);
  if (state.nuker.store.energy !== C.NUKER_ENERGY_CAPACITY) problems.push(`${label}: the nuker holds ${state.nuker.store.energy} energy`);
  if (state.terminal.store[G]) problems.push(`${label}: the terminal still holds ${state.terminal.store[G]} ghodium`);
  const summary = commandResults(world, SUMMARY).at(-1) ?? '';
  const want = `${nukerHead(false, C.NUKER_ENERGY_CAPACITY, C.NUKER_GHODIUM_CAPACITY, OFF)}cooldown 0, ready, 1 hauler(s), 0 launched, 0 refused`;
  if (summary !== want) problems.push(`${label}: the last summary\n    ${summary}\n  expected\n    ${want}`);
  if (nukeLines(world).length) problems.push(`${label}: nuke lines ${JSON.stringify(nukeLines(world))}`);
  if (state.launches.length) problems.push(`${label}: launchNuke calls ${JSON.stringify(state.launches)}`);
  return { ticks: world.ticksRun, byMethod, hauler: `${carry}C${moves}M`, fullAt };
}

export function nukeSim(dir = join(ROOT, 'dist')) {
  const problems = [];
  const a = runLaunch(dir, problems);
  const b = runLost(dir, problems);
  runBuilt(dir, problems);
  const d = runGhodium(dir, problems);
  if (problems.length) throw new Error(`nuke-sim:\n  ${problems.slice(0, 30).join('\n  ')}${problems.length > 30 ? `\n  ... ${problems.length - 30} more` : ''}`);
  return { a, b, d };
}

if (isMain(import.meta.url)) {
  try {
    const { a, b, d } = nukeSim(process.argv[2]);
    console.log(`nuke-sim ok: run A looked at ${TARGET} on loop ${a.lookAt} and launched on loop ${a.launchAt} at ${a.tile} `
      + `(${a.reads} nuker reads); run B found the lost nuke after a look on loop ${b.lookAt}; run C a new nuker, no flight; `
      + `run D hauler ${d.hauler} filled the ghodium by loop ${d.fullAt} (calls ${JSON.stringify(d.byMethod)})`);
  } catch (e) {
    fail(e.message);
  }
}
