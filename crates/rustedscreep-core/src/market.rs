//! P9.5 market policy for the seven base minerals. An Optional tick may buy to fill a terminal
//! or sell surplus from it. Quotes and terminal stock are sampled again for each slot.
//!
//! ADR-048 amendment 2 adds two things:
//! - **Commodity sales.** Half a slot interval after each mineral slot comes a commodity slot
//!   ([`Slot::commodity_round`]). It sells one of [`COMMODITY_RESOURCES`] that a terminal holds
//!   (the factory's bars, chiefly), keeping none, since no job of the bot uses one. The commodity
//!   rotates over those held ([`pick_commodity`]), so one nobody buys cannot block the others. The
//!   lowest price is `market.commodity_pct` of the median of the days' average prices in the
//!   market's history ([`history_floor`]); a commodity with no history is not sold.
//! - **The energy bank** ([`Banks`]). A deal's fee is paid in the terminal's energy, and the
//!   market keeps `market.energy_keep` of it. While a slot finds something to trade in a terminal
//!   holding less than [`bank_target`], the source haulers bring that terminal energy, the way
//!   they do for the factory (`economy::Hauling::set_banks`).
//!
//! ADR-048 amendment 3 (the user's "uncap the price of buying base minerals that the terminal is
//! missing"): **the labs' need is bought at any price.** While a terminal holds less of a base
//! mineral than the labs need before they start a chain ([`need_target`]: `labs.batch_min`, 500),
//! its buy slot takes the cheapest sell order of the whole book for what is missing
//! ([`needed_lot`]), however far above `market.buy_max_milli` its price is. Above that stock the
//! price limit holds as before. Only the credit floor (`market.credit_floor`) bounds what such a
//! purchase spends. A book read cut short by the CPU budget buys only within the price limit
//! ([`Best`]), so an unread cheaper order can never make the bot overpay.

use rustedscreep_consts::{
    Position, ResourceType, RoomName, TERMINAL_COOLDOWN, extra::MARKET_CREDIT_SCALE,
};

use crate::{
    config::{LabsConfig, MarketConfig},
    economy::{terminal_affordable, terminal_fee, terminal_range},
    snapshot::{BALANCED_RESOURCES, Snapshot, StructureHandle},
};

/// The commodities the market sells (ADR-048 amendment 2): every product in `COMMODITIES`
/// (V606 to V608) but the 9 decompression outputs (energy and the 8 base minerals, which the
/// mineral slots and the bot's own jobs use). That leaves the 8 bars and the battery (V607) and
/// the 27 products of the regional chains (V608). The bot uses none of them: its factory only
/// compresses (P9.3, ADR-046), so every unit held is surplus. Deposits (`silicon`, `metal`,
/// `biomass`, `mist`, V609) are no product and are left out.
///
/// Uses: `COMMODITIES` (`ResourceType::commodity_recipe`, in the tests).
pub const COMMODITY_RESOURCES: [ResourceType; 36] = {
    use ResourceType as R;
    [
        R::UtriumBar,
        R::LemergiumBar,
        R::ZynthiumBar,
        R::KeaniumBar,
        R::GhodiumMelt,
        R::Oxidant,
        R::Reductant,
        R::Purifier,
        R::Battery,
        R::Composite,
        R::Crystal,
        R::Liquid,
        R::Wire,
        R::Switch,
        R::Transistor,
        R::Microchip,
        R::Circuit,
        R::Device,
        R::Cell,
        R::Phlegm,
        R::Tissue,
        R::Muscle,
        R::Organoid,
        R::Organism,
        R::Alloy,
        R::Tube,
        R::Fixtures,
        R::Frame,
        R::Hydraulics,
        R::Machine,
        R::Condensate,
        R::Concentrate,
        R::Extract,
        R::Spirit,
        R::Emanation,
        R::Essence,
    ]
};

/// Whether the market sells `kind` in its commodity slots ([`COMMODITY_RESOURCES`]).
pub fn is_commodity(kind: ResourceType) -> bool {
    COMMODITY_RESOURCES.contains(&kind)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    pub kind: ResourceType,
    pub side: Side,
    /// Number of times this mineral and side came up before this slot.
    pub round: u32,
}

impl Slot {
    /// The ticks between two mineral slots: `market.scan_ticks`, at least `TERMINAL_COOLDOWN`
    /// (a terminal deals at most once a cooldown, V449).
    ///
    /// Uses: `TERMINAL_COOLDOWN`.
    pub fn interval(cfg: &MarketConfig) -> u32 {
        cfg.scan_ticks.max(TERMINAL_COOLDOWN).max(1)
    }

    /// A fixed tick schedule survives global resets. Each mineral gets a buy slot and a sell
    /// slot. A disabled side leaves its slot idle. Uses: `TERMINAL_COOLDOWN`.
    pub fn at(time: u32, cfg: &MarketConfig) -> Option<Self> {
        let interval = Self::interval(cfg);
        if !cfg.enabled || !time.is_multiple_of(interval) || cfg.min_amount > cfg.max_amount {
            return None;
        }
        let slot = time / interval;
        let side = if slot.is_multiple_of(2) {
            Side::Buy
        } else {
            Side::Sell
        };
        if match side {
            Side::Buy => cfg.buy_target == 0 || cfg.buy_max_milli == 0,
            Side::Sell => cfg.sell_min_milli == 0,
        } {
            return None;
        }
        let mineral = slot as usize / 2;
        Some(Self {
            kind: *BALANCED_RESOURCES.get(mineral % BALANCED_RESOURCES.len())?,
            side,
            round: (mineral / BALANCED_RESOURCES.len()) as u32,
        })
    }

    /// The commodity slot at `time`, if it is one (ADR-048 amendment 2): half an
    /// [`Self::interval`] after each mineral slot, so the two never share a tick (the interval is
    /// at least `TERMINAL_COOLDOWN`, 10, so the half is at least 5). Its number, `time` over the
    /// interval, picks the commodity ([`pick_commodity`]) and the book's window
    /// ([`Self::offset`]). None while the market is off, `market.commodity_pct` is 0, or the
    /// smallest deal is above the largest.
    ///
    /// Uses: `TERMINAL_COOLDOWN`.
    pub fn commodity_round(time: u32, cfg: &MarketConfig) -> Option<u32> {
        let interval = Self::interval(cfg);
        (cfg.enabled
            && cfg.commodity_pct > 0
            && cfg.min_amount <= cfg.max_amount
            && time % interval == interval / 2)
            .then_some(time / interval)
    }

    /// Start of the rotating window in a freshly fetched market book.
    pub fn offset(self, len: u32, limit: u32) -> u32 {
        (u64::from(self.round) * u64::from(limit))
            .checked_rem(u64::from(len))
            .unwrap_or(0) as u32
    }
}

/// Translate verified engine money values without rounding a quote to a more favorable price.
/// Values outside the safe JavaScript integer range or off the milli-credit grid fail closed.
/// Uses: `extra::MARKET_CREDIT_SCALE` (V447).
pub fn milli(credits: f64) -> Option<u64> {
    let scale = f64::from(MARKET_CREDIT_SCALE);
    let scaled = (credits * scale).round();
    let max_safe_integer = ((1_u64 << f64::MANTISSA_DIGITS) - 1) as f64;
    (scaled >= 0.0 && scaled <= max_safe_integer && scaled / scale == credits)
        .then_some(scaled as u64)
}

/// Round a fractional balance down before applying the credit floor. Order expiry can leave
/// fractional engine money units (V453). Uses: `extra::MARKET_CREDIT_SCALE`.
pub fn credit_balance(credits: f64) -> Option<u64> {
    if let Some(exact) = milli(credits) {
        return Some(exact);
    }
    let scale = f64::from(MARKET_CREDIT_SCALE);
    let scaled = (credits * scale).floor();
    let max_safe_integer = ((1_u64 << f64::MANTISSA_DIGITS) - 1) as f64;
    if !(0.0..=max_safe_integer).contains(&scaled) {
        return None;
    }
    Some((scaled as u64).saturating_sub(u64::from(scaled / scale > credits)))
}

pub fn spendable(credits_milli: u64, cfg: &MarketConfig) -> u64 {
    credits_milli.saturating_sub(u64::from(cfg.credit_floor) * u64::from(MARKET_CREDIT_SCALE))
}

/// The commodity a slot numbered `round` sells: of [`COMMODITY_RESOURCES`] that some terminal
/// holds at least `min_amount` of (`held` gives the most any one holds), the `round`th modulo
/// their count, in the list's order. Each held commodity comes up in turn, so one nobody buys
/// above its floor does not hold back the others. None when no terminal holds enough of any.
pub fn pick_commodity(
    round: u32,
    held: impl Fn(ResourceType) -> u32,
    min_amount: u32,
) -> Option<ResourceType> {
    let enough = |k: &&ResourceType| held(**k) >= min_amount.max(1);
    let count = COMMODITY_RESOURCES.iter().filter(enough).count();
    let nth = (round as usize).checked_rem(count)?;
    COMMODITY_RESOURCES.iter().filter(enough).nth(nth).copied()
}

/// A day's average price from the market's history (`avgPrice`, in credits, not divided by
/// 1000, V602) in milli-credits, rounded up so a floor built from it never sells lower. None
/// for a price that is not a positive finite number within the safe integer range.
///
/// Uses: `extra::MARKET_CREDIT_SCALE` (V447).
pub fn history_milli(avg_price: f64) -> Option<u64> {
    let scaled = (avg_price * f64::from(MARKET_CREDIT_SCALE)).ceil();
    let max_safe_integer = ((1_u64 << f64::MANTISSA_DIGITS) - 1) as f64;
    (scaled.is_finite() && scaled >= 1.0 && scaled <= max_safe_integer).then_some(scaled as u64)
}

/// A commodity's lowest sale price, in milli-credits: `pct` percent of the median of `days`
/// (each day's average price, [`history_milli`]), rounded up, and at least 1. With an even
/// count the higher of the two middle days is the median, the higher floor. The median needs
/// neither the days' order nor their dates (V604: the order and whether today's partial day is
/// in are unverified), and one odd day, such as a partial one, moves it at most one rank. None
/// with no day, or for a floor past `u32::MAX`. Sorts `days`.
pub fn history_floor(days: &mut [u64], pct: u32) -> Option<u32> {
    days.sort_unstable();
    let median = *days.get(days.len() / 2)?;
    let floor = median.checked_mul(u64::from(pct))?.div_ceil(100).max(1);
    u32::try_from(floor).ok()
}

/// The settings a commodity sale goes through [`lot`] and [`offer`] with: its floor as the
/// lowest price, and nothing kept, since no job of the bot uses a commodity.
pub fn commodity_terms(cfg: &MarketConfig, floor_milli: u32) -> MarketConfig {
    MarketConfig {
        sell_min_milli: floor_milli.max(1),
        sell_keep: 0,
        buy_target: 0,
        ..*cfg
    }
}

/// The energy the haulers bring a terminal to while a slot finds something to trade there
/// ([`Banks`]): `market.energy_keep` and `market.max_amount` more. A deal's fee,
/// `ceil(amount × (1 − e^(−range / TERMINAL_SEND_COST_SCALE)))` (V432), is never above its
/// amount, so this pays the fee of the largest deal at any range and keeps the reserve.
///
/// Uses: `TERMINAL_SEND_COST_SCALE` (through `terminal_fee`, in the tests).
pub fn bank_target(cfg: &MarketConfig) -> u32 {
    cfg.energy_keep.saturating_add(cfg.max_amount)
}

/// A terminal the haulers fill with energy for the market ([`Banks`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bank {
    pub room: RoomName,
    pub handle: StructureHandle,
    pub at: Position,
    /// Its energy, as last read. Unit: energy.
    pub energy: u32,
    /// Its energy when the last slot asked, and its free room then (one pool for every
    /// resource, V401): the room left is the free room less the energy brought since.
    pub asked_energy: u32,
    pub asked_free: u32,
    /// The tick the bank ends unless a slot asks again.
    pub until: u32,
}

impl Bank {
    /// How much more energy the terminal takes: up to [`bank_target`], within the free room it
    /// had at the slot's read less what was brought since.
    pub fn want(&self, cfg: &MarketConfig) -> u32 {
        let brought = self.energy.saturating_sub(self.asked_energy);
        bank_target(cfg)
            .saturating_sub(self.energy)
            .min(self.asked_free.saturating_sub(brought))
    }
}

/// The market's energy bank (ADR-048 amendment 2): at most one terminal at a time, the one the
/// last slot that found something to trade could not pay for. A slot asks ([`Self::ask`]); the
/// bank then lasts two slot intervals, so the next slot of either kind can ask again. Each tick
/// before the hauling job, [`Self::plan`] updates the terminal's energy from this tick's reads and
/// gives the haulers the bank while the Standard tier runs and the room's sources are hauled. It
/// ends once the terminal holds [`bank_target`], when its time is up, when the market is off, or
/// when the terminal is gone.
#[derive(Debug, Default)]
pub struct Banks {
    bank: Option<Bank>,
    out: Vec<(RoomName, StructureHandle, Position, u32)>,
    read: Option<RoomName>,
    started: u32,
}

impl Banks {
    /// A slot at `now` found something to trade in `room`'s terminal, which holds `energy` and
    /// has `free` room, less than [`bank_target`]. Returns whether this starts a bank (none was
    /// open, or one for another room), for the log line.
    #[allow(clippy::too_many_arguments)]
    pub fn ask(
        &mut self,
        room: RoomName,
        handle: StructureHandle,
        at: Position,
        energy: u32,
        free: u32,
        now: u32,
        cfg: &MarketConfig,
    ) -> bool {
        let new = self.bank.is_none_or(|b| b.room != room);
        if new {
            self.started = self.started.saturating_add(1);
        }
        self.bank = Some(Bank {
            room,
            handle,
            at,
            energy,
            asked_energy: energy,
            asked_free: free,
            until: now.saturating_add(Slot::interval(cfg).saturating_mul(2)),
        });
        new
    }

    /// The step before the hauling job at `now`: `energy` gives this tick's read of a room's
    /// terminal energy, if any ([`terminal_energy`]), `exists` whether a terminal still stands,
    /// and `hauled` whether a room's sources are hauled. Returns the banks for
    /// `economy::Hauling::set_banks`: the open one while `standard` (the Standard tier runs) and
    /// its room is hauled, else none.
    pub fn plan(
        &mut self,
        now: u32,
        energy: impl Fn(RoomName) -> Option<u32>,
        exists: impl Fn(StructureHandle) -> bool,
        hauled: impl Fn(RoomName) -> bool,
        standard: bool,
        cfg: &MarketConfig,
    ) -> &[(RoomName, StructureHandle, Position, u32)] {
        self.out.clear();
        self.read = None;
        if let Some(b) = self.bank.as_mut()
            && let Some(e) = energy(b.room)
        {
            b.energy = e;
        }
        let Some(b) = self.bank else {
            return &self.out;
        };
        let want = b.want(cfg);
        if !cfg.enabled || now >= b.until || want == 0 || !exists(b.handle) {
            self.bank = None;
            return &self.out;
        }
        if standard && hauled(b.room) {
            self.out.push((b.room, b.handle, b.at, want));
            self.read = Some(b.room);
        }
        &self.out
    }

    /// The open bank, if any.
    pub fn bank(&self) -> Option<&Bank> {
        self.bank.as_ref()
    }

    /// The room whose terminal energy the next snapshot reads: the bank given to the haulers
    /// this tick, so they stop once it is full.
    pub fn read(&self) -> Option<RoomName> {
        self.read
    }

    /// The banks started since the global began.
    pub fn started(&self) -> u32 {
        self.started
    }
}

/// `room`'s terminal energy from this tick's snapshot, if a read took it: the factory's bank read
/// (which the market's bank also asks for, [`Banks::read`]) or its full read, or terminal
/// balancing's full read or energy read.
pub fn terminal_energy(snap: &Snapshot, room: RoomName) -> Option<u32> {
    snap.factory
        .bank(room)
        .or_else(|| {
            snap.factory
                .get(room)
                .and_then(|r| r.terminal)
                .map(|t| t.energy)
        })
        .or_else(|| snap.terminals.get(room).map(|t| t.energy))
        .or_else(|| snap.terminals.energy(room))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Terminal {
    pub room: RoomName,
    pub stock: u32,
    pub free: u32,
    pub energy: u32,
}

/// The stock of each base mineral a terminal is bought up to at any price (ADR-048 amendment 3):
/// `labs.batch_min`, the least of each base mineral in a target's chain before the labs start it
/// (`economy::labs::pick`), but never above `market.buy_target`, while `market.buy_needed` and
/// `labs.enabled` are on; else 0, so every purchase keeps to `market.buy_max_milli`.
pub fn need_target(market: &MarketConfig, labs: &LabsConfig) -> u32 {
    if market.buy_needed && labs.enabled {
        labs.batch_min.min(market.buy_target)
    } else {
        0
    }
}

/// The units a purchase at any price may bring a terminal holding less than `need` of the slot's
/// mineral ([`need_target`]): what it lacks, at least `market.min_amount` (a smaller deal is never
/// made, so a terminal a little short would otherwise stay short), within its free room and
/// `market.max_amount`. 0 when it holds `need` or more.
pub fn needed_lot(t: Terminal, need: u32, cfg: &MarketConfig) -> u32 {
    if t.stock >= need {
        return 0;
    }
    need.saturating_sub(t.stock)
        .max(cfg.min_amount)
        .min(t.free)
        .min(cfg.max_amount)
}

/// Local bounds after protecting the terminal's mineral stocks and initial free capacity.
/// The engine clips an incoming deal against free capacity before deducting its fee (V449).
pub fn lot(side: Side, t: Terminal, other_mineral_keep: u32, cfg: &MarketConfig) -> u32 {
    match side {
        Side::Buy => cfg.buy_target.saturating_sub(t.stock).min(t.free),
        Side::Sell => t
            .stock
            .saturating_sub(cfg.sell_keep.max(cfg.buy_target).max(other_mineral_keep)),
    }
    .min(cfg.max_amount)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quote {
    pub room: RoomName,
    pub price_milli: u32,
    /// The smaller of the available and remaining volumes (V451).
    pub amount: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deal {
    pub amount: u32,
    pub price_milli: u32,
    /// Conservative fee before the live wrapped-cost check.
    pub fee: u32,
}

impl Deal {
    /// Best credit price first, then lower energy per unit and larger volume.
    pub fn preferred_to(self, other: Self, side: Side) -> bool {
        let price = match side {
            Side::Buy => other.price_milli.cmp(&self.price_milli),
            Side::Sell => self.price_milli.cmp(&other.price_milli),
        };
        let left = u64::from(self.fee) * u64::from(other.amount);
        let right = u64::from(other.fee) * u64::from(self.amount);
        price
            .then_with(|| right.cmp(&left))
            .then_with(|| self.amount.cmp(&other.amount))
            .is_gt()
    }
}

/// Clip a deal against local stock or space, both order volume fields, the volume cap, energy,
/// price and the credit floor. Quoted prices use integer engine money units (V447–V453). The unwrapped fee
/// is conservative away from rounding boundaries. The boundary checks the selected fee again.
/// A purchase within `market.buy_max_milli` takes up to `local_limit` ([`lot`]) or `needed`
/// ([`needed_lot`]), whichever is more; one above it takes up to `needed` only, at any price
/// (ADR-048 amendment 3), so with `needed` 0 it is refused.
/// Uses: `TERMINAL_SEND_COST_SCALE` through `terminal_fee` and `terminal_affordable`.
pub fn offer(
    side: Side,
    t: Terminal,
    local_limit: u32,
    needed: u32,
    q: Quote,
    spendable_milli: u64,
    cfg: &MarketConfig,
) -> Option<Deal> {
    if q.price_milli == 0 || t.room == q.room {
        return None;
    }
    let local = match side {
        Side::Buy if q.price_milli <= cfg.buy_max_milli => local_limit.max(needed),
        Side::Buy => needed,
        Side::Sell if cfg.sell_min_milli > 0 && q.price_milli >= cfg.sell_min_milli => local_limit,
        Side::Sell => return None,
    };
    let mut amount = local.min(q.amount).min(cfg.max_amount);
    if side == Side::Buy {
        let funded = spendable_milli / u64::from(q.price_milli);
        amount = amount.min(u32::try_from(funded).unwrap_or(u32::MAX));
    }
    let range = terminal_range(t.room, q.room);
    amount = amount.min(terminal_affordable(
        t.energy.saturating_sub(cfg.energy_keep),
        range,
    ));
    (amount >= cfg.min_amount.max(1)).then(|| Deal {
        amount,
        price_milli: q.price_milli,
        fee: terminal_fee(amount, range),
    })
}

/// The deal a slot makes from a book read one quote at a time (ADR-048 amendment 3): the
/// preferred of every quote read ([`Deal::preferred_to`]), and apart from it the preferred of
/// those that need no whole read: a sale, or a purchase within `market.buy_max_milli`. A purchase
/// above that limit has no price bound, so it is made only from a book read whole: an unread
/// order could be cheaper. `T` is what the caller keeps with each deal (the order's id).
#[derive(Clone, Debug)]
pub struct Best<T> {
    any: Option<(Deal, T)>,
    capped: Option<(Deal, T)>,
}

impl<T> Default for Best<T> {
    fn default() -> Self {
        Self {
            any: None,
            capped: None,
        }
    }
}

impl<T: Clone> Best<T> {
    /// Weighs one quote's deal on `side`.
    pub fn offer(&mut self, deal: Deal, item: T, side: Side, cfg: &MarketConfig) {
        let better = |slot: &Option<(Deal, T)>| {
            slot.as_ref()
                .is_none_or(|(best, _)| deal.preferred_to(*best, side))
        };
        if (side == Side::Sell || deal.price_milli <= cfg.buy_max_milli) && better(&self.capped) {
            self.capped = Some((deal, item.clone()));
        }
        if better(&self.any) {
            self.any = Some((deal, item));
        }
    }

    /// The deal to make: the preferred of all when the whole book was read, else the preferred
    /// of those that need no whole read.
    pub fn take(self, whole: bool) -> Option<(Deal, T)> {
        if whole { self.any } else { self.capped }
    }

    /// Whether a quote at `price_milli` on `side` can be passed over unread: it is strictly worse
    /// than the preferred deal so far, which ranks on price first ([`Deal::preferred_to`]). It can
    /// replace neither kept deal: the preferred of all is never priced worse than the preferred
    /// within the limit, so a quote worse than the first is worse than the second too.
    pub fn beaten(&self, price_milli: u32, side: Side) -> bool {
        self.any.as_ref().is_some_and(|(best, _)| match side {
            Side::Buy => price_milli > best.price_milli,
            Side::Sell => price_milli < best.price_milli,
        })
    }
}

#[cfg(test)]
mod tests {
    use rustedscreep_consts::{RESOURCES_ALL, RoomCoordinate, StructureType, TERMINAL_CAPACITY};

    use super::*;
    use crate::config::{LABS_MMO, MARKET_MMO};
    use crate::snapshot::{ObjectKey, StructureStatic, TickContext};

    fn terminal() -> Terminal {
        Terminal {
            room: "E1N1".parse().expect("home"),
            stock: 0,
            free: MARKET_MMO.max_amount,
            energy: MARKET_MMO.energy_keep + MARKET_MMO.max_amount,
        }
    }

    fn quote(price_milli: u32, amount: u32) -> Quote {
        Quote {
            room: "E2N1".parse().expect("other room"),
            price_milli,
            amount,
        }
    }

    #[test]
    fn slot_schedule_is_reset_independent_and_rotates_both_sides() {
        const {
            assert!(
                MARKET_MMO.enabled,
                "the market is on by default (ADR-048 amendment 1)"
            )
        };
        let cfg = MarketConfig {
            enabled: true,
            ..MARKET_MMO
        };
        let off = MarketConfig {
            enabled: false,
            ..MARKET_MMO
        };
        for (i, &kind) in BALANCED_RESOURCES.iter().enumerate() {
            let start = 2 * i as u32 * cfg.scan_ticks;
            let buy = Slot::at(start, &cfg).expect("buy");
            let sell = Slot::at(start + cfg.scan_ticks, &cfg).expect("sell");
            assert_eq!((buy.kind, buy.side, buy.round), (kind, Side::Buy, 0));
            assert_eq!((sell.kind, sell.side, sell.round), (kind, Side::Sell, 0));
            assert_eq!(Slot::at(start + 1, &cfg), None);
            assert_eq!(Slot::at(start, &off), None);
        }
        let next = 2 * BALANCED_RESOURCES.len() as u32 * cfg.scan_ticks;
        assert_eq!(Slot::at(next, &cfg).expect("next round").offset(97, 64), 64);
    }

    #[test]
    fn money_accepts_integer_milli_credits_and_rejects_corrupt_quotes() {
        for n in [0_u32, 1, 1_003, 4_001_111] {
            assert_eq!(
                milli(f64::from(n) / f64::from(MARKET_CREDIT_SCALE)),
                Some(u64::from(n))
            );
        }
        assert_eq!(credit_balance(1.2349), Some(1_234));
        assert_eq!(credit_balance(f64::INFINITY), None);
        for malformed in [f64::NAN, f64::INFINITY, -0.001, 0.0001, f64::MAX] {
            assert_eq!(milli(malformed), None);
        }
    }

    #[test]
    fn buy_and_sell_limits_are_inclusive() {
        let c = &MARKET_MMO;
        for (side, good, bad) in [
            (Side::Buy, c.buy_max_milli, c.buy_max_milli + 1),
            (Side::Sell, c.sell_min_milli, c.sell_min_milli - 1),
        ] {
            assert!(
                offer(
                    side,
                    terminal(),
                    c.max_amount,
                    0,
                    quote(good, c.max_amount),
                    u64::MAX,
                    c
                )
                .is_some()
            );
            assert!(
                offer(
                    side,
                    terminal(),
                    c.max_amount,
                    0,
                    quote(bad, c.max_amount),
                    u64::MAX,
                    c
                )
                .is_none()
            );
        }
    }

    #[test]
    fn equal_prices_favor_lower_fee_per_unit_then_larger_lots() {
        let cfg = &MARKET_MMO;
        let t = terminal();
        let mut q = quote(cfg.buy_max_milli, cfg.max_amount);
        let buy =
            |q| offer(Side::Buy, t, cfg.max_amount, 0, q, u64::MAX, cfg).expect("viable offer");
        let large = buy(q);
        q.amount = cfg.min_amount;
        let small = buy(q);
        assert!(large.preferred_to(small, Side::Buy));
    }

    #[test]
    fn floor_and_volume_hold_at_the_milli_credit_boundary() {
        let c = &MARKET_MMO;
        let t = terminal();
        let price = c.buy_max_milli - 1;
        let floor = u64::from(c.credit_floor) * u64::from(MARKET_CREDIT_SCALE);
        let minimum_cost = u64::from(c.min_amount) * u64::from(price);
        let buy = |credit, offered| {
            offer(
                Side::Buy,
                t,
                lot(Side::Buy, t, 0, c),
                0,
                quote(price, offered),
                spendable(credit, c),
                c,
            )
        };
        assert!(buy(floor - 1, c.max_amount).is_none());
        assert!(buy(floor + minimum_cost - 1, c.max_amount).is_none());
        assert_eq!(
            buy(floor + minimum_cost, c.max_amount)
                .expect("exact floor")
                .amount,
            c.min_amount
        );
        assert_eq!(
            buy(u64::MAX, c.max_amount + 1).expect("cap").amount,
            c.max_amount
        );
        assert_eq!(
            buy(u64::MAX, c.min_amount).expect("quoted volume").amount,
            c.min_amount
        );
    }

    #[test]
    fn stock_capacity_and_energy_bound_deal_volume() {
        let c = &MARKET_MMO;
        let mut t = terminal();
        t.free = c.min_amount;
        assert_eq!(lot(Side::Buy, t, 0, c), c.min_amount);
        t.stock = c.sell_keep + c.max_amount;
        assert_eq!(lot(Side::Sell, t, t.stock - c.min_amount, c), c.min_amount);
        let overlapping = MarketConfig {
            buy_target: t.stock,
            ..*c
        };
        assert_eq!(lot(Side::Sell, t, 0, &overlapping), 0);
        let q = quote(c.sell_min_milli, c.max_amount);
        let rg = terminal_range(t.room, q.room);
        let fee = terminal_fee(c.min_amount, rg);
        t.energy = c.energy_keep + fee - 1;
        let sell = |t| offer(Side::Sell, t, c.max_amount, 0, q, 0, c);
        assert!(sell(t).is_none());
        t.energy += 1;
        let deal = sell(t).expect("fee funded");
        assert!(deal.amount >= c.min_amount && deal.amount <= c.max_amount);
        assert_eq!(deal.fee, fee);
        assert!(
            offer(
                Side::Sell,
                t,
                c.max_amount,
                0,
                Quote { room: t.room, ..q },
                0,
                c
            )
            .is_none()
        );
    }
    /// Every product of `COMMODITIES` but energy and the base minerals, derived from the
    /// constants: 45 products, 9 of them decompressions (V606 to V608). The list is closed under
    /// the recipes: a listed product's components are energy, base minerals, deposits (V609), or
    /// listed products.
    #[test]
    fn the_commodities_are_every_product_but_the_decompressions() {
        let base = |k: ResourceType| {
            k == ResourceType::Energy
                || k == ResourceType::Ghodium
                || BALANCED_RESOURCES.contains(&k)
        };
        let products: Vec<ResourceType> = RESOURCES_ALL
            .iter()
            .copied()
            .filter(|k| k.commodity_recipe().is_some())
            .collect();
        let sold: Vec<ResourceType> = products.iter().copied().filter(|&k| !base(k)).collect();
        assert_eq!(
            products.len() - sold.len(),
            1 + BALANCED_RESOURCES.len() + 1
        );
        assert_eq!(sold.len(), COMMODITY_RESOURCES.len());
        for k in &sold {
            assert!(is_commodity(*k), "{k} is a product to sell");
        }
        for (i, k) in COMMODITY_RESOURCES.iter().enumerate() {
            assert!(sold.contains(k), "{k} is a product");
            assert!(!COMMODITY_RESOURCES[..i].contains(k), "{k} is listed once");
            let deposit = |c: ResourceType| {
                matches!(
                    c,
                    ResourceType::Silicon
                        | ResourceType::Metal
                        | ResourceType::Biomass
                        | ResourceType::Mist
                )
            };
            let recipe = k.commodity_recipe().expect("a recipe");
            for c in recipe.components.keys() {
                assert!(
                    base(*c) || deposit(*c) || is_commodity(*c),
                    "{k} takes {c}, which is energy, a base mineral, a deposit or listed"
                );
            }
        }
        for k in [
            ResourceType::Energy,
            ResourceType::Hydrogen,
            ResourceType::Power,
            ResourceType::Ops,
            ResourceType::Silicon,
        ] {
            assert!(!is_commodity(k), "{k} is not sold as a commodity");
        }
    }

    #[test]
    fn commodity_slots_fall_between_the_mineral_slots() {
        let cfg = MARKET_MMO;
        let interval = Slot::interval(&cfg);
        assert_eq!(interval, cfg.scan_ticks.max(TERMINAL_COOLDOWN));
        let start = 7 * interval;
        let mut rounds = Vec::new();
        for t in start..start + 4 * interval {
            let round = Slot::commodity_round(t, &cfg);
            assert_eq!(round.is_some(), t % interval == interval / 2, "tick {t}");
            assert!(round.is_none() || Slot::at(t, &cfg).is_none(), "tick {t}");
            rounds.extend(round);
        }
        assert_eq!(rounds, (7..11).collect::<Vec<u32>>());
        let t = start + interval / 2;
        for off in [
            MarketConfig {
                enabled: false,
                ..cfg
            },
            MarketConfig {
                commodity_pct: 0,
                ..cfg
            },
            MarketConfig {
                min_amount: cfg.max_amount + 1,
                ..cfg
            },
        ] {
            assert_eq!(Slot::commodity_round(t, &off), None);
        }
        // At the shortest interval the two kinds of slot still never share a tick.
        let fast = MarketConfig {
            scan_ticks: TERMINAL_COOLDOWN,
            ..cfg
        };
        for t in 0..4 * TERMINAL_COOLDOWN {
            assert!(Slot::commodity_round(t, &fast).is_none() || Slot::at(t, &fast).is_none());
        }
        assert!(Slot::commodity_round(TERMINAL_COOLDOWN / 2, &fast).is_some());
    }

    #[test]
    fn each_held_commodity_comes_up_in_turn() {
        let min = MARKET_MMO.min_amount;
        let held = |k| match k {
            ResourceType::Reductant => 15 * MARKET_MMO.max_amount,
            ResourceType::Oxidant => min - 1,
            ResourceType::Battery => min,
            _ => 0,
        };
        // In the list's order (reductant before battery); oxidant has too little.
        assert_eq!(pick_commodity(0, held, min), Some(ResourceType::Reductant));
        assert_eq!(pick_commodity(1, held, min), Some(ResourceType::Battery));
        assert_eq!(pick_commodity(2, held, min), Some(ResourceType::Reductant));
        assert_eq!(
            pick_commodity(u32::MAX, held, min),
            Some(ResourceType::Battery)
        );
        assert_eq!(pick_commodity(0, |_| 0, min), None);
        assert_eq!(
            pick_commodity(0, |_| 0, 0),
            None,
            "a minimum of 0 still needs a unit"
        );
    }

    #[test]
    fn the_floor_is_a_share_of_the_median_day() {
        let scale = u64::from(MARKET_CREDIT_SCALE);
        let pct = MARKET_MMO.commodity_pct;
        let share = |m: u64| u32::try_from((m * u64::from(pct)).div_ceil(100)).expect("small");
        // An odd count: the middle day, whatever the order.
        for mut days in [
            [3 * scale, scale, 2 * scale],
            [scale, 2 * scale, 3 * scale],
            [2 * scale, 3 * scale, scale],
        ] {
            assert_eq!(history_floor(&mut days, pct), Some(share(2 * scale)));
        }
        // An even count: the higher middle day.
        let mut even = [4 * scale, scale, 3 * scale, 2 * scale];
        assert_eq!(history_floor(&mut even, pct), Some(share(3 * scale)));
        // One odd day, high or low, leaves it.
        let mut spike = [scale, scale, 1_000 * scale, scale, scale];
        assert_eq!(history_floor(&mut spike, pct), Some(share(scale)));
        let mut dip = [scale, scale, 1, scale, scale];
        assert_eq!(history_floor(&mut dip, pct), Some(share(scale)));
        assert_eq!(history_floor(&mut [], pct), None);
        // Rounded up, and at least a milli-credit.
        let mut odd = [scale + 1];
        assert_eq!(history_floor(&mut odd, pct), Some(share(scale + 1)));
        assert!(u64::from(share(scale + 1)) * 100 >= (scale + 1) * u64::from(pct));
        assert_eq!(history_floor(&mut [1], 1), Some(1));
        assert_eq!(history_floor(&mut [u64::from(u32::MAX) + 1], 100), None);
        // A day's price in milli-credits, rounded up; the docs' sample day of L (V601).
        assert_eq!(history_milli(1.0), Some(scale));
        assert_eq!(
            history_milli(3.63),
            Some((3.63 * scale as f64).ceil() as u64)
        );
        assert_eq!(history_milli(1.0 / (10.0 * scale as f64)), Some(1));
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::MAX] {
            assert_eq!(history_milli(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_commodity_sells_all_it_holds_above_its_floor() {
        let c = &MARKET_MMO;
        let floor = 2 * c.sell_min_milli + 1;
        let terms = commodity_terms(c, floor);
        let mut t = terminal();
        t.stock = c.min_amount;
        assert_eq!(lot(Side::Sell, t, 0, &terms), c.min_amount, "nothing kept");
        t.stock = 15 * c.max_amount;
        assert_eq!(lot(Side::Sell, t, 0, &terms), c.max_amount, "up to the cap");
        let sell = |price| {
            offer(
                Side::Sell,
                t,
                c.max_amount,
                0,
                quote(price, c.max_amount),
                0,
                &terms,
            )
        };
        assert_eq!(sell(floor).expect("at the floor").amount, c.max_amount);
        assert!(sell(floor - 1).is_none());
        assert_eq!((terms.sell_keep, terms.buy_target), (0, 0));
        assert_eq!(commodity_terms(c, 0).sell_min_milli, 1, "never a free sale");
    }

    /// ADR-048 amendment 3: a terminal short of the labs' need (`labs.batch_min`) buys what it
    /// lacks at any price, within the credit floor; at the need the price limit holds again.
    #[test]
    fn the_labs_need_is_bought_at_any_price() {
        let c = &MARKET_MMO;
        let labs = &LABS_MMO;
        let need = need_target(c, labs);
        assert_eq!(need, labs.batch_min);
        let low_target = MarketConfig {
            buy_target: labs.batch_min - 1,
            ..*c
        };
        assert_eq!(need_target(&low_target, labs), low_target.buy_target);
        let unneeded = MarketConfig {
            buy_needed: false,
            ..*c
        };
        assert_eq!(need_target(&unneeded, labs), 0);
        let no_labs = LabsConfig {
            enabled: false,
            ..*labs
        };
        assert_eq!(need_target(c, &no_labs), 0);

        let dear = c.buy_max_milli.saturating_mul(1_000);
        let buy = |t: Terminal, price, credit| {
            offer(
                Side::Buy,
                t,
                lot(Side::Buy, t, 0, c),
                needed_lot(t, need, c),
                quote(price, c.max_amount),
                credit,
                c,
            )
        };
        let mut t = terminal();
        assert_eq!(needed_lot(t, need, c), need.min(c.max_amount));
        assert_eq!(
            buy(t, dear, u64::MAX)
                .expect("the need at any price")
                .amount,
            need.min(c.max_amount)
        );
        assert_eq!(
            buy(t, c.buy_max_milli, u64::MAX)
                .expect("within the limit")
                .amount,
            lot(Side::Buy, t, 0, c),
            "toward the fill target"
        );
        t.stock = need - 1;
        assert_eq!(needed_lot(t, need, c), c.min_amount, "the smallest deal");
        t.free = c.min_amount - 1;
        assert_eq!(needed_lot(t, need, c), t.free, "within the free room");
        t = terminal();
        t.stock = need;
        assert_eq!(needed_lot(t, need, c), 0);
        assert!(buy(t, dear, u64::MAX).is_none(), "the limit again");
        assert!(buy(t, c.buy_max_milli, u64::MAX).is_some());

        // The credit floor bounds a dear purchase.
        t.stock = 0;
        let floor = u64::from(c.credit_floor) * u64::from(MARKET_CREDIT_SCALE);
        let cost = u64::from(c.min_amount) * u64::from(dear);
        assert_eq!(
            buy(t, dear, spendable(floor + cost, c))
                .expect("funded")
                .amount,
            c.min_amount
        );
        assert!(buy(t, dear, spendable(floor + cost - 1, c)).is_none());
        assert!(
            offer(
                Side::Buy,
                t,
                lot(Side::Buy, t, 0, c),
                0,
                quote(dear, c.max_amount),
                u64::MAX,
                c
            )
            .is_none(),
            "no need, no dear purchase"
        );
    }

    /// ADR-048 amendment 3: a purchase above the price limit is made only from a book read whole,
    /// since an order the read did not reach could be cheaper; a sale or a purchase within the
    /// limit is made from any read.
    #[test]
    fn a_dear_purchase_needs_the_whole_book() {
        let c = &MARKET_MMO;
        let deal = |price_milli| Deal {
            amount: c.min_amount,
            price_milli,
            fee: 0,
        };
        let dear = c.buy_max_milli + 1;
        let id = |b: &Best<u32>, whole| b.clone().take(whole).map(|(_, i)| i);
        let mut b = Best::default();
        assert_eq!(id(&b, true), None);
        b.offer(deal(dear), 1, Side::Buy, c);
        b.offer(deal(dear + 1), 2, Side::Buy, c);
        assert_eq!(id(&b, true), Some(1), "the cheapest, however dear");
        assert_eq!(
            id(&b, false),
            None,
            "a partial read buys within the limit only"
        );
        b.offer(deal(c.buy_max_milli), 3, Side::Buy, c);
        assert_eq!((id(&b, true), id(&b, false)), (Some(3), Some(3)));

        let mut s = Best::default();
        s.offer(deal(c.sell_min_milli), 4, Side::Sell, c);
        s.offer(deal(c.sell_min_milli + 1), 5, Side::Sell, c);
        assert_eq!((id(&s, true), id(&s, false)), (Some(5), Some(5)));

        // A quote priced worse than the best so far is passed over unread; one that ties may
        // still win on fee or volume.
        assert!(!Best::<u32>::default().beaten(dear, Side::Buy));
        let p = c.buy_max_milli;
        assert!(b.beaten(p + 1, Side::Buy) && !b.beaten(p, Side::Buy));
        let q = c.sell_min_milli + 1;
        assert!(s.beaten(q - 1, Side::Sell) && !s.beaten(q, Side::Sell));
    }

    #[test]
    fn the_bank_target_pays_the_largest_deals_fee_at_any_range() {
        let c = &MARKET_MMO;
        assert_eq!(bank_target(c), c.energy_keep + c.max_amount);
        for range in [0, 1, 10, 30, 100, 255, u32::MAX / 2] {
            let fee = terminal_fee(c.max_amount, range);
            assert!(fee <= c.max_amount, "range {range}: fee {fee}");
            assert!(c.energy_keep + fee <= bank_target(c));
            for amount in (1..=c.max_amount).step_by(37) {
                assert!(
                    terminal_fee(amount, range) <= amount,
                    "range {range}, amount {amount}"
                );
            }
        }
    }

    #[test]
    fn a_bank_fills_its_terminal_and_ends() {
        let c = MARKET_MMO;
        let mut snap = Snapshot::default();
        snap.begin(TickContext::from_raw(1, 20, 500.0, 10_000));
        let at = Position::new(
            RoomCoordinate::new(20).expect("x"),
            RoomCoordinate::new(20).expect("y"),
            "E1N1".parse().expect("room"),
        );
        let h = snap
            .structures
            .push(ObjectKey(1), || {
                Ok(StructureStatic {
                    kind: StructureType::Terminal,
                    pos: at,
                })
            })
            .expect("terminal");
        let room = at.room_name();
        let other: RoomName = "E2N1".parse().expect("room");
        let target = bank_target(&c);
        let low = c.energy_keep / 2;
        let now = 1_000;
        let until = now + 2 * Slot::interval(&c);
        let mut banks = Banks::default();
        let plan = |banks: &mut Banks, t, energy: Option<u32>, exists, hauled, standard, cfg| {
            banks
                .plan(t, |_| energy, |_| exists, |_| hauled, standard, cfg)
                .to_vec()
        };

        assert!(banks.ask(room, h, at, low, TERMINAL_CAPACITY, now, &c));
        assert!(
            !banks.ask(room, h, at, low, TERMINAL_CAPACITY, now, &c),
            "the same bank"
        );
        assert_eq!(banks.started(), 1);
        // Given to the haulers while the Standard tier runs and the room is hauled, and read.
        assert_eq!(
            plan(&mut banks, now, None, true, true, true, &c),
            [(room, h, at, target - low)]
        );
        assert_eq!(banks.read(), Some(room));
        // Not hauled, or the Standard tier off: none given, nothing read, still open.
        assert!(plan(&mut banks, now, None, true, false, true, &c).is_empty());
        assert_eq!(banks.read(), None);
        assert!(plan(&mut banks, now, None, true, true, false, &c).is_empty());
        assert!(banks.bank().is_some());
        // A read shows what was brought; full, it ends.
        let near = target - c.min_amount;
        assert_eq!(
            plan(&mut banks, now + 1, Some(near), true, true, true, &c),
            [(room, h, at, c.min_amount)]
        );
        assert!(plan(&mut banks, now + 2, Some(target), true, true, true, &c).is_empty());
        assert!(banks.bank().is_none());

        // The free room at the ask, less what was brought since, bounds the want.
        let free = c.min_amount;
        banks.ask(room, h, at, low, free, now, &c);
        assert_eq!(
            plan(&mut banks, now, None, true, true, true, &c),
            [(room, h, at, free)]
        );
        let half = free / 2;
        assert_eq!(
            plan(&mut banks, now, Some(low + half), true, true, true, &c),
            [(room, h, at, free - half)]
        );
        assert!(plan(&mut banks, now, Some(low + free), true, true, true, &c).is_empty());
        assert!(banks.bank().is_none(), "no room left");

        // Two intervals after the last ask.
        banks.ask(room, h, at, low, TERMINAL_CAPACITY, now, &c);
        assert!(!plan(&mut banks, until - 1, None, true, true, true, &c).is_empty());
        assert!(plan(&mut banks, until, None, true, true, true, &c).is_empty());
        assert!(banks.bank().is_none());
        banks.ask(room, h, at, low, TERMINAL_CAPACITY, now, &c);
        banks.ask(room, h, at, low, TERMINAL_CAPACITY, until - 1, &c);
        assert!(
            !plan(&mut banks, until, None, true, true, true, &c).is_empty(),
            "asked again"
        );

        // The terminal gone, or the market off.
        assert!(plan(&mut banks, now, None, false, true, true, &c).is_empty());
        assert!(banks.bank().is_none());
        banks.ask(room, h, at, low, TERMINAL_CAPACITY, now, &c);
        let off = MarketConfig {
            enabled: false,
            ..c
        };
        assert!(plan(&mut banks, now, None, true, true, true, &off).is_empty());
        assert!(banks.bank().is_none());

        // Another room's ask starts another bank.
        let started = banks.started();
        assert!(banks.ask(room, h, at, low, TERMINAL_CAPACITY, now, &c));
        assert!(banks.ask(other, h, at, low, TERMINAL_CAPACITY, now, &c));
        assert_eq!(banks.started(), started + 2);
    }
}
