// Offense budgets (P10.1, ADR-053) end to end in the Screeps-like sandbox (js/tools/smoke.mjs), with the plain build in
// dist/ (crates/rustedscreep-wasm/src/offense.rs over rustedscreep-core `offense::OffenseBudget`). The world is the smoke
// test's (js/tools/lib/world.mjs: W1N1 owned at RCL2, no source, so its upgraders' plan counts no yield). No offense job
// runs yet; the budget's tick reads only the snapshot, the scheduler's record, the threat assessment and the upgraders'
// plans, and `rustedscreep.offense()` shows it. The ledger's rules (the rolling creep life, the reset's window, grants)
// and the CPU share are tested natively (offense/budget_tests.rs, scheduler/slice.rs).
// Run A, the profile's values at the free tier's limit of 20: on the last loop the summary says offense is on (the
// profile's default since ADR-053 amendment 2), the CPU
// share is 25% of the limit (5.00), nothing spent, the launch cap 80% of it (16.00), the base load's mean warming with
// TICKS − 3 loops folded in (the loader compiles on the first tick and runs the first loop on the next, V99; a
// global's first loop is left out of the mean; and each loop folds in the one before), the bucket and its minimum, and
// W1N1 at RCL 2 with no yield, no share, no charge, and "no launch: RCL 2 below MIN_LEVEL" (OFFENSE_MMO.min_level).
// Run B, `offense.enabled`, `offense.min_level` 1, `offense.cpu_mean_loops` MEAN and `offense.launch_cpu_pct` 100 in the
// record (segment 97), at a limit of LIMIT_B (the sandbox's clock is wall time, so a slow loop must not reach the launch
// cap): the summary says on on the loop before the record loads (the default) and after it; on the last loop the share is 25% of
// LIMIT_B, the mean is a number, and the first refusal is "no yield counted" (the level, the threat, the bucket and the
// CPU pass).
// Run C, as B with `offense.min_level` 3: "no launch: RCL 2 below 3".
// Run D, as B with a melee raider in W1N1 on the last RAID loops: the threat assessment opens a threat, and the summary
// shows W1N1 with ", threat; no launch: a threat is open".
// Run E, target selection (P10.2, ADR-054), with `offense.min_level` 1, `scout.min_level` 1 and `scout.save_ticks` 1
// in the record, a `Game.map.getRoomStatus` that says `normal`, and segment 94 seeded with an atlas of the first
// layout (schema 1, no players' names): W2N1 owned by Bob at RCL 3 and W1N2 reserved by Carol, both seen just before the run. Both rooms are
// visible: W2N1's controller (`owner` Bob, `safeModeAvailable` 2, a full `ticksToDowngrade`) with a spawn and two
// ramparts of Bob's (FIND_HOSTILE_STRUCTURES holds the owned controller too, V550), W1N2's reserved by Carol with a
// container at its first source (each room has something to strike, ADR-054 amendment 2). It checks:
// 1. segment 93 (the ally list) is in no `setActiveSegments` call before the config record's load, and in one after;
// 2. one line `rustedscreep scout: atlas loaded from segment 94 (2 rooms, written at W; its first layout, written again
//    with the players' names)`;
// 3. the atlas is written again in schema 3 (ADR-054 amendment 2), its names `Bob` then `Carol` (the entries' room
//    order);
// 4. W2N1's controller getters `owner`, `safeModeAvailable`, `safeModeCooldown`, `upgradeBlocked` and
//    `ticksToDowngrade` are each read once, and W2N1's hostile structures through the rampart filter once (the
//    unnamed rooms were made due once, then read once);
// 5. the best target's line names W1N2 first: Carol's room scores lower than Bob's, but Bob could activate safe mode
//    (charges, no cooldown, a full timer) and so ranks last; the values, costs and scores are computed here from the
//    engine's constants (CONTROLLER_STRUCTURES, CONSTRUCTION_COST, SOURCE_ENERGY_CAPACITY, ENERGY_REGEN_TIME,
//    CREEP_LIFE_TIME, RAMPART_HITS_MAX, DISMANTLE_POWER, BODYPART_COST, ROOM_SIZE 50) and OFFENSE_MMO;
// 6. `rustedscreep.allies("add", "CAROL")` answers `added carol; 1 allies (loaded): carol`, segment 93 is written with
//    a frame of kind 6 (persist::kind::ALLIES), schema 1 and the payload `carol\n`, and the next ranking logs
//    `W1N2 is no longer a target (ally)` and Bob's room as the best;
// 7. the last `rustedscreep.targets()` shows 1 ranked, the ally list loaded with 1 player, W1N1 as a normal home,
//    `left out: ally 1`, and W2N1's line;
// 8. `rustedscreep.boosts()` on the last loop (P10.4, ADR-056) names W2N1 with 0 towers from W1N1, which has no terminal
//    or lab to plan boosts from (the plan itself is tested natively, offense/boosts_tests.rs);
// 9. `rustedscreep.breaker()` on the loop before (P11.1, ADR-061) names W2N1 with 0 towers and its ramparts from W1N1,
//    with the same answer (the siege breaker's plan is tested natively, offense/breaker_tests.rs).
// Run F, a sortie's glue (P10.6, ADR-058), with `offense.enabled` and `offense.min_level` 1 in the record: an attacker
// `aW1N1W2N1-1` and a healer `bW1N1W2N1-2` stand in W2N1, Bob's room, next to an armed tower under a rampart, the
// attacker damaged; the sandbox does not move creeps, so from offset HOME_F they stand next to W1N1's spawn, as if
// they had walked home. It checks:
// 1. the lines: the sortie rebuilt from the members' names in breach, the combat log's strike on the rampart at
//    (25, 25) (P12), its abort in breach once Bob is made an ally (`rustedscreep.allies("add", "Bob")` after loop
//    ALLY_F), and its end with both members recycled, nothing lost;
// 2. W2N1's reads: whole ones (`FIND_HOSTILE_STRUCTURES`, then the walls and containers through `FIND_STRUCTURES`'s
//    filters, as many of each), and between them the towers through the tower filter and the struck rampart by id
//    (`Game.getObjectById`);
// 3. `attack` by the attacker on the rampart that shields the tower (V520), only before the ally edit took effect;
// 4. `heal` by the healer on the attacker;
// 5. `recycleCreep` at W1N1's spawn on the attacker, then on the healer the next tick (one a spawn a tick, V538);
// 6. `rustedscreep.sorties()` in the fight (a duo in breach, 2 of 2 members, striking a barrier) and with none out at
//    the end;
// 7. no `console.addVisual` call: the plain build has no overlay (js/tools/visuals-sim.mjs runs this world drawn).
// Every run: no fault, error or trap line, no halt, one global.
// npm run check runs it (row 35); standalone: node js/tools/offense-sim.mjs [dir].
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { ROOT } from './lib/common.mjs';
import { crc32 } from './lib/crc32.mjs';
import { IDS, findFiltered, FIND_HOSTILE_CREEPS, makeStore, packPos, sceneAt } from './lib/world.mjs';
import { ATLAS_SEGMENT, CONFIG_SEGMENT, ENGINE_CONSTANTS, commandResults, configRecord, simulate } from './smoke.mjs';

const C = Object.fromEntries(ENGINE_CONSTANTS.map(([name, json]) => [name, JSON.parse(json)]));
const DIR = process.argv[2] ?? join(ROOT, 'dist');
const ROOM = 'W1N1';
const SUMMARY = 'rustedscreep.offense()';
const BUCKET = 10000; // CPU_BUCKET_MAX, the smoke world's bucket.
/** OFFENSE_MMO (crates/rustedscreep-core/src/config.rs). */
const CPU_PCT = 25;
const MIN_LEVEL = 6;
const LAUNCH_PCT = 80;
const BUCKET_MIN = 5000;
const MEAN_LOOPS = 1500;
const INCOME_PCT = 25;
const LIMIT_A = 20;
const LIMIT_B = 100;
const MEAN = 3;
const TICKS = 8;
const RAID = 2;
const RAIDER = { id: 'aaaaaaaaaaaaaaaaaaaaaa01', name: 'Raider1', x: 45, y: 45 };

/** A melee raider in W1N1 as the engine shows it (V289): unboosted parts, full hits. */
function raider() {
  const body = [C.ATTACK, C.MOVE].map((type) => ({ type, hits: 100 }));
  return {
    id: RAIDER.id, name: RAIDER.name, my: false, spawning: false, owner: { username: 'Raider' },
    pos: { x: RAIDER.x, y: RAIDER.y, roomName: ROOM, __packedPos: packPos(ROOM, RAIDER.x, RAIDER.y) },
    body, hits: 100 * body.length, hitsMax: 100 * body.length,
  };
}

/** One sandbox run of TICKS loops with `config` in the record, the CPU limit `limit`, and the raider from `raidFrom`. */
function run({ config, limit, raidFrom = null }) {
  return simulate(DIR, {
    ticks: TICKS,
    setup: (_context, w) => {
      if (config.length) w.segments[CONFIG_SEGMENT] ??= configRecord(config);
    },
    cpuExtra: () => ({ limit, tickLimit: Math.min(500, BUCKET + limit) }),
    scene: (offset) => {
      const scene = sceneAt(offset);
      if (raidFrom !== null && offset >= raidFrom) {
        const room = scene.rooms[ROOM];
        const base = room.find;
        const hostiles = [raider()];
        room.find = (type, opts) => (type === FIND_HOSTILE_CREEPS ? findFiltered(hostiles, opts) : base(type, opts));
        // The raider makes the defense order defenders (P7.5): accepted, and not modeled here.
        scene.structures[IDS.spawn].spawnCreep = () => C.OK;
      }
      return scene;
    },
    command: (w) => (w.ticksRun >= 1 ? SUMMARY : null),
  });
}

/** The bot's and the loader's own lines: the log less the console commands and their results. */
const ownLines = (world) => world.logs.filter((l, i) => !l.startsWith('> ') && !(i > 0 && world.logs[i - 1].startsWith('> ')));

function checkClean(world, label) {
  const bad = ownLines(world).filter((l) => l.includes('fault') || l.includes('[error]') || l.includes('trapped') || l.includes('incident'));
  assert.deepEqual(bad, [], `${label}: fault, error or trap lines`);
  assert.equal(world.halts, 0, `${label}: halts`);
  assert.equal(world.globals, 1, `${label}: globals`);
}

const pct = (v, p) => ((v * p) / 100).toFixed(2);
const head = (on, limit, launchPct) => `rustedscreep offense: ${on ? 'on' : 'off'} | CPU share ${pct(limit, CPU_PCT)} a tick (${CPU_PCT}% of the limit), 0.00 spent and 0 stops last tick`
  + ` | launch cap ${pct(limit, launchPct)} (${launchPct}%), base load `;
const home = (extra, refusal) => ` | ${ROOM}: RCL 2, yield 0 a life, share 0 (${INCOME_PCT}%), spent 0, balance 0, 0 out${extra}; no launch: ${refusal}`;
const tail = `, bucket ${BUCKET} (min ${BUCKET_MIN})`;

// Run A: the profile's values.
const a = run({ config: [], limit: LIMIT_A });
const aLines = commandResults(a, SUMMARY);
assert.equal(aLines.length, TICKS - 1, 'run A: one summary a tick after the first');
const aLast = aLines.at(-1);
assert.equal(aLast, `${head(true, LIMIT_A, LAUNCH_PCT)}mean warming (${TICKS - 3} of ${MEAN_LOOPS} loops)${tail}${home('', `RCL 2 below ${MIN_LEVEL}`)}`, 'run A summary');
checkClean(a, 'run A');

// Run B: on in the record.
const B_CONFIG = ['offense.enabled=true', 'offense.min_level=1', 'offense.launch_cpu_pct=100', `offense.cpu_mean_loops=${MEAN}`];
const meanRe = /base load mean (\d+\.\d\d), /;
const b = run({ config: B_CONFIG, limit: LIMIT_B });
const bLines = commandResults(b, SUMMARY);
assert.equal(bLines.length, TICKS - 1, 'run B: one summary a tick after the first');
assert(bLines[0].startsWith('rustedscreep offense: on | '), `run B before the record loads: ${bLines[0]}`);
const bLast = bLines.at(-1);
assert(bLast.startsWith(head(true, LIMIT_B, 100)), `run B head: ${bLast}`);
assert(meanRe.test(bLast), `run B mean: ${bLast}`);
assert(bLast.endsWith(`${tail}${home('', 'no yield counted')}`), `run B home: ${bLast}`);
checkClean(b, 'run B');

// Run C: a home level above W1N1's.
const c = run({ config: [...B_CONFIG, 'offense.min_level=3'].filter((l) => l !== 'offense.min_level=1'), limit: LIMIT_B });
const cLast = commandResults(c, SUMMARY).at(-1) ?? '';
assert(cLast.endsWith(home('', 'RCL 2 below 3')), `run C: ${cLast}`);
checkClean(c, 'run C');

// Run D: a raider on the last loops.
const d = run({ config: B_CONFIG, limit: LIMIT_B, raidFrom: TICKS - RAID });
const dLines = commandResults(d, SUMMARY);
const dLast = dLines.at(-1) ?? '';
assert(dLast.endsWith(home(', threat', 'a threat is open')), `run D: ${dLast}`);
assert(dLines.at(-(RAID + 1))?.endsWith(home('', 'no yield counted')), `run D before the raider: ${dLines.at(-(RAID + 1))}`);
assert(ownLines(d).some((l) => l.startsWith('rustedscreep defense:')), 'run D: the raider opened a threat');
checkClean(d, 'run D');

// ---- Run E: target selection and the ally list (P10.2, ADR-054) ----

/** PERSIST_MMO.allies_segment (crates/rustedscreep-core/src/config.rs). */
const ALLIES_SEGMENT = 93;
const T0 = 50000000; // simulate's first Game.time.
const OWNED = 'W2N1';
const RESERVED = 'W1N2';
const BOB = 'Bob';
const CAROL = 'Carol';
const LEVEL = 3;
const RAMPARTS = 2;
const RESERVE_END = T0 + 4000;
const SEEN = T0 - 10;
const TICKS_E = 16;
const ALLY_AT = 10;
/** The rooms' sources. */
const SOURCES_E = { [OWNED]: [{ x: 10, y: 10 }], [RESERVED]: [{ x: 10, y: 10 }, { x: 40, y: 40 }] };

/** A room's position in the world's grid (RoomName::packed_repr's halves, V255): W<n> and N<n> are −n − 1. */
function roomXY(name) {
  const m = /^([WE])(\d+)([NS])(\d+)$/.exec(name);
  const x = m[1] === 'W' ? -Number(m[2]) - 1 : Number(m[2]);
  const y = m[3] === 'N' ? -Number(m[4]) - 1 : Number(m[4]);
  return [x, y];
}
const packedRoom = (name) => { const [x, y] = roomXY(name); return ((x + 128) << 8) | (y + 128); };
const roomDistance = (a, b) => { const [ax, ay] = roomXY(a); const [bx, by] = roomXY(b); return Math.max(Math.abs(ax - bx), Math.abs(ay - by)); };

/** A persist/frame.rs frame (see smoke.mjs configRecord) of `kind` and `schema` around `payload`. */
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

/** A frame's header and payload, or null (scout-sim.mjs decodeFrame). */
function unframe(text) {
  if (typeof text !== 'string' || !text.startsWith('rs1b')) return null;
  const bytes = Buffer.from(text.slice(4), 'base64');
  const head = bytes.subarray(0, 12);
  const payload = bytes.subarray(16);
  return {
    kind: bytes.readUInt16LE(0), schema: bytes.readUInt16LE(2), crcOk: crc32(Buffer.concat([head, payload])) === bytes.readUInt32LE(12), payload,
  };
}

/** The schema 1 atlas (expansion/atlas.rs, ADR-039) of the two rooms, in packed-name order, seen at SEEN. */
function atlasV1() {
  const parts = [];
  const u8 = (v) => parts.push(Buffer.from([v]));
  const u16 = (v) => { const b = Buffer.alloc(2); b.writeUInt16LE(v); parts.push(b); };
  const u32 = (v) => { const b = Buffer.alloc(4); b.writeUInt32LE(v >>> 0); parts.push(b); };
  const rooms = [OWNED, RESERVED].sort((a, b) => packedRoom(a) - packedRoom(b));
  u16(rooms.length);
  for (const r of rooms) {
    const owned = r === OWNED;
    u16(packedRoom(r)); u32(SEEN); u8(1); u8(0); u8(owned ? 3 : 1); u8(owned ? LEVEL : 0); u16(25 * 50 + 25);
    u8(owned ? 0 : 2); u32(owned ? 0 : RESERVE_END); u32(0);
    u8(SOURCES_E[r].length);
    for (const p of SOURCES_E[r]) u16(p.x * 50 + p.y);
    u8(0); u16(65535); u8(0); u8(0); u8(owned ? 1 : 0); u8(0); u8(255); u8(0);
  }
  return Buffer.concat(parts);
}

/** The schema 3 atlas's names (after the entries): skips each entry (schema 1's 31 bytes and 2 a source, schema 2's
 * 12 more, and schema 3's strike count), then reads the names. */
function atlasNames(payload) {
  let i = 2;
  const n = payload.readUInt16LE(0);
  for (let k = 0; k < n; k++) {
    const sources = payload.readUInt8(i + 21);
    i += 31 + 2 * sources + 12 + 1;
  }
  const names = [];
  const m = payload.readUInt16LE(i);
  i += 2;
  for (let k = 0; k < m; k++) {
    const len = payload.readUInt8(i);
    names.push(payload.subarray(i + 1, i + 1 + len).toString('utf8'));
    i += 1 + len;
  }
  return { names, rest: payload.length - i };
}

/** Counts each read of `keys` on `object` into `counts`, by key. */
function counted(object, values, counts) {
  for (const [k, v] of Object.entries(values)) {
    Object.defineProperty(object, k, { get: () => { counts[k] = (counts[k] ?? 0) + 1; return v; }, enumerable: true });
  }
  return object;
}

const FIND_SOURCES = 105;
const FIND_HOSTILE_STRUCTURES = 109;

/** W2N1, owned by Bob, and W1N2, reserved by Carol, as visible rooms; `reads` counts the getters ADR-054 adds. */
function playerRooms(reads) {
  const posOf = (room, x, y) => ({ x, y, roomName: room, __packedPos: packPos(room, x, y) });
  const sourcesOf = (room) => SOURCES_E[room].map((p, k) => ({ id: `5bbcaa9099f9b0a0f7f4c${room === OWNED ? 1 : 2}${k}0`, pos: posOf(room, p.x, p.y), energy: 0 }));
  const bob = { username: BOB };
  const controller = counted(
    { id: '5bbcaa9099f9b0a0f7f4c100', structureType: 'controller', my: false, level: LEVEL, pos: posOf(OWNED, 25, 25), reservation: undefined },
    { owner: bob, safeModeAvailable: 2, safeModeCooldown: undefined, upgradeBlocked: undefined, ticksToDowngrade: C.CONTROLLER_DOWNGRADE[LEVEL] },
    reads,
  );
  // FIND_HOSTILE_STRUCTURES holds another player's owned controller (V550).
  const hostile = [
    controller,
    { id: '5bbcaa9099f9b0a0f7f4c110', structureType: 'spawn', my: false, owner: bob, pos: posOf(OWNED, 30, 30) },
    ...Array.from({ length: RAMPARTS }, (_, k) => ({ id: `5bbcaa9099f9b0a0f7f4c12${k}`, structureType: 'rampart', my: false, owner: bob, pos: posOf(OWNED, 30 + k, 31) })),
  ];
  const owned = {
    name: OWNED, controller, energyAvailable: 0, energyCapacityAvailable: 0,
    find: (type, opts) => {
      if (type === FIND_SOURCES) return sourcesOf(OWNED);
      if (type === FIND_HOSTILE_STRUCTURES) {
        if (opts?.filter?.structureType === 'rampart') reads.rampartFinds = (reads.rampartFinds ?? 0) + 1;
        return findFiltered(hostile, opts);
      }
      return [];
    },
    getTerrain: () => ({ getRawBuffer: () => new Uint8Array(2500) }),
  };
  // Carol's container at her first source, which has no owner (FIND_STRUCTURES only, V550).
  const first = SOURCES_E[RESERVED][0];
  const containers = [{ id: '5bbcaa9099f9b0a0f7f4c210', structureType: 'container', pos: posOf(RESERVED, first.x + 1, first.y) }];
  const reserved = {
    name: RESERVED,
    controller: { id: '5bbcaa9099f9b0a0f7f4c200', structureType: 'controller', level: 0, pos: posOf(RESERVED, 25, 25), reservation: { username: CAROL, ticksToEnd: RESERVE_END - T0 } },
    energyAvailable: 0, energyCapacityAvailable: 0,
    find: (type, opts) => {
      if (type === FIND_SOURCES) return sourcesOf(RESERVED);
      if (type === C.FIND_STRUCTURES) return findFiltered(containers, opts);
      return [];
    },
    getTerrain: () => ({ getRawBuffer: () => new Uint8Array(2500) }),
  };
  return { [OWNED]: owned, [RESERVED]: reserved };
}

/** offense::targets's value and cost (crates/rustedscreep-core/src/offense/targets.rs), from the engine's constants. */
const ECONOMY = ['spawn', 'extension', 'link', 'storage', 'terminal', 'container', 'lab', 'factory', 'powerSpawn'];
const ownedValue = (level) => ECONOMY.reduce((sum, t) => sum + (C.CONTROLLER_STRUCTURES[t][level] ?? 0) * C.CONSTRUCTION_COST[t], 0);
const reservedValue = (sources) => sources * (C.CONSTRUCTION_COST.container + Math.floor((C.SOURCE_ENERGY_CAPACITY * C.CREEP_LIFE_TIME) / C.ENERGY_REGEN_TIME));
const BASE_COST = Math.floor((((2 * C.SOURCE_ENERGY_CAPACITY) / C.ENERGY_REGEN_TIME) * C.CREEP_LIFE_TIME * INCOME_PCT) / 100);
const DISTANCE_COST = Math.floor((2 * BASE_COST * 50) / C.CREEP_LIFE_TIME);
const rampartCost = (level) => Math.ceil(Math.min(C.RAMPART_HITS_MAX[3], C.RAMPART_HITS_MAX[level]) / (C.DISMANTLE_POWER * C.CREEP_LIFE_TIME))
  * (C.BODYPART_COST.work + C.BODYPART_COST.move);

/** A target's line up to its read's age (offense.rs `describe`). */
function targetLine(room) {
  const d = roomDistance(ROOM, room);
  const owned = room === OWNED;
  const value = owned ? ownedValue(LEVEL) : reservedValue(SOURCES_E[room].length);
  const cost = BASE_COST + (owned ? RAMPARTS * rampartCost(LEVEL) : 0) + d * DISTANCE_COST;
  const held = owned ? `RCL ${LEVEL}` : 'reserved for';
  const who = owned ? BOB : CAROL;
  const score = Math.floor((value * 100) / cost);
  const head = `${room} (${who}, ${held}`;
  const rest = `score ${score}%: value ${value}, cost ${cost}; distance ${d} from ${ROOM}; towers 0, ramparts ${owned ? RAMPARTS : 0}, creeps 0; safe mode ${owned ? 'ready' : 'not ready'}; seen `;
  return { head, rest, score };
}

const E_CONFIG = ['scout.min_level=1', 'scout.save_ticks=1', 'offense.min_level=1'];
const reads = {};
const e = simulate(DIR, {
  ticks: TICKS_E,
  setup: (_context, w) => {
    w.segments[CONFIG_SEGMENT] ??= configRecord(E_CONFIG);
    w.segments[ATLAS_SEGMENT] ??= frame(5, 1, atlasV1(), SEEN);
  },
  cpuExtra: () => ({ limit: LIMIT_B, tickLimit: 500 }),
  scene: (offset) => {
    const scene = sceneAt(offset);
    delete scene.rooms.W2N1;
    Object.assign(scene.rooms, playerRooms(reads));
    scene.structures[IDS.spawn].spawnCreep = () => C.OK;
    scene.map = { getRoomStatus: () => ({ status: 'normal', timestamp: null }) };
    return scene;
  },
  command: (w) => {
    if (w.ticksRun === ALLY_AT) return 'rustedscreep.allies("add", "CAROL")';
    if (w.ticksRun === TICKS_E - 1) return 'rustedscreep.boosts()';
    if (w.ticksRun === TICKS_E - 2) return 'rustedscreep.breaker()';
    return w.ticksRun >= 1 ? 'rustedscreep.targets()' : null;
  },
});
const eOwn = ownLines(e);
// 1. The ally list's segment, requested only once the config record has loaded.
const active = e.loopCalls.flatMap((c, offset) => (c?.setActive ?? []).map((ids) => [offset, ids]));
const configActive = active.find(([, ids]) => ids.includes(CONFIG_SEGMENT));
const alliesActive = active.filter(([, ids]) => ids.includes(ALLIES_SEGMENT)).map(([o]) => o);
assert(configActive, `run E: no activation of the config segment (${JSON.stringify(active)})`);
assert(alliesActive.length >= 1 && alliesActive.every((o) => o > configActive[0]), `run E: segment ${ALLIES_SEGMENT} activated at ${JSON.stringify(alliesActive)}, the config at ${configActive[0]}`);
// 2. The first layout's load line.
const loadedLines = eOwn.filter((l) => l.startsWith('rustedscreep scout: atlas loaded'));
assert.deepEqual(loadedLines, [`rustedscreep scout: atlas loaded from segment ${ATLAS_SEGMENT} (2 rooms, written at ${SEEN}; its first layout, written again with the players' names)`], 'run E: the atlas load line');
// 3. The atlas written again in schema 3, with the players' names.
const atlasFrame = unframe(e.segments[ATLAS_SEGMENT]);
assert(atlasFrame && atlasFrame.kind === 5 && atlasFrame.schema === 3 && atlasFrame.crcOk, `run E: the atlas frame ${JSON.stringify(atlasFrame && { ...atlasFrame, payload: undefined })}`);
assert.deepEqual(atlasNames(atlasFrame.payload), { names: [BOB, CAROL], rest: 0 }, 'run E: the atlas names');
// 4. Each new getter once: the unnamed rooms were made due once, and read once.
assert.deepEqual(
  Object.fromEntries(['owner', 'safeModeAvailable', 'safeModeCooldown', 'upgradeBlocked', 'ticksToDowngrade', 'rampartFinds'].map((k) => [k, reads[k] ?? 0])),
  { owner: 1, safeModeAvailable: 1, safeModeCooldown: 1, upgradeBlocked: 1, ticksToDowngrade: 1, rampartFinds: 1 },
  'run E: W2N1\'s reads',
);
// 5. The best target: Carol's room before Bob's ready one.
const bob = targetLine(OWNED);
const carol = targetLine(RESERVED);
assert(bob.score > carol.score, `run E: the setup wants Bob's room to score higher (${bob.score} against ${carol.score})`);
const bestLines = eOwn.filter((l) => l.startsWith('rustedscreep offense: '));
assert.equal(bestLines.length, 3, `run E: offense lines ${JSON.stringify(bestLines)}`);
const bestRe = (t) => new RegExp(`^rustedscreep offense: best target ${t.head.replace(/[()]/g, '\\$&')}( \\d+ more ticks)?, ${t.rest.replace(/[()%]/g, '\\$&')}\\d+ ticks ago\\)$`);
assert.match(bestLines[0], bestRe(carol), 'run E: the first best');
// 6. The ally edit: its answer, its record, and the next ranking.
const answer = commandResults(e, 'rustedscreep.allies("add", "CAROL")');
assert.deepEqual(answer, ['rustedscreep allies: added carol; 1 allies (loaded): carol'], 'run E: the edit');
const alliesFrame = unframe(e.segments[ALLIES_SEGMENT]);
assert(alliesFrame && alliesFrame.kind === 6 && alliesFrame.schema === 1 && alliesFrame.crcOk, `run E: the ally frame ${JSON.stringify(alliesFrame && { ...alliesFrame, payload: undefined })}`);
assert.equal(alliesFrame.payload.toString('utf8'), 'carol\n', 'run E: the ally record');
assert.equal(bestLines[1], `rustedscreep offense: ${RESERVED} is no longer a target (ally)`, 'run E: the drop');
assert.match(bestLines[2], bestRe(bob), 'run E: the next best');
// 7. The last summary.
const summaries = commandResults(e, 'rustedscreep.targets()');
const last = summaries.at(-1) ?? '';
const lastRe = new RegExp(`^rustedscreep targets: 1 ranked at \\d+ \\(\\d+ rankings this global, every 100 ticks at most\\) \\| offense on \\| allies 1 \\(loaded\\) \\| homes ${ROOM} \\(RCL 2, normal\\) \\| left out: ally 1 \\| 1\\. `);
assert.match(last, lastRe, 'run E: the last summary');
assert(last.includes(`${bob.head}, ${bob.rest}`), `run E: the last summary's target: ${last}`);
// 8. The boost plan's line: the home has nothing to plan from.
const boosts = commandResults(e, 'rustedscreep.boosts()');
assert.equal(boosts.length, 1, `run E: boosts answers ${JSON.stringify(boosts)}`);
assert.match(boosts[0], new RegExp(`^rustedscreep boosts: ${OWNED} \\(0 towers, seen \\d+ ticks ago\\) from ${ROOM}: no terminal or lab there$`), 'run E: the boosts line');
// 9. The breaker plan's line: the same home, with the target's ramparts.
const breaker = commandResults(e, 'rustedscreep.breaker()');
assert.equal(breaker.length, 1, `run E: breaker answers ${JSON.stringify(breaker)}`);
assert.match(breaker[0], new RegExp(`^rustedscreep breaker: ${OWNED} \\(0 towers, ${RAMPARTS} ramparts, seen \\d+ ticks ago\\) from ${ROOM}: no terminal or lab there$`), 'run E: the breaker line');
checkClean(e, 'run E');

// ---- Run F: a sortie's glue (P10.6, ADR-058) ----

const TARGET = 'W2N1';
const ATTACKER = `a${ROOM}${TARGET}-1`;
const HEALER = `b${ROOM}${TARGET}-2`;
const TICKS_F = 18;
/** The loop after which Bob is made an ally: the next loop's sortie aborts and leaves. */
const ALLY_F = 9;
/** From this offset the members stand next to W1N1's spawn, as if they had walked home. */
const HOME_F = 12;
const F_CONFIG = ['offense.enabled=true', 'offense.min_level=1'];
const F_IDS = {
  attacker: '5bbcaa9099f9b0a0f7f4d001', healer: '5bbcaa9099f9b0a0f7f4d002', controller: '5bbcaa9099f9b0a0f7f4d010',
  spawn: '5bbcaa9099f9b0a0f7f4d011', rampart: '5bbcaa9099f9b0a0f7f4d012', tower: '5bbcaa9099f9b0a0f7f4d013',
};
const FIND_STRUCTURES = C.FIND_STRUCTURES;
const fReads = { whole: 0, towers: 0, byId: 0, walls: 0, containers: 0 };
const fCalls = [];
const recycles = [];
const fPos = (room, x, y) => ({ x, y, roomName: room, __packedPos: packPos(room, x, y) });

/** A member as the engine shows it: its body, hits and life, and its recorded calls. */
function member(id, name, room, x, y, parts, hits, offset) {
  const body = parts.map((type) => ({ type, hits: 100 }));
  const c = {
    id, name, my: true, spawning: false, owner: { username: 'bot' }, pos: fPos(room, x, y), fatigue: 0,
    body, hits, hitsMax: 100 * body.length, ticksToLive: 1000,
  };
  for (const m of ['move', 'heal', 'rangedHeal', 'attack', 'say']) {
    c[m] = (...args) => { fCalls.push([offset, m, name, ...args.map((a) => a?.name ?? a?.structureType ?? a)]); return C.OK; };
  }
  return c;
}

/** Bob's room: an armed tower under a rampart, a spawn, the controller; `find` and `getObjectById` count the reads. */
function bobRoom() {
  const bob = { username: BOB };
  const controller = {
    id: F_IDS.controller, structureType: 'controller', my: false, level: LEVEL, owner: bob, pos: fPos(TARGET, 10, 10),
    safeMode: undefined, reservation: undefined,
  };
  // The tower is the first objective (towers, spawns, then value: the user's order, ADR-058), and the rampart on its
  // tile is struck first (V520).
  const spawn = { id: F_IDS.spawn, structureType: 'spawn', my: false, owner: bob, pos: fPos(TARGET, 35, 35), hits: 5000, hitsMax: 5000 };
  const rampart = {
    id: F_IDS.rampart, structureType: 'rampart', my: false, owner: bob, pos: fPos(TARGET, 25, 25), hits: 10000, hitsMax: 10000, isPublic: false,
  };
  const tower = {
    id: F_IDS.tower, structureType: 'tower', my: false, owner: bob, pos: fPos(TARGET, 25, 25), hits: 3000, hitsMax: 3000,
    store: makeStore({ energy: 500 }, { resourceCapacity: { energy: C.TOWER_CAPACITY } }),
  };
  const all = [controller, spawn, rampart, tower];
  const byId = Object.fromEntries(all.map((o) => [o.id, o]));
  const room = {
    name: TARGET, controller, energyAvailable: 0, energyCapacityAvailable: 0,
    find: (type, opts) => {
      if (type === FIND_HOSTILE_STRUCTURES) {
        if (opts?.filter?.structureType === 'tower') fReads.towers += 1;
        else if (!opts) fReads.whole += 1;
        return findFiltered(all, opts);
      }
      if (type === FIND_STRUCTURES) {
        if (opts?.filter?.structureType === 'constructedWall') fReads.walls += 1;
        if (opts?.filter?.structureType === 'container') fReads.containers += 1;
        return findFiltered(all, opts);
      }
      return [];
    },
    getTerrain: () => ({ getRawBuffer: () => new Uint8Array(2500) }),
  };
  return { room, byId };
}

const f = simulate(DIR, {
  ticks: TICKS_F,
  setup: (_context, w) => {
    w.segments[CONFIG_SEGMENT] ??= configRecord(F_CONFIG);
  },
  cpuExtra: () => ({ limit: LIMIT_B, tickLimit: 500 }),
  scene: (offset) => {
    const scene = sceneAt(offset);
    delete scene.rooms[TARGET];
    const { room, byId } = bobRoom();
    scene.rooms[TARGET] = room;
    scene.getObjectById = (id) => { fReads.byId += 1; return byId[id] ?? null; };
    const home = offset >= HOME_F;
    const gone = new Set(recycles.filter(([o]) => o < offset).map(([, n]) => n));
    const members = [
      member(F_IDS.attacker, ATTACKER, home ? ROOM : TARGET, 25, 24, [C.ATTACK, C.ATTACK, C.ATTACK, C.MOVE, C.MOVE, C.MOVE], 500, offset),
      member(F_IDS.healer, HEALER, home ? ROOM : TARGET, home ? 26 : 25, home ? 24 : 23, [C.HEAL, C.HEAL, C.MOVE, C.MOVE], 400, offset),
    ].filter((c) => !gone.has(c.name));
    for (const c of members) scene.creeps[c.name] = c;
    scene.structures[IDS.spawn].recycleCreep = (creep) => { recycles.push([offset, creep.name]); return C.OK; };
    return scene;
  },
  command: (w) => {
    if (w.ticksRun === ALLY_F) return `rustedscreep.allies("add", "${BOB}")`;
    return w.ticksRun >= 1 ? 'rustedscreep.sorties()' : null;
  },
});
const fOwn = ownLines(f);
const sortieLines = fOwn.filter((l) => l.startsWith(`rustedscreep offense: a sortie of ${ROOM}`) || l.startsWith(`rustedscreep offense: the sortie of ${ROOM}`));
// 1. The rebuild from the members' names, the combat log's strike on the rampart over the tower (P12), the abort on
//    the ally edit, and the end, in that order.
assert.deepEqual(sortieLines, [
  `rustedscreep offense: a sortie of ${ROOM} at ${TARGET} rebuilt from 2 members' names, in breach`,
  `rustedscreep offense: the sortie of ${ROOM} at ${TARGET} strikes the rampart at (25, 25)`,
  `rustedscreep offense: the sortie of ${ROOM} at ${TARGET} aborts in breach: an ally holds it; it leaves`,
  `rustedscreep offense: the sortie of ${ROOM} at ${TARGET} ends: charged 0 energy, 2 spawned, 0 lost, 2 recycled, 0 destroyed`,
], 'run F: the sortie\'s lines');
// 2. The target room's reads: whole ones (another player's structures, then walls and containers), and between them
//    the towers and the struck rampart by id.
assert(fReads.whole >= 1 && fReads.walls === fReads.whole && fReads.containers === fReads.whole, `run F: whole reads ${JSON.stringify(fReads)}`);
assert(fReads.towers >= 1 && fReads.byId >= 1, `run F: partial reads ${JSON.stringify(fReads)}`);
// 3. The strikes: the attacker on the rampart that shields the tower (V520), only before the ally edit took effect.
const attacks = fCalls.filter(([, m]) => m === 'attack');
assert(attacks.length >= 1, `run F: no attack (${JSON.stringify(fCalls)})`);
assert(attacks.every(([o, , who, what]) => who === ATTACKER && what === 'rampart' && o <= ALLY_F), `run F: attacks ${JSON.stringify(attacks)}`);
// 4. The heals: the healer on the damaged attacker, next to it.
const heals = fCalls.filter(([, m]) => m === 'heal' || m === 'rangedHeal');
assert(heals.some(([, m, who, target]) => m === 'heal' && who === HEALER && target === ATTACKER), `run F: heals ${JSON.stringify(heals)}`);
// 5. The recycles at home: the attacker, then the healer, one a tick at the one spawn (V538).
assert.deepEqual(recycles.map(([, n]) => n), [ATTACKER, HEALER], `run F: recycles ${JSON.stringify(recycles)}`);
assert.equal(recycles[1][0], recycles[0][0] + 1, `run F: one recycle a tick ${JSON.stringify(recycles)}`);
// 6. The console line in the fight.
const fSummaries = commandResults(f, 'rustedscreep.sorties()');
const fightRe = new RegExp(`^rustedscreep sorties: offense on \\| at most 1 \\| 1 out( \\| last launch: [^|]+)? \\| ${ROOM} at ${TARGET}: duo in breach for \\d+ ticks, 2 of 2 members, striking a barrier, charged 0, 0 lost, 0 recycled, 0 destroyed \\| breakers: at most 1, 5000 ticks apart(, last launch: [^|]+)?$`);
assert(fSummaries.some((l) => fightRe.test(l)), `run F: the fight's summary ${JSON.stringify(fSummaries.slice(0, 6))}`);
assert.match(fSummaries.at(-1) ?? '', /^rustedscreep sorties: offense on \| at most 1 \| 0 out/, 'run F: the last summary');
// 7. The plain build draws no overlay (the `visuals` feature is off; js/tools/visuals-sim.mjs runs this world drawn).
assert.deepEqual(f.visualCalls, [], 'run F: drawings in the plain build');
checkClean(f, 'run F');

console.log(`offense-sim ok: run A on by default (below its level, mean warming), run B on (${bLast.match(meanRe)?.[1]} CPU mean, no yield), run C below its level, run D threat, run E targets (${carol.score}% before a ready ${bob.score}%, then the ally edit), run F a sortie (${attacks.length} strikes, ${heals.length} heals, ${fReads.whole} whole and ${fReads.towers} tower reads, 2 recycles)`);
