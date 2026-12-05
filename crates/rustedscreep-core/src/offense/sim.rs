//! Combat simulation (ROADMAP P10.5, SPEC §4a, ADR-057): what a squad can expect from a sortie,
//! played tick by tick before it commits, and the verdict that aborts a sortie whose expected loss
//! is too high for the value it would destroy.
//!
//! SPEC §4a asks to "model tower damage falloff by range, heal output and TOUGH damage reduction
//! (applied in body order)", to "simulate expected outcomes before committing", and to
//! "abort/retreat when expected loss exceeds a threshold". The boost plan ([`super::boosts`])
//! already sizes a squad to hold against a target's towers. The simulation plays that squad (or,
//! from P10.6, the squad as it stands in the target room) against the towers and the structures it
//! must break, and says what it destroys, what it loses, and by when.
//!
//! # One tick, in the engine's order
//!
//! A battle ([`Battle`]) is a squad of at most [`MAX_MEMBERS`] creeps that stand at one post, the
//! target room's towers with their ranges to each member and to the structures the squad strikes,
//! the hostile creeps' damage, the structures to destroy in order ([`Objective`]), and the ticks the
//! squad has there. Each tick:
//!
//! 1. **Heals.** Every member that does not strike heals as [`plan_heals`] orders, the order
//!    P10.6's squads will use: the member that carries the most loss first, then in advance of the
//!    tick's damage (ADR-055 amendment 1, the user's "Most damaged first"). Each member's incoming
//!    damage for the plan is every tower's shot that reaches it and the hostile creeps' fire, as
//!    P10.6 will pass it (`formation::exposure`): the squad does not know which towers fire.
//! 2. **Fire.** The towers that fire this tick and the hostile creeps choose their targets after
//!    seeing the heals ([`Aim`]). The engine has both sides choose at once from the tick's start
//!    (V278), so within a tick this defender knows more than a real one; across ticks it keeps one
//!    plan (below).
//! 3. **Damage, then heal.** Each member takes its damage through its boosted TOUGH parts, front
//!    first ([`damage_taken`], V287, V283), then its heals, capped at its maximum. A member at 0
//!    hits or fewer dies (V287): its spawn's and boosts' energy is lost ([`Fighter::cost`]).
//! 4. **Strike.** The strikers alive at the tick's start hit the first standing objective with
//!    their live ATTACK parts (`ATTACK_POWER` a part, boosted, V286, V288): the intents of a tick
//!    are decided before its damage lands (V278). The towers that repair this tick restore that
//!    structure, up to its maximum (V534: a tower repairs only a structure below its maximum). The
//!    engine applies both to a structure at once (V278), one player's intents at a time in an order
//!    the bot does not set (V179), so this plays the slower of the two orders each tick (ADR-057
//!    amendment 1, the user's "Accept and apply"). The strike destroys the structure when it is at
//!    least `min(hits + repair, maximum)`, its hits with the repair first: then it falls in either
//!    order. Otherwise, when the strike alone leaves it standing, the strike first is the slower
//!    order, since a repair before the strike can be capped at the maximum and wasted, and the
//!    structure keeps `min(hits + repair − strike, maximum)`. When the strike alone would destroy
//!    it, only the repair first saves it, and it keeps `min(hits + repair, maximum) − strike`. Both
//!    remainders and the test for a kill are monotone in the hits, so no order of the repair and
//!    the strike, tick by tick, has a structure fall later than this plays, and a defender that
//!    picks the order each tick has it fall exactly then. A structure at its maximum can stand up
//!    to `ceil(repair / (strike − repair))` ticks longer than with the repair always first. A
//!    structure at 0 hits or fewer is destroyed, and the next is struck from the following tick.
//!
//! A tower's attack and repair fall off with range (`tower_amount`, V239, V533), and both are
//! taken times `offense.fire_margin_pct` (ADR-056), for what neither a count nor a read shows: a
//! power creep's `PWR_OPERATE_TOWER` (V534).
//!
//! # The defender: every split of the towers
//!
//! A tower does one thing a tick (V536): heal, repair, or attack. Every tower that shoots slows
//! nothing and every tower that repairs harms no one, so the defender's choice is a split. The
//! simulation plays each split in turn ([`Defense`]): `firing` towers fire every tick and the rest
//! repair every tick, from no tower firing to all of them. For each count it plays the towers that
//! hit the squad hardest firing ([`Order::Fire`]), and then the towers that repair the struck
//! structure least firing, so the strongest repairers repair ([`Order::Repair`], ADR-057's audit,
//! M2, added by P10.6): with towers at different ranges from the squad and from its target, the
//! two can differ. A split whose firing towers are the same set as an earlier one is played once,
//! so the atlas's battle (every tower alike) plays the same defenses as before.
//! Each split is played with three aims, each chosen after seeing the tick's heals:
//! - [`Aim::Kill`]: all fire on the member it brings nearest death;
//! - [`Aim::Wear`]: all fire on the member the heals cover least, the one left with the most loss
//!   after them. It kills over several ticks a member the healers leave behind: the boost plan's
//!   audit killed a one-tower duo's attacker this way when the healer kept its heals for itself
//!   (ADR-056's risk);
//! - [`Aim::Split`]: the strongest firing tower's shot on the member the heals cover least, the
//!   rest of the fire on the next (ADR-056's H1: split fire leaves several members carrying a
//!   loss while the healers restore one).
//!
//! A defender that changes its split or its aim during the fight is not played: one that fires
//! until a member dies and then repairs can do worse than every fixed split (ADR-057's risks).
//!
//! # When a play ends early
//!
//! A play stops when the squad's ticks run out, when every objective is destroyed, or when no
//! member that strikes is left (the sortie can destroy nothing more). Once the squad's hits at a
//! tick's start repeat those of one of the last [`CYCLE`] ticks, nothing that decides the members'
//! next tick has changed (the heals, the fire and the deaths depend only on their hits), so no
//! member dies after it, and its strikes repeat with the same period. The play then only replays
//! the strikes against the objectives, a few operations a tick ([`Outcome::settled`]).
//!
//! # The verdict: loss against value
//!
//! [`judge`] plays every defense and keeps the worst for the squad. A play's **value** is the energy
//! its owner spent on the structures it destroys ([`Objective::value`]), its **loss** the energy of
//! the members it loses. The sortie aborts (the user's "Loss against value") when, for some
//! defense:
//! - it destroys nothing of value within its ticks ([`Why::Nothing`]): the walls or the repair hold;
//! - or its loss exceeds `offense.abort_loss_pct` of the value it destroys ([`Why::Loss`]).
//!
//! A play that destroys nothing ranks worse than one that loses members, so the verdict also keeps
//! the heaviest loss of any play ([`Verdict::heaviest`]), which the worst play may not show.
//!
//! The boosts' minerals are not counted in either: no constant prices a compound in energy.
//!
//! # From the atlas
//!
//! Before a launch only the atlas's counts are known ([`crate::expansion::RoomIntel`]), so the
//! battle a target gets from them takes the towers at the worst a count allows, as the boost
//! plan's does (ADR-056), and guesses the rest:
//! - every tower within `TOWER_OPTIMAL_RANGE` of every member and of the struck structure
//!   ([`AT_HAND`]);
//! - no hostile creep's damage or repair: the atlas reads no body. Where towers stand, the margin
//!   covers some; in a room with none, nothing does (ADR-057's risks). P10.6's read of the room
//!   supplies [`Battle::foe_fire`] and [`Battle::foe_repair`] (the hostile creeps' WORK parts at
//!   `REPAIR_POWER`, added to the towers' repair: ADR-057's audit, M5);
//! - the structures ([`intel_objectives`]): for an owned room, one rampart of
//!   `offense.rampart_hits` (at most its level's `RAMPART_HITS_MAX`) when the atlas counts any,
//!   however many it counts, then every economy structure the room's level allows
//!   (`CONTROLLER_STRUCTURES`), the most build cost a hit first, each at its type's hits
//!   (`StructureType::initial_hits`); for a reserved room, a container a source, worth its build
//!   cost and its source's yield over a creep life (ADR-054's value);
//! - the squad's ticks at its post ([`intel_ticks`]): a creep life, less the walk (`ROOM_SIZE`
//!   ticks a room, ADR-054's guess) and the spawning of the members after the first.
//!
//! The structures stand at one post, with no step between them, in the order of the most build
//! cost a hit; under repair a structure of fewer hits can be worth more a tick. P10.6's breach and
//! clear phases pick the real ones and their order from a read.
//!
//! # What runs now
//!
//! The simulation is pure Rust with no allocation in a play: [`judge`] on a battle, and the builders
//! above. [`Judging`] plays the same defenses a few at a time, so a read room's battle, whose
//! towers at different ranges make more distinct splits, is judged across ticks
//! (`offense.judge_plays` a tick). `rustedscreep.boosts()` shows the verdict for the best target's
//! plan. P10.6's sorties (`super::sorties`, ADR-058) judge a sortie before its launch and again
//! from a read of the target room (the towers with energy, the hostile creeps' bodies, the
//! structures' hits), and leave when the verdict turns.

use std::cmp::Reverse;
use std::fmt;

use rustedscreep_consts::{
    CREEP_LIFE_TIME, CREEP_SPAWN_TIME, LAB_BOOST_ENERGY, Position, ROOM_SIZE, RoomCoordinate,
    RoomName, StructureType, TOWER_POWER_ATTACK, TOWER_POWER_REPAIR,
};

use super::boosts::{SquadPlan, breach_for, reads};
use super::formation::{MAX_MEMBERS, Member};
use super::heal::plan_heals;
use super::targets::{ECONOMY, TargetKind, reserved_value};
use crate::config::OffenseConfig;
use crate::defense::{damage_taken, tower_amount};
use crate::snapshot::BodyPartRead;

/// The most towers a room holds: `CONTROLLER_STRUCTURES[tower]` at level 8 (6). A battle's towers
/// past it are left out.
pub const MAX_TOWERS: usize = 6;

/// How many past ticks a play compares the squad's hits with (module docs). Unit: ticks.
pub const CYCLE: usize = 16;

/// Most parts a body holds (`MAX_CREEP_SIZE`).
const MAX_PARTS: usize = rustedscreep_consts::MAX_CREEP_SIZE as usize;

/// One member of the squad.
#[derive(Clone, Copy, Debug)]
pub struct Fighter<'a> {
    /// Its tile, hits and body. The simulation keeps it at this tile; its fatigue is not read.
    pub member: Member<'a>,
    /// It strikes the objective with `attack` this tick, so it does not heal (`heal` blocks
    /// `attack`, V44).
    pub strikes: bool,
    /// What its death loses: its spawn's energy and its boosts' (`LAB_BOOST_ENERGY` a boosted
    /// part). Unit: energy.
    pub cost: u64,
}

/// One tower of the target room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SimTower {
    /// Chebyshev range to each member, in the squad's order. Unit: tiles.
    pub to_members: [u32; MAX_MEMBERS],
    /// Chebyshev range to the structures the squad strikes. Unit: tiles.
    pub to_target: u32,
}

/// A tower within `TOWER_OPTIMAL_RANGE` of every member and of the struck structure: the worst a
/// count allows (module docs).
pub const AT_HAND: SimTower = SimTower {
    to_members: [0; MAX_MEMBERS],
    to_target: 0,
};

/// Structures of one kind the squad destroys one after another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Objective {
    pub kind: StructureType,
    /// Each one's hits when the squad starts on it. Unit: hit points.
    pub hits: u32,
    /// Each one's most hits, which a repair never passes (V534). Unit: hit points.
    pub hits_max: u32,
    /// How many stand. Unit: structures.
    pub count: u32,
    /// What destroying one costs its owner: its build cost (`CONSTRUCTION_COST`), and for a
    /// reserved room's container its source's yield as well (ADR-054); 0 for a rampart, which only
    /// stands in the way. Unit: energy.
    pub value: u64,
}

/// One fight to play (module docs).
#[derive(Clone, Copy, Debug)]
pub struct Battle<'a> {
    /// The squad; members past [`MAX_MEMBERS`] are left out.
    pub squad: &'a [Fighter<'a>],
    /// The target room's towers; towers past [`MAX_TOWERS`] are left out.
    pub towers: &'a [SimTower],
    /// The hostile creeps' damage a tick that can land on one member: their melee and ranged
    /// attacks together, all in reach. Unit: hit points.
    pub foe_fire: u32,
    /// The hostile creeps' repair a tick on the struck structure (WORK parts at `REPAIR_POWER`,
    /// boosted), added to the repairing towers' (ADR-057's audit, M5; ADR-058). Unit: hit points.
    pub foe_repair: u32,
    /// The structures to destroy, in order.
    pub objectives: &'a [Objective],
    /// The ticks the squad fights, at most `CREEP_LIFE_TIME` (a creep's whole life, which no
    /// member outlives). Unit: ticks.
    pub ticks: u32,
}

/// Where the firing towers and the hostile creeps aim, after seeing the tick's heals (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Aim {
    /// All fire on the member it brings nearest death (the fewest hits after the fire and the
    /// heals).
    Kill,
    /// All fire on the member the heals cover least (the most loss left after the heals).
    Wear,
    /// The strongest firing tower's shot on the member the heals cover least, the rest on the next.
    Split,
}

impl Aim {
    /// The aims [`judge`] plays, in its order.
    pub const ALL: [Self; 3] = [Self::Kill, Self::Wear, Self::Split];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kill => "kill",
            Self::Wear => "wear",
            Self::Split => "split",
        }
    }
}

/// Which `firing` towers of a [`Defense`] fire (module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Order {
    /// The towers that hit the squad hardest fire; the rest repair.
    #[default]
    Fire,
    /// The towers that repair the struck structure least fire, so the strongest repairers repair
    /// (ADR-057's audit, M2; ADR-058).
    Repair,
}

impl Order {
    pub const ALL: [Self; 2] = [Self::Fire, Self::Repair];
}

/// One defense to play: `firing` towers, chosen by `by`, fire every tick, the rest repair every
/// tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Defense {
    /// Unit: towers.
    pub firing: u8,
    pub aim: Aim,
    pub by: Order,
}

/// What one play found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub defense: Defense,
    /// Ticks played: the battle's, or fewer when the squad cleared the objectives or had no
    /// striker left. Unit: ticks.
    pub ticks: u32,
    /// Structures destroyed. Unit: structures.
    pub destroyed: u32,
    /// The value of the structures destroyed. Unit: energy.
    pub value: u64,
    /// The tick (from 1) the last objective fell, when it did. Unit: ticks.
    pub cleared: Option<u32>,
    /// Members lost. Unit: creeps.
    pub lost: u32,
    /// Their energy. Unit: energy.
    pub loss: u64,
    /// The tick (from 1) the first member died, when one did. Unit: ticks.
    pub first_loss: Option<u32>,
    /// The tick from which the squad's hits repeated (module docs), when they did. Unit: ticks.
    pub settled: Option<u32>,
}

/// Why a sortie aborts (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// It destroys nothing of value within its ticks.
    Nothing,
    /// Its loss exceeds `offense.abort_loss_pct` of the value it destroys.
    Loss,
}

impl Why {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nothing => "nothing of value destroyed",
            Self::Loss => "loss above its share of the value",
        }
    }
}

/// The verdict on a battle: the worst defense's outcome, and why the sortie aborts, if it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub abort: Option<Why>,
    pub worst: Outcome,
    /// The play that lost the most energy (the first on a tie), which [`Self::worst`] may not be:
    /// a play that destroys nothing ranks worse than one that loses members.
    pub heaviest: Outcome,
    /// Defenses played. Unit: plays.
    pub plays: u32,
}

impl Verdict {
    pub const fn go(&self) -> bool {
        self.abort.is_none()
    }
}

/// The verdict as `rustedscreep.boosts()` shows it: go or abort with the reason, then the worst
/// defense and its outcome, and the heaviest loss when another play lost more, for example
/// `abort (nothing of value destroyed); worst of 9 defenses: 0 towers firing, kill; 0 destroyed
/// (value 0); 0 lost (energy 0)`.
impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.abort {
            None => f.write_str("go")?,
            Some(why) => write!(f, "abort ({})", why.as_str())?,
        }
        let w = &self.worst;
        write!(
            f,
            "; worst of {} defenses: {} towers firing{}, {}; {} destroyed (value {})",
            self.plays,
            w.defense.firing,
            order_text(w.defense.by),
            w.defense.aim.as_str(),
            w.destroyed,
            w.value
        )?;
        if let Some(t) = w.cleared {
            write!(f, ", cleared at tick {t}")?;
        }
        write!(f, "; {} lost (energy {})", w.lost, w.loss)?;
        if let Some(t) = w.first_loss {
            write!(f, ", the first at tick {t}")?;
        }
        let h = &self.heaviest;
        if h.loss > w.loss {
            write!(
                f,
                "; heaviest loss {} lost (energy {}) to {} towers firing{}, {}",
                h.lost,
                h.loss,
                h.defense.firing,
                order_text(h.defense.by),
                h.defense.aim.as_str()
            )?;
        }
        Ok(())
    }
}

/// The text after "N towers firing" for an order: nothing for [`Order::Fire`].
const fn order_text(by: Order) -> &'static str {
    match by {
        Order::Fire => "",
        Order::Repair => " (the strongest repairing)",
    }
}

/// Why `o` aborts under `cfg`, if it does (module docs): nothing of value destroyed, or a loss
/// above `offense.abort_loss_pct` of the value.
pub fn why(o: &Outcome, cfg: &OffenseConfig) -> Option<Why> {
    if o.value == 0 {
        return Some(Why::Nothing);
    }
    let loss = u128::from(o.loss).saturating_mul(100);
    let allowed = u128::from(o.value).saturating_mul(u128::from(cfg.abort_loss_pct));
    (loss > allowed).then_some(Why::Loss)
}

/// How bad `o` is for the squad, the larger the worse: an abort before a go, nothing destroyed
/// before a loss, then the loss over the value, then the less value, then the more loss.
fn badness(o: &Outcome, cfg: &OffenseConfig) -> (u8, u128, Reverse<u64>, u64) {
    let rank = match why(o, cfg) {
        Some(Why::Nothing) => 2,
        Some(Why::Loss) => 1,
        None => 0,
    };
    // The loss over the value in millionths; nothing destroyed is the most.
    let ratio = if o.value == 0 {
        u128::MAX
    } else {
        u128::from(o.loss).saturating_mul(1_000_000) / u128::from(o.value)
    };
    (rank, ratio, Reverse(o.value), o.loss)
}

/// The aims that differ with `shots` sources of fire (firing towers, and the hostile creeps
/// together as one): none with no fire, [`Aim::Kill`] and [`Aim::Wear`] with one, all three from
/// two (a split needs two shots).
pub fn aims(shots: usize) -> &'static [Aim] {
    let n = match shots {
        0 => 1,
        1 => 2,
        _ => Aim::ALL.len(),
    };
    Aim::ALL.get(..n).unwrap_or(&[])
}

/// Plays every defense against `b` (module docs) and keeps the worst for the squad: the first of
/// the worst, from no tower firing up, [`Order::Fire`] before [`Order::Repair`], in
/// [`Aim::ALL`]'s order. [`Judging`] plays the same defenses a few at a time.
///
/// Uses: see [`play`] and [`why`].
pub fn judge(b: &Battle<'_>, cfg: &OffenseConfig) -> Verdict {
    let mut j = Judging::default();
    j.start(b, cfg);
    match j.step(b, cfg, u32::MAX) {
        Some(v) => v,
        None => {
            let o = play(b, Defense::default(), cfg);
            Verdict {
                abort: why(&o, cfg),
                worst: o,
                heaviest: o,
                plays: 1,
            }
        }
    }
}

impl Default for Defense {
    /// No tower firing, [`Aim::Kill`].
    fn default() -> Self {
        Self {
            firing: 0,
            aim: Aim::Kill,
            by: Order::Fire,
        }
    }
}

/// [`judge`] spread over several calls (ADR-058): [`Self::start`] lists the defenses of a battle,
/// and each [`Self::step`] plays up to a number of them, so a battle of many distinct splits (a
/// read room's towers at different ranges) can be judged across ticks. The caller passes the same
/// battle to every step of one judging.
#[derive(Clone, Debug, Default)]
pub struct Judging {
    defenses: Vec<Defense>,
    next: usize,
    worst: Option<Outcome>,
    heaviest: Option<Outcome>,
    plays: u32,
}

impl Judging {
    /// Starts judging `b` afresh: every distinct defense (module docs), from no tower firing up,
    /// [`Order::Fire`] before [`Order::Repair`], each with the aims its sources of fire allow. A
    /// split whose firing towers equal an earlier one's is played once.
    pub fn start(&mut self, b: &Battle<'_>, cfg: &OffenseConfig) {
        self.defenses.clear();
        self.next = 0;
        self.worst = None;
        self.heaviest = None;
        self.plays = 0;
        let n = b.squad.len().min(MAX_MEMBERS);
        let towers = b
            .towers
            .get(..b.towers.len().min(MAX_TOWERS))
            .unwrap_or(&[]);
        for firing in 0..=towers.len() {
            let mut seen: [Option<u8>; 2] = [None; 2];
            for (k, by) in Order::ALL.into_iter().enumerate() {
                let order = firing_order(towers, n, by, cfg);
                let mask = order
                    .iter()
                    .take(firing)
                    .fold(0u8, |m, &t| m | 1u8.checked_shl(t as u32).unwrap_or(0));
                if seen.iter().take(k).any(|&m| m == Some(mask)) {
                    continue;
                }
                if let Some(slot) = seen.get_mut(k) {
                    *slot = Some(mask);
                }
                let shots = firing + usize::from(b.foe_fire > 0);
                for &aim in aims(shots) {
                    self.defenses.push(Defense {
                        firing: u8::try_from(firing).unwrap_or(u8::MAX),
                        aim,
                        by,
                    });
                }
            }
        }
    }

    /// Defenses left to play. Unit: plays.
    pub fn left(&self) -> usize {
        self.defenses.len().saturating_sub(self.next)
    }

    /// Plays up to `max` more defenses of `b`; the verdict once every one has been played, else
    /// `None`. With nothing started, `None`.
    ///
    /// Uses: see [`play`] and [`why`].
    pub fn step(&mut self, b: &Battle<'_>, cfg: &OffenseConfig, max: u32) -> Option<Verdict> {
        let mut budget = max;
        while budget > 0 {
            let Some(&d) = self.defenses.get(self.next) else {
                break;
            };
            self.next += 1;
            budget -= 1;
            let o = play(b, d, cfg);
            self.plays = self.plays.saturating_add(1);
            if self
                .worst
                .is_none_or(|w| badness(&o, cfg) > badness(&w, cfg))
            {
                self.worst = Some(o);
            }
            if self.heaviest.is_none_or(|h| o.loss > h.loss) {
                self.heaviest = Some(o);
            }
        }
        if self.left() > 0 {
            return None;
        }
        let worst = self.worst?;
        Some(Verdict {
            abort: why(&worst, cfg),
            worst,
            heaviest: self.heaviest.unwrap_or(worst),
            plays: self.plays.max(1),
        })
    }
}

/// The towers in the order a defense picks its firing ones from (module docs): by `Order::Fire`
/// the most fire on the `n` members first; by `Order::Repair` the least repair on the struck
/// structure first, then the most fire; the lower index on a tie. Indexes into `towers`; entries
/// past its length are unused.
///
/// Uses: [`fire_at`], [`repair_at`].
fn firing_order(
    towers: &[SimTower],
    n: usize,
    by: Order,
    cfg: &OffenseConfig,
) -> [usize; MAX_TOWERS] {
    let mut order = [0usize; MAX_TOWERS];
    for (i, o) in order.iter_mut().enumerate() {
        *o = i;
    }
    let total_fire = |t: &SimTower| -> u64 {
        t.to_members
            .iter()
            .take(n)
            .map(|&r| u64::from(fire_at(r, cfg)))
            .sum()
    };
    let len = towers.len().min(MAX_TOWERS);
    if let Some(slice) = order.get_mut(..len) {
        match by {
            Order::Fire => {
                slice.sort_by_key(|&i| (Reverse(towers.get(i).map_or(0, total_fire)), i));
            }
            Order::Repair => slice.sort_by_key(|&i| {
                let t = towers.get(i);
                (
                    t.map_or(0, |t| repair_at(t.to_target, cfg)),
                    Reverse(t.map_or(0, total_fire)),
                    i,
                )
            }),
        }
    }
    order
}

/// `amount` times `offense.fire_margin_pct` / 100, rounded up (ADR-056). Unit: hit points.
fn margin(amount: u32, cfg: &OffenseConfig) -> u32 {
    let v = u64::from(amount)
        .saturating_mul(u64::from(cfg.fire_margin_pct))
        .div_ceil(100);
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// One tower's attack on a member `range` tiles away, with the margin (V239). Unit: hit points.
///
/// Uses: rustedscreep_consts::TOWER_POWER_ATTACK; [`tower_amount`].
fn fire_at(range: u32, cfg: &OffenseConfig) -> u32 {
    margin(tower_amount(TOWER_POWER_ATTACK, range), cfg)
}

/// One tower's repair on a structure `range` tiles away, with the margin (V533). Unit: hit points.
///
/// Uses: rustedscreep_consts::TOWER_POWER_REPAIR; [`tower_amount`].
fn repair_at(range: u32, cfg: &OffenseConfig) -> u32 {
    margin(tower_amount(TOWER_POWER_REPAIR, range), cfg)
}

/// Plays `b` against one defense (module docs).
///
/// Uses: rustedscreep_consts::{TOWER_POWER_ATTACK, TOWER_POWER_REPAIR, ATTACK_POWER (through
/// `Power::melee_damage`), HEAL_POWER and RANGED_HEAL_POWER (through [`plan_heals`])};
/// [`tower_amount`], [`damage_taken`].
pub fn play(b: &Battle<'_>, d: Defense, cfg: &OffenseConfig) -> Outcome {
    play_with(b, d, cfg, true)
}

/// [`play`], with the replay of a settled squad (module docs) on or off: the tests check that both
/// give the same outcome.
pub(crate) fn play_with(b: &Battle<'_>, d: Defense, cfg: &OffenseConfig, replay: bool) -> Outcome {
    let squad = b.squad.get(..b.squad.len().min(MAX_MEMBERS)).unwrap_or(&[]);
    let n = squad.len();
    let towers = b
        .towers
        .get(..b.towers.len().min(MAX_TOWERS))
        .unwrap_or(&[]);

    // The towers that fire: the first `firing` of the defense's order (module docs).
    let all = firing_order(towers, n, d.by, cfg);
    let order = all.get(..towers.len()).unwrap_or(&[]);
    let firing = usize::from(d.firing).min(towers.len());

    // Each member's fire if chosen: the whole, and the strongest firing tower's shot alone (for a
    // split). Under `Order::Repair` the order's first is the weakest repairer, not the strongest
    // shot, so the strongest is looked for among the firing (the combat-math audit's L2).
    let total = |t: &SimTower| -> u64 {
        t.to_members
            .iter()
            .take(n)
            .map(|&r| u64::from(fire_at(r, cfg)))
            .sum()
    };
    let strongest = order
        .iter()
        .take(firing)
        .copied()
        .enumerate()
        .max_by_key(|&(k, t)| (towers.get(t).map_or(0, total), Reverse(k)))
        .map(|(_, t)| t);
    let mut whole = [0u32; MAX_MEMBERS];
    let mut first = [0u32; MAX_MEMBERS];
    for &t in order.iter().take(firing) {
        let Some(tower) = towers.get(t) else { continue };
        for (i, (w, f)) in whole.iter_mut().zip(first.iter_mut()).enumerate().take(n) {
            let shot = tower.to_members.get(i).map_or(0, |&r| fire_at(r, cfg));
            *w = w.saturating_add(shot);
            if Some(t) == strongest {
                *f = shot;
            }
        }
    }
    for w in whole.iter_mut().take(n) {
        *w = w.saturating_add(b.foe_fire);
    }
    // What the squad plans its heals against: every tower's shot that reaches a member and the
    // hostile creeps' fire, whichever towers fire (module docs).
    let mut exposed = [b.foe_fire; MAX_MEMBERS];
    for tower in towers {
        for (e, &r) in exposed.iter_mut().zip(&tower.to_members).take(n) {
            *e = e.saturating_add(fire_at(r, cfg));
        }
    }
    let repair = order
        .iter()
        .skip(firing)
        .filter_map(|&t| towers.get(t))
        .fold(b.foe_repair, |sum, t| {
            sum.saturating_add(repair_at(t.to_target, cfg))
        });

    let mut hits = [0u32; MAX_MEMBERS];
    for (h, f) in hits.iter_mut().zip(squad) {
        *h = f.member.hits.min(f.member.hits_max());
    }

    let mut out = Outcome {
        defense: d,
        ticks: 0,
        destroyed: 0,
        value: 0,
        cleared: None,
        lost: 0,
        loss: 0,
        first_loss: None,
        settled: None,
    };

    // The objectives: the index of the one struck, how many of its kind stand, and its hits.
    let mut target = b.objectives.iter().position(|o| o.count > 0);
    let mut standing = target
        .and_then(|i| b.objectives.get(i))
        .map_or(0, |o| o.count);
    let mut obj_hits = target
        .and_then(|i| b.objectives.get(i))
        .map_or(0, |o| o.hits);
    if target.is_none() {
        return out;
    }

    // The squad's hits at the start of each of the last CYCLE ticks and that tick's strike, by
    // tick modulo CYCLE.
    let mut history: [Option<([u32; MAX_MEMBERS], u32)>; CYCLE] = [None; CYCLE];
    let past = |history: &[Option<([u32; MAX_MEMBERS], u32)>; CYCLE], t: usize, p: usize| {
        history.get((t + CYCLE - p) % CYCLE).copied().flatten()
    };
    // Once settled, the period of the squad's hits (module docs).
    let mut period: Option<usize> = None;

    // No member outlives a creep life, so no battle is played longer (a caller's sentinel such as
    // `u32::MAX` would otherwise run for billions of ticks).
    for tick in 0..b.ticks.min(CREEP_LIFE_TIME) {
        let t = tick as usize;
        let start = hits;
        if period.is_none() {
            if !squad.iter().zip(&hits).any(|(f, &h)| f.strikes && h > 0) {
                break;
            }
            if replay {
                period = (1..=CYCLE.min(t))
                    .find(|&p| past(&history, t, p).is_some_and(|(h, _)| h == start));
                if period.is_some() {
                    out.settled = Some(tick);
                }
            }
        }
        let attack = match period {
            // The strikes repeat with the squad's hits.
            Some(p) => past(&history, t, p).map_or(0, |(_, a)| a),
            None => {
                let attack = strike(squad, &hits);
                let fire = Fire {
                    whole: &whole,
                    first: &first,
                    exposed: &exposed,
                    aim: d.aim,
                };
                fight(squad, &mut hits, &fire, tick, &mut out);
                attack
            }
        };
        if let Some(slot) = history.get_mut(t % CYCLE) {
            *slot = Some((start, attack));
        }
        out.ticks = tick.saturating_add(1);

        // The strike and the repair, in the slower order (module docs).
        let Some(obj) = target.and_then(|i| b.objectives.get(i)) else {
            break;
        };
        let restored = obj_hits
            .saturating_add(repair)
            .min(obj.hits_max.max(obj_hits));
        if attack >= restored {
            out.destroyed = out.destroyed.saturating_add(1);
            out.value = out.value.saturating_add(obj.value);
            standing = standing.saturating_sub(1);
            if standing == 0 {
                let from = target.map_or(0, |i| i.saturating_add(1));
                target = b
                    .objectives
                    .iter()
                    .enumerate()
                    .skip(from)
                    .find(|(_, o)| o.count > 0)
                    .map(|(i, _)| i);
                standing = target
                    .and_then(|i| b.objectives.get(i))
                    .map_or(0, |o| o.count);
            }
            match target.and_then(|i| b.objectives.get(i)) {
                Some(next) => obj_hits = next.hits,
                None => {
                    out.cleared = Some(out.ticks);
                    break;
                }
            }
        } else if attack < obj_hits {
            // The strike alone leaves it standing, so the strike first is the slower order: a
            // repair before it can be capped at the maximum and wasted (module docs, ADR-057
            // amendment 1, V179). `attack < obj_hits`, so the subtraction never saturates.
            obj_hits = obj_hits
                .saturating_add(repair)
                .saturating_sub(attack)
                .min(obj.hits_max.max(obj_hits));
        } else {
            // The strike alone would destroy it: only the repair first saves it.
            obj_hits = restored - attack;
        }
    }
    out
}

/// The strikers' damage this tick, from their live ATTACK parts at the tick's start (V286, V288).
/// Unit: hit points.
///
/// Uses: rustedscreep_consts::ATTACK_POWER (through `Power::melee_damage`).
fn strike(squad: &[Fighter<'_>], hits: &[u32; MAX_MEMBERS]) -> u32 {
    squad
        .iter()
        .zip(hits)
        .filter(|(f, h)| f.strikes && **h > 0)
        .fold(0u32, |sum, (f, &h)| {
            let m = Member {
                hits: h,
                ..f.member
            };
            sum.saturating_add(m.power().melee_damage())
        })
}

/// One tick of heals, fire and damage on the living members (module docs, steps 1 to 3).
/// One play's fire on each member, in the squad's order: the whole fire of the firing towers and
/// the hostile creeps if it is chosen, the strongest firing tower's shot alone (for a split), and
/// what the squad plans its heals against (every tower's shot and the hostile creeps').
struct Fire<'a> {
    whole: &'a [u32; MAX_MEMBERS],
    first: &'a [u32; MAX_MEMBERS],
    exposed: &'a [u32; MAX_MEMBERS],
    aim: Aim,
}

fn fight(
    squad: &[Fighter<'_>],
    hits: &mut [u32; MAX_MEMBERS],
    fire: &Fire<'_>,
    tick: u32,
    out: &mut Outcome,
) {
    let (whole, first, aim) = (fire.whole, fire.first, fire.aim);
    // The living members, compacted for the heal plan, with their indices in the squad.
    let Some(f0) = squad.first() else { return };
    let mut live = [f0.member; MAX_MEMBERS];
    let mut index = [0usize; MAX_MEMBERS];
    let mut healers = [false; MAX_MEMBERS];
    let mut incoming = [0u32; MAX_MEMBERS];
    let mut k = 0usize;
    for (i, (f, &h)) in squad.iter().zip(hits.iter()).enumerate() {
        if h == 0 {
            continue;
        }
        if let (Some(m), Some(x), Some(heals), Some(inc)) = (
            live.get_mut(k),
            index.get_mut(k),
            healers.get_mut(k),
            incoming.get_mut(k),
        ) {
            *m = Member {
                hits: h,
                ..f.member
            };
            *x = i;
            *heals = !f.strikes;
            *inc = fire.exposed.get(i).copied().unwrap_or(0);
            k += 1;
        }
    }
    let live = live.get(..k).unwrap_or(&[]);
    let plan = plan_heals(
        live,
        healers.get(..k).unwrap_or(&[]),
        incoming.get(..k).unwrap_or(&[]),
    );
    let mut heal = [0u32; MAX_MEMBERS];
    for o in plan.orders.iter().flatten() {
        let i = index.get(usize::from(o.target)).copied().unwrap_or(0);
        if let Some(h) = heal.get_mut(i) {
            *h = h.saturating_add(o.amount);
        }
    }

    // The defender aims after seeing the heals (module docs). Kill: the member its whole fire
    // brings lowest first. Wear and split: the member left with the most loss after the heals
    // first, then as kill. Then the costliest, then the first.
    let end = |i: usize, damage: u32| -> i64 {
        let (Some(f), Some(&h), Some(&g)) = (squad.get(i), hits.get(i), heal.get(i)) else {
            return i64::MAX;
        };
        i64::from(h) - i64::from(damage_taken(f.member.parts, h, damage)) + i64::from(g)
    };
    let uncovered = |i: usize| -> i64 {
        let (Some(f), Some(&h), Some(&g)) = (squad.get(i), hits.get(i), heal.get(i)) else {
            return 0;
        };
        i64::from(f.member.hits_max()) - i64::from(h) - i64::from(g)
    };
    let mut targets = [0usize; MAX_MEMBERS];
    for (t, &i) in targets.iter_mut().zip(index.iter()).take(k) {
        *t = i;
    }
    let targets = targets.get_mut(..k).unwrap_or(&mut []);
    targets.sort_by_key(|&i| {
        let cost = squad.get(i).map_or(0, |f| f.cost);
        let wear = match aim {
            Aim::Kill => 0,
            Aim::Wear | Aim::Split => uncovered(i),
        };
        (
            Reverse(wear),
            end(i, whole.get(i).copied().unwrap_or(0)),
            Reverse(cost),
            i,
        )
    });
    let mut damage = [0u32; MAX_MEMBERS];
    match (aim, targets.first(), targets.get(1)) {
        (Aim::Split, Some(&a), Some(&b)) => {
            let one = first.get(a).copied().unwrap_or(0);
            let rest = whole
                .get(b)
                .copied()
                .unwrap_or(0)
                .saturating_sub(first.get(b).copied().unwrap_or(0));
            if let Some(d) = damage.get_mut(a) {
                *d = one;
            }
            if let Some(d) = damage.get_mut(b) {
                *d = d.saturating_add(rest);
            }
        }
        (_, Some(&a), _) => {
            if let Some(d) = damage.get_mut(a) {
                *d = whole.get(a).copied().unwrap_or(0);
            }
        }
        _ => {}
    }

    // Damage, then heal, capped; a member at 0 or fewer dies (V287).
    for (i, f) in squad.iter().enumerate() {
        let (Some(h), Some(&dmg), Some(&g)) = (hits.get_mut(i), damage.get(i), heal.get(i)) else {
            continue;
        };
        if *h == 0 {
            continue;
        }
        let max = i64::from(f.member.hits_max());
        let after = (i64::from(*h) - i64::from(damage_taken(f.member.parts, *h, dmg))
            + i64::from(g))
        .min(max);
        if after <= 0 {
            *h = 0;
            out.lost = out.lost.saturating_add(1);
            out.loss = out.loss.saturating_add(f.cost);
            out.first_loss.get_or_insert(tick.saturating_add(1));
        } else {
            *h = u32::try_from(after).unwrap_or(u32::MAX);
        }
    }
}

/// The objectives a target holds as the atlas counts it (module docs), into `out` (cleared
/// first): for an owned room at `level`, the boost plan's rampart ([`breach_for`]: one of
/// `offense.rampart_hits`, at most `RAMPART_HITS_MAX` at that level) when `ramparts` > 0 and the
/// level allows one, then every
/// economy structure `CONTROLLER_STRUCTURES` allows there at its type's hits, the most build cost a
/// hit first (the economy list's order on a tie); for a reserved room, a container a source, worth
/// [`reserved_value`] of one source.
///
/// Uses: rustedscreep_consts::{CONTROLLER_STRUCTURES, CONSTRUCTION_COST, RAMPART_HITS_MAX}, the
/// structures' `*_HITS` (through `StructureType::initial_hits`); [`reserved_value`].
pub fn intel_objectives(
    kind: TargetKind,
    ramparts: u8,
    sources: usize,
    cfg: &OffenseConfig,
    out: &mut Vec<Objective>,
) {
    out.clear();
    match kind {
        TargetKind::Owned { level } => {
            if let Some(b) = breach_for(kind, ramparts, cfg) {
                out.push(Objective {
                    kind: StructureType::Rampart,
                    hits: b.hits,
                    hits_max: b.hits_max,
                    count: 1,
                    value: 0,
                });
            }
            let level = u32::from(level);
            let first = out.len();
            for t in ECONOMY {
                let count = t.controller_structures(level);
                let (Some(hits), Some(cost)) = (t.initial_hits(), t.construction_cost()) else {
                    continue;
                };
                if count == 0 || hits == 0 {
                    continue;
                }
                out.push(Objective {
                    kind: t,
                    hits,
                    hits_max: hits,
                    count,
                    value: u64::from(cost),
                });
            }
            // The most value a hit first: a/b above c/d when a·d > c·b. A stable sort keeps the
            // economy list's order on a tie.
            if let Some(economy) = out.get_mut(first..) {
                economy.sort_by(|a, b| {
                    let left = u128::from(a.value).saturating_mul(u128::from(b.hits));
                    let right = u128::from(b.value).saturating_mul(u128::from(a.hits));
                    right.cmp(&left)
                });
            }
        }
        TargetKind::Reserved { .. } => {
            let t = StructureType::Container;
            let Some(hits) = t.initial_hits() else { return };
            let count = u32::try_from(sources).unwrap_or(u32::MAX);
            if count > 0 && hits > 0 {
                out.push(Objective {
                    kind: t,
                    hits,
                    hits_max: hits,
                    count,
                    value: reserved_value(1),
                });
            }
        }
    }
}

/// The ticks a squad of `plan` has at its post `distance` rooms from its home (module docs): a
/// creep life, less the walk (`ROOM_SIZE` ticks a room) and the spawning of every member after the
/// one with the shortest body (on one spawn, `CREEP_SPAWN_TIME` a part), which waits for them.
/// Unit: ticks.
///
/// Uses: rustedscreep_consts::{CREEP_LIFE_TIME, CREEP_SPAWN_TIME, ROOM_SIZE}.
pub fn intel_ticks(plan: &SquadPlan, distance: u32) -> u32 {
    let len = |b: &crate::spawning::Body| u32::try_from(b.len()).unwrap_or(u32::MAX);
    let (a, h) = (len(&plan.attacker), len(&plan.healer));
    let parts = a
        .saturating_mul(plan.shape.attackers())
        .saturating_add(h.saturating_mul(plan.shape.healers()));
    let wait = parts
        .saturating_sub(a.min(h))
        .saturating_mul(CREEP_SPAWN_TIME);
    let walk = distance.saturating_mul(u32::from(ROOM_SIZE));
    CREEP_LIFE_TIME.saturating_sub(walk).saturating_sub(wait)
}

/// A plan's squad, whole and boosted, with storage for its bodies: the [`Fighter`]s that
/// [`PlanSquad::fighters`] lends out borrow from it.
#[derive(Clone, Copy, Debug)]
pub struct PlanSquad {
    plan: SquadPlan,
    attacker: ([BodyPartRead; MAX_PARTS], usize),
    healer: ([BodyPartRead; MAX_PARTS], usize),
}

impl PlanSquad {
    pub fn new(plan: &SquadPlan) -> Self {
        Self {
            plan: *plan,
            attacker: reads(&plan.attacker, &plan.boosts),
            healer: reads(&plan.healer, &plan.boosts),
        }
    }

    /// What one member's death loses: its body's spawn cost and `LAB_BOOST_ENERGY` for each part
    /// the plan boosts. Unit: energy.
    ///
    /// Uses: `BODYPART_COST` (`Body::cost`), rustedscreep_consts::LAB_BOOST_ENERGY.
    fn cost(&self, body: &crate::spawning::Body) -> u64 {
        let boosted = body
            .parts()
            .iter()
            .filter(|&&p| self.plan.boosts.of(p).is_some())
            .count();
        u64::from(body.cost()).saturating_add(
            u64::try_from(boosted)
                .unwrap_or(u64::MAX)
                .saturating_mul(u64::from(LAB_BOOST_ENERGY)),
        )
    }

    /// The squad's members at full hits, the attackers first, on a 2×2 block at the center of
    /// `room` (a duo takes its first row), so each member is next to every other, as a duo and a
    /// quad keep them (ADR-055). Writes them into `out` (cleared first).
    pub fn fighters<'s>(&'s self, room: RoomName, out: &mut Vec<Fighter<'s>>) {
        out.clear();
        let c = ROOM_SIZE / 2;
        let tiles = [(c - 1, c - 1), (c, c - 1), (c - 1, c), (c, c)];
        let p = &self.plan;
        let roles = (0..p.shape.attackers())
            .map(|_| (true, &self.attacker, &p.attacker))
            .chain((0..p.shape.healers()).map(|_| (false, &self.healer, &p.healer)));
        for ((strikes, (reads, len), body), (x, y)) in roles.zip(tiles) {
            let (Ok(x), Ok(y), Some(parts)) = (
                RoomCoordinate::new(x),
                RoomCoordinate::new(y),
                reads.get(..*len),
            ) else {
                continue;
            };
            let member = Member {
                pos: Position::new(x, y, room),
                hits: 0,
                fatigue: 0,
                parts,
            };
            out.push(Fighter {
                member: Member {
                    hits: member.hits_max(),
                    ..member
                },
                strikes,
                cost: self.cost(body),
            });
        }
    }
}
