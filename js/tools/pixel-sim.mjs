// Pixels (P9.8, ADR-051) end to end in the Screeps-like sandbox (js/tools/smoke.mjs), with the plain build in dist/
// (crates/rustedscreep-wasm/src/pixels.rs over rustedscreep-core `scheduler::Pixels`). The world is the smoke test's
// (js/tools/lib/world.mjs: W1N1 owned at RCL2). `Game.cpu.generatePixel` records each call with the bucket of its
// tick. The bucket models the engine's (V37, V38): an accepted call takes PIXEL_CPU_COST at the tick's end, and the
// bucket gains RISE a tick up to CPU_BUCKET_MAX (the bot's use is folded into RISE; the sandbox's clock is wall time),
// with `tickLimit` at min(500, bucket + LIMIT) as the engine sets it. The CPU limit is LIMIT, 100 (a subscriber's
// share), not the free tier's 20: the bot holds a pixel whose tick has spent more than the limit less a margin
// (`Pixels::affordable`), and the sandbox's clock is wall time, so at 20 a slow loop on a loaded machine could move
// the call. That check is tested natively (scheduler/pixels_tests.rs).
// Run A, the default pixel settings with `defense.threat_end_ticks` at END:
// - no call on the first loop that runs the Optional tier (offset 2), whose config is the profile's until the
//   record loads in that loop; one call on the next loop, with a full bucket, and its "pixel accepted" line;
// - from the loop the bucket reads low: the waiver's start line, and `rustedscreep.scheduler()` shows Standard on
//   below its gate ("pixel waiver", capped at the limit less the reserve) with Optional off, on each loop until the
//   bucket reaches
//   `scheduler.standard_bucket_min`, where the waiver's end line says it refilled, and Standard is on with no waiver;
// - no call while the bucket is below CPU_BUCKET_MAX, nor while a dangerous hostile (ATTACK) stands in W1N1 or its
//   threat stays open (END loops after the last sight), though the bucket is full again: the next call is on the loop
//   the threat ends, and the summary counts the held loops;
// - every call with a bucket of at least `pixels.bucket_min` (the ROADMAP P9 gate's check, here);
// - `rustedscreep.pixels()`: the settings, the account's pixels (`Game.resources.pixel`), two accepted calls, the
//   last one's tick and bucket, the waiver running with its floor, and the threat's held loops;
// - no fault, error or trap line, and no halt (the spawn accepts the defenders the raider makes the defense order).
// Run B, `pixels.enabled=false` in the record: no call on any loop, a reset's first Optional loop included.
// Run C, no `generatePixel` (as on a private server, V36): no call, the summary says it is missing, no fault line.
// Run D, `pixels.settle_ticks` at SETTLE: an accepted call whose bucket does not drop gets its "did not drop" line
// SETTLE loops later, and the next call SETTLE loops after that; the game refuses it (ERR_NOT_ENOUGH_RESOURCES) with
// a "refused" line; the next call waits SETTLE loops more.
// Run E, a threat during a waiver (`defense.threat_end_ticks` at END, the bucket rising RISE_E a loop): the waiver
// starts on the drop, `rustedscreep.scheduler()` shows Standard off on the threat's loops (a raider on one loop, the
// threat open END loops), and the waiver on again after it until the bucket reaches the gate; the summary counts the
// waived and the suspended loops.
// Run F, `pixels.bucket_min` at 9000 on an account without the Pixelization upgrade (the game refuses any call below
// 10000), the bucket rising RISE_F a loop from START_F: one call, refused, with its "refused" line and the line that
// pixels now wait for a full bucket; no call below 10000 after it, though `settle_ticks` pass; the next on the loop
// the bucket is full, accepted; the summary says "full bucket only".
// npm run check runs it (row 34); standalone: node js/tools/pixel-sim.mjs [dir].
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { ROOT } from './lib/common.mjs';
import { IDS, findFiltered, FIND_HOSTILE_CREEPS, packPos, sceneAt } from './lib/world.mjs';
import { CONFIG_SEGMENT, ENGINE_CONSTANTS, commandResults, configRecord, simulate } from './smoke.mjs';

const C = Object.fromEntries(ENGINE_CONSTANTS.map(([name, json]) => [name, JSON.parse(json)]));
const BUCKET_MAX = 10000; // CPU_BUCKET_MAX, the driver's (V37); not in the engine's constants.
const GATE = 2000; // SCHEDULER_MMO.standard_bucket_min (crates/rustedscreep-core/src/config.rs).
const RESERVE_PCT = 10; // SCHEDULER_MMO.tick_reserve_pct.
const LIMIT = 100;
// Standard's cap under a waiver: the limit less the reserve (`Budget::compute_with`), within the ceiling.
const WAIVED_CAP = (LIMIT * (100 - RESERVE_PCT) / 100).toFixed(1);
const BUCKET_MIN = BUCKET_MAX; // PIXELS_MMO.bucket_min.
const RISE = 400;
const END = 3;
const SETTLE = 4;
const ROOM = 'W1N1';
const START = 50000000;
const PIXELS = 7;
const DIR = process.argv[2] ?? join(ROOT, 'dist');

// Run A's loops. The first loop with the overrides in force is offset 3; the drop shows on the next loop, where the
// bucket reads RISE, and RISE more each loop after: REFILL is the first loop at the gate, FULL the first at the top.
const CALL1 = 3;
const DROP1 = CALL1 + 1;
const REFILL = DROP1 + Math.ceil(GATE / RISE) - 1;
const FULL = DROP1 + BUCKET_MAX / RISE - 1;
const HOSTILE_FROM = FULL - 2;
const CALL2 = FULL + END;
const DROP2 = CALL2 + 1;
const TICKS_A = DROP2 + 2;

const SCHEDULER = 'rustedscreep.scheduler()';
const SUMMARY = 'rustedscreep.pixels()';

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

/**
 * One sandbox run. `answer(n, bucket)` is the n-th call's return (OK by default) and `charge(n)` whether it takes the
 * bucket; `withPixel` false leaves `generatePixel` out of Game.cpu. The bucket starts at `start` and gains `rise` a loop.
 */
function run({ ticks, config, hostileFrom = null, hostileTo = null, withPixel = true, answer = () => C.OK,
  charge = () => true, command = () => null, start = BUCKET_MAX, rise = RISE }) {
  const calls = [];
  let bucket = start;
  let charged = 0;
  let pixels = PIXELS;
  const world = simulate(DIR, {
    ticks,
    bucket: () => bucket,
    setup: (_context, w) => { w.segments[CONFIG_SEGMENT] ??= configRecord(config); },
    cpuExtra: (offset) => ({
      limit: LIMIT,
      tickLimit: Math.min(500, bucket + LIMIT),
      ...(withPixel ? {
        generatePixel() {
        const n = calls.length;
        calls.push([offset, bucket]);
        const r = answer(n, bucket);
        if (r === C.OK && charge(n)) charged = C.PIXEL_CPU_COST;
        return r;
        },
      } : {}),
    }),
    scene: (offset) => {
      // The tick before this one ends: the engine's refill and the pixel's charge (V37, V38).
      if (offset > 0) {
        if (charged > 0) pixels += 1;
        bucket = Math.min(BUCKET_MAX, bucket - charged + rise);
        charged = 0;
      }
      const scene = sceneAt(offset);
      scene.resources = { [C.PIXEL]: pixels };
      if (hostileFrom !== null && offset >= hostileFrom && offset <= hostileTo) {
        const room = scene.rooms[ROOM];
        const base = room.find;
        const hostiles = [raider()];
        room.find = (type, opts) => (type === FIND_HOSTILE_CREEPS ? findFiltered(hostiles, opts) : base(type, opts));
        // The raider makes the defense order defenders (P7.5): accepted, and not modeled in this run.
        scene.structures[IDS.spawn].spawnCreep = () => C.OK;
      }
      return scene;
    },
    command: (w) => command(w.ticksRun),
  });
  return { world, calls };
}

/** The bot's and the loader's own lines: the log less the console commands and their results. */
const ownLines = (world) => world.logs.filter((l, i) => !l.startsWith('> ') && !(i > 0 && world.logs[i - 1].startsWith('> ')));

function checkClean(world, label) {
  const bad = ownLines(world).filter((l) => l.includes('fault') || l.includes('[error]') || l.includes('trapped') || l.includes('incident'));
  assert.deepEqual(bad, [], `${label}: fault, error or trap lines`);
  assert.equal(world.halts, 0, `${label}: halts`);
}

const linesOf = (world, prefix) => ownLines(world).filter((l) => l.startsWith(prefix));
const tick = (offset) => START + offset;

// Run A: the scheduler's line on each loop, and the summary on the last.
const a = run({
  ticks: TICKS_A,
  config: [`defense.threat_end_ticks=${END}`],
  hostileFrom: HOSTILE_FROM,
  hostileTo: FULL,
  command: (offset) => (offset === TICKS_A - 1 ? SUMMARY : offset >= 1 ? SCHEDULER : null),
});
const aSummary = commandResults(a.world, SUMMARY);
assert.deepEqual(a.calls, [[CALL1, BUCKET_MAX], [CALL2, BUCKET_MAX]], 'run A calls');
assert(a.calls.every(([, b]) => b >= BUCKET_MIN), 'every call at or above pixels.bucket_min');
assert.deepEqual(linesOf(a.world, 'rustedscreep pixels:'), [
  `rustedscreep pixels: pixel accepted at tick ${tick(CALL1)} (bucket ${BUCKET_MAX})`,
  `rustedscreep pixels: Standard runs below its bucket gate from tick ${tick(DROP1)} (bucket ${RISE}, gate ${GATE})`,
  `rustedscreep pixels: the Standard waiver from tick ${tick(DROP1)} ends at tick ${tick(REFILL)}: bucket ${RISE * (REFILL - DROP1 + 1)}, refilled to the gate`,
  `rustedscreep pixels: pixel accepted at tick ${tick(CALL2)} (bucket ${BUCKET_MAX})`,
  `rustedscreep pixels: Standard runs below its bucket gate from tick ${tick(DROP2)} (bucket ${RISE}, gate ${GATE})`,
], 'run A pixel lines');
const scheduler = commandResults(a.world, SCHEDULER);
assert.equal(scheduler.length, TICKS_A - 2, 'one scheduler line a loop but the last');
scheduler.forEach((line, i) => {
  const offset = i + 1;
  const b = line.match(/bucket (\d+) \|/)?.[1];
  const waived = (offset >= DROP1 && offset < REFILL) || offset >= DROP2;
  assert(!line.includes('standard off'), `offset ${offset}: Standard off: ${line}`);
  assert.equal(line.includes('pixel waiver'), waived, `offset ${offset} (bucket ${b}): ${line}`);
  if (waived) {
    assert(Number(b) < GATE, `offset ${offset}: waiver at bucket ${b}`);
    assert(line.includes(`standard on (cap ${WAIVED_CAP}, pixel waiver); optional off (bucket below minimum)`), `offset ${offset}: ${line}`);
  }
});
assert.equal(aSummary.length, 1, 'run A summary');
const holds = END;
const waivedTicks = REFILL - DROP1 + (TICKS_A - DROP2);
assert.equal(aSummary[0], `rustedscreep pixels: on, bucket at least ${BUCKET_MIN}, settle 10 ticks | bucket ${RISE * (TICKS_A - DROP2)} at tick ${tick(TICKS_A - 1)}, account pixels ${PIXELS + 2}`
  + ` | accepted 2, refused 0, no drop 0 since boot; last at tick ${tick(CALL2)} (bucket ${BUCKET_MAX})`
  + ` | waiver since tick ${tick(DROP2)}, floor ${RISE} (2 since boot, ${waivedTicks} ticks waived, 0 suspended for a threat) | held: threat ${holds} ticks, naive span 0 ticks, CPU 0 ticks`);
assert(linesOf(a.world, 'rustedscreep defense:').length > 0, 'the raider opened a threat');
checkClean(a.world, 'run A');

// Run B: off in the record.
const B_TICKS = 8;
const b = run({ ticks: B_TICKS, config: ['pixels.enabled=false'], command: (o) => (o === B_TICKS - 1 ? SUMMARY : null) });
assert.deepEqual(b.calls, [], 'run B calls');
assert(commandResults(b.world, SUMMARY)[0]?.startsWith(`rustedscreep pixels: off, bucket at least ${BUCKET_MIN}`), 'run B summary');
checkClean(b.world, 'run B');

// Run C: no generatePixel.
const C_TICKS = 6;
const c = run({ ticks: C_TICKS, config: [], withPixel: false, command: (o) => (o === C_TICKS - 1 ? SUMMARY : null) });
assert.deepEqual(c.calls, [], 'run C calls');
const cSummary = commandResults(c.world, SUMMARY)[0] ?? '';
assert(cSummary.includes(' | generatePixel missing | accepted 0, refused 0, no drop 0 since boot'), `run C summary: ${cSummary}`);
assert.deepEqual(linesOf(c.world, 'rustedscreep pixels:'), [], 'run C pixel lines (the missing call logs at debug)');
checkClean(c.world, 'run C');

// Run D: no drop, then a refusal.
const D_NO_DROP = CALL1 + SETTLE;
const D_CALLS = [CALL1, D_NO_DROP + SETTLE, D_NO_DROP + 2 * SETTLE];
const d = run({
  ticks: D_CALLS[2] + 1,
  config: [`pixels.settle_ticks=${SETTLE}`],
  answer: (n) => (n === 1 ? C.ERR_NOT_ENOUGH_RESOURCES : C.OK),
  charge: (n) => n !== 0,
});
assert.deepEqual(d.calls, D_CALLS.map((o) => [o, BUCKET_MAX]), 'run D calls');
assert.deepEqual(linesOf(d.world, 'rustedscreep pixels:'), [
  `rustedscreep pixels: pixel accepted at tick ${tick(D_CALLS[0])} (bucket ${BUCKET_MAX})`,
  `rustedscreep pixels: the bucket did not drop by tick ${tick(D_NO_DROP)} after the pixel at tick ${tick(D_CALLS[0])}`,
  `rustedscreep pixels: refused at tick ${tick(D_CALLS[1])}: not enough`,
  `rustedscreep pixels: pixel accepted at tick ${tick(D_CALLS[2])} (bucket ${BUCKET_MAX})`,
], 'run D pixel lines');
checkClean(d.world, 'run D');

// Run E: a threat during a waiver. The drop shows on DROP1 at RISE_E; the raider stands on one loop, and the threat
// stays open END loops from it; the bucket reaches the gate on REFILL_E.
const RISE_E = 200;
const HOSTILE_E = DROP1 + 1;
const THREAT_END_E = HOSTILE_E + END;
const REFILL_E = DROP1 + GATE / RISE_E - 1;
const TICKS_E = REFILL_E + 2;
const e = run({
  ticks: TICKS_E,
  config: [`defense.threat_end_ticks=${END}`],
  hostileFrom: HOSTILE_E,
  hostileTo: HOSTILE_E,
  rise: RISE_E,
  command: (offset) => (offset === TICKS_E - 1 ? SUMMARY : offset >= 1 ? SCHEDULER : null),
});
assert.deepEqual(e.calls, [[CALL1, BUCKET_MAX]], 'run E calls');
assert.deepEqual(linesOf(e.world, 'rustedscreep pixels:'), [
  `rustedscreep pixels: pixel accepted at tick ${tick(CALL1)} (bucket ${BUCKET_MAX})`,
  `rustedscreep pixels: Standard runs below its bucket gate from tick ${tick(DROP1)} (bucket ${RISE_E}, gate ${GATE})`,
  `rustedscreep pixels: the Standard waiver from tick ${tick(DROP1)} ends at tick ${tick(REFILL_E)}: bucket ${GATE}, refilled to the gate`,
], 'run E pixel lines');
commandResults(e.world, SCHEDULER).forEach((line, i) => {
  const offset = i + 1;
  const suspended = offset >= HOSTILE_E && offset < THREAT_END_E;
  const waived = offset >= DROP1 && offset < REFILL_E && !suspended;
  assert.equal(line.includes('pixel waiver'), waived, `run E offset ${offset}: ${line}`);
  assert.equal(line.includes('standard off (bucket below minimum)'), suspended, `run E offset ${offset}: ${line}`);
});
const eWaived = REFILL_E - DROP1 - END;
assert((commandResults(e.world, SUMMARY)[0] ?? '').includes(` | no waiver (1 since boot, ${eWaived} ticks waived, ${END} suspended for a threat)`),
  `run E summary: ${commandResults(e.world, SUMMARY)[0]}`);
checkClean(e.world, 'run E');

// Run F: the upgraded cost refused. The first call goes out on CALL1 at START_F + CALL1 × RISE_F; the bucket is full
// on FULL_F.
const START_F = 9500;
const RISE_F = 20;
const FULL_F = (BUCKET_MAX - START_F) / RISE_F;
const f = run({
  ticks: FULL_F + 2,
  config: ['pixels.bucket_min=9000', `pixels.settle_ticks=${SETTLE}`],
  start: START_F,
  rise: RISE_F,
  answer: (_n, bucket) => (bucket >= C.PIXEL_CPU_COST ? C.OK : C.ERR_NOT_ENOUGH_RESOURCES),
  command: (offset) => (offset === FULL_F + 1 ? SUMMARY : null),
});
const F_LOW = START_F + CALL1 * RISE_F;
assert(FULL_F > CALL1 + 2 * SETTLE, 'run F: settle_ticks pass below a full bucket');
assert.deepEqual(f.calls, [[CALL1, F_LOW], [FULL_F, BUCKET_MAX]], 'run F calls');
assert.deepEqual(linesOf(f.world, 'rustedscreep pixels:'), [
  `rustedscreep pixels: refused at tick ${tick(CALL1)}: not enough`,
  `rustedscreep pixels: no pixel at bucket ${F_LOW} at tick ${tick(CALL1)} (no Pixelization upgrade?); pixels wait for a full bucket in this global`,
  `rustedscreep pixels: pixel accepted at tick ${tick(FULL_F)} (bucket ${BUCKET_MAX})`,
  `rustedscreep pixels: Standard runs below its bucket gate from tick ${tick(FULL_F + 1)} (bucket ${RISE_F}, gate ${GATE})`,
], 'run F pixel lines');
assert((commandResults(f.world, SUMMARY)[0] ?? '').includes(' | full bucket only (the upgraded cost was refused) | accepted 1, refused 1,'),
  `run F summary: ${commandResults(f.world, SUMMARY)[0]}`);
checkClean(f.world, 'run F');

console.log(`pixel-sim ok: run A calls at ${a.calls.map(([o]) => o).join(', ')} (waiver ${DROP1}–${REFILL}, threat held ${holds} loops), `
  + `run B none (off), run C none (missing), run D calls at ${d.calls.map(([o]) => o).join(', ')}, `
  + `run E waiver suspended ${HOSTILE_E}–${THREAT_END_E - 1}, run F calls at ${f.calls.map(([o]) => o).join(', ')}`);
