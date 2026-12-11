//! P9.5 market boundary. Optional jobs sample terminal and market data and prepare at most one
//! deal. The act step issues it, then the game may fill all or part of the request (V449).
//!
//! ADR-048 amendment 2 adds the commodity slots ([`read_commodities`]: every own terminal's
//! store keys, one held commodity, and its floor from `Game.market.getHistory`, V601 to V605),
//! and the bank: a slot that finds something to trade in a terminal short of energy asks the
//! haulers to bring it some ([`Market::banks`], `rustedscreep_core::market::Banks`).
//!
//! ADR-048 amendment 3: a buy slot whose terminal holds less of its mineral than the labs need
//! (`rustedscreep_core::market::need_target`) reads the whole sell book instead of
//! `market.scan_orders` of it, and may buy what is missing at any price; a read the CPU budget
//! cuts short buys only within `market.buy_max_milli` (`rustedscreep_core::market::Best`).

use std::cmp::Reverse;
use std::fmt::Write as _;

use js_sys::{Array, JsString, Object, Reflect};
use rustedscreep_consts::extra::MARKET_CREDIT_SCALE;
use rustedscreep_core::{
    config::{Config, MarketConfig, SchedulerConfig},
    economy::Hauling,
    intents::{ActLog, IntentBuffer, Outcome, error_name},
    market::{
        Banks, Best, Deal, Quote, Side, Slot, Terminal, bank_target, commodity_terms,
        credit_balance, history_floor, history_milli, is_commodity, lot, milli, need_target,
        needed_lot, offer, pick_commodity, spendable, terminal_energy,
    },
    scheduler::{Clock, Fault, FaultRecord, Job, JobState, Scheduler, TickCpu, Tier},
    snapshot::{Controller, Snapshot, StructureHandle, balanced_resource, parse_room_name},
};
use screeps::{OrderType, Position, ResourceType, RoomName, StructureType};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

use crate::snapshot::JsWorld;

#[wasm_bindgen]
extern "C" {
    type MarketStore;

    #[wasm_bindgen(method, catch, js_name = getUsedCapacity)]
    fn used(this: &MarketStore, resource: ResourceType) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(method, catch, js_name = getFreeCapacity)]
    fn free(this: &MarketStore) -> Result<JsValue, JsValue>;

    type MarketApi;

    #[wasm_bindgen(method, catch, js_name = getAllOrders)]
    fn get_all_orders(this: &MarketApi, filter: &Object) -> Result<JsValue, JsValue>;

    /// `Game.market.getHistory(resourceType)` (V601 to V603): an array of the days' records, or
    /// `{}` for a resource with none.
    #[wasm_bindgen(method, catch, js_name = getHistory)]
    fn get_history(this: &MarketApi, resource: &JsValue) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(method, catch, js_name = calcTransactionCost)]
    fn transaction_cost(
        this: &MarketApi,
        amount: u32,
        from: &JsString,
        to: &JsString,
    ) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(method, catch)]
    fn deal(
        this: &MarketApi,
        id: &JsString,
        amount: u32,
        local: &JsString,
    ) -> Result<JsValue, JsValue>;
}

const MARKET: Job = Job {
    name: "market",
    tier: Tier::Optional,
};
const QUOTES: Job = Job {
    name: "market quotes",
    tier: Tier::Optional,
};

/// The most history records a commodity slot reads (one call each): the docs give 14 days
/// (V601), and the driver keeps whatever `market.stats` holds (V603), so this only bounds the
/// calls.
const HISTORY_MAX: u32 = 60;

struct Book {
    market: MarketApi,
    orders: Array,
    resource: JsValue,
    side: JsValue,
    terminal: Terminal,
    limit: u32,
    /// What a purchase may buy at any price (`market::needed_lot`); 0 for a sale.
    needed: u32,
    budget: u64,
    slot: Slot,
    /// The settings the deal goes through: the market's, or a commodity's
    /// (`market::commodity_terms`).
    terms: MarketConfig,
}

/// A terminal a mineral slot could trade from, with its structure row.
#[derive(Clone, Copy)]
struct Found {
    t: Terminal,
    limit: u32,
    /// What a purchase may buy at any price (`market::needed_lot`); 0 for a sale.
    needed: u32,
    row: usize,
}

/// A terminal a slot found something to trade in, with less energy than `market::bank_target`.
#[derive(Clone, Copy)]
struct Ask {
    room: RoomName,
    handle: StructureHandle,
    at: Position,
    energy: u32,
    free: u32,
}

/// A commodity a terminal holds enough of to sell, from a commodity slot's read.
#[derive(Clone, Copy)]
struct Held {
    row: usize,
    room: RoomName,
    /// The terminal's energy.
    energy: u32,
    kind: ResourceType,
    amount: u32,
}

/// Why the last commodity slot looked for no deal.
#[derive(Clone, Copy)]
enum Stop {
    NothingHeld,
    ShortOfEnergy,
    OwnOrders,
    NoBuyer,
    NoHistory,
}

impl Stop {
    fn as_str(self) -> &'static str {
        match self {
            Self::NothingHeld => "nothing held to sell",
            Self::ShortOfEnergy => "the terminal is short of energy",
            Self::OwnOrders => "own orders stand",
            Self::NoBuyer => "no buy order",
            Self::NoHistory => "no price history",
        }
    }
}

/// What the last commodity slot found, for `rustedscreep.market()`.
#[derive(Clone, Copy)]
struct Note {
    time: u32,
    kind: Option<ResourceType>,
    stop: Option<Stop>,
    /// The chosen terminal's energy.
    energy: u32,
    /// The floor, the median day and the days it came from (milli-credits).
    floor: Option<(u32, u64, usize)>,
    /// The highest bid seen in the book's window (milli-credits).
    best: Option<u32>,
}

#[derive(Clone)]
struct Candidate {
    id: JsString,
    remote: RoomName,
    deal: Deal,
}

struct Order {
    market: MarketApi,
    id: JsString,
    room: RoomName,
    slot: Slot,
    deal: Deal,
}

#[derive(Default)]
pub struct Market {
    probe: JobState,
    quotes: JobState,
    queued: Option<Order>,
    last_slot: Option<u32>,
    scanned: u32,
    accepted: u32,
    refused: u32,
    banks: Banks,
    /// Scratch for a commodity slot: what the terminals hold, and the history's days.
    held: Vec<Held>,
    days: Vec<u64>,
    note: Option<Note>,
}

impl Market {
    /// Runs after terminal balancing and all creep resource jobs to leave their intents priority.
    /// Waits until the config record has loaded (`overrides`, `Runtime::overrides_loaded`), so
    /// `market.enabled=false` in the record holds from a global's first loop on (ADR-048
    /// amendment 1: the market is on by default).
    #[allow(clippy::too_many_arguments)]
    pub fn work<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        snap: &Snapshot,
        js: &JsWorld,
        buffer: &IntentBuffer,
        terminal_send: bool,
        overrides: bool,
        cfg: &Config,
    ) {
        self.queued = None;
        let now = snap.tick.time;
        let mineral = Slot::at(now, &cfg.market);
        let round = Slot::commodity_round(now, &cfg.market);
        if mineral.is_none() && round.is_none() {
            return;
        }
        if !overrides
            || terminal_send
            || !tick.allows(Tier::Optional)
            || self.last_slot == Some(now)
            || !any_terminal(snap)
        {
            return;
        }

        let mut book = None;
        let mut ask = None;
        tick.run_units(&MARKET, &mut self.probe, 1, |_, _| {
            self.last_slot = Some(now);
            book = match (mineral, round) {
                (Some(slot), _) => read_book(slot, snap, js, buffer, cfg, &mut ask)?,
                (None, Some(round)) => read_commodities(
                    round,
                    snap,
                    js,
                    buffer,
                    cfg,
                    (&mut self.held, &mut self.days),
                    &mut self.note,
                    &mut ask,
                )?,
                (None, None) => None,
            };
            Ok(())
        });
        if let Some(a) = ask
            && self
                .banks
                .ask(a.room, a.handle, a.at, a.energy, a.free, now, &cfg.market)
        {
            log::info!(
                "rustedscreep market: {}'s terminal has {} energy for a trade; the haulers bring it to {} while they can",
                a.room,
                a.energy,
                bank_target(&cfg.market),
            );
        }
        let Some(book) = book else { return };
        self.scanned = self.scanned.saturating_add(1);
        let len = book.orders.length();
        // A purchase the labs need may go past the price limit, so it reads the whole book for
        // the cheapest order (ADR-048 amendment 3).
        let whole = book.needed > 0;
        let count = if whole {
            len
        } else {
            cfg.market.scan_orders.min(len)
        };
        if count == 0 {
            return;
        }
        let slot = book.slot;
        let start = if whole { 0 } else { slot.offset(len, count) };
        let mut best = Best::default();
        let mut bid = None;
        let mut read = 0u32;
        let mut queued = None;
        tick.run_units(&QUOTES, &mut self.quotes, count, |i, commit| {
            let index = ((u64::from(start) + u64::from(i)) % u64::from(len)) as u32;
            if let Some(candidate) = read_candidate(&book, index, snap, &mut bid, &best) {
                best.offer(candidate.deal, candidate, slot.side, &book.terms);
            }
            read += 1;
            // The read is complete: the fee check runs in its last unit, so a read that ends at
            // the Optional cap still makes its deal (the hot-path review).
            if read == count
                && let Some((_, candidate)) = core::mem::take(&mut best).take(true)
            {
                queued = check_fee(&book, candidate)?;
                if queued.is_some() {
                    commit.intents(1);
                }
            }
            Ok(())
        });
        if mineral.is_none()
            && let Some(note) = self.note.as_mut().filter(|n| n.time == now)
        {
            note.best = bid;
        }
        self.queued = queued;
        if read == count {
            return;
        }
        // A read the CPU budget cut short: only a deal within the price limit, since an order it
        // did not reach could be cheaper (ADR-048 amendment 3), checked in a unit of its own.
        let Some((_, candidate)) = best.take(false) else {
            return;
        };
        let mut selected = Some(candidate);
        tick.run_units(&MARKET, &mut self.probe, 1, |_, commit| {
            if let Some(candidate) = selected.take() {
                self.queued = check_fee(&book, candidate)?;
            }
            if self.queued.is_some() {
                commit.intents(1);
            }
            Ok(())
        });
    }

    pub fn issue(
        &mut self,
        now: u32,
        log: &mut ActLog,
        sched: &mut Scheduler,
        cfg: &SchedulerConfig,
    ) {
        let Some(order) = self.queued.take() else {
            return;
        };
        let outcome = match order
            .market
            .deal(&order.id, order.deal.amount, &order.room.into())
        {
            Ok(result) => Outcome::from_return(result.as_f64().unwrap_or(f64::NAN)),
            Err(_) => {
                sched.faults_mut().record(
                    FaultRecord {
                        time: now,
                        job: MARKET.name,
                        fault: Fault::new("market deal threw", 0),
                    },
                    cfg,
                );
                Outcome::Threw
            }
        };
        log.record_structure(outcome);
        let status = match outcome {
            Outcome::Ok => {
                self.accepted = self.accepted.saturating_add(1);
                "queued"
            }
            other => {
                self.refused = self.refused.saturating_add(1);
                match other {
                    Outcome::Failed(code) => error_name(code),
                    Outcome::Unknown => "unknown return",
                    _ => "threw",
                }
            }
        };
        log::info!(
            "rustedscreep market: tick {now} {:?} {} {} in {} at {} milli-credits/unit, fee {} ({status})",
            order.slot.side,
            order.deal.amount,
            order.slot.kind,
            order.room,
            order.deal.price_milli,
            order.deal.fee
        );
    }

    /// The market's bank for the haulers this tick (ADR-048 amendment 2,
    /// `rustedscreep_core::market::Banks::plan`), merged with the factory's and the terminals'
    /// banks before the hauling job. `standard`: the Standard tier runs this tick.
    pub fn banks(
        &mut self,
        snap: &Snapshot,
        hauling: &Hauling,
        standard: bool,
        cfg: &MarketConfig,
    ) -> &[(RoomName, StructureHandle, Position, u32)] {
        let hauled = |room: RoomName| {
            hauling.room_states().any(|(name, plan, _)| {
                name == room && plan.is_some_and(|p| p.sources.iter().any(|s| s.want > 0))
            })
        };
        self.banks.plan(
            snap.tick.time,
            |room| terminal_energy(snap, room),
            |handle| snap.structures.row_of(handle).is_some(),
            hauled,
            standard,
            cfg,
        )
    }

    /// Gives the next snapshot the bank's terminal to read for its energy alone. Call after
    /// `Factories::set_reads`' list is set.
    pub fn set_reads(&self, js: &mut JsWorld) {
        if let Some(room) = self.banks.read() {
            js.add_bank_read(room);
        }
    }

    pub fn summary(&self, cfg: &MarketConfig) -> String {
        let mut s = format!(
            "rustedscreep market: {} | scans {}, queued {}, refused {}, banks {} since boot",
            if cfg.enabled { "on" } else { "off" },
            self.scanned,
            self.accepted,
            self.refused,
            self.banks.started(),
        );
        if let Some(b) = self.banks.bank() {
            let _ = write!(
                s,
                " | bank {}: {} of {} energy, until tick {}",
                b.room,
                b.energy,
                bank_target(cfg),
                b.until
            );
        }
        if let Some(n) = self.note {
            let _ = write!(s, " | commodities at tick {}: ", n.time);
            if let Some(kind) = n.kind {
                let _ = write!(s, "{kind}");
            }
            if let Some((floor, median, days)) = n.floor {
                let _ = write!(
                    s,
                    ", floor {} ({}% of the median day, {}, over {} days)",
                    Credits(u64::from(floor)),
                    cfg.commodity_pct,
                    Credits(median),
                    days
                );
            }
            if let Some(best) = n.best {
                let _ = write!(s, ", best bid {}", Credits(u64::from(best)));
            }
            if let Some(stop) = n.stop {
                if n.kind.is_some() {
                    s.push_str(", ");
                }
                s.push_str(stop.as_str());
                if matches!(stop, Stop::ShortOfEnergy) {
                    let _ = write!(s, " ({} of {})", n.energy, bank_target(cfg));
                }
            }
        }
        s
    }
}

/// Milli-credits written as credits with three decimals.
///
/// Uses: `extra::MARKET_CREDIT_SCALE`.
struct Credits(u64);

impl core::fmt::Display for Credits {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let scale = u64::from(MARKET_CREDIT_SCALE.max(1));
        write!(f, "{}.{:03}", self.0 / scale, self.0 % scale)
    }
}

/// `Game.market`, unless the account has standing orders of its own: those can change stock
/// and credit balances when other players deal on them.
fn market_api() -> Result<Option<MarketApi>, Fault> {
    let game = get(&js_sys::global(), "Game")?;
    let api = get(&game, "market")?;
    if !api.is_object() {
        return Err(Fault::new("market is unavailable", 0));
    }
    let market = api.unchecked_into::<MarketApi>();
    let own = get(market.as_ref(), "orders")?;
    if !own.is_object() {
        return Err(Fault::new("missing own market orders", 0));
    }
    let standing = Reflect::own_keys(&own)
        .map_err(|_| Fault::new("cannot read own market orders", 0))?
        .length();
    Ok((standing == 0).then_some(market))
}

/// The bank's ask for terminal row `row`, which holds `energy` and has `free` room, when it holds
/// less than `market::bank_target` and has room for some (none for a full terminal, which would
/// open and close a bank on each slot, the hot-path review).
fn ask_for(snap: &Snapshot, row: usize, t: Terminal, cfg: &MarketConfig) -> Option<Ask> {
    (t.energy < bank_target(cfg) && t.free > 0).then_some(())?;
    Some(Ask {
        room: t.room,
        handle: *snap.structures.handles().get(row)?,
        at: *snap.structures.positions().get(row)?,
        energy: t.energy,
        free: t.free,
    })
}

fn read_book(
    slot: Slot,
    snap: &Snapshot,
    js: &JsWorld,
    buffer: &IntentBuffer,
    cfg: &Config,
    ask: &mut Option<Ask>,
) -> Result<Option<Book>, Fault> {
    let Some(Found {
        t: terminal,
        limit,
        needed,
        row,
    }) = find_terminal(slot, snap, js, buffer, cfg)?
    else {
        return Ok(None);
    };
    let Some(market) = market_api()? else {
        return Ok(None);
    };
    let budget = if slot.side == Side::Buy {
        let credits = get(market.as_ref(), "credits")?
            .as_f64()
            .and_then(credit_balance)
            .ok_or_else(|| Fault::new("invalid market credit balance", 0))?;
        let budget = spendable(credits, &cfg.market);
        if budget == 0 {
            return Ok(None);
        }
        budget
    } else {
        0
    };
    // Something to trade: a terminal short of energy for its fee asks for the bank (ADR-048
    // amendment 2), and trades only above the reserve.
    // A purchase may fill the room the slot read, so the bank counts only what it leaves (the
    // hot-path review).
    let mut asked = terminal;
    if slot.side == Side::Buy {
        asked.free = asked.free.saturating_sub(limit.max(needed));
    }
    *ask = ask_for(snap, row, asked, &cfg.market);
    if terminal.energy <= cfg.market.energy_keep {
        return Ok(None);
    }
    let filter = Object::new();
    let resource = JsValue::from_str(&slot.kind.to_string());
    let side = JsValue::from(match slot.side {
        Side::Buy => OrderType::Sell,
        Side::Sell => OrderType::Buy,
    });
    set_filter(&filter, "resourceType", &resource)?;
    set_filter(&filter, "type", &side)?;
    let orders = market
        .get_all_orders(&filter)
        .ok()
        .and_then(|v| v.dyn_into::<Array>().ok())
        .ok_or_else(|| Fault::new("getAllOrders failed or returned a non-array", 0))?;
    Ok(Some(Book {
        market,
        orders,
        resource,
        side,
        terminal,
        limit,
        needed,
        budget,
        slot,
        terms: cfg.market,
    }))
}

/// A commodity slot numbered `round` (ADR-048 amendment 2): reads every own terminal's commodities
/// ([`read_held`]), picks the commodity (`market::pick_commodity`) and the terminal that holds the
/// most of it (one with energy above the reserve first), asks for the bank when that terminal is
/// short of energy, then reads the book of buy orders and, only with one there, the price
/// history for the floor (`market::history_floor`). `scratch` is the market's reused buffers;
/// `note` keeps what the slot found.
#[allow(clippy::too_many_arguments)]
fn read_commodities(
    round: u32,
    snap: &Snapshot,
    js: &JsWorld,
    buffer: &IntentBuffer,
    cfg: &Config,
    scratch: (&mut Vec<Held>, &mut Vec<u64>),
    note: &mut Option<Note>,
    ask: &mut Option<Ask>,
) -> Result<Option<Book>, Fault> {
    let (held, days) = scratch;
    let m = &cfg.market;
    let now = snap.tick.time;
    held.clear();
    let mut fault = None;
    for (row, &kind) in snap.structures.kinds().iter().enumerate() {
        if kind != StructureType::Terminal {
            continue;
        }
        let (Some(room), Some(&handle), Some(terminal)) = (
            terminal_room(snap, row),
            snap.structures.handles().get(row),
            js.structures.get(row),
        ) else {
            continue;
        };
        if buffer.changes_market_stock(handle, false) {
            continue;
        }
        if let Err(e) = read_held(terminal.as_ref(), row, room, m, held) {
            fault = Some(e);
        }
    }
    let most = |k: ResourceType| {
        held.iter()
            .filter(|h| h.kind == k)
            .map(|h| h.amount)
            .max()
            .unwrap_or(0)
    };
    let mut n = Note {
        time: now,
        kind: None,
        stop: Some(Stop::NothingHeld),
        energy: 0,
        floor: None,
        best: None,
    };
    let chosen = pick_commodity(round, most, m.min_amount).and_then(|kind| {
        held.iter()
            .copied()
            .filter(|h| h.kind == kind)
            .max_by_key(|h| {
                (
                    h.energy > m.energy_keep,
                    h.amount.min(m.max_amount),
                    h.energy,
                    Reverse(h.room.packed_repr()),
                )
            })
    });
    let Some(h) = chosen else {
        *note = Some(n);
        return fault.map_or(Ok(None), Err);
    };
    n.kind = Some(h.kind);
    n.energy = h.energy;
    n.stop = None;
    let mut t = Terminal {
        room: h.room,
        stock: h.amount,
        free: 0,
        energy: h.energy,
    };
    if t.energy < bank_target(m)
        && let Some(terminal) = js.structures.get(h.row)
    {
        t.free = read_free(terminal.as_ref())?;
        *ask = ask_for(snap, h.row, t, m);
    }
    let stop = |n: &mut Note, note: &mut Option<Note>, stop| {
        n.stop = Some(stop);
        *note = Some(*n);
        Ok(None)
    };
    if t.energy <= m.energy_keep {
        return stop(&mut n, note, Stop::ShortOfEnergy);
    }
    let Some(market) = market_api()? else {
        return stop(&mut n, note, Stop::OwnOrders);
    };
    let filter = Object::new();
    let resource = JsValue::from_str(&h.kind.to_string());
    let side = JsValue::from(OrderType::Buy);
    set_filter(&filter, "resourceType", &resource)?;
    set_filter(&filter, "type", &side)?;
    let orders = market
        .get_all_orders(&filter)
        .ok()
        .and_then(|v| v.dyn_into::<Array>().ok())
        .ok_or_else(|| Fault::new("getAllOrders failed or returned a non-array", 0))?;
    if orders.length() == 0 {
        return stop(&mut n, note, Stop::NoBuyer);
    }
    // The floor from the days' average prices; `{}` (no history, V602) gives none.
    days.clear();
    let history = market
        .get_history(&resource)
        .map_err(|_| Fault::new("getHistory threw", 0))?;
    if let Ok(history) = history.dyn_into::<Array>() {
        for i in 0..history.length().min(HISTORY_MAX) {
            let day = Reflect::get_u32(&history, i).ok();
            if let Some(price) = day
                .and_then(|d| get(&d, "avgPrice").ok())
                .and_then(|v| v.as_f64())
                .and_then(history_milli)
            {
                days.push(price);
            }
        }
    }
    let Some(floor) = history_floor(days, m.commodity_pct) else {
        return stop(&mut n, note, Stop::NoHistory);
    };
    let median = days.get(days.len() / 2).copied().unwrap_or(0);
    n.floor = Some((floor, median, days.len()));
    *note = Some(n);
    let terms = commodity_terms(m, floor);
    let limit = lot(Side::Sell, t, 0, &terms);
    Ok(Some(Book {
        market,
        orders,
        resource,
        side,
        terminal: t,
        limit,
        needed: 0,
        budget: 0,
        slot: Slot {
            kind: h.kind,
            side: Side::Sell,
            round,
        },
        terms,
    }))
}

/// Terminal `terminal`'s commodities for a commodity slot, unless it cools down: `cooldown`,
/// `store`, `Object.keys(store)`, and the amount of energy and of each commodity key (the
/// snapshot's key pass, `read_terminal_stock`), so 3 calls and 1 a commodity held. Pushes each
/// commodity held at `market.min_amount` or more to `held`, with the terminal's energy.
fn read_held(
    terminal: &JsValue,
    row: usize,
    room: RoomName,
    cfg: &MarketConfig,
    held: &mut Vec<Held>,
) -> Result<(), Fault> {
    let invalid = || Fault::new("invalid market terminal read", 0);
    if units(get(terminal, "cooldown")?).ok_or_else(invalid)? > 0 {
        return Ok(());
    }
    let store = get(terminal, "store")?;
    if !store.is_object() {
        return Err(invalid());
    }
    let start = held.len();
    let mut energy = 0;
    for key in Object::keys(store.unchecked_ref::<Object>()).iter() {
        let Some(kind) = ResourceType::from_js_value(&key) else {
            continue;
        };
        let is_energy = kind == ResourceType::Energy;
        if !is_energy && !is_commodity(kind) {
            continue;
        }
        let amount = Reflect::get(&store, &key)
            .ok()
            .and_then(units)
            .ok_or_else(invalid)?;
        if is_energy {
            energy = amount;
        } else if amount >= cfg.min_amount.max(1) {
            held.push(Held {
                row,
                room,
                energy: 0,
                kind,
                amount,
            });
        }
    }
    for h in held.iter_mut().skip(start) {
        h.energy = energy;
    }
    Ok(())
}

/// Terminal `terminal`'s free room for anything (`store.getFreeCapacity()`, one pool, V401): 2
/// calls, made only for the bank.
fn read_free(terminal: &JsValue) -> Result<u32, Fault> {
    let invalid = || Fault::new("invalid market terminal read", 0);
    let store = get(terminal, "store")?;
    if !store.is_object() {
        return Err(invalid());
    }
    store
        .unchecked_into::<MarketStore>()
        .free()
        .ok()
        .and_then(units)
        .ok_or_else(invalid)
}

/// Whether any structure row is a terminal that [`find_terminal`] could trade from: in an owned
/// room at a level that allows one. A slot with none starts no scheduler unit (no clock reads).
///
/// Uses: `CONTROLLER_STRUCTURES` (`StructureType::controller_structures`).
fn any_terminal(snap: &Snapshot) -> bool {
    snap.structures
        .kinds()
        .iter()
        .enumerate()
        .any(|(row, &kind)| kind == StructureType::Terminal && terminal_room(snap, row).is_some())
}

/// The room of terminal row `row` when it is owned at a level that allows a terminal.
///
/// Uses: `CONTROLLER_STRUCTURES` (`StructureType::controller_structures`).
fn terminal_room(snap: &Snapshot, row: usize) -> Option<RoomName> {
    let room = snap.structures.positions().get(row)?.room_name();
    let Controller::Mine { level } = *snap.rooms.controllers().get(snap.rooms.row_of(room)?)?
    else {
        return None;
    };
    (StructureType::Terminal.controller_structures(u32::from(level)) > 0).then_some(room)
}

/// The terminal a mineral slot trades from: of those not cooling down with a lot of at least
/// `market.min_amount` and no creep changing their stock this tick, one with energy above the
/// reserve first, then the largest lot, the most energy, and the lowest room name. A terminal
/// short of energy is still found, so the slot can ask for the bank.
fn find_terminal(
    slot: Slot,
    snap: &Snapshot,
    js: &JsWorld,
    buffer: &IntentBuffer,
    cfg: &Config,
) -> Result<Option<Found>, Fault> {
    let st = &snap.structures;
    let keep = cfg.factory.mineral_keep.max(cfg.terminals.mineral_keep);
    let Some(index) = balanced_resource(slot.kind) else {
        return Ok(None);
    };
    let buying = slot.side == Side::Buy;
    let need = if buying {
        need_target(&cfg.market, &cfg.labs)
    } else {
        0
    };
    let mut fault = None;
    let terminal = st
        .kinds()
        .iter()
        .enumerate()
        .filter_map(|(row, &kind)| {
            if kind != StructureType::Terminal {
                return None;
            }
            let room = terminal_room(snap, row)?;
            let t = if let Some(t) = snap.terminals.get(room) {
                if t.cooldown > 0 {
                    return None;
                }
                Terminal {
                    room,
                    stock: *t.stock.get(index)?,
                    free: t.free,
                    energy: t.energy,
                }
            } else {
                match read_terminal(js.structures.get(row)?.as_ref(), room, slot, &cfg.market) {
                    Ok(t) => t?,
                    Err(e) => {
                        fault = Some(e);
                        return None;
                    }
                }
            };
            let limit = lot(slot.side, t, keep, &cfg.market);
            let needed = needed_lot(t, need, &cfg.market);
            if limit.max(needed) < cfg.market.min_amount
                || buffer.changes_market_stock(*st.handles().get(row)?, buying)
            {
                return None;
            }
            Some(Found {
                t,
                limit,
                needed,
                row,
            })
        })
        // A terminal short of the labs' need first, so one that is not cannot take its slot (the
        // hot-path review): it asks for the bank if it lacks energy for the fee.
        .max_by_key(|f| {
            (
                f.needed > 0,
                f.t.energy > cfg.market.energy_keep,
                f.limit.max(f.needed),
                f.t.energy,
                Reverse(f.t.room.packed_repr()),
            )
        });
    match (terminal, fault) {
        (None, Some(e)) => Err(e),
        _ => Ok(terminal),
    }
}

fn read_terminal(
    terminal: &JsValue,
    room: RoomName,
    slot: Slot,
    cfg: &MarketConfig,
) -> Result<Option<Terminal>, Fault> {
    let invalid = || Fault::new("invalid market terminal read", 0);
    if units(get(terminal, "cooldown")?).ok_or_else(invalid)? > 0 {
        return Ok(None);
    }
    let store = get(terminal, "store")?;
    if !store.is_object() {
        return Err(invalid());
    }
    let store = store.unchecked_into::<MarketStore>();
    let used = |resource| {
        store
            .used(resource)
            .ok()
            .and_then(units)
            .ok_or_else(invalid)
    };
    let energy = used(ResourceType::Energy)?;
    let stock = used(slot.kind)?;
    // The free room: for a purchase's lot, and for the bank's want when short of energy.
    let free = if slot.side == Side::Buy || energy < bank_target(cfg) {
        store.free().ok().and_then(units).ok_or_else(invalid)?
    } else {
        0
    };
    Ok(Some(Terminal {
        room,
        stock,
        free,
        energy,
    }))
}

/// Quote `index` of the book as a deal, if it makes one. `bid` keeps the highest price of a buy
/// order seen (for the commodity note). The price is read first: an order priced worse than
/// `best`'s deal cannot be taken, so its other fields are not read (`market::Best::beaten`; such
/// an order is also below the highest bid, so `bid` is unchanged).
fn read_candidate(
    book: &Book,
    index: u32,
    snap: &Snapshot,
    bid: &mut Option<u32>,
    best: &Best<Candidate>,
) -> Option<Candidate> {
    let raw = Reflect::get_u32(&book.orders, index).ok()?;
    let price = get(&raw, "price").ok()?.as_f64().and_then(milli)?;
    let price_milli = u32::try_from(price).ok()?;
    if best.beaten(price_milli, book.slot.side)
        || get(&raw, "resourceType").ok()? != book.resource
        || get(&raw, "type").ok()? != book.side
    {
        return None;
    }
    let amount = units(get(&raw, "amount").ok()?)?.min(units(get(&raw, "remainingAmount").ok()?)?);
    let name = get(&raw, "roomName").ok()?.as_string()?;
    let room = parse_room_name(name.as_bytes())?;
    if snap
        .rooms
        .row_of(room)
        .and_then(|row| snap.rooms.controllers().get(row))
        .is_some_and(|c| matches!(c, Controller::Mine { .. }))
    {
        return None;
    }
    if book.slot.side == Side::Sell {
        *bid = Some(bid.map_or(price_milli, |b| b.max(price_milli)));
    }
    let deal = offer(
        book.slot.side,
        book.terminal,
        book.limit,
        book.needed,
        Quote {
            room,
            price_milli,
            amount,
        },
        book.budget,
        &book.terms,
    )?;
    let id = get(&raw, "id").ok()?.dyn_into::<JsString>().ok()?;
    (id.length() > 0).then_some(Candidate {
        id,
        remote: room,
        deal,
    })
}

fn check_fee(book: &Book, candidate: Candidate) -> Result<Option<Order>, Fault> {
    let slot = book.slot;
    let cfg = &book.terms;
    let room = book.terminal.room;
    let Candidate {
        id,
        remote,
        mut deal,
    } = candidate;
    let fee = book
        .market
        .transaction_cost(deal.amount, &room.into(), &remote.into())
        .ok()
        .and_then(units)
        .ok_or_else(|| Fault::new("invalid market transaction cost", 0))?;
    if fee > deal.amount || fee > book.terminal.energy.saturating_sub(cfg.energy_keep) {
        return Ok(None);
    }
    deal.fee = fee;
    Ok(Some(Order {
        market: JsValue::clone(&book.market).unchecked_into(),
        id,
        room,
        slot,
        deal,
    }))
}

fn units(v: JsValue) -> Option<u32> {
    let v = v.as_f64()?;
    (v.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&v)).then_some(v as u32)
}

fn get(obj: &JsValue, key: &str) -> Result<JsValue, Fault> {
    Reflect::get(obj, &JsValue::from_str(key))
        .map_err(|_| Fault::new("market property read failed", 0))
}

fn set_filter(obj: &Object, key: &str, value: &JsValue) -> Result<(), Fault> {
    match Reflect::set(obj, &JsValue::from_str(key), value) {
        Ok(true) => Ok(()),
        _ => Err(Fault::new("market filter could not be set", 0)),
    }
}
