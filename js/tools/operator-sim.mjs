// Power creeps' glue end to end in the Screeps-like sandbox (js/tools/smoke.mjs), with the plain build in dist/
// (crates/rustedscreep-wasm/src/operators.rs and snapshot.rs `push_operators` over rustedscreep-core
// `economy::operators`; ROADMAP P9.7, ADR-050: the bot spends the account's power levels, one operator deepened first,
// the operators cast PWR_GENERATE_OPS, PWR_OPERATE_EXTENSION and PWR_OPERATE_TOWER). W1N1 is owned at LEVEL, the
// first level CONTROLLER_STRUCTURES allows a power spawn: an open plain room with walls on its border ring, one spawn,
// the controller, EXTENSIONS extensions, an own terminal holding T_ENERGY energy and an own power spawn, no source and
// no mineral. As in power-sim.mjs, an idle own creep whose name the bot did not give (KEEPER) stands in the room from
// the start, since movement reads a room's terrain only while an own creep stands in it. The account has processed
// ACCOUNT power, GPL 3 (V458), and no power creep: three levels, one to create an operator and two to spend on it.
// The run starts with the overrides of CONFIG_LINES in segment 97: the planner, the interim sites, remote mining, the
// signer, scouting, claim scoring, the labs and the factory off; `power_creeps.read_ticks` READ_TICKS and
// `power_creeps.renew_ticks` RENEW_TICKS. The record loads on the global's second loop, so the first reads run with
// the profile's values. The harness gives a spawned operator a short life (LIFE ticks instead of
// POWER_CREEP_LIFE_TIME) so a renew comes within the run, and empties the extensions DRAIN loops after the room is
// enabled, so an extension cast comes too. For the last CRITICAL_FOR loops of that life, until the renew, the bucket
// is LOW, below the Standard tier's gate, so only the Critical tier runs (ADR-050: the renew is Critical).
// The power spawn stands only from loop BUILT: before it, no operator can act, so the bot reads `Game.powerCreeps` on
// its global's first loop only (the module's idle path).
// The harness plays the engine's part as far as the bot can see it:
// - `Game.powerCreeps` holds the account's operators by name, spawned or not, each with an `id` (V488); a spawned one
//   has `room`, `pos` and `ticksToLive` (ageTime less the tick); `level`, `powers`, `spawnCooldownTime`,
//   `deleteTime` and `ticksToLive` count their reads;
// - `PowerCreep.create(name, className)`, `upgrade(power)` and `spawn(powerSpawn)` make the game side's checks in
//   V468's, V469's and V470's orders (spawn also writes `Memory.powerCreeps[name] = {}`); their global intents apply
//   after the loop (V468 to V470): a new operator is level 0 with no powers, an upgrade raises the level, the power
//   and the store by `POWER_CREEP_STORE_PER_LEVEL`, a spawn puts the operator on the power spawn's tile;
// - `move`, `enableRoom`, `usePower` and `renew` make the game side's checks in V482's, V474's, V475's and V471's
//   orders; the processor (V476 to V478, V471, V474) moves the operator with no fatigue, sets `isPowerEnabled`,
//   applies GENERATE_OPS (an overflow is a model error, V477) and OPERATE_EXTENSION (the fill from the target, nearest
//   extensions first, V478), sets the cooldown and takes the ops, and resets the life;
// - an operator reaching `ageTime - 1` dies (V471), a model error.
// It checks:
// - before BUILT, `Game.powerCreeps` listed (its keys taken) on the global's first loop (offset 1) only;
// - the account calls: one `PowerCreep.create` with an `rso-` name and class "operator", one `upgrade` of each of
//   PWR_GENERATE_OPS (1) and PWR_OPERATE_EXTENSION (6), in UPGRADE_ORDER's order, and one `spawn` of the new operator
//   at the power spawn; every call OK, each with its log line;
// - the account getters (`level`, `powers`, `spawnCooldownTime`, `deleteTime`) all on a loop or none, at least every
//   READ_TICKS loops once the overrides load, and `ticksToLive` only 2 loops after a spawn and 1 after a renew;
// - `enableRoom(controller)` next to it, once, before any `usePower`; `usePower(1)` with no target, a cooldown apart
//   and only with room in the store; `usePower(6, terminal)` within range 3 once the extensions miss energy;
//   `renew(powerSpawn)` next to it, with at most its walk plus RENEW_TICKS left, on a loop of the low bucket, with no
//   `usePower` on those loops (CRITICAL_FOR is longer than GENERATE_OPS's cooldown, so a Standard tier would have
//   cast) and one within 3 loops after;
// - the log lines (create, learn, spawn, enable, renew), `Memory.powerCreeps` holding only the game side's entry and
//   `Memory.creeps` nothing, and `rustedscreep.operators()` at the end;
// - no fault, error or trap line, no model error, no halt, one global.
// npm run check runs it (row 33); standalone: node js/tools/operator-sim.mjs [dir].
import { join } from 'node:path';
import { ROOT, fail, isMain } from './lib/common.mjs';
import { findFiltered, makeStore, packPos } from './lib/world.mjs';
import { CONFIG_SEGMENT, ENGINE_CONSTANTS, commandResults, configRecord, simulate } from './smoke.mjs';

/** @screeps/common 2.16.0, the fixture the sandbox puts on the global (smoke.mjs ENGINE_CONSTANTS). */
const C = Object.fromEntries(ENGINE_CONSTANTS.map(([name, json]) => [name, JSON.parse(json)]));
/** The engine's offsetsByDirection (V155). */
const OFFSETS = [null, [0, -1], [1, -1], [1, 0], [1, 1], [0, 1], [-1, 1], [-1, 0], [-1, -1]];
const ROOM = 'W1N1';
const T0 = 50000000;
/** The first level that allows a power spawn (CONTROLLER_STRUCTURES.powerSpawn, V460). */
const LEVEL = [1, 2, 3, 4, 5, 6, 7, 8].find((l) => C.CONTROLLER_STRUCTURES.powerSpawn[l] >= 1);
const EXTENSIONS = 10;
const EXT_CAPACITY = C.EXTENSION_ENERGY_CAPACITY[LEVEL];
const CAPACITY = C.SPAWN_ENERGY_CAPACITY + EXTENSIONS * EXT_CAPACITY;
const SPAWN = { x: 25, y: 32 };
const CONTROLLER = { x: 40, y: 10 };
const TERMINAL = { x: 30, y: 24 };
const POWER_SPAWN = { x: 32, y: 24 };
const KEEPER = { name: 'Keeper', x: 40, y: 40 };
const T_ENERGY = 10000;
/** GPL 3 (V458): one level for the operator and two for its powers. */
const ACCOUNT = C.POWER_LEVEL_MULTIPLY * 3 ** C.POWER_LEVEL_POW;
/** POWER_CREEP_STORE_PER_LEVEL (rustedscreep-consts extra.rs; the engine's literal, V469). */
const STORE_PER_LEVEL = 100;
const GEN = C.PWR_GENERATE_OPS;
const EXT = C.PWR_OPERATE_EXTENSION;
const READ_TICKS = 5;
const RENEW_TICKS = 5;
const LIFE = 120;
const DRAIN = 5;
// Below SCHEDULER_MMO.standard_bucket_min (2000, crates/rustedscreep-core/src/config.rs), so only the Critical tier
// runs, for CRITICAL_FOR loops: GENERATE_OPS's cooldown and room for the renew's walk and margin.
const LOW = 1000;
const CRITICAL_FOR = C.POWER_INFO[C.PWR_GENERATE_OPS].cooldown + 4 * RENEW_TICKS;
/** The power spawn stands from this loop: before it nothing can act, so nothing is read but on the first loop. */
const BUILT = 12;
const RUN = 260;
const SUMMARY = 'rustedscreep.operators()';
/** The overrides, in the config's field order (config::FIELDS). */
const CONFIG_LINES = [
  'opening.place_extensions=false',
  'mining.place_containers=false',
  'links.place_links=false',
  'hauling.place_container=false',
  'planner.enabled=false',
  'remote.enabled=false',
  'sign.enabled=false',
  'scout.enabled=false',
  'claim.enabled=false',
  'labs.enabled=false',
  'factory.enabled=false',
  `power_creeps.read_ticks=${READ_TICKS}`,
  `power_creeps.renew_ticks=${RENEW_TICKS}`,
];

const id = (n) => `5bbcaa9099f9b0a0f7f4e${n.toString(16).padStart(3, '0')}`;
const pos = (x, y) => ({ x, y, roomName: ROOM, __packedPos: packPos(ROOM, x, y) });
const range = (a, b) => Math.max(Math.abs(a.x - b.x), Math.abs(a.y - b.y));
const used = (store) => Object.values(store).reduce((s, v) => s + v, 0);
const gplOf = (power) => {
  const level = Math.floor(Math.pow(power / C.POWER_LEVEL_MULTIPLY, 1 / C.POWER_LEVEL_POW));
  const base = Math.pow(level, C.POWER_LEVEL_POW) * C.POWER_LEVEL_MULTIPLY;
  return { level, progress: power - base, progressTotal: Math.pow(level + 1, C.POWER_LEVEL_POW) * C.POWER_LEVEL_MULTIPLY - base };
};
const extensionTiles = Array.from({ length: EXTENSIONS }, (_, i) => ({ x: 20 + i, y: 40 }));

/** Row-major terrain (V156): walls on the border ring. */
const RAW = (() => {
  const raw = new Uint8Array(2500);
  for (let y = 0; y < 50; y++) {
    for (let x = 0; x < 50; x++) if (x === 0 || y === 0 || x === 49 || y === 49) raw[y * 50 + x] = C.TERRAIN_MASK_WALL;
  }
  return raw;
})();
const isWall = (x, y) => (RAW[y * 50 + x] & C.TERRAIN_MASK_WALL) !== 0;

function makeWorld() {
  return {
    powerSpawn: { id: id(11), ...POWER_SPAWN },
    terminal: { id: id(4), ...TERMINAL, store: { energy: T_ENERGY } },
    spawn: { id: id(5), name: 'Spawn1', ...SPAWN },
    controller: { id: id(6), ...CONTROLLER, isPowerEnabled: false },
    extensions: extensionTiles.map((t, i) => ({ id: id(40 + i), ...t, energy: EXT_CAPACITY })),
    keeper: { id: id(7), name: KEEPER.name, x: KEEPER.x, y: KEEPER.y },
    /** The account's operators, by creation. */
    ops: [],
    account: ACCOUNT,
    nextId: 60,
    /** This loop's global intents and creep intents. */
    globals: [],
    intents: new Map(),
    calls: [],
    /** Per offset: reads of the account getters and of `ticksToLive`. */
    reads: [],
    errors: [],
    enabledAt: null,
    drained: null,
    context: null,
  };
}

const freeLevels = (state) => gplOf(state.account).level - state.ops.reduce((s, o) => s + o.level + 1, 0)
  - state.globals.filter((g) => g.kind === 'create').length;

function isObstacle(state, x, y) {
  if (isWall(x, y)) return 'wall';
  const here = (o) => o.x === x && o.y === y;
  if ([state.spawn, state.terminal, state.controller, state.powerSpawn, ...state.extensions].some(here)) return 'obstacle';
  return null;
}

/** The game side of one operator (V468 to V483), spawned or not. */
function operatorObject(state, op, offset, objects) {
  const reads = state.reads[offset];
  const record = (method, target, args, result) => {
    state.calls.push({ offset, actor: op.name, method, target: target?.id ?? null, args, argCount: args.length, result });
    return result;
  };
  const spawned = op.ageTime !== null;
  const info = (p) => C.POWER_INFO[p];
  const self = {
    id: op.id, name: op.name, my: true, className: 'operator', owner: { username: 'bot' },
    get level() {
      reads.level += 1;
      return op.level;
    },
    get powers() {
      reads.powers += 1;
      return Object.fromEntries(Object.entries(op.powers).map(([p, v]) => [p, { level: v.level, cooldown: Math.max(0, v.cooldownTime - state.time) }]));
    },
    get spawnCooldownTime() {
      reads.cooldown += 1;
      return undefined;
    },
    get deleteTime() {
      reads.deleteTime += 1;
      return undefined;
    },
    get ticksToLive() {
      reads.ttl += 1;
      return spawned ? op.ageTime - state.time : NaN;
    },
    upgrade(...args) {
      // V469, in its order.
      const [power] = args;
      if (freeLevels(state) <= 0) return record('upgrade', null, args, C.ERR_NOT_ENOUGH_RESOURCES);
      if (op.level >= C.POWER_CREEP_MAX_LEVEL) return record('upgrade', null, args, C.ERR_FULL);
      if (!info(power) || info(power).className !== 'operator') return record('upgrade', null, args, C.ERR_INVALID_ARGS);
      const pl = op.powers[power]?.level ?? 0;
      if (pl === 5) return record('upgrade', null, args, C.ERR_FULL);
      if (op.level < info(power).level[pl]) return record('upgrade', null, args, C.ERR_FULL);
      state.globals.push({ kind: 'upgrade', op, power });
      return record('upgrade', null, args, C.OK);
    },
    spawn(...args) {
      // V470, in its order.
      const [target] = args;
      if (spawned) return record('spawn', target, args, C.ERR_BUSY);
      if (objects.kindOf(target) !== 'powerSpawn') return record('spawn', target, args, C.ERR_INVALID_TARGET);
      if (C.CONTROLLER_STRUCTURES.powerSpawn[LEVEL] < 1) return record('spawn', target, args, C.ERR_RCL_NOT_ENOUGH);
      const mem = state.context.Memory;
      if (mem.powerCreeps === undefined) mem.powerCreeps = {};
      if (mem.powerCreeps && typeof mem.powerCreeps === 'object' && mem.powerCreeps[op.name] === undefined) mem.powerCreeps[op.name] = {};
      state.globals.push({ kind: 'spawn', op });
      return record('spawn', target, args, C.OK);
    },
  };
  if (!spawned) return self;
  Object.assign(self, {
    room: objects.room,
    pos: pos(op.x, op.y),
    store: makeStore(op.store, { capacity: STORE_PER_LEVEL * (op.level + 1) }),
    move(...args) {
      const d = +args[0];
      if (!Number.isInteger(d) || d < 1 || d > 8) return record('move', null, args, C.ERR_INVALID_ARGS);
      state.intents.set(op.name, { ...(state.intents.get(op.name) ?? {}), move: d });
      return record('move', null, args, C.OK);
    },
    enableRoom(...args) {
      // V474, in its order.
      const [target] = args;
      if (objects.kindOf(target) === null) return record('enableRoom', target, args, C.ERR_INVALID_TARGET);
      if (range(op, target.pos) > 1) return record('enableRoom', target, args, C.ERR_NOT_IN_RANGE);
      if (objects.kindOf(target) !== 'controller') return record('enableRoom', target, args, C.ERR_INVALID_TARGET);
      state.intents.set(op.name, { ...(state.intents.get(op.name) ?? {}), enableRoom: target.id });
      return record('enableRoom', target, args, C.OK);
    },
    renew(...args) {
      // V471, in its order.
      const [target] = args;
      if (objects.kindOf(target) !== 'powerSpawn') return record('renew', target, args, C.ERR_INVALID_TARGET);
      if (range(op, target.pos) > 1) return record('renew', target, args, C.ERR_NOT_IN_RANGE);
      state.intents.set(op.name, { ...(state.intents.get(op.name) ?? {}), renew: target.id });
      return record('renew', target, args, C.OK);
    },
    usePower(...args) {
      // V475, in its order.
      const [power, target] = args;
      if (!state.controller.isPowerEnabled) return record('usePower', target, args, C.ERR_INVALID_ARGS);
      const p = op.powers[power];
      if (!p || !p.level || !info(power)) return record('usePower', target, args, C.ERR_NO_BODYPART);
      if (p.cooldownTime > state.time) return record('usePower', target, args, C.ERR_TIRED);
      const ops = Array.isArray(info(power).ops) ? info(power).ops[p.level - 1] : info(power).ops ?? 0;
      if ((op.store.ops ?? 0) < ops) return record('usePower', target, args, C.ERR_NOT_ENOUGH_RESOURCES);
      if (info(power).range) {
        if (!target) return record('usePower', target, args, C.ERR_INVALID_TARGET);
        if (range(op, target.pos) > info(power).range) return record('usePower', target, args, C.ERR_NOT_IN_RANGE);
      }
      state.intents.set(op.name, { ...(state.intents.get(op.name) ?? {}), usePower: { power, id: target?.id } });
      return record('usePower', target, args, C.OK);
    },
    transfer(...args) {
      return record('transfer', args[0], args.slice(1), C.OK);
    },
    withdraw(...args) {
      return record('withdraw', args[0], args.slice(1), C.OK);
    },
    say(...args) {
      return record('say', null, args, C.OK);
    },
  });
  return self;
}

function sceneFor(state, offset) {
  state.intents.clear();
  state.globals = [];
  state.reads[offset] = { level: 0, powers: 0, cooldown: 0, deleteTime: 0, ttl: 0, values: 0 };
  const kinds = new Map();
  const objects = { kindOf: (o) => (o && typeof o === 'object' ? kinds.get(o.id) ?? null : null), room: null };
  const ps = state.powerSpawn;
  const powerSpawn = {
    id: ps.id, structureType: 'powerSpawn', my: true, owner: { username: 'bot' }, pos: pos(ps.x, ps.y),
    hits: C.POWER_SPAWN_HITS, hitsMax: C.POWER_SPAWN_HITS,
    store: makeStore({ energy: 0 }, { resourceCapacity: { energy: C.POWER_SPAWN_ENERGY_CAPACITY, power: C.POWER_SPAWN_POWER_CAPACITY } }),
  };
  const tm = state.terminal;
  const terminal = {
    id: tm.id, structureType: 'terminal', my: true, owner: { username: 'bot' }, pos: pos(tm.x, tm.y), hits: C.TERMINAL_HITS, hitsMax: C.TERMINAL_HITS,
    cooldown: 0, store: makeStore(tm.store, { capacity: C.TERMINAL_CAPACITY }),
  };
  const ctl = state.controller;
  const controller = {
    id: ctl.id, structureType: 'controller', my: true, owner: { username: 'bot' }, level: LEVEL, pos: pos(ctl.x, ctl.y),
    progress: 0, progressTotal: C.CONTROLLER_LEVELS[LEVEL] ?? 0, ticksToDowngrade: C.CONTROLLER_DOWNGRADE[LEVEL],
    isPowerEnabled: ctl.isPowerEnabled,
  };
  const sp = state.spawn;
  const spawn = {
    id: sp.id, name: sp.name, structureType: 'spawn', my: true, owner: { username: 'bot' }, pos: pos(sp.x, sp.y),
    store: makeStore({ energy: C.SPAWN_ENERGY_CAPACITY }, { resourceCapacity: { energy: C.SPAWN_ENERGY_CAPACITY } }),
    spawning: null,
    spawnCreep: () => C.ERR_BUSY,
  };
  const extensions = state.extensions.map((e) => ({
    id: e.id, structureType: 'extension', my: true, owner: { username: 'bot' }, pos: pos(e.x, e.y), hits: C.EXTENSION_HITS, hitsMax: C.EXTENSION_HITS,
    store: makeStore({ energy: e.energy }, { resourceCapacity: { energy: EXT_CAPACITY } }),
  }));
  kinds.set(powerSpawn.id, 'powerSpawn');
  kinds.set(terminal.id, 'terminal');
  kinds.set(controller.id, 'controller');
  kinds.set(spawn.id, 'spawn');
  for (const e of extensions) kinds.set(e.id, 'extension');
  const k = state.keeper;
  const keeper = {
    id: k.id, name: k.name, my: true, spawning: false, fatigue: 0, owner: { username: 'bot' }, pos: pos(k.x, k.y),
    body: [{ type: 'move', hits: 100 }], hits: 100, hitsMax: 100, store: makeStore({}, { capacity: 0 }), ticksToLive: C.CREEP_LIFE_TIME,
  };
  const owned = [controller, spawn, terminal, ...(offset >= BUILT ? [powerSpawn] : []), ...extensions];
  const lists = {
    [C.FIND_MINERALS]: [], [C.FIND_SOURCES]: [], [C.FIND_STRUCTURES]: owned, [C.FIND_MY_STRUCTURES]: owned,
    [C.FIND_MY_SPAWNS]: [spawn], [C.FIND_CREEPS]: [keeper], [C.FIND_MY_CREEPS]: [keeper],
  };
  const available = C.SPAWN_ENERGY_CAPACITY + state.extensions.reduce((s, e) => s + e.energy, 0);
  const room = {
    name: ROOM, controller, energyAvailable: available, energyCapacityAvailable: CAPACITY,
    find: (type, opts) => findFiltered(lists[type] ?? [], opts),
    getTerrain: () => ({ getRawBuffer: () => RAW.slice() }),
    createConstructionSite: () => C.OK,
  };
  objects.room = room;
  const reads = state.reads[offset];
  // `Object.values` takes the keys through `ownKeys`, which counts the listing.
  const powerCreeps = new Proxy(Object.fromEntries(state.ops.map((op) => [op.name, operatorObject(state, op, offset, objects)])), {
    ownKeys(target) {
      reads.values += 1;
      return Reflect.ownKeys(target);
    },
  });
  return {
    creeps: { [keeper.name]: keeper },
    rooms: { [ROOM]: room },
    structures: Object.fromEntries(owned.map((s) => [s.id, s])),
    powerCreeps,
    gpl: gplOf(state.account),
  };
}

/** The processor after loop `offset` (module docs). */
function advance(state, offset) {
  const now = state.time;
  for (const g of state.globals) {
    if (g.kind === 'create') {
      state.ops.push({ id: id(state.nextId++), name: g.name, level: 0, powers: {}, store: {}, ageTime: null, x: 0, y: 0 });
    } else if (g.kind === 'upgrade') {
      g.op.level += 1;
      g.op.powers[g.power] = { level: (g.op.powers[g.power]?.level ?? 0) + 1, cooldownTime: g.op.powers[g.power]?.cooldownTime ?? 0 };
    } else if (g.kind === 'spawn') {
      if (state.ops.some((o) => o.ageTime !== null && o.x === POWER_SPAWN.x && o.y === POWER_SPAWN.y)) {
        state.errors.push(`offset ${offset}: a spawn onto an operator (V470)`);
        continue;
      }
      g.op.ageTime = now + LIFE;
      g.op.x = POWER_SPAWN.x;
      g.op.y = POWER_SPAWN.y;
      g.op.spawnedAt = offset;
    }
  }
  for (const op of state.ops) {
    const i = state.intents.get(op.name);
    if (!i) continue;
    if (i.enableRoom) {
      state.controller.isPowerEnabled = true;
      state.enabledAt ??= offset;
    }
    if (i.usePower) {
      const { power, id: targetId } = i.usePower;
      const info = C.POWER_INFO[power];
      const p = op.powers[power];
      const level = p.level;
      if (power === GEN) {
        op.store.ops = (op.store.ops ?? 0) + info.effect[level - 1];
        if (used(op.store) > STORE_PER_LEVEL * (op.level + 1)) state.errors.push(`offset ${offset}: ops dropped (V477)`);
      } else if (power === EXT) {
        if (targetId !== state.terminal.id) state.errors.push(`offset ${offset}: an extension cast on ${targetId}`);
        const limit = Math.min(state.terminal.store.energy ?? 0, info.effect[level - 1] * EXTENSIONS * EXT_CAPACITY);
        let sent = 0;
        const byRange = [...state.extensions].sort((a, b) => range(a, TERMINAL) - range(b, TERMINAL));
        for (const e of byRange) {
          const n = Math.min(limit - sent, EXT_CAPACITY - e.energy);
          e.energy += n;
          sent += n;
          if (sent >= limit) break;
        }
        if (!sent) state.errors.push(`offset ${offset}: an extension cast that fills nothing (V478)`);
        state.terminal.store.energy -= sent;
        state.fills = [...(state.fills ?? []), { offset, sent }];
      } else {
        state.errors.push(`offset ${offset}: usePower(${power})`);
      }
      p.cooldownTime = now + info.cooldown;
      op.store.ops = (op.store.ops ?? 0) - (info.ops ?? 0);
    }
    if (i.renew) op.ageTime = now + C.POWER_CREEP_LIFE_TIME;
  }
  // Moves (V482): no fatigue; obstacles and edge tiles block.
  for (const op of state.ops) {
    const d = state.intents.get(op.name)?.move;
    if (d === undefined) continue;
    const [dx, dy] = OFFSETS[d];
    const t = { x: op.x + dx, y: op.y + dy };
    const why = t.x <= 0 || t.y <= 0 || t.x >= 49 || t.y >= 49 ? 'an edge tile' : isObstacle(state, t.x, t.y)
      ?? (state.keeper.x === t.x && state.keeper.y === t.y ? 'the keeper' : null);
    if (why) state.errors.push(`offset ${offset}: ${op.name}'s move to (${t.x}, ${t.y}) fails (${why})`);
    else {
      op.x = t.x;
      op.y = t.y;
    }
  }
  for (const op of state.ops) {
    if (op.ageTime !== null && now + 1 >= op.ageTime - 1) {
      state.errors.push(`offset ${offset}: ${op.name} died of age (V471)`);
      op.ageTime = null;
    }
  }
  if (state.enabledAt !== null && state.drained === null && offset >= state.enabledAt + DRAIN) {
    for (const e of state.extensions) e.energy = 0;
    state.drained = offset;
  }
}

/** The first loop of the low bucket: CRITICAL_FOR loops before the first life ends; `null` before the spawn. */
function lowFrom(state) {
  const spawn = state.calls.find((c) => c.method === 'spawn');
  return spawn ? spawn.offset + LIFE - CRITICAL_FOR : null;
}

export function operatorSim(dir = join(ROOT, 'dist')) {
  const state = makeWorld();
  let finished = false;
  const world = simulate(dir, {
    ticks: RUN,
    // LOW from lowFrom until the loop after the renew.
    bucket: (offset) => {
      const from = lowFrom(state);
      const renewed = state.calls.some((c) => c.method === 'renew');
      return from !== null && offset >= from && !renewed ? LOW : 10000;
    },
    setup: (context, w) => {
      w.segments[CONFIG_SEGMENT] ??= configRecord(CONFIG_LINES);
      state.context = context;
      context.PowerCreep = {
        create(...args) {
          // V468, in its order.
          const [name, className] = args;
          const call = (result) => {
            state.calls.push({ offset: w.ticksRun, actor: 'PowerCreep', method: 'create', target: null, args, argCount: args.length, result });
            return result;
          };
          if (!name || typeof name !== 'string' || name.length > 100) return call(C.ERR_INVALID_ARGS);
          if (freeLevels(state) <= 0) return call(C.ERR_NOT_ENOUGH_RESOURCES);
          if (state.ops.some((o) => o.name === name)) return call(C.ERR_NAME_EXISTS);
          if (!Object.values(C.POWER_CLASS).includes(className)) return call(C.ERR_INVALID_ARGS);
          state.globals.push({ kind: 'create', name: name.substring(0, 50) });
          return call(C.OK);
        },
      };
    },
    scene: (offset) => {
      state.time = T0 + offset;
      return sceneFor(state, offset);
    },
    command: (w) => {
      const offset = w.ticksRun;
      advance(state, offset);
      const renewed = state.calls.some((c) => c.method === 'renew');
      const filled = (state.fills ?? []).length > 0;
      if (renewed && filled && offset >= (state.calls.findLast((c) => c.method === 'renew')?.offset ?? 0) + 3) {
        finished = true;
        return SUMMARY;
      }
      return null;
    },
    until: () => finished,
  });
  const problems = [...state.errors.slice(0, 10)];
  if (!finished) problems.push(`the run did not finish within ${RUN} loops`);
  const bad = world.logs.filter((l) => /rustedscreep fault|incident|loader error|\[error\]|trapped|refused/.test(l));
  problems.push(...bad.map((l) => `log: ${l}`));
  if (world.halts || world.globals !== 1) problems.push(`halts ${world.halts}, globals ${world.globals}`);
  const last = world.ticksRun - 1;
  const byMethod = {};
  for (const c of state.calls) {
    byMethod[c.method] = (byMethod[c.method] ?? 0) + 1;
    if (c.result !== C.OK) problems.push(`offset ${c.offset}: ${c.method} by ${c.actor} returned ${c.result}`);
  }
  const op = state.ops[0];
  if (state.ops.length !== 1) problems.push(`${state.ops.length} operators, expected 1`);
  const name = op?.name ?? '';
  // The account calls.
  const creates = state.calls.filter((c) => c.method === 'create');
  if (creates.length !== 1 || !/^rso-[0-9a-z]+$/.test(creates[0]?.args[0] ?? '') || creates[0].args[1] !== 'operator') {
    problems.push(`creates ${JSON.stringify(creates)}`);
  }
  const upgrades = state.calls.filter((c) => c.method === 'upgrade').map((c) => c.args[0]);
  if (JSON.stringify(upgrades) !== JSON.stringify([GEN, EXT])) problems.push(`upgrades ${JSON.stringify(upgrades)}, expected [${GEN}, ${EXT}]`);
  const spawns = state.calls.filter((c) => c.method === 'spawn');
  if (spawns.length !== 1 || spawns[0].target !== state.powerSpawn.id) problems.push(`spawns ${JSON.stringify(spawns)}`);
  if (op?.level !== 2) problems.push(`the operator is level ${op?.level}, expected 2`);
  // The account getters: all four on a loop or none, at least every READ_TICKS loops after the overrides load.
  const accountLoops = [];
  for (let o = 0; o <= last; o++) {
    const r = state.reads[o];
    const n = [r.level, r.powers, r.cooldown, r.deleteTime];
    const any = n.some((x) => x > 0);
    if (any && n.some((x) => x !== state.ops.length && x !== n[0])) problems.push(`offset ${o}: account reads ${JSON.stringify(r)}`);
    if (any) accountLoops.push(o);
  }
  const firstOp = state.calls.find((c) => c.method === 'create')?.offset ?? 0;
  // The idle path: before the power spawn stands, `Game.powerCreeps` is listed on the first loop only.
  const listed = state.reads.slice(0, BUILT).map((r, o) => (r.values ? o : null)).filter((o) => o !== null);
  // The boot loop (offset 0) runs no bot loop, so the global's first loop is offset 1.
  if (JSON.stringify(listed) !== '[1]') problems.push(`Game.powerCreeps listed before the power spawn on ${JSON.stringify(listed)}, expected [1]`);
  if (state.calls.some((c) => c.offset < BUILT)) problems.push('a call before the power spawn stood');
  for (let i = 1; i < accountLoops.length; i++) {
    if (accountLoops[i] > BUILT + 1 && accountLoops[i] - accountLoops[i - 1] > READ_TICKS) {
      problems.push(`account reads at ${accountLoops[i - 1]} and ${accountLoops[i]}, more than ${READ_TICKS} apart`);
    }
  }
  // `ticksToLive` only when the module asks: 2 loops after a spawn (the operator shows in the world on the next loop,
  // which asks), 1 loop after a renew (the renew's loop asks).
  const ttlLoops = state.reads.map((r, o) => (r.ttl > 0 ? o : null)).filter((o) => o !== null);
  const asked = new Set([
    ...spawns.map((c) => c.offset + 2),
    ...state.calls.filter((c) => c.method === 'renew').map((c) => c.offset + 1),
  ]);
  for (const o of ttlLoops) if (!asked.has(o)) problems.push(`offset ${o}: ticksToLive read with no spawn or renew before (asked ${[...asked]})`);
  if (ttlLoops.length < 2) problems.push(`ticksToLive read on ${JSON.stringify(ttlLoops)}, expected after the spawn and the renew`);
  // enableRoom once, next to the controller, before any usePower.
  const enables = state.calls.filter((c) => c.method === 'enableRoom');
  if (enables.length !== 1 || enables[0].target !== state.controller.id) problems.push(`enableRoom calls ${JSON.stringify(enables)}`);
  const casts = state.calls.filter((c) => c.method === 'usePower');
  if (casts.some((c) => c.offset <= (enables[0]?.offset ?? Infinity))) problems.push('usePower before the room was enabled');
  const gens = casts.filter((c) => c.args[0] === GEN);
  if (gens.some((c) => c.args[1] !== undefined || c.argCount !== 2)) problems.push(`GENERATE_OPS with a target: ${JSON.stringify(gens[0])}`);
  for (let i = 1; i < gens.length; i++) {
    if (gens[i].offset - gens[i - 1].offset < C.POWER_INFO[GEN].cooldown) problems.push(`GENERATE_OPS at ${gens[i - 1].offset} and ${gens[i].offset}`);
  }
  if (!gens.length) problems.push('no GENERATE_OPS');
  const exts = casts.filter((c) => c.args[0] === EXT);
  if (exts.length < 1 || exts.some((c) => c.target !== state.terminal.id || c.offset <= state.drained)) {
    problems.push(`extension casts ${JSON.stringify(exts)} (drained at ${state.drained})`);
  }
  // The renew: next to the power spawn, with at most its walk plus RENEW_TICKS left.
  const renews = state.calls.filter((c) => c.method === 'renew');
  if (renews.length !== 1 || renews[0].target !== state.powerSpawn.id) problems.push(`renew calls ${JSON.stringify(renews)}`);
  // Under the low bucket: the renew, and no cast until it; with the Standard tier back, a cast within 3 loops.
  const from = lowFrom(state) ?? Infinity;
  const renewAt = renews[0]?.offset ?? -1;
  if (renewAt < from) problems.push(`the renew at ${renewAt}, before the low bucket from ${from}`);
  const lowCasts = casts.filter((c) => c.offset >= from && c.offset <= renewAt);
  if (lowCasts.length) problems.push(`usePower under the low bucket: ${JSON.stringify(lowCasts.slice(0, 3))}`);
  if (!casts.some((c) => c.offset > renewAt && c.offset <= renewAt + 3)) problems.push(`no usePower within 3 loops after the renew at ${renewAt}`);
  const unexpected = state.calls.filter((c) => !['create', 'upgrade', 'spawn', 'move', 'enableRoom', 'usePower', 'renew'].includes(c.method));
  if (unexpected.length) problems.push(`unexpected calls ${JSON.stringify(unexpected.slice(0, 3))}`);
  // The lines.
  const lines = world.logs.filter((l) => l.startsWith('rustedscreep operators'));
  const want = [
    `rustedscreep operators: creates the operator ${name} at tick`,
    `rustedscreep operators: ${name} learns PWR_GENERATE_OPS at tick`,
    `rustedscreep operators: ${name} learns PWR_OPERATE_EXTENSION at tick`,
    `rustedscreep operators: ${name} spawns in ${ROOM} at tick`,
    `rustedscreep operators: ${name} enables power in ${ROOM}`,
    `rustedscreep operators: ${name} renews (`,
  ];
  for (const w of want) if (lines.filter((l) => l.startsWith(w)).length !== 1) problems.push(`expected one line "${w}…": ${JSON.stringify(lines)}`);
  // Memory: only the game side's `Memory.powerCreeps` entry.
  const memory = JSON.parse(world.memoryJson ?? '{}');
  if (JSON.stringify(memory.powerCreeps) !== JSON.stringify({ [name]: {} })) problems.push(`Memory.powerCreeps ${JSON.stringify(memory.powerCreeps)}`);
  if (memory.creeps && Object.keys(memory.creeps).length) problems.push(`Memory.creeps ${JSON.stringify(memory.creeps)}`);
  // The summary.
  const summary = commandResults(world, SUMMARY).at(-1) ?? '';
  const parts = [
    `rustedscreep operators at tick ${T0 + last}: on, levels spent`,
    '| GPL 3, 0 level(s) free',
    `| power spawn rooms: ${ROOM}`,
    `| ${name}: `,
    'level 2, PWR_GENERATE_OPS 1, PWR_OPERATE_EXTENSION 1',
    `; at ${ROOM} `,
    'renews 1',
  ];
  for (const p of parts) if (!summary.includes(p)) problems.push(`the summary lacks "${p}": ${summary}`);
  if (problems.length) throw new Error(`operator-sim:\n  ${problems.slice(0, 25).join('\n  ')}${problems.length > 25 ? `\n  ... ${problems.length - 25} more` : ''}`);
  return {
    ticks: world.ticksRun, byMethod, accountLoops: accountLoops.length, created: firstOp, spawned: spawns[0]?.offset,
    enabled: enables[0]?.offset, renewed: renews[0]?.offset, lowFrom: from, fills: (state.fills ?? []).map((f) => f.sent), summary,
  };
}

if (isMain(import.meta.url)) {
  try {
    const r = operatorSim(process.argv[2]);
    console.log(`operator-sim ok: ${r.ticks} ticks; ${r.accountLoops} account read loops; created at ${r.created}, spawned at ${r.spawned}, ` +
      `enabled at ${r.enabled}, renewed at ${r.renewed} (bucket ${LOW} from ${r.lowFrom}); fills ${JSON.stringify(r.fills)}; calls ${JSON.stringify(r.byMethod)} | ${r.summary}`);
  } catch (e) {
    fail(e.message);
  }
}
