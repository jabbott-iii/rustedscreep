//! The siege breaker's survival rules (ROADMAP P11.4, SPEC §4b, ADR-064): each tick in its target
//! room, whether the breaker stays on its plan or leaves, and why. SPEC §4b: "continuously evaluate
//! incoming tower damage against remaining TOUGH hits. Retreat when survival time drops below
//! time-to-objective, and when boosts are gone or the creep is not paying off. Add a 'no regrets'
//! retreat threshold to configuration." Pure Rust: the sorties call it each tick a breaker spends in
//! its target room (P11.5, ADR-065, [`super::sorties`]).
//!
//! # One tick
//!
//! [`Survival::judge`] runs after the breach's tick ([`super::breaker_breach::Breach::tick`]), on
//! the same read of the room, and weighs the rules below in order. The first that fails gives the
//! reason the breaker leaves ([`Why`]); with none failing it stays. Leaving is for good: P11.5 walks
//! it home and a spawn recycles it, as the squads' Leave does (ADR-058, the user's "Leave and
//! recycle"), so its energy and boosts come back at the share of life it has left (V541, V542).
//!
//! 1. **No WORK part with hits** ([`Why::NoWork`]): it has nothing to dismantle with (a part acts
//!    only with hits left, V286; ADR-063's contract for P11.5).
//! 2. **Boosts gone** ([`Why::ToughGone`], the SPEC's "boosts are gone"): its TOUGH parts' hits are
//!    spent ([`Breaker::tough_left`]). Damage takes the front parts' hits first (V283), and a TOUGH
//!    part's boost reduces only what a part with hits left absorbs (V287), so once they are gone the
//!    WORK parts take the fire whole. The squads leave on the same sign (ADR-058, `tough_gone`).
//! 3. **Not paying off** ([`Why::Stalled`], the user's "Stalled strikes"): what it strikes of what
//!    must fall has taken no hits off for `breaker.payoff_ticks` ticks of strikes in a row
//!    ("Stalled strikes" below).
//! 4. **Survival against the time to its objective** (the user's "Worst defender"): from where it
//!    stands, its TOUGH hits left must cover the most fire any defender can land before what must
//!    still fall has fallen, and its life must last until then. The check is the body solver's own
//!    (ADR-061), run from now ("The fight from now" below). It fails as [`Why::Survival`] (the TOUGH
//!    hits do not cover it), [`Why::Outrepaired`] (every tower's repair at least matches the
//!    dismantle, so nothing bounds the fall), or [`Why::Life`] (it dies of age first).
//! 5. **No regrets** ([`Why::NoRegrets`], the user's "Reserve after the kill"): once it has
//!    destroyed a target, it starts the next one only if rule 4 holds with a reserve held back:
//!    the TOUGH hits the walk out of the room costs, plus `breaker.no_regrets_pct` of it ("The
//!    reserve" below). The first target is finished as its plan sized it (ADR-061's "Kill, then the
//!    rules"), and a target it started is finished while rule 4 holds without the reserve.
//!
//! # The fight from now
//!
//! The body solver (ADR-061) sizes a breaker so that, whatever the towers do each tick (fire at it,
//! or repair what it strikes, before or after its strike), what it must break falls within its life
//! before the fire wears through its TOUGH parts. [`Survival::judge`] runs that bound
//! ([`super::breaker::fight`]) from the breaker's state now:
//! - **The lead**: the ticks its fatigue holds it on its tile, and the tick it steps off, under the
//!   fire on that tile, when it still has a way to walk. Fatigue: `ceil(fatigue / (MOVE_POWER ×
//!   MOVE parts × boost))` ticks (V55).
//! - **The approach**: the way's tiles still to walk to its post ([`Breach::way_left`]), each step's
//!   ticks from the fatigue rules on its ground ([`super::breaker::step_ticks`], V54), under every
//!   tower's fire on that tile.
//! - **The objective**: what must still fall ([`Breach::falls`]), in order, with its hits as read
//!   this tick ("The read" below).
//! - **The towers**: every tower the last whole read held, whatever its energy. A tower needs
//!   `TOWER_ENERGY_COST` to fire or repair (V281), but its owner can refill a dry one at any tick,
//!   so the rules count it as armed. Each fires, during the kill, its most on any tile the breaker
//!   strikes from ([`struck_from`]: the post for the target and the rampart on it, the tile before
//!   each barrier on the way), and repairs its most on any structure that must fall, both by range
//!   (V239, V533) times `offense.fire_margin_pct`.
//!
//! A breaker that meets what its plan was sized against does not leave on this rule: any tick's
//! state lies on some schedule of the defender the plan covered, and the bound from it covers the
//! rest of that schedule. A test plays planned breakers against defenders that switch at random to
//! check it.
//!
//! **The read.** The bound needs the hits of everything that must still fall, not only of what
//! is in reach, so each tick's read holds [`to_read`]: what the breach names ([`Breach::keep`],
//! the structures within range 1) and every structure that must fall, read by id. That is a few
//! more reads a tick than the breach alone needs (at most one more per structure that must fall,
//! usually two: the target and its rampart). Without them, the rules would have to assume every
//! tower repaired each unread structure on every tick since it was last read; the towers repair
//! one structure each a tick, so that counts one tower's repair once per unread structure, and a
//! planned breaker would leave for nothing. A read that still lacks one (P11.5's to fill) falls
//! back to that assumption, up to the structure's maximum (V534): it can only make the breaker
//! leave sooner.
//!
//! **The fire seen.** The model counts only towers. When the hits the breaker lost on the last
//! tick, worked back through its TOUGH boost, come to more fire than every tower could land on the
//! tile it stood on (with the margin), the difference is fire the model does not see: defender
//! creeps, or a power creep's `PWR_OPERATE_TOWER` above the margin (V467). It joins every tick of
//! the fight from now, and of the reserve, as fire no tower trades for repair
//! ([`super::breaker::Towers::with_extra`]). Fire that stays under the towers' own total (creeps
//! firing while the towers repair) is not seen this way; the TOUGH hits it costs are, since every
//! check starts from the hits the breaker has. The loss is weighed against the towers that could
//! fire on that tick, before a whole read refreshes them, and only when the last judgment was on
//! the tick before: the hits lost over a tick the rules missed (a cut budget, no read) are not one
//! tick's fire, and counting them so would make the breaker leave for good.
//!
//! # The reserve
//!
//! The walk out is the way back along the tiles the breaker walked in the room, loops left out, to
//! the edge tile it entered by: every one of them let it pass. It is priced like the approach: one
//! tick on the tile it starts from before it leaves, the lead there, then each step's ticks on its
//! ground under every tower's fire there (with the margin and the fire seen), up to the tile before
//! the edge. A step onto an edge tile moves the creep to the next room at the tick's end (V151), out
//! of the towers' reach. The reserve is that loss plus `breaker.no_regrets_pct` of it.
//!
//! The tick before it leaves is the kill tick or a tick spent waiting. Rule 4's worst fire counts
//! the ticks before the kill only: the strike that fells the target runs before that tick's fire
//! lands (V278), so the kill tick's fire on the post is the reserve's. With no plan, the breaker
//! that stays spends this tick where it stands waiting for the next whole read.
//!
//! The reserve is held for the walk out from where the breaker will stand when it leaves:
//! - **Starting the next target**, from that target's post: the kill tick there, then back along
//!   the way it will walk to the post ([`Breach::way_left`]), then along its trail. The lead on the
//!   post is a whole step's ticks on its ground, the most its fatigue can hold it there after the
//!   fall. A way that crosses the trail makes the real walk out shorter, never longer. So a breaker
//!   that starts a target has, after the fall, TOUGH hits for the walk out at the fire the model
//!   counts, and the reserve's percentage to spare.
//! - **With no plan** (its target just fell, before the next whole read), from where it stands:
//!   this tick, then the lead, its fatigue's wait and the tick it steps off. With fewer TOUGH hits
//!   than that reserve, no next target can start, so it leaves at once. The same holds when the
//!   next target's plan names a structure no read has held yet: the rules cannot weigh it, and
//!   after a kill they do not start what they cannot weigh.
//!
//! The walk out is unknown, and taken as more than any TOUGH hits, when the trail began off an edge
//! tile or skipped a tile (a tick the rules did not see) or the breaker has no MOVE part with hits:
//! then after its first kill it leaves.
//!
//! [`Survival::way_out`] gives the way from where it stands for P11.5's retreat, so the breaker
//! leaves along the way its reserve priced.
//!
//! # Stalled strikes
//!
//! Rule 4 requires the dismantle to beat every tower's repair. Then each strike lowers the struck
//! structure's hits below the fewest seen on it, in either order of the strike and the repairs
//! (ADR-057 amendment 1: each tick's remainder is below its hits whenever the strike beats the
//! repair), or it falls. A tick whose read shows neither, after a strike, counts one; a new low or a
//! fall ends the count; a strike on another structure starts it again, and a tick with no strike
//! leaves it. A strike after a tick with no strike, or after ticks the rules missed, measures from
//! its own read, since the repairs in between met no strike. Only strikes on what must fall count: rule 4 bounds nothing else, and the towers may
//! well out-repair a structure struck in passing, so such a strike counts as none. A stall means
//! what the model leaves out: a power creep's `PWR_FORTIFY` (a rampart
//! takes no damage while it lasts, V519), creeps repairing, a rebuild. Under fire, rule 4 usually
//! leaves first, since a stall keeps the fall far off; rule 3 catches a stall that costs only life.
//!
//! # Left out
//!
//! The target room's safe mode, the ally list, and a breach that is `Done` or has `NoWay` are P11.5's
//! to check, as the squads' fight does (ADR-058). The telemetry of a sortie is P11.6's; each
//! [`Judgment`] carries the figures it logs. Rules 1 to 3 need no plan; rules 4 and 5 judge the
//! breach's current plan, and with none (its target just fell, before the next whole read), only
//! the reserve is weighed.

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    DISMANTLE_POWER, MOVE_POWER, Part, StructureType, TOWER_POWER_ATTACK, TOWER_POWER_REPAIR,
};

use super::boosts::Breach as Hits;
use super::boosts::{multiplier, tough_ratio};
use super::breaker::{
    Exposed, Fighter, Fought, Ground, TowerFire, Towers, Unheld, dismantle_multiplier, fight,
    scaled, step_ticks, survival_ticks, tough_loss,
};
use super::breaker_breach::{Breach, Known, Orders, View};
use super::sim::MAX_TOWERS;
use super::sortie::Building;
use crate::config::Config;
use crate::defense::tower_amount;
use crate::movement::{BLOCKED, TerrainKind, Tile};
use crate::snapshot::BodyPartRead;

/// An unboosted TOUGH part's damage ratio, in hundredths.
const UNBOOSTED: u32 = 100;

/// The breaker as this tick's read gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Breaker {
    /// Its hits. Unit: hit points.
    pub hits: u32,
    /// Its parts. Unit: parts.
    pub parts: u32,
    /// Its TOUGH parts, which lead its body (ADR-061). Unit: parts.
    pub tough: u32,
    /// Its TOUGH boost's damage ratio, in hundredths: 100 unboosted
    /// ([`super::boosts::tough_ratio`]).
    pub ratio: u32,
    /// Its parts that weigh: TOUGH and WORK, dead ones too (V284). Unit: parts.
    pub weight: u32,
    /// Its MOVE parts with hits (V284). Unit: parts.
    pub moves: u32,
    /// Its MOVE boost's `fatigue` multiplier, 1 unboosted.
    pub fatigue_mult: u32,
    /// Unit: ticks.
    pub ticks_to_live: u32,
}

impl Breaker {
    /// The breaker as the snapshot reads it (P11.5, ADR-065), and its dismantle a tick: `parts` in
    /// body order, with its `hits` and `ticks_to_live`. Damage takes the front parts first (V283),
    /// so the parts with hits are the last `ceil(hits / BODYPART_HITS)`. A part acts only with hits
    /// (V286), and every part but MOVE weighs, dead ones too (V284; a breaker carries no CARRY
    /// part). A partly boosted body (a lab ran short) counts at its worst, as ADR-064's contract
    /// asks: the damage ratio of its least boosted TOUGH part with hits, and the `fatigue`
    /// multiplier of its least boosted MOVE part with hits. The dismantle is each WORK part with
    /// hits at its own boost: `DISMANTLE_POWER` times the boost's multiplier (V316, V537).
    ///
    /// Uses: rustedscreep_consts::{DISMANTLE_POWER, extra::BODYPART_HITS};
    /// [`super::boosts::tough_ratio`], [`super::boosts::multiplier`],
    /// [`super::breaker::dismantle_multiplier`].
    pub fn of_body(parts: &[BodyPartRead], hits: u32, ticks_to_live: u32) -> (Self, u32) {
        let count = u32::try_from(parts.len()).unwrap_or(u32::MAX);
        let live = hits.div_ceil(BODYPART_HITS).min(count);
        let dead = usize::try_from(count.saturating_sub(live)).unwrap_or(usize::MAX);
        let mut b = Self {
            hits,
            parts: count,
            tough: 0,
            ratio: UNBOOSTED,
            weight: 0,
            moves: 0,
            fatigue_mult: 1,
            ticks_to_live,
        };
        let mut worst_ratio: Option<u32> = None;
        let mut worst_mult: Option<u32> = None;
        let mut dismantle = 0u32;
        for (i, p) in parts.iter().enumerate() {
            let alive = i >= dead;
            match p.part {
                Part::Move => {
                    if alive {
                        b.moves = b.moves.saturating_add(1);
                        let m = p.boost.and_then(|c| multiplier(Part::Move, c)).unwrap_or(1);
                        worst_mult = Some(worst_mult.map_or(m, |w| w.min(m)));
                    }
                }
                Part::Carry => {}
                part => {
                    b.weight = b.weight.saturating_add(1);
                    if part == Part::Tough {
                        b.tough = b.tough.saturating_add(1);
                        if alive {
                            let r = p.boost.and_then(tough_ratio).unwrap_or(UNBOOSTED);
                            worst_ratio = Some(worst_ratio.map_or(r, |w| w.max(r)));
                        }
                    } else if part == Part::Work && alive {
                        let m = p.boost.and_then(dismantle_multiplier).unwrap_or(1);
                        dismantle = dismantle.saturating_add(DISMANTLE_POWER.saturating_mul(m));
                    }
                }
            }
        }
        b.ratio = worst_ratio.unwrap_or(UNBOOSTED);
        b.fatigue_mult = worst_mult.unwrap_or(1);
        (b, dismantle)
    }

    /// Its TOUGH parts' hits left (module docs, rule 2): its hits less what its other parts hold
    /// whole, at most the TOUGH parts' full hits. Damage takes the front parts first (V283) and
    /// nothing heals it. Unit: hit points.
    ///
    /// Uses: rustedscreep_consts::extra::BODYPART_HITS.
    pub fn tough_left(&self) -> u32 {
        let others = self
            .parts
            .saturating_sub(self.tough)
            .saturating_mul(BODYPART_HITS);
        self.hits
            .saturating_sub(others)
            .min(self.tough.saturating_mul(BODYPART_HITS))
    }

    /// The ticks its fatigue `fatigue` holds it before it can step: `ceil(fatigue / (MOVE_POWER ×
    /// moves × boost))` (V55); `None` with fatigue and no MOVE part with hits. Unit: ticks.
    ///
    /// Uses: rustedscreep_consts::MOVE_POWER.
    fn wait(&self, fatigue: u32) -> Option<u32> {
        if fatigue == 0 {
            return Some(0);
        }
        let removes = MOVE_POWER
            .saturating_mul(self.moves)
            .saturating_mul(self.fatigue_mult.max(1));
        (removes > 0).then(|| fatigue.div_ceil(removes))
    }
}

/// Why the breaker leaves (module docs, "One tick").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// No WORK part with hits: nothing to dismantle with.
    NoWork,
    /// Its TOUGH parts' hits are gone: the boosts' armor is spent.
    ToughGone,
    /// What it strikes of what must fall took no hits off for `breaker.payoff_ticks` ticks of
    /// strikes.
    Stalled,
    /// Its TOUGH hits left do not cover the worst fire before what must fall falls.
    Survival,
    /// Every tower's repair at least matches its dismantle: nothing bounds the fall.
    Outrepaired,
    /// Its life ends before what must fall can fall.
    Life,
    /// After a kill, its TOUGH hits left do not cover the next fight and the walk out's reserve.
    NoRegrets,
}

impl Why {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoWork => "no WORK part left",
            Self::ToughGone => "its TOUGH parts are gone",
            Self::Stalled => "its strikes stalled",
            Self::Survival => "its TOUGH parts would not last until the target falls",
            Self::Outrepaired => "the towers' repair matches its dismantle",
            Self::Life => "too little life left to finish",
            Self::NoRegrets => "no reserve left for the walk out",
        }
    }
}

/// What the survival rules decide this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Stay,
    Leave(Why),
}

/// The survival rules' verdict and the figures behind it, for the logs and P11.6's telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Judgment {
    pub verdict: Verdict,
    /// Its TOUGH parts' hits left ([`Breaker::tough_left`]). Unit: hit points.
    pub tough: u32,
    /// The ticks those hits take every tower's fire on its tile (with the margin and the fire
    /// seen); `u32::MAX` with no fire. Unit: ticks.
    pub survival: u32,
    /// The most ticks until what must fall has fallen, whatever the towers do: the lead, the walk to
    /// the post, and the latest fall ([`super::breaker::Fought`]); `None` when rule 4 was not
    /// weighed or nothing bounds the fall. Unit: ticks.
    pub to_objective: Option<u32>,
    /// The reserve held back for the walk out (module docs), `u32::MAX` when unknown; `None` before
    /// the first kill. Unit: hit points.
    pub reserve: Option<u32>,
    /// The fire seen beyond the towers' on the last tick, after the margin. Unit: hit points.
    pub extra: u32,
}

/// What a tick's rules share: the game tick, `offense.fire_margin_pct`, and the fire seen.
#[derive(Clone, Copy)]
struct Tick {
    now: u32,
    margin: u32,
    extra: u32,
}

/// What must fall, with its hits when a read last held it.
#[derive(Clone, Copy, Debug)]
struct Seen {
    known: Known,
    hits: u32,
    hits_max: u32,
    /// The tick of that read.
    at: u32,
}

/// One breaker's survival rules (module docs), kept from its first tick in the target room until
/// it leaves.
#[derive(Clone, Debug, Default)]
pub struct Survival {
    /// The tiles of the towers the last whole read held, whatever their energy (module docs, "The
    /// fight from now").
    towers: Vec<Tile>,
    /// The tiles it walked in the room, loops left out, from the one it entered on; the last is
    /// where it stands.
    trail: Vec<Tile>,
    /// The trail did not begin on an edge tile, or it skipped a tile: the way out is unknown.
    lost: bool,
    /// Its hits, TOUGH hits left, and tile at the last judgment, and that judgment's game tick.
    last: Option<(u32, u32, Tile, u32)>,
    /// The targets it destroyed.
    kills: u32,
    /// The target it started and finishes while rule 4 holds (module docs, rule 5).
    committed: Option<Known>,
    /// What must fall, with the hits last read.
    seen: Vec<Seen>,
    /// What it struck on the last tick.
    struck: Option<Known>,
    /// The structure it strikes and the fewest hits seen on it.
    low: Option<(Known, u32)>,
    /// Ticks of strikes in a row with no new low and no fall.
    stall: u32,
    /// Scratch: the approach's steps.
    approach: Vec<Exposed>,
    /// Scratch: what must fall, with its hits now.
    objective: Vec<Hits>,
    /// Scratch: the tiles the breaker strikes from.
    posts: Vec<Tile>,
}

impl Survival {
    /// The targets it destroyed.
    pub fn kills(&self) -> u32 {
        self.kills
    }

    /// The walk out (module docs, "The reserve"): the tiles back along its walk, the edge tile it
    /// entered by last, the one it stands on left out; `None` when unknown.
    pub fn way_out(&self) -> Option<impl Iterator<Item = Tile> + '_> {
        (!self.lost).then(|| self.trail.iter().rev().skip(1).copied())
    }

    /// The breaker's tick (module docs, "One tick"): after the breach's `tick` gave `orders` on the
    /// read `v`, at game tick `now`. Call it on every tick the breach runs, from the tick the
    /// breaker enters the room: a tick it misses loses the walk out.
    pub fn judge(
        &mut self,
        v: &View<'_>,
        me: &Breaker,
        breach: &Breach,
        orders: &Orders,
        now: u32,
        cfg: &Config,
    ) -> Judgment {
        let margin = cfg.offense.fire_margin_pct;
        // The last judgment was on the tick before: this read shows one tick since it.
        let fresh = self
            .last
            .is_some_and(|(.., then)| then.checked_add(1) == Some(now));
        // Against the towers that could fire on the last tick, before this read refreshes them.
        let extra = if fresh { self.extra(me, margin) } else { 0 };
        self.last = Some((me.hits, me.tough_left(), v.at, now));
        if v.whole {
            self.towers.clear();
            self.towers.extend(
                v.buildings
                    .iter()
                    .filter(|b| b.kind == StructureType::Tower)
                    .map(|b| b.tile)
                    .take(MAX_TOWERS),
            );
        }
        self.walk(v.at);
        if orders.fell.is_some_and(|f| f.target) {
            self.kills = self.kills.saturating_add(1);
            self.committed = None;
        }
        self.remember(breach.falls(), v.buildings, now);
        self.progress(v.buildings, orders, fresh);
        let tough = me.tough_left();
        let here = self.per_tick(v.at, me.ratio, margin, extra);
        let mut j = Judgment {
            verdict: Verdict::Stay,
            tough,
            survival: survival_ticks(tough, here),
            to_objective: None,
            reserve: None,
            extra,
        };
        j.verdict = if v.dismantle == 0 {
            Verdict::Leave(Why::NoWork)
        } else if me.tough > 0 && tough == 0 {
            Verdict::Leave(Why::ToughGone)
        } else if self.stall >= cfg.breaker.payoff_ticks.max(1) {
            Verdict::Leave(Why::Stalled)
        } else {
            let t = Tick { now, margin, extra };
            self.weigh(v, me, breach, t, cfg.breaker.no_regrets_pct, &mut j)
        };
        j
    }

    /// Rules 4 and 5 (module docs), with `no_regrets_pct` (`breaker.no_regrets_pct`).
    fn weigh(
        &mut self,
        v: &View<'_>,
        me: &Breaker,
        breach: &Breach,
        t: Tick,
        no_regrets_pct: u32,
        j: &mut Judgment,
    ) -> Verdict {
        let reserve = |back: &[Tile]| {
            self.way_out_loss(v, me, t, back)
                .map_or(u32::MAX, |l| scaled(l, no_regrets_pct.saturating_add(100)))
        };
        if self.kills == 0 {
            j.reserve = None;
        } else if let Some(aim) = breach.aim()
            && self.committed != Some(aim.target)
        {
            j.reserve = Some(reserve(breach.way_left()));
        } else {
            j.reserve = Some(reserve(&[]));
        }
        let Some(aim) = breach.aim() else {
            // No plan this tick: no next target can start below the reserve from here.
            return if j.reserve.is_some_and(|r| j.tough < r) {
                Verdict::Leave(Why::NoRegrets)
            } else {
                Verdict::Stay
            };
        };
        // A next target, after a kill: rule 5 holds the reserve back.
        let next = self.kills > 0 && self.committed != Some(aim.target);
        let held = if next { j.reserve.unwrap_or(0) } else { 0 };
        let Some(out) = self.fight_now(v, me, breach, t, j.tough) else {
            // A structure that must fall was never read: rule 4 cannot be weighed. Before the first
            // kill, or on a started target, it keeps on; a next target it cannot weigh does not
            // start.
            return if next {
                Verdict::Leave(Why::NoRegrets)
            } else {
                Verdict::Stay
            };
        };
        let out = match out {
            Ok(out) => out,
            Err(Unheld::Approach) => return Verdict::Leave(Why::Survival),
            Err(Unheld::Never) => return Verdict::Leave(Why::Outrepaired),
        };
        let to_objective = out.approach_ticks.saturating_add(out.etk_latest);
        j.to_objective = Some(to_objective);
        if out.worst > u64::from(out.left) {
            Verdict::Leave(Why::Survival)
        } else if to_objective > me.ticks_to_live {
            Verdict::Leave(Why::Life)
        } else if out.worst.saturating_add(u64::from(held)) > u64::from(out.left) {
            Verdict::Leave(Why::NoRegrets)
        } else {
            self.committed = Some(aim.target);
            Verdict::Stay
        }
    }

    /// The fight from now (module docs) with `tough` TOUGH hits; `None` when a structure that must
    /// fall was never read.
    ///
    /// Uses: rustedscreep_consts::{TOWER_POWER_ATTACK, TOWER_POWER_REPAIR} (through
    /// [`tower_amount`]); [`fight`].
    fn fight_now(
        &mut self,
        v: &View<'_>,
        me: &Breaker,
        breach: &Breach,
        t: Tick,
        tough: u32,
    ) -> Option<Result<Fought, Unheld>> {
        let Tick { now, margin, extra } = t;
        let way = breach.way_left();
        let falls = breach.falls();
        let lead = if way.is_empty() {
            0
        } else {
            me.wait(v.fatigue).map_or(u32::MAX, |w| w.saturating_add(1))
        };
        self.approach.clear();
        for &w in way {
            self.approach.push(Exposed {
                ground: ground(v, w),
                fire: self.fire_at(w),
            });
        }
        struck_from(v.at, way, falls, &mut self.posts);
        self.objective.clear();
        for k in falls {
            let s = self.seen.iter().find(|s| s.known == *k)?;
            let since = now.saturating_sub(s.at);
            let repair = self
                .towers
                .iter()
                .map(|&w| {
                    scaled(
                        tower_amount(TOWER_POWER_REPAIR, u32::from(w.range(k.tile))),
                        margin,
                    )
                })
                .fold(0u32, u32::saturating_add);
            let hits_max = s.hits_max.max(s.hits);
            self.objective.push(Hits {
                hits: s
                    .hits
                    .saturating_add(repair.saturating_mul(since))
                    .min(hits_max),
                hits_max,
            });
        }
        let mut each = [TowerFire { fire: 0, repair: 0 }; MAX_TOWERS];
        for (slot, &w) in each.iter_mut().zip(&self.towers) {
            let fire = self
                .posts
                .iter()
                .map(|&p| tower_amount(TOWER_POWER_ATTACK, u32::from(w.range(p))))
                .max()
                .unwrap_or(0);
            let repair = falls
                .iter()
                .map(|k| tower_amount(TOWER_POWER_REPAIR, u32::from(w.range(k.tile))))
                .max()
                .unwrap_or(0);
            *slot = TowerFire { fire, repair };
        }
        let count = self.towers.len().min(MAX_TOWERS);
        let towers = Towers::new(each.get(..count).unwrap_or(&[]), margin).with_extra(extra);
        let f = Fighter {
            tough_hits: tough,
            ratio: me.ratio,
            dismantle: v.dismantle,
            weight: me.weight,
            moves: me.moves,
            fatigue: me.fatigue_mult,
            lead,
            lead_fire: self.fire_at(v.at),
        };
        Some(fight(
            &f,
            &towers,
            &self.approach,
            &self.objective,
            margin,
            u32::MAX,
        ))
    }

    /// Adds `at` to the trail (module docs, "The reserve"): a tile it walked before cuts the loop
    /// since; a first tile off an edge, or a tile beyond range 1 of the last, loses the way out.
    fn walk(&mut self, at: Tile) {
        match self.trail.last() {
            None => {
                self.lost = !at.is_edge();
                self.trail.push(at);
            }
            Some(&last) if last == at => {}
            Some(&last) => {
                if let Some(i) = self.trail.iter().position(|&t| t == at) {
                    self.trail.truncate(i.saturating_add(1));
                } else {
                    if last.range(at) > 1 {
                        self.lost = true;
                    }
                    self.trail.push(at);
                }
            }
        }
    }

    /// The fire seen beyond the towers' on the last tick (module docs, "The fire seen"), after the
    /// margin: the least fire that costs the hits it lost ([`least_fire`]), less every tower's fire
    /// on the tile it stood on, with the margin. The caller asks only when the last judgment was on
    /// the tick before: the hits lost over more ticks are not one tick's fire. Unit: hit points.
    fn extra(&self, me: &Breaker, margin: u32) -> u32 {
        let Some((hits, tough, at, _)) = self.last else {
            return 0;
        };
        let raw = least_fire(hits.saturating_sub(me.hits), tough, me.ratio);
        let towers = u64::from(scaled(self.fire_at(at), margin));
        u32::try_from(raw.saturating_sub(towers)).unwrap_or(u32::MAX)
    }

    /// Records the hits of what must fall that the read holds, and forgets what no longer must.
    fn remember(&mut self, falls: &[Known], buildings: &[Building], now: u32) {
        self.seen.retain(|s| falls.contains(&s.known));
        for &k in falls {
            let Some(b) = k.find(buildings) else {
                continue;
            };
            let s = Seen {
                known: k,
                hits: b.hits,
                hits_max: b.hits_max,
                at: now,
            };
            match self.seen.iter_mut().find(|x| x.known == k) {
                Some(x) => *x = s,
                None => self.seen.push(s),
            }
        }
    }

    /// Rule 3's count (module docs, "Stalled strikes"): the last tick's strike against this read,
    /// when `fresh` (the last judgment was on the tick before), then this tick's strike.
    fn progress(&mut self, buildings: &[Building], orders: &Orders, fresh: bool) {
        let struck = self.struck.take().filter(|_| fresh);
        if let Some(k) = struck {
            if orders.fell.is_some_and(|f| f.known == k) {
                self.low = None;
                self.stall = 0;
            } else if let Some(b) = k.find(buildings)
                && let Some((lk, lh)) = self.low
                && lk == k
            {
                if b.hits < lh {
                    self.low = Some((k, b.hits));
                    self.stall = 0;
                } else {
                    self.stall = self.stall.saturating_add(1);
                }
            }
        }
        if let Some(st) = orders.dismantle.filter(|st| !st.passing) {
            let hits = st.known.find(buildings).map_or(u32::MAX, |b| b.hits);
            if self.low.is_none_or(|(lk, _)| lk != st.known) {
                self.low = Some((st.known, hits));
                self.stall = 0;
            } else if struck != Some(st.known) {
                // Not struck on the tick before (no strike, or a tick the rules missed): the
                // repairs since count against no strike, so the low starts again from this read and
                // the count stands.
                self.low = Some((st.known, hits));
            }
            self.struck = Some(st.known);
        }
    }

    /// The TOUGH hits the walk out costs (module docs, "The reserve") once the breaker has walked
    /// `back` (the way to the next target's post; empty for the walk out from where it stands);
    /// `None` when unknown.
    ///
    /// Uses: [`step_ticks`] (rustedscreep_consts::{MOVE_COST_ROAD, MOVE_COST_PLAIN,
    /// MOVE_COST_SWAMP, MOVE_POWER}).
    fn way_out_loss(&self, v: &View<'_>, me: &Breaker, t: Tick, back: &[Tile]) -> Option<u32> {
        let Tick { margin, extra, .. } = t;
        if self.lost {
            return None;
        }
        // The trail past the edge tile it entered by, which the walk out steps onto last.
        let (_, walked) = self.trail.split_first()?;
        // The tick before it leaves, on the tile it leaves from: the kill tick, whose fire lands
        // after the strike that fells the target (V278), or this tick, spent waiting for a plan.
        let start = back.last().copied().unwrap_or(v.at);
        let held = u64::from(self.per_tick(start, me.ratio, margin, extra));
        if back.is_empty() && walked.is_empty() {
            // It stands on the edge tile it entered by, and leaves the room at the tick's end.
            return Some(u32::try_from(held).unwrap_or(u32::MAX));
        }
        if me.moves == 0 {
            return None;
        }
        let step = |w: Tile| {
            let ticks = step_ticks(me.weight, ground(v, w).cost(), me.moves, me.fatigue_mult);
            u64::from(ticks).saturating_mul(u64::from(self.per_tick(w, me.ratio, margin, extra)))
        };
        // The lead, then the tiles it steps onto: back along `back` to its tile, then along the
        // trail.
        let (lead, onto, trail) = match back.split_last() {
            // The most its fatigue holds it on the post after the fall, and the tick it leaves;
            // then every tile of the trail but the entry, its own included.
            Some((&post, before)) => (step(post), before, walked),
            None => {
                let ticks = me.wait(v.fatigue)?.saturating_add(1);
                let here = u64::from(ticks).saturating_mul(held);
                let rest = walked.split_last().map_or(&[][..], |(_, rest)| rest);
                (here, &[][..], rest)
            }
        };
        let loss = onto
            .iter()
            .rev()
            .chain(trail.iter().rev())
            .fold(held.saturating_add(lead), |sum, &w| {
                sum.saturating_add(step(w))
            });
        Some(u32::try_from(loss).unwrap_or(u32::MAX))
    }

    /// Every tower's fire on `t` a tick, before the margin (V239). Unit: hit points.
    ///
    /// Uses: rustedscreep_consts::TOWER_POWER_ATTACK (through [`tower_amount`]).
    fn fire_at(&self, t: Tile) -> u32 {
        self.towers
            .iter()
            .map(|&w| tower_amount(TOWER_POWER_ATTACK, u32::from(w.range(t))))
            .fold(0u32, u32::saturating_add)
    }

    /// The TOUGH hits a tick on `t` costs: every tower's fire with the margin, and the fire seen
    /// ([`tough_loss`]). Unit: hit points.
    fn per_tick(&self, t: Tile, ratio: u32, margin: u32, extra: u32) -> u32 {
        tough_loss(scaled(self.fire_at(t), margin).saturating_add(extra), ratio)
    }
}

/// The tiles the breaker strikes what must fall from (module docs, "The fight from now"), into
/// `out`, one for each of `falls` in order: on `way` (the tiles still to walk, the post last), the
/// tile before a barrier it must break, which is `at` for the first; else the post, or `at` with no
/// way left. A plan's [`TowerFire::fire`] is each tower's most over these tiles (ADR-064's contract
/// for P11.5), so the rules weigh the fire the plan was sized against.
pub fn struck_from(at: Tile, way: &[Tile], falls: &[Known], out: &mut Vec<Tile>) {
    let post = way.last().copied().unwrap_or(at);
    out.clear();
    out.extend(falls.iter().map(|k| {
        match way.iter().position(|&w| w == k.tile) {
            Some(i) => i
                .checked_sub(1)
                .and_then(|before| way.get(before))
                .copied()
                .unwrap_or(at),
            None => post,
        }
    }));
}

/// What this tick's read must hold by id (module docs, "The read"): what must still fall, then the
/// rest of what the breach names ([`Breach::keep`]).
pub fn to_read(breach: &Breach) -> impl Iterator<Item = Known> + '_ {
    let falls = breach.falls();
    falls.iter().copied().chain(
        breach
            .keep()
            .iter()
            .copied()
            .filter(move |k| !falls.contains(k)),
    )
}

/// The least fire `D` that costs a creep `lost` hits in a tick when its TOUGH parts, of damage ratio
/// `ratio` in hundredths, had `tough` hits at the tick's start (V287: the parts in front absorb
/// first, each boosted TOUGH part saves `(1 − ratio)` of what it absorbs, and the saving is rounded
/// once, so the loss is `D` less the rounded saving). While the loss fits in the TOUGH hits, the
/// TOUGH parts took it all and `lost ≤ D × ratio + 0.5` (rounded, the saving is at most a half
/// below its exact value), so `D ≥ (lost − 0.5) / ratio`, and `D`, a whole number, is at least its ceiling (and
/// when they did not, `D` is past what they absorb, which is more). Past them, the fire went
/// through every TOUGH hit, which saved exactly `tough × (1 − ratio) / ratio`, rounded, so `D ≥
/// lost + floor(tough × (1 − ratio) / ratio)`. Unboosted, `D` is `lost`. Unit: hit points.
pub(crate) fn least_fire(lost: u32, tough: u32, ratio: u32) -> u64 {
    let lost = u64::from(lost);
    let ratio = u64::from(ratio.clamp(1, 100));
    if lost == 0 {
        0
    } else if lost <= u64::from(tough) {
        (2 * lost - 1).saturating_mul(100).div_ceil(2 * ratio)
    } else {
        lost.saturating_add(u64::from(tough).saturating_mul(100 - ratio) / ratio)
    }
}

/// The ground of `t` for a step's fatigue (V54): a road where the grid gives the profile's road
/// cost and that is cheaper than a plain step; else the terrain's swamp or plain. A tile the grid
/// blocks (a barrier broken since its scan) takes its terrain; with no terrain, the grid's swamp
/// cost reads as swamp, and so does a blocked tile, whose ground is unknown. When the profile
/// cannot tell a road from a plain step it reads the slower.
fn ground(v: &View<'_>, t: Tile) -> Ground {
    let c = v.grid.cost(t);
    let p = v.profile;
    if c != BLOCKED && c == p.road && p.road < p.plain {
        return Ground::Road;
    }
    let swamp = match v.terrain {
        Some(tg) => tg.kind(t) == TerrainKind::Swamp,
        None => c == BLOCKED || (c == p.swamp && p.swamp > p.plain),
    };
    if swamp { Ground::Swamp } else { Ground::Plain }
}
