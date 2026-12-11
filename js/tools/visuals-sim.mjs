// The debug overlays in the sandbox (ROADMAP P12, rustedscreep-wasm's `visuals` feature). It builds the `visuals`
// variant under target/ (the build also runs the plain smoke test on it) and runs a duo's sortie as offense-sim's run F
// does: an attacker `aW1N1W2N1-1` and a healer `bW1N1W2N1-2` stand in W2N1, Bob's room, next to an armed tower under a
// rampart, with `offense.enabled` and `offense.min_level` 1 in the record. The sandbox's console models
// `console.addVisual` as the engine does (V615, V616). It checks:
// 1. no drawing on the global's first loop (no Optional work then) nor on the next, the loop the config record loads
//    on (the overlay waits for the record's overrides to be in force at a tick's start), and from then on at most one
//    `addVisual` a room a tick, only for W2N1, the one room a member stands in;
// 2. each call's text: one JSON object a line, every line ending in a newline, with the engine's shape keys (V619);
// 3. on the loops the squad strikes: the attacker's red circle and the healer's green one on their tiles, the label
//    `W1N1 > W2N1: breach` above the attacker, the struck rampart's square on the tower's tile with its kind, and the
//    attacker's strike line to it; and the combat log's line `strikes the rampart at (25, 25)`;
// 4. with `visuals.enabled=false` in the record: no call at all (the record loads before the first Optional loop).
// Every run: no fault, error or trap line, no halt, one global.
// npm run check runs it (row 37); standalone: node js/tools/visuals-sim.mjs.
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { build } from './build.mjs';
import { ROOT, fail, isMain } from './lib/common.mjs';
import { findFiltered, makeStore, packPos, sceneAt } from './lib/world.mjs';
import { CONFIG_SEGMENT, ENGINE_CONSTANTS, configRecord, simulate } from './smoke.mjs';

const C = Object.fromEntries(ENGINE_CONSTANTS.map(([name, json]) => [name, JSON.parse(json)]));
const ROOM = 'W1N1';
const TARGET = 'W2N1';
const BOB = 'Bob';
const ATTACKER = `a${ROOM}${TARGET}-1`;
const HEALER = `b${ROOM}${TARGET}-2`;
const TICKS = 10;
const LIMIT = 100;
const CONFIG = ['offense.enabled=true', 'offense.min_level=1'];
const IDS = {
  attacker: '5bbcaa9099f9b0a0f7f4e001', healer: '5bbcaa9099f9b0a0f7f4e002', controller: '5bbcaa9099f9b0a0f7f4e010',
  spawn: '5bbcaa9099f9b0a0f7f4e011', rampart: '5bbcaa9099f9b0a0f7f4e012', tower: '5bbcaa9099f9b0a0f7f4e013',
};
/** The tower and the rampart over it, the attacker next to them, and the healer behind it. */
const TOWER = { x: 25, y: 25 };
const AT_ATTACKER = { x: 25, y: 24 };
const AT_HEALER = { x: 25, y: 23 };
/** The shape keys the engine writes (rooms.js at a90d26f, V619). */
const SHAPE_KEYS = {
  c: ['t', 'x', 'y', 's'], l: ['t', 'x1', 'y1', 'x2', 'y2', 's'], r: ['t', 'x', 'y', 'w', 'h', 's'],
  p: ['t', 'points', 's'], t: ['t', 'text', 'x', 'y', 's'],
};

const pos = (room, x, y) => ({ x, y, roomName: room, __packedPos: packPos(room, x, y) });

/** A member as the engine shows it, its calls answered OK. */
function member(id, name, at, parts, hits) {
  const body = parts.map((type) => ({ type, hits: 100 }));
  const c = {
    id, name, my: true, spawning: false, owner: { username: 'bot' }, pos: pos(TARGET, at.x, at.y), fatigue: 0,
    body, hits, hitsMax: 100 * body.length, ticksToLive: 1000,
  };
  for (const m of ['move', 'heal', 'rangedHeal', 'attack', 'say']) c[m] = () => C.OK;
  return c;
}

/** Bob's room: an armed tower under a rampart, a spawn, the controller. */
function bobRoom() {
  const bob = { username: BOB };
  const controller = {
    id: IDS.controller, structureType: 'controller', my: false, level: 3, owner: bob, pos: pos(TARGET, 10, 10),
    safeMode: undefined, reservation: undefined,
  };
  const spawn = { id: IDS.spawn, structureType: 'spawn', my: false, owner: bob, pos: pos(TARGET, 35, 35), hits: 5000, hitsMax: 5000 };
  const rampart = {
    id: IDS.rampart, structureType: 'rampart', my: false, owner: bob, pos: pos(TARGET, TOWER.x, TOWER.y), hits: 10000,
    hitsMax: 10000, isPublic: false,
  };
  const tower = {
    id: IDS.tower, structureType: 'tower', my: false, owner: bob, pos: pos(TARGET, TOWER.x, TOWER.y), hits: 3000,
    hitsMax: 3000, store: makeStore({ energy: 500 }, { resourceCapacity: { energy: C.TOWER_CAPACITY } }),
  };
  const all = [controller, spawn, rampart, tower];
  const byId = Object.fromEntries(all.map((o) => [o.id, o]));
  const room = {
    name: TARGET, controller, energyAvailable: 0, energyCapacityAvailable: 0,
    find: (type, opts) => (type === C.FIND_HOSTILE_STRUCTURES || type === C.FIND_STRUCTURES ? findFiltered(all, opts) : []),
    getTerrain: () => ({ getRawBuffer: () => new Uint8Array(2500) }),
  };
  return { room, byId };
}

function run(dist, config) {
  return simulate(dist, {
    ticks: TICKS,
    setup: (_context, w) => {
      w.segments[CONFIG_SEGMENT] ??= configRecord(config);
    },
    cpuExtra: () => ({ limit: LIMIT, tickLimit: 500 }),
    scene: (offset) => {
      const scene = sceneAt(offset);
      delete scene.rooms[TARGET];
      const { room, byId } = bobRoom();
      scene.rooms[TARGET] = room;
      scene.getObjectById = (id) => byId[id] ?? null;
      for (const c of [
        member(IDS.attacker, ATTACKER, AT_ATTACKER, [C.ATTACK, C.ATTACK, C.ATTACK, C.MOVE, C.MOVE, C.MOVE], 500),
        member(IDS.healer, HEALER, AT_HEALER, [C.HEAL, C.HEAL, C.MOVE, C.MOVE], 400),
      ]) scene.creeps[c.name] = c;
      return scene;
    },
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

export function visualsSim() {
  const dist = join(ROOT, 'target', 'visuals');
  build({ features: ['visuals'], dist });

  // ---- Run A: drawn ----
  const a = run(dist, CONFIG);
  // 1. The first loop (offset 1, after the split boot) and the record's loop draw nothing; later, one call a room a
  //    tick, W2N1 only.
  assert.deepEqual(a.visualCalls.filter(([o]) => o <= 2), [], 'run A: a drawing before the record was in force');
  assert(a.visualCalls.length >= 1, 'run A: nothing drawn');
  const perTick = new Map();
  for (const [o, room] of a.visualCalls) {
    assert.equal(room, TARGET, `run A: a drawing in ${room}`);
    perTick.set(o, (perTick.get(o) ?? 0) + 1);
  }
  assert([...perTick.values()].every((n) => n === 1), `run A: calls a tick ${JSON.stringify([...perTick])}`);
  // 2. Each text: whole JSON lines with the engine's keys.
  const shapes = (text) => {
    assert(text.endsWith('\n'), 'run A: a text without its last newline');
    return text.slice(0, -1).split('\n').map((line) => {
      const o = JSON.parse(line);
      assert.deepEqual(Object.keys(o), SHAPE_KEYS[o.t] ?? [], `run A: keys of ${line}`);
      return o;
    });
  };
  const drawn = a.visuals.map((v) => (v[TARGET] ? shapes(v[TARGET]) : []));
  // 3. A tick that strikes: both members, the label, the struck rampart's square and kind, and the strike line.
  const striking = drawn.find((list) => list.some((o) => o.t === 'l'));
  assert(striking, `run A: no strike drawn: ${JSON.stringify(drawn.filter((l) => l.length).at(-1))}`);
  const circleAt = (p) => striking.find((o) => o.t === 'c' && o.x === p.x && o.y === p.y);
  assert.equal(circleAt(AT_ATTACKER)?.s?.fill, '#ff4444', 'run A: the attacker\'s circle');
  assert.equal(circleAt(AT_HEALER)?.s?.fill, '#44dd66', 'run A: the healer\'s circle');
  const label = striking.find((o) => o.t === 't' && o.text === `${ROOM} > ${TARGET}: breach`);
  assert(label && label.x === AT_ATTACKER.x && label.y === AT_ATTACKER.y - 0.8, `run A: the label ${JSON.stringify(label)}`);
  const square = striking.find((o) => o.t === 'r');
  assert.deepEqual([square?.x, square?.y, square?.w, square?.h], [TOWER.x - 0.5, TOWER.y - 0.5, 1, 1], 'run A: the strike\'s square');
  assert(striking.some((o) => o.t === 't' && o.text === 'rampart' && o.x === TOWER.x), 'run A: the strike\'s kind');
  const line = striking.find((o) => o.t === 'l');
  assert.deepEqual([line.x1, line.y1, line.x2, line.y2], [AT_ATTACKER.x, AT_ATTACKER.y, TOWER.x, TOWER.y], 'run A: the strike line');
  // The combat log's line for the strike, once.
  const strikes = ownLines(a).filter((l) => l.includes(' strikes the '));
  assert.deepEqual(strikes, [`rustedscreep offense: the sortie of ${ROOM} at ${TARGET} strikes the rampart at (${TOWER.x}, ${TOWER.y})`], 'run A: the strike\'s line');
  checkClean(a, 'run A');

  // ---- Run B: `visuals.enabled=false` in the record ----
  const b = run(dist, [...CONFIG, 'visuals.enabled=false']);
  // The record loads on the loop after the boot (its segment is requested on the boot loop, V41), before the first
  // Optional loop; nothing is drawn.
  assert(ownLines(b).some((l) => l.startsWith('rustedscreep config:') && l.includes('visuals.enabled=false')), `run B: the record's line: ${JSON.stringify(b.logs.slice(0, 12))}`);
  assert.deepEqual(b.visualCalls, [], 'run B: drawings with visuals off');
  checkClean(b, 'run B');
  return { calls: a.visualCalls.length, shapes: striking.length };
}

if (isMain(import.meta.url)) {
  try {
    const r = visualsSim();
    console.log(`visuals-sim ok: run A ${r.calls} drawings (${r.shapes} shapes on a striking tick), run B none with visuals off`);
  } catch (e) {
    fail(`visuals test failed: ${e.message}`);
  }
}
