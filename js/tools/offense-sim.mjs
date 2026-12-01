// Offense budgets (P10.1, ADR-053) end to end in the Screeps-like sandbox (js/tools/smoke.mjs), with the plain build in
// dist/ (crates/rustedscreep-wasm/src/offense.rs over rustedscreep-core `offense::OffenseBudget`). The world is the smoke
// test's (js/tools/lib/world.mjs: W1N1 owned at RCL2, no source, so its upgraders' plan counts no yield). No offense job
// runs yet; the budget's tick reads only the snapshot, the scheduler's record, the threat assessment and the upgraders'
// plans, and `rustedscreep.offense()` shows it. The ledger's rules (the rolling creep life, the reset's window, grants)
// and the CPU share are tested natively (offense/budget_tests.rs, scheduler/slice.rs).
// Run A, the profile's values at the free tier's limit of 20: on the last loop the summary says offense is off, the CPU
// share is 25% of the limit (5.00), nothing spent, the launch cap 80% of it (16.00), the base load's mean warming with
// TICKS − 3 loops folded in (the loader compiles on the first tick and runs the first loop on the next, V99; a
// global's first loop is left out of the mean; and each loop folds in the one before), the bucket and its minimum, and
// W1N1 at RCL 2 with no yield, no share, no charge, and "no launch: offense off".
// Run B, `offense.enabled`, `offense.min_level` 1, `offense.cpu_mean_loops` MEAN and `offense.launch_cpu_pct` 100 in the
// record (segment 97), at a limit of LIMIT_B (the sandbox's clock is wall time, so a slow loop must not reach the launch
// cap): the summary says off on the loop before the record loads and on after it; on the last loop the share is 25% of
// LIMIT_B, the mean is a number, and the first refusal is "no yield counted" (the level, the threat, the bucket and the
// CPU pass).
// Run C, as B with `offense.min_level` 3: "no launch: RCL 2 below 3".
// Run D, as B with a melee raider in W1N1 on the last RAID loops: the threat assessment opens a threat, and the summary
// shows W1N1 with ", threat; no launch: a threat is open".
// Every run: no fault, error or trap line, no halt, one global.
// npm run check runs it (row 35); standalone: node js/tools/offense-sim.mjs [dir].
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { ROOT } from './lib/common.mjs';
import { IDS, findFiltered, FIND_HOSTILE_CREEPS, packPos, sceneAt } from './lib/world.mjs';
import { CONFIG_SEGMENT, ENGINE_CONSTANTS, commandResults, configRecord, simulate } from './smoke.mjs';

const C = Object.fromEntries(ENGINE_CONSTANTS.map(([name, json]) => [name, JSON.parse(json)]));
const DIR = process.argv[2] ?? join(ROOT, 'dist');
const ROOM = 'W1N1';
const SUMMARY = 'rustedscreep.offense()';
const BUCKET = 10000; // CPU_BUCKET_MAX, the smoke world's bucket.
/** OFFENSE_MMO (crates/rustedscreep-core/src/config.rs). */
const CPU_PCT = 25;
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
assert.equal(aLast, `${head(false, LIMIT_A, LAUNCH_PCT)}mean warming (${TICKS - 3} of ${MEAN_LOOPS} loops)${tail}${home('', 'offense off')}`, 'run A summary');
checkClean(a, 'run A');

// Run B: on in the record.
const B_CONFIG = ['offense.enabled=true', 'offense.min_level=1', 'offense.launch_cpu_pct=100', `offense.cpu_mean_loops=${MEAN}`];
const meanRe = /base load mean (\d+\.\d\d), /;
const b = run({ config: B_CONFIG, limit: LIMIT_B });
const bLines = commandResults(b, SUMMARY);
assert.equal(bLines.length, TICKS - 1, 'run B: one summary a tick after the first');
assert(bLines[0].startsWith('rustedscreep offense: off | '), `run B before the record loads: ${bLines[0]}`);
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

console.log(`offense-sim ok: run A off (mean warming), run B on (${bLast.match(meanRe)?.[1]} CPU mean, no yield), run C below its level, run D threat`);
