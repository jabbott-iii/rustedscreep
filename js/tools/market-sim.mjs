// P9.5 end-to-end test of the release wasm against the market API in V447–V454.
import assert from 'node:assert/strict';
import { join } from 'node:path';
import { ROOT } from './lib/common.mjs';
import { CONFIG_SEGMENT, ENGINE_CONSTANTS, commandResults, configRecord, simulate } from './smoke.mjs';
import { CONFIG_LINES, makeWorld, sceneFor } from './terminal-sim.mjs';

const C = Object.fromEntries(ENGINE_CONSTANTS.map(([name, json]) => [name, JSON.parse(json)]));
const HOME = 'W1N1';
const REMOTE = 'W3N1';
const LEVEL = Number(Object.keys(C.CONTROLLER_STRUCTURES.terminal).find((l) => C.CONTROLLER_STRUCTURES.terminal[l] > 0));
const SCAN = C.TERMINAL_COOLDOWN;
const START = 50000000;
// H is the first base mineral. The next slot for it is the start of a 14-slot cycle.
const FIRST = SCAN * 14 - START % (SCAN * 14);
const SELL = FIRST + SCAN;
const STANDING = FIRST + 2 * SCAN;
const LOW_BUCKET = FIRST + 4 * SCAN;
const FAILED_FEE = FIRST + 6 * SCAN;
const REFUSED = FIRST + 8 * SCAN;
const FAILED_TERMINAL = FIRST + 10 * SCAN;
const FLOOR = 1000;
const KEEP = 30000;
const ENERGY_KEEP = 1000;
const VOLUME = 1000;
const PRICE = 1.25;
const AFFORDABLE = 150;
const H = C.RESOURCE_HYDROGEN;
const L = C.RESOURCE_LEMERGIUM;
const K = C.RESOURCE_KEANIUM;
const BUY_ORDER = C.ORDER_BUY;
const SCALE = 30; // TERMINAL_SEND_COST_SCALE, V432.
const SELL_ORDER = C.ORDER_SELL;

function run(enabled) {
  const world = makeWorld([{ name: HOME, level: LEVEL, spawn: true, store: { energy: 3000 } }]);
  const terminal = world.rooms[0].terminal;
  const config = [
    ...CONFIG_LINES,
    `market.enabled=${enabled}`,
    `market.scan_ticks=${SCAN}`,
    'market.scan_orders=4',
    `market.max_amount=${VOLUME}`,
    `market.credit_floor=${FLOOR}`,
    `market.sell_keep=${KEEP}`,
    `market.energy_keep=${ENERGY_KEEP}`,
  ];
  let credits = FLOOR + AFFORDABLE * PRICE;
  const accesses = [];
  const books = [];
  const deals = [];
  const fills = [];
  const costCalls = [];
  let pending;
  const quote = (id, resourceType, type, price, roomName = REMOTE) => ({
    id, resourceType, type, price, roomName, amount: 2 * VOLUME, remainingAmount: 3 * VOLUME,
  });
  const publicBook = (offset) => {
    if (offset === FIRST) {
      const rows = [
        quote('over-buy-ceiling', H, SELL_ORDER, 2.001),
        quote('own-room', H, SELL_ORDER, 0.01, HOME),
        quote('buy', H, SELL_ORDER, PRICE),
        quote('sub-milli-price', H, SELL_ORDER, 0.0311),
        quote('beyond-scan-cap', H, SELL_ORDER, 0.01),
      ];
      const start = Math.floor((START + FIRST) / (14 * SCAN)) * 4 % rows.length;
      return rows.map((_, i) => rows[(i + rows.length - start) % rows.length]);
    }
    if (offset === SELL) return [
      quote('under-sell-floor', H, BUY_ORDER, 0.099),
      quote('sell', H, BUY_ORDER, 1),
    ];
    if (offset === FAILED_FEE) return [quote('fee-fault', L, SELL_ORDER, 1)];
    if (offset === REFUSED) return [quote('refused', K, SELL_ORDER, 1)];
    return [];
  };

  const exactFee = (amount) => Math.ceil(amount * (1 - Math.exp(-2 / SCALE)));
  const result = simulate(join(ROOT, 'dist'), {
    ticks: FAILED_TERMINAL + 4,
    bucket: (o) => o === LOW_BUCKET ? 1000 : 10000,
    setup: (_context, w) => { w.segments[CONFIG_SEGMENT] ??= configRecord(config); },
    scene: (offset) => {
      if (offset === SELL) terminal.store[H] = KEEP + 2 * VOLUME;
      const orders = publicBook(offset);
      const scene = sceneFor(world, offset);
      if (offset === FAILED_TERMINAL) {
        Object.defineProperty(scene.structures[terminal.id], 'cooldown', {
          get() { throw new Error('test terminal getter error'); },
        });
      }
      Object.defineProperty(scene, 'market', { enumerable: true, value: {
        get orders() {
          accesses.push(offset);
          return offset === STANDING ? { standing: { type: BUY_ORDER } } : {};
        },
        get credits() { return credits; },
        getAllOrders(filter) {
          books.push([offset, { ...filter }]);
          return orders;
        },
        calcTransactionCost(amount, from, to) {
          assert.deepEqual([from, to], [HOME, REMOTE]);
          costCalls.push(offset);
          if (offset === FAILED_FEE) throw new Error('test error');
          return exactFee(amount);
        },
        deal(id, amount, room) {
          deals.push([offset, id, amount, room]);
          const order = orders.find((o) => o.id === id);
          assert(order && room === HOME && amount > 0 && amount <= VOLUME);
          const selling = order.type === BUY_ORDER;
          const fee = exactFee(amount);
          assert(terminal.cooldownTime <= offset && terminal.store.energy - fee >= ENERGY_KEEP);
          if (offset === REFUSED) return C.ERR_TIRED;
          pending = () => {
            const stock = terminal.store[order.resourceType] ?? 0;
            terminal.store[order.resourceType] = stock + (selling ? -amount : amount);
            terminal.store.energy -= fee;
            terminal.cooldownTime = offset + C.TERMINAL_COOLDOWN;
            credits += (selling ? 1 : -1) * amount * order.price;
            assert(credits >= FLOOR);
            fills.push({ credits, stock: terminal.store[order.resourceType] });
          };
          return C.OK;
        },
      } });
      return scene;
    },
    command: (w) => {
      pending?.();
      pending = undefined;
      return w.ticksRun === FAILED_TERMINAL + 3 ? 'rustedscreep.market()' : null;
    },
  });

  assert.equal(result.halts, 0);
  assert.equal(result.globals, 1);
  const [summary] = commandResults(result, 'rustedscreep.market()');
  if (!enabled) {
    assert.equal(accesses.length + books.length + costCalls.length + deals.length, 0);
    assert.match(summary, /off \| scans 0, queued 0, refused 0/);
    return;
  }
  assert.deepEqual(deals, [
    [FIRST, 'buy', AFFORDABLE, HOME],
    [SELL, 'sell', VOLUME, HOME],
    [REFUSED, 'refused', VOLUME, HOME],
  ]);
  assert.deepEqual(fills, [
    { credits: FLOOR, stock: AFFORDABLE },
    { credits: FLOOR + VOLUME, stock: KEEP + VOLUME },
  ]);
  assert.deepEqual(books, [
    [FIRST, { resourceType: H, type: SELL_ORDER }],
    [SELL, { resourceType: H, type: BUY_ORDER }],
    [FAILED_FEE, { resourceType: L, type: SELL_ORDER }],
    [REFUSED, { resourceType: K, type: SELL_ORDER }],
  ]);
  assert(accesses.includes(STANDING) && !accesses.includes(LOW_BUCKET));
  assert.deepEqual(costCalls, [FIRST, SELL, FAILED_FEE, REFUSED]);
  assert.match(summary, /on \| scans 4, queued 2, refused 1/);
  assert(result.logs.some((line) => line.includes('invalid market transaction cost')));
  assert(result.logs.some((line) => line.includes('market property read failed')));
  assert(!accesses.includes(FAILED_TERMINAL));
}

function internal_send_has_priority() {
  const receiver = 'W1N2';
  const mineralKeep = C.LAB_MINERAL_CAPACITY;
  const state = makeWorld([
    { name: HOME, level: LEVEL, spawn: true, store: { [H]: 2 * mineralKeep, energy: 3000 } },
    { name: receiver, level: LEVEL, store: { energy: 3000 } },
  ]);
  const config = [...CONFIG_LINES, 'market.enabled=true', `market.scan_ticks=${SCAN}`];
  const marketReads = [];
  simulate(join(ROOT, 'dist'), {
    ticks: FIRST + 1,
    setup: (_context, w) => { w.segments[CONFIG_SEGMENT] ??= configRecord(config); },
    scene: (offset) => {
      // A new member triggers a fresh balancing read on the due market tick.
      const rooms = offset >= FIRST - 1 ? state.rooms : state.rooms.slice(0, 1);
      return {
        ...sceneFor({ ...state, rooms }, offset),
        market: { get orders() { marketReads.push(offset); return {}; } },
      };
    },
  });
  assert(state.calls.some((call) => call.offset === FIRST && call.result === C.OK));
  assert(!marketReads.includes(FIRST));
}

/**
 * Commodity sales and the bank (ADR-048 amendment 2). The terminal holds reductant (a bar the factory makes) above the
 * smallest deal and battery below it, and no credits, so no mineral slot deals. Commodity slots fall half an interval
 * after the mineral slots (time % SCAN === SCAN / 2):
 * - C1: the history gives three days whose median is 2 credits, so the floor is `market.commodity_pct` (PCT) of it; of
 *   a bid just under the floor, one at it and one in the own room, the one at the floor is dealt, VOLUME units;
 * - C2: getHistory answers `{}` (V602), so no deal ("no price history");
 * - C3: the terminal holds less than `market.energy_keep`: the slot asks for the bank (a log line) and reads no book.
 * Earlier commodity slots find an empty book; getHistory is called only where a book has a buy order (C1, C2). `rustedscreep.market()` after each slot shows the note,
 * and after C3 the bank (the world has no hauled source, so no hauler takes it and no bank read follows).
 */
function commodities() {
  const R = C.RESOURCE_REDUCTANT;
  const B = C.RESOURCE_BATTERY;
  const MIN = 100; // MarketConfig::min_amount's default
  const PCT = 80; // MarketConfig::commodity_pct's default
  const HELD = 2 * VOLUME + MIN / 2;
  const world = makeWorld([{ name: HOME, level: LEVEL, spawn: true, store: { energy: 3000, [R]: HELD, [B]: MIN - 1 } }]);
  const terminal = world.rooms[0].terminal;
  const config = [
    ...CONFIG_LINES,
    'market.enabled=true',
    `market.scan_ticks=${SCAN}`,
    'market.scan_orders=4',
    `market.max_amount=${VOLUME}`,
    `market.energy_keep=${ENERGY_KEEP}`,
    `market.commodity_pct=${PCT}`,
  ];
  const C1 = 25;
  const C2 = C1 + SCAN;
  const C3 = C2 + SCAN;
  const LOW = ENERGY_KEEP - 100;
  const DAYS = [3, 1, 2];
  // The median day in milli-credits (MARKET_CREDIT_SCALE 1000, V447), and PCT of it rounded up.
  const median = 1000 * [...DAYS].sort((a, b) => a - b)[1];
  const floor = Math.ceil((median * PCT) / 100);
  const credits = (milli) => `${Math.floor(milli / 1000)}.${String(milli % 1000).padStart(3, '0')}`;
  const books = [];
  const histories = [];
  const deals = [];
  let pending;
  const bid = (id, price, roomName = REMOTE) => ({ id, resourceType: R, type: BUY_ORDER, price, roomName, amount: 2 * VOLUME, remainingAmount: 2 * VOLUME });
  const book = (offset) => (offset === C1 || offset === C2
    ? [bid('under-floor', (floor - 1) / 1000), bid('at-floor', floor / 1000), bid('own-room', 2 * floor / 1000, HOME)]
    : []);
  const exactFee = (amount) => Math.ceil(amount * (1 - Math.exp(-2 / SCALE)));
  const result = simulate(join(ROOT, 'dist'), {
    ticks: C3 + 8,
    setup: (_context, w) => { w.segments[CONFIG_SEGMENT] ??= configRecord(config); },
    scene: (offset) => {
      if (offset === C3) terminal.store.energy = LOW;
      const orders = book(offset);
      const scene = sceneFor(world, offset);
      Object.defineProperty(scene, 'market', { enumerable: true, value: {
        get orders() { return {}; },
        get credits() { return 0; },
        getAllOrders(filter) {
          books.push([offset, { ...filter }]);
          return orders;
        },
        getHistory(resource) {
          histories.push([offset, resource]);
          return offset === C1 ? DAYS.map((avgPrice) => ({ resourceType: resource, date: '2026-12-01', transactions: 1, volume: 1, avgPrice, stddevPrice: 0 })) : {};
        },
        calcTransactionCost(amount, from, to) {
          assert.deepEqual([from, to], [HOME, REMOTE]);
          return exactFee(amount);
        },
        deal(id, amount, room) {
          deals.push([offset, id, amount, room]);
          const order = orders.find((o) => o.id === id);
          assert(order && room === HOME);
          pending = () => {
            terminal.store[R] -= amount;
            terminal.store.energy -= exactFee(amount);
            terminal.cooldownTime = offset + C.TERMINAL_COOLDOWN;
          };
          return C.OK;
        },
      } });
      return scene;
    },
    command: (w) => {
      pending?.();
      pending = undefined;
      return [C1 + 2, C2 + 2, C3 + 2].includes(w.ticksRun) ? 'rustedscreep.market()' : null;
    },
  });
  assert.equal(result.halts, 0);
  assert.equal(result.globals, 1);
  assert.deepEqual(deals, [[C1, 'at-floor', VOLUME, HOME]]);
  assert.equal(terminal.store[R], HELD - VOLUME);
  // Earlier commodity slots, once the record loaded, find an empty book and read no history.
  const early = books.filter(([o]) => o < C1);
  assert(early.every(([o]) => o % SCAN === SCAN / 2), JSON.stringify(early));
  assert.deepEqual(books.slice(early.length), [C1, C2].map((o) => [o, { resourceType: R, type: BUY_ORDER }]));
  assert.deepEqual(histories, [[C1, R], [C2, R]]);
  const bank = ENERGY_KEEP + VOLUME;
  assert(result.logs.includes(`rustedscreep market: ${HOME}'s terminal has ${LOW} energy for a trade; the haulers bring it to ${bank} while they can`),
    result.logs.filter((l) => l.startsWith('rustedscreep market')).join('\n'));
  assert(!result.logs.some((l) => /^rustedscreep (fault|incident)/.test(l)), result.logs.join('\n'));
  const summaries = commandResults(result, 'rustedscreep.market()');
  assert.equal(summaries.length, 3, summaries.join('\n'));
  const tick = (o) => START + o;
  assert(summaries[0].includes(`queued 1, refused 0, banks 0 since boot | commodities at tick ${tick(C1)}: ${R}, floor ${credits(floor)} (${PCT}% of the median day, ${credits(median)}, over ${DAYS.length} days), best bid ${credits(floor)}`), summaries[0]);
  assert(summaries[1].endsWith(`| commodities at tick ${tick(C2)}: ${R}, no price history`), summaries[1]);
  assert(summaries[2].includes(`banks 1 since boot | bank ${HOME}: ${LOW} of ${bank} energy, until tick ${tick(C3) + 2 * SCAN} | commodities at tick ${tick(C3)}: ${R}, the terminal is short of energy (${LOW} of ${bank})`), summaries[2]);
}

/**
 * The labs' need bought at any price (ADR-048 amendment 3). With the labs on, a terminal holding less of a base mineral
 * than `labs.batch_min` (NEED) buys what it lacks from the cheapest sell order of the whole book, however far above
 * `market.buy_max_milli` (2 credits) its price is. Every H order here is above it, and `market.scan_orders` is 2:
 * - N1, H's buy slot with no H held: the window of 2 would see only an order in the own room and the dearest one, so
 *   buying the cheapest, at index 0, shows the whole book was read; NEED units, the credits down by their price;
 * - N2, H's next buy slot, NEED held: the price limit holds again, so no deal from the same book.
 */
function needed() {
  const NEED = 10 * C.CARRY_CAPACITY; // LabsConfig::batch_min's default
  const DEAR = 50;
  const world = makeWorld([{ name: HOME, level: LEVEL, spawn: true, store: { energy: 3000 } }]);
  const terminal = world.rooms[0].terminal;
  const config = [
    // The record's first line for a key counts, so CONFIG_LINES's `labs.enabled=false` is left out.
    ...CONFIG_LINES.filter((line) => !line.startsWith('labs.enabled=')),
    'labs.enabled=true',
    'market.enabled=true',
    `market.scan_ticks=${SCAN}`,
    'market.scan_orders=2',
    `market.max_amount=${VOLUME}`,
    `market.credit_floor=${FLOOR}`,
    `market.energy_keep=${ENERGY_KEEP}`,
  ];
  const N1 = FIRST;
  const N2 = FIRST + 14 * SCAN;
  let credits = FLOOR + NEED * DEAR + 1;
  const books = [];
  const deals = [];
  let pending;
  const ask = (id, price, roomName = REMOTE) => ({ id, resourceType: H, type: SELL_ORDER, price, roomName, amount: 2 * VOLUME, remainingAmount: 2 * VOLUME });
  // The window starts at index 2 for N1's round and at 0 for N2's (`Slot::offset`).
  const rows = [ask('cheapest', DEAR), ask('dearer', DEAR + 30), ask('own-room', 0.5, HOME), ask('dearest', DEAR + 40)];
  const exactFee = (amount) => Math.ceil(amount * (1 - Math.exp(-2 / SCALE)));
  const result = simulate(join(ROOT, 'dist'), {
    ticks: N2 + 4,
    setup: (_context, w) => { w.segments[CONFIG_SEGMENT] ??= configRecord(config); },
    scene: (offset) => {
      const orders = offset === N1 || offset === N2 ? rows : [];
      const scene = sceneFor(world, offset);
      Object.defineProperty(scene, 'market', { enumerable: true, value: {
        get orders() { return {}; },
        get credits() { return credits; },
        getAllOrders(filter) {
          books.push([offset, { ...filter }]);
          return orders;
        },
        calcTransactionCost(amount, from, to) {
          assert.deepEqual([from, to], [HOME, REMOTE]);
          return exactFee(amount);
        },
        deal(id, amount, room) {
          deals.push([offset, id, amount, room]);
          const order = orders.find((o) => o.id === id);
          assert(order && room === HOME);
          pending = () => {
            terminal.store[H] = (terminal.store[H] ?? 0) + amount;
            terminal.store.energy -= exactFee(amount);
            terminal.cooldownTime = offset + C.TERMINAL_COOLDOWN;
            credits -= amount * order.price;
          };
          return C.OK;
        },
      } });
      return scene;
    },
    command: () => {
      pending?.();
      pending = undefined;
      return null;
    },
  });
  assert.equal(result.halts, 0);
  assert.equal(result.globals, 1);
  assert.deepEqual(deals, [[N1, 'cheapest', NEED, HOME]]);
  assert.equal(terminal.store[H], NEED);
  assert.equal(credits, FLOOR + 1);
  const hBooks = books.filter(([, f]) => f.resourceType === H);
  assert.deepEqual(hBooks, [N1, N2].map((o) => [o, { resourceType: H, type: SELL_ORDER }]));
  assert(result.logs.some((l) => l.includes(`Buy ${NEED} ${H} in ${HOME} at ${DEAR * 1000} milli-credits/unit, fee ${exactFee(NEED)} (queued)`)),
    result.logs.filter((l) => l.startsWith('rustedscreep market')).join('\n'));
  assert(!result.logs.some((l) => /^rustedscreep (fault|incident)/.test(l)), result.logs.join('\n'));
}

run(false);
run(true);
internal_send_has_priority();
commodities();
needed();
console.log('market-sim ok: buy to the credit floor, sell at the volume cap, gated scans and isolated refusals; a commodity sold at its history floor, none without history, the bank asked for; the labs\' need bought at any price from the whole book, the limit again once held');
