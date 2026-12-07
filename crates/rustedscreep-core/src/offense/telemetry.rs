//! Sortie telemetry (ROADMAP P11.6, SPEC §4b, ADR-066): each siege breaker sortie's cost against
//! the damage it dealt, and the body solver's predictions next to what happened, kept across
//! global resets so the user can tune `breaker.cooldown_ticks` and the solver's margins by hand
//! (the user's "By hand": with one breaker every 5000 ticks, too few sorties end for the bot to
//! tune itself).
//!
//! # What a report holds
//!
//! When a breaker's sortie ends (its creep recycled or dead), [`super::sorties::Sorties`] makes one
//! [`Report`] (the user's "Breakers only": the squads keep their end line):
//! - **Its cost** ([`Spend`]): the energy and compounds its body took, read from the body itself
//!   while it was seen: each part's `BODYPART_COST`, plus `LAB_BOOST_ENERGY` and
//!   `LAB_BOOST_MINERAL` for each boosted part. Read this way, a sortie rebuilt after a reset
//!   (whose launch charge the reset lost) still reports what it cost. It is the gross cost: a
//!   recycle at home gives part of it back (V541, V542), which the report does not count.
//! - **The plan** ([`Planned`], none for a sortie rebuilt after a reset): the body solver's
//!   expected time to kill (ETK, ticks of `dismantle` at its post with every tower firing) and its
//!   latest bound, its survival (the ticks its TOUGH parts take every tower's fire), and the fire,
//!   repair, and dismantle a tick it planned with ([`super::breaker::BreakerPlan`]).
//! - **The fight** ([`Fight`], none if it never entered its target room): the ticks it fought, its
//!   strikes, the damage it dealt (below), the ticks and strikes to its first kill, and its hits
//!   and its TOUGH parts' hits at its entry and on its last tick there.
//! - **What fell**: the economy structures it destroyed and their build cost (`CONSTRUCTION_COST`),
//!   and the ramparts and walls it broke.
//! - **How it ended** ([`End`]): the room cleared, the reason it aborted, or a death, and whether
//!   it died at all.
//!
//! # How damage is counted
//!
//! The user's "Read and gross" counts it twice:
//! - **Gross:** the dismantle of every strike sent: its live WORK parts × `DISMANTLE_POWER` × the
//!   boost's multiplier ([`super::breaker_breach::View::dismantle`]).
//! - **As read:** for each strike, the struck structure's hits on the read before the strike, less
//!   its hits on the next read that holds it (none when the towers' repair matched the strike); a
//!   strike that felled it counts its hits before the strike. Either is capped at the strike's
//!   own dismantle, the most a strike takes off (`dismantle.js`: `Math.min(power, hits)`, V537), so
//!   a structure that another attacker or its owner removes is not counted as this strike's. The
//!   engine applies the strike and the towers' repair between the two reads (V179), so this is net
//!   of the repair.
//!
//! The gap between them is the towers' repair of what it struck, at most one strike's dismantle a
//! strike, plus what a felling strike had left over: a check on the repair the solver planned for.
//! A strike the game refused (the target under `PWR_FORTIFY` or `EFFECT_INVULNERABILITY`, or the
//! room's safe mode begun on that tick) counts in the gross with nothing taken off, so it shows as
//! repair.
//!
//! # Where reports live
//!
//! [`Telemetry`] keeps the last [`MAX_REPORTS`], oldest first, in one frame (`persist::frame`,
//! owner [`crate::persist::kind::TELEMETRY`], schema [`SCHEMA`]) in the segment
//! `PersistConfig::telemetry_segment`, written when a report is added, on a tick that runs the
//! Standard tier. Until the record loads, finished reports wait and then follow the loaded ones,
//! so a reset never writes over the record; a segment that could not be read is never written in
//! that global. Its payload is `count:u8`, then [`REPORT_LEN`] bytes a report
//! ([`Report::write`]), little-endian.

use rustedscreep_consts::{LAB_BOOST_ENERGY, LAB_BOOST_MINERAL, Part, RoomName, StructureType};

use super::breaker::BreakerPlan;
use super::breaker_breach::{Fell, Known};
use super::breaker_survival::Why as BreakerWhy;
use super::sortie::{Abort, Bar, Building};
use crate::signing::RecordLoad;
use crate::snapshot::BodyPartRead;

/// The payload layout's version (the frame's `schema`).
pub const SCHEMA: u16 = 1;

/// The most reports kept: the newest. Unit: reports.
pub const MAX_REPORTS: usize = 16;

/// One report's length in the payload ([`Report::write`]). Unit: bytes.
pub const REPORT_LEN: usize = 101;

/// How a sortie ended (module docs), as one code that persists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// It left with no abort: nothing was left to dismantle.
    Cleared,
    /// Its creep died before it left, with no abort.
    Died,
    /// It aborted ([`Abort`]); the squads' verdict and the boosts' shortage keep no detail.
    StageTime,
    BoostTime,
    Short,
    Threat,
    Target(Bar),
    Death,
    Life,
    Verdict,
    Tough,
    NoWay,
    Off,
    Breaker(BreakerWhy),
    Defended,
}

/// The reasons [`End::from_code`] reads, in the order [`End::code`] gives them.
const BARS: [Bar; 4] = [Bar::Ally, Bar::SafeMode, Bar::Closed, Bar::Lost];
const WHYS: [BreakerWhy; 7] = [
    BreakerWhy::NoWork,
    BreakerWhy::ToughGone,
    BreakerWhy::Stalled,
    BreakerWhy::Survival,
    BreakerWhy::Outrepaired,
    BreakerWhy::Life,
    BreakerWhy::NoRegrets,
];
/// The first code of [`End::Target`] and of [`End::Breaker`], and the last code.
const TARGET_CODE: u8 = 6;
const BREAKER_CODE: u8 = 16;
const LAST_CODE: u8 = 23;

impl End {
    /// How a sortie ended: its abort, if any; else cleared when it reached Leave, or a death.
    pub fn of(abort: Option<Abort>, left: bool) -> Self {
        match abort {
            None if left => Self::Cleared,
            None => Self::Died,
            Some(a) => match a {
                Abort::StageTime => Self::StageTime,
                Abort::BoostTime => Self::BoostTime,
                Abort::Short { .. } => Self::Short,
                Abort::Threat => Self::Threat,
                Abort::Target(b) => Self::Target(b),
                Abort::Death => Self::Death,
                Abort::Life => Self::Life,
                Abort::Verdict(_) => Self::Verdict,
                Abort::Tough => Self::Tough,
                Abort::NoWay => Self::NoWay,
                Abort::Off => Self::Off,
                Abort::Breaker(w) => Self::Breaker(w),
                Abort::Defended => Self::Defended,
            },
        }
    }

    /// Its code in the payload.
    pub fn code(self) -> u8 {
        // Exhaustive, so a new reason cannot be stored as another's: the order is `BARS`' and
        // `WHYS`'.
        match self {
            Self::Cleared => 0,
            Self::Died => 1,
            Self::StageTime => 2,
            Self::BoostTime => 3,
            Self::Short => 4,
            Self::Threat => 5,
            Self::Target(b) => {
                TARGET_CODE
                    + match b {
                        Bar::Ally => 0,
                        Bar::SafeMode => 1,
                        Bar::Closed => 2,
                        Bar::Lost => 3,
                    }
            }
            Self::Death => 10,
            Self::Life => 11,
            Self::Verdict => 12,
            Self::Tough => 13,
            Self::NoWay => 14,
            Self::Off => 15,
            Self::Breaker(w) => {
                BREAKER_CODE
                    + match w {
                        BreakerWhy::NoWork => 0,
                        BreakerWhy::ToughGone => 1,
                        BreakerWhy::Stalled => 2,
                        BreakerWhy::Survival => 3,
                        BreakerWhy::Outrepaired => 4,
                        BreakerWhy::Life => 5,
                        BreakerWhy::NoRegrets => 6,
                    }
            }
            Self::Defended => LAST_CODE,
        }
    }

    /// The end of `code`; `None` for a code this build does not know.
    pub fn from_code(code: u8) -> Option<Self> {
        Some(match code {
            0 => Self::Cleared,
            1 => Self::Died,
            2 => Self::StageTime,
            3 => Self::BoostTime,
            4 => Self::Short,
            5 => Self::Threat,
            c @ TARGET_CODE..10 => Self::Target(*BARS.get(usize::from(c - TARGET_CODE))?),
            10 => Self::Death,
            11 => Self::Life,
            12 => Self::Verdict,
            13 => Self::Tough,
            14 => Self::NoWay,
            15 => Self::Off,
            c @ BREAKER_CODE..LAST_CODE => Self::Breaker(*WHYS.get(usize::from(c - BREAKER_CODE))?),
            LAST_CODE => Self::Defended,
            _ => return None,
        })
    }

    /// The text of the log line and the console, an abort's as [`Abort::as_str`] gives it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cleared => "nothing left to dismantle",
            Self::Died => "it died",
            Self::StageTime => Abort::StageTime.as_str(),
            Self::BoostTime => Abort::BoostTime.as_str(),
            Self::Short => "the boosts' stock is short",
            Self::Threat => Abort::Threat.as_str(),
            Self::Target(b) => b.as_str(),
            Self::Death => Abort::Death.as_str(),
            Self::Life => Abort::Life.as_str(),
            Self::Verdict => "the combat simulation's verdict",
            Self::Tough => Abort::Tough.as_str(),
            Self::NoWay => Abort::NoWay.as_str(),
            Self::Off => Abort::Off.as_str(),
            Self::Breaker(w) => w.as_str(),
            Self::Defended => Abort::Defended.as_str(),
        }
    }
}

/// What a breaker's body cost (module docs, "Its cost").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spend {
    /// Its TOUGH, WORK, and MOVE parts. Unit: parts.
    pub tough: u8,
    pub work: u8,
    pub moves: u8,
    /// Its parts' `BODYPART_COST`, plus `LAB_BOOST_ENERGY` a boosted part. Unit: energy.
    pub energy: u32,
    /// `LAB_BOOST_MINERAL` a boosted part, of whatever compound. Unit: units of compounds.
    pub compounds: u32,
}

impl Spend {
    /// The cost of a body as the snapshot read it.
    ///
    /// Uses: rustedscreep_consts::{BODYPART_COST (`Part::cost`), LAB_BOOST_ENERGY,
    /// LAB_BOOST_MINERAL}.
    pub fn of_body(parts: &[BodyPartRead]) -> Self {
        let mut s = Self::default();
        for p in parts {
            match p.part {
                Part::Tough => s.tough = s.tough.saturating_add(1),
                Part::Work => s.work = s.work.saturating_add(1),
                Part::Move => s.moves = s.moves.saturating_add(1),
                _ => {}
            }
            s.energy = s.energy.saturating_add(p.part.cost());
            if p.boost.is_some() {
                s.energy = s.energy.saturating_add(LAB_BOOST_ENERGY);
                s.compounds = s.compounds.saturating_add(LAB_BOOST_MINERAL);
            }
        }
        s
    }
}

/// The body solver's predictions at the launch (module docs, "The plan").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Planned {
    /// Ticks at the post to kill the objective with every tower firing, and the latest it can
    /// fall whatever the towers do. Unit: ticks.
    pub etk: u32,
    pub etk_latest: u32,
    /// Ticks at the post its TOUGH parts take every tower's fire; `u32::MAX` with no fire. Unit:
    /// ticks.
    pub survival: u32,
    /// Every tower's fire on the post and repair on the objective a tick, with the margin, and its
    /// dismantle a tick. Unit: hit points.
    pub fire: u32,
    pub repair: u32,
    pub dismantle: u32,
}

impl Planned {
    pub fn of(p: &BreakerPlan) -> Self {
        Self {
            etk: p.etk,
            etk_latest: p.etk_latest,
            survival: p.survival,
            fire: p.fire,
            repair: p.repair,
            dismantle: p.dismantle,
        }
    }
}

/// What happened in the target room (module docs, "The fight"), counted on each tick its breach
/// and survival rules ran ([`Fight::tick`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Fight {
    /// The tick of its first fight tick in the room. Unit: game tick.
    pub entered: u32,
    /// Its fight ticks in the room. Unit: ticks.
    pub ticks: u32,
    /// The strikes sent. Unit: strikes.
    pub strikes: u32,
    /// The damage it dealt, gross and as read (module docs). Unit: hit points.
    pub dealt: u32,
    pub taken_off: u32,
    /// The ticks from its entry, and the strikes, to the fall of its first target; `None` before.
    /// Unit: ticks; strikes.
    pub first_kill: Option<(u32, u32)>,
    /// Its hits and its TOUGH parts' hits at its entry, and on its last fight tick. Unit: hit
    /// points.
    pub hits_in: u32,
    pub tough_in: u32,
    pub hits: u32,
    pub tough: u32,
    /// The ramparts and walls it broke. Unit: structures.
    pub barriers: u32,
    /// The structure the last strike went at, its hits on that strike's read, whether it was the
    /// plan's target, and the strike's dismantle; not persisted.
    struck: Option<(Known, u32, bool, u32)>,
}

/// What [`Fight::settle`] found of the last strike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// It felled its structure: an economy structure's type, or a barrier.
    Fell(StructureType),
    /// The structure stands.
    Stands,
}

impl Fight {
    /// Its first fight tick in the room, at `now`, with `hits` and its TOUGH parts' `tough`.
    pub fn begin(now: u32, hits: u32, tough: u32) -> Self {
        Self {
            entered: now,
            hits_in: hits,
            tough_in: tough,
            hits,
            tough,
            ..Self::default()
        }
    }

    /// One fight tick at `now` (module docs, "How damage is counted"): `hits` and `tough` as read,
    /// `fell` what the breach saw fall since the last strike, `buildings` this tick's read, and the
    /// strike sent now: what it struck, whether it is the plan's target, and its dismantle
    /// ([`super::breaker_breach::View::dismantle`]).
    pub fn tick(
        &mut self,
        now: u32,
        hits: u32,
        tough: u32,
        fell: Option<Fell>,
        buildings: &[Building],
        strike: Option<(Known, bool, u32)>,
    ) {
        self.ticks = self.ticks.saturating_add(1);
        self.hits = hits;
        self.tough = tough;
        // On a fight tick the breach's word decides a fall, as it does the record's kills.
        let _ = self.settle_with(buildings, now, |k| fell.is_some_and(|f| f.known == k));
        if let Some((known, target, power)) = strike {
            self.strikes = self.strikes.saturating_add(1);
            self.dealt = self.dealt.saturating_add(power);
            let before = known.find(buildings).map_or(0, |b| b.hits);
            self.struck = Some((known, before, target, power));
        }
    }

    /// The last strike as the read `buildings` at `now` shows it, when that read holds the struck
    /// structure by id if it stands (the walk out's one read after a leave, ADR-066): gone from
    /// the read, it fell. Counts the hits taken off, a broken barrier, and the first kill of a
    /// target; returns `None` with no strike to settle.
    pub fn settle_by_id(&mut self, buildings: &[Building], now: u32) -> Option<Settled> {
        self.settle_with(buildings, now, |k| k.find(buildings).is_none())
    }

    fn settle_with(
        &mut self,
        buildings: &[Building],
        now: u32,
        gone: impl FnOnce(Known) -> bool,
    ) -> Option<Settled> {
        // A strike takes off at most its power (`dismantle.js`: `Math.min(power, hits)`, V537):
        // anything past it between the two reads (the owner's `destroy`, another attacker) is not
        // this strike's.
        let (known, before, target, power) = self.struck.take()?;
        if gone(known) {
            self.taken_off = self.taken_off.saturating_add(before.min(power));
            if is_barrier(known.kind) {
                self.barriers = self.barriers.saturating_add(1);
            } else if target && self.first_kill.is_none() {
                self.first_kill = Some((now.saturating_sub(self.entered), self.strikes));
            }
            Some(Settled::Fell(known.kind))
        } else {
            let now_hits = known.find(buildings).map_or(before, |b| b.hits);
            self.taken_off = self
                .taken_off
                .saturating_add(before.saturating_sub(now_hits).min(power));
            Some(Settled::Stands)
        }
    }

    /// The structure the last strike went at, while no read has settled it.
    pub fn pending(&self) -> Option<Known> {
        self.struck.map(|(k, ..)| k)
    }

    /// Drops the last strike unsettled (no read could show it).
    pub fn drop_pending(&mut self) {
        self.struck = None;
    }
}

/// A rampart or a wall.
const fn is_barrier(kind: StructureType) -> bool {
    matches!(kind, StructureType::Rampart | StructureType::Wall)
}

/// One finished breaker sortie (module docs, "What a report holds").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub home: RoomName,
    pub target: RoomName,
    /// The tick of its launch, or of its rebuild after a reset, and of its end. Unit: game tick.
    pub launched: u32,
    pub ended: u32,
    pub end: End,
    /// Its creep died rather than being recycled.
    pub died: bool,
    /// What its body cost; `None` if it was never seen.
    pub spend: Option<Spend>,
    /// The launch's plan; `None` for a sortie rebuilt after a reset.
    pub plan: Option<Planned>,
    /// Its fight; `None` if it never fought in its target room.
    pub fight: Option<Fight>,
    /// The economy structures it destroyed, and their build cost. Unit: structures; energy.
    pub kills: u32,
    pub value: u32,
}

/// Flag bits of a report in the payload.
const DIED: u8 = 1;
const SPENT: u8 = 2;
const PLANNED: u8 = 4;
const FOUGHT: u8 = 8;
const KILLED: u8 = 16;

impl Report {
    /// Appends the report's [`REPORT_LEN`] bytes: `home:u16 target:u16 launched:u32 ended:u32
    /// end:u8 flags:u8`, the spend `tough:u8 work:u8 move:u8 energy:u32 compounds:u32`, the plan
    /// `etk:u32 etk_latest:u32 survival:u32 fire:u32 repair:u32 dismantle:u32`, the fight
    /// `entered:u32 ticks:u32 strikes:u32 dealt:u32 taken_off:u32 kill_ticks:u32 kill_strikes:u32
    /// hits_in:u32 tough_in:u32 hits:u32 tough:u32 barriers:u16`, then `kills:u16 value:u32`; a
    /// part that is `None` is written as zeros, with its flag clear.
    pub fn write(&self, out: &mut Vec<u8>) {
        let u32s = |out: &mut Vec<u8>, xs: &[u32]| {
            for x in xs {
                out.extend_from_slice(&x.to_le_bytes());
            }
        };
        let u16_of = |x: u32| u16::try_from(x).unwrap_or(u16::MAX);
        out.extend_from_slice(&self.home.packed_repr().to_le_bytes());
        out.extend_from_slice(&self.target.packed_repr().to_le_bytes());
        u32s(out, &[self.launched, self.ended]);
        out.push(self.end.code());
        let f = self.fight.unwrap_or_default();
        let flags = if self.died { DIED } else { 0 }
            | if self.spend.is_some() { SPENT } else { 0 }
            | if self.plan.is_some() { PLANNED } else { 0 }
            | if self.fight.is_some() { FOUGHT } else { 0 }
            | if f.first_kill.is_some() { KILLED } else { 0 };
        out.push(flags);
        let s = self.spend.unwrap_or_default();
        out.extend_from_slice(&[s.tough, s.work, s.moves]);
        u32s(out, &[s.energy, s.compounds]);
        let p = self.plan.unwrap_or_default();
        u32s(
            out,
            &[
                p.etk,
                p.etk_latest,
                p.survival,
                p.fire,
                p.repair,
                p.dismantle,
            ],
        );
        let (kill_ticks, kill_strikes) = f.first_kill.unwrap_or((0, 0));
        u32s(
            out,
            &[
                f.entered,
                f.ticks,
                f.strikes,
                f.dealt,
                f.taken_off,
                kill_ticks,
                kill_strikes,
                f.hits_in,
                f.tough_in,
                f.hits,
                f.tough,
            ],
        );
        out.extend_from_slice(&u16_of(f.barriers).to_le_bytes());
        out.extend_from_slice(&u16_of(self.kills).to_le_bytes());
        out.extend_from_slice(&self.value.to_le_bytes());
    }

    /// Reads a report [`Self::write`] wrote.
    fn read(r: &mut Reader<'_>) -> Result<Self, RecordError> {
        let home = RoomName::from_packed(r.u16()?);
        let target = RoomName::from_packed(r.u16()?);
        let launched = r.u32()?;
        let ended = r.u32()?;
        let code = r.u8()?;
        let end = End::from_code(code).ok_or(RecordError::Code("end", code))?;
        let flags = r.u8()?;
        if flags & !(DIED | SPENT | PLANNED | FOUGHT | KILLED) != 0 {
            return Err(RecordError::Code("flags", flags));
        }
        let spend = Spend {
            tough: r.u8()?,
            work: r.u8()?,
            moves: r.u8()?,
            energy: r.u32()?,
            compounds: r.u32()?,
        };
        let plan = Planned {
            etk: r.u32()?,
            etk_latest: r.u32()?,
            survival: r.u32()?,
            fire: r.u32()?,
            repair: r.u32()?,
            dismantle: r.u32()?,
        };
        let entered = r.u32()?;
        let ticks = r.u32()?;
        let strikes = r.u32()?;
        let dealt = r.u32()?;
        let taken_off = r.u32()?;
        let kill = (r.u32()?, r.u32()?);
        let fight = Fight {
            entered,
            ticks,
            strikes,
            dealt,
            taken_off,
            first_kill: (flags & KILLED != 0).then_some(kill),
            hits_in: r.u32()?,
            tough_in: r.u32()?,
            hits: r.u32()?,
            tough: r.u32()?,
            barriers: u32::from(r.u16()?),
            struck: None,
        };
        let kills = u32::from(r.u16()?);
        let value = r.u32()?;
        Ok(Self {
            home,
            target,
            launched,
            ended,
            end,
            died: flags & DIED != 0,
            spend: (flags & SPENT != 0).then_some(spend),
            plan: (flags & PLANNED != 0).then_some(plan),
            fight: (flags & FOUGHT != 0).then_some(fight),
            kills,
            value,
        })
    }
}

/// Why the record was not used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordError {
    /// The payload ends inside a report, or before its count.
    Short,
    /// Bytes are left after the last report.
    Long,
    /// More than [`MAX_REPORTS`] reports.
    TooMany(u8),
    /// A code this build does not know: the field's name and the code.
    Code(&'static str, u8),
    /// Not this owner's frame, or another schema.
    Refused,
    /// The segment could not be read.
    Unavailable,
}

/// Where the record stands (module docs, "Where reports live").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecordState {
    /// Not loaded yet: reports wait.
    #[default]
    Loading,
    /// Loaded, or started empty: written when a report is added.
    Kept,
    /// No segment keeps it: reports live in the heap only.
    NoRecord,
    /// The segment could not be read this global: never written in it.
    Unavailable,
}

/// The last [`MAX_REPORTS`] reports (module docs).
#[derive(Debug, Default)]
pub struct Telemetry {
    state: RecordState,
    /// Oldest first.
    reports: Vec<Report>,
    dirty: bool,
}

impl Telemetry {
    pub fn state(&self) -> RecordState {
        self.state
    }

    /// The reports, oldest first.
    pub fn reports(&self) -> &[Report] {
        &self.reports
    }

    /// Adds a finished sortie's report, dropping the oldest past [`MAX_REPORTS`].
    pub fn add(&mut self, r: Report) {
        self.reports.push(r);
        self.trim();
        self.dirty = true;
    }

    fn trim(&mut self) {
        let over = self.reports.len().saturating_sub(MAX_REPORTS);
        if over > 0 {
            self.reports.drain(..over);
        }
    }

    /// The record's load finished: a payload's reports come before those added since the global
    /// began (module docs). A record that does not parse is logged by the caller and written over
    /// with what this global has, once a report comes; one that could not be read is never
    /// written in this global.
    pub fn loaded(&mut self, load: RecordLoad<'_>) -> Result<(), RecordError> {
        if self.state != RecordState::Loading {
            return Ok(());
        }
        let result = match load {
            RecordLoad::Empty => Ok(()),
            RecordLoad::Payload(bytes) => decode(bytes).map(|mut old| {
                old.append(&mut self.reports);
                self.reports = old;
                self.trim();
            }),
            RecordLoad::Refused => Err(RecordError::Refused),
            RecordLoad::Unavailable => {
                self.state = RecordState::Unavailable;
                return Err(RecordError::Unavailable);
            }
        };
        self.state = RecordState::Kept;
        result
    }

    /// No segment keeps the record: reports live in the heap only.
    pub fn no_record(&mut self) {
        if self.state == RecordState::Loading {
            self.state = RecordState::NoRecord;
        }
    }

    /// Whether the record should be written now, and if so it counts as written (the persistence
    /// glue retries a failed write itself).
    pub fn take_save(&mut self) -> bool {
        let due = self.dirty && self.state == RecordState::Kept;
        if due {
            self.dirty = false;
        }
        due
    }

    /// Marks the record as not written, after a write that failed.
    pub fn save_failed(&mut self) {
        self.dirty = true;
    }

    /// Appends the record's payload to `out` (module docs).
    pub fn payload(&self, out: &mut Vec<u8>) {
        out.push(u8::try_from(self.reports.len()).unwrap_or(0));
        for r in &self.reports {
            r.write(out);
        }
    }

    /// The reports' sums, for the console.
    pub fn totals(&self) -> Totals {
        let mut t = Totals::default();
        for r in &self.reports {
            t.sorties = t.sorties.saturating_add(1);
            t.died = t.died.saturating_add(u32::from(r.died));
            let s = r.spend.unwrap_or_default();
            t.energy = t.energy.saturating_add(u64::from(s.energy));
            t.compounds = t.compounds.saturating_add(u64::from(s.compounds));
            let f = r.fight.unwrap_or_default();
            t.dealt = t.dealt.saturating_add(u64::from(f.dealt));
            t.taken_off = t.taken_off.saturating_add(u64::from(f.taken_off));
            t.kills = t.kills.saturating_add(r.kills);
            t.value = t.value.saturating_add(u64::from(r.value));
        }
        t
    }
}

/// The reports' sums ([`Telemetry::totals`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub sorties: u32,
    pub died: u32,
    /// Unit: energy; units of compounds.
    pub energy: u64,
    pub compounds: u64,
    /// Unit: hit points.
    pub dealt: u64,
    pub taken_off: u64,
    /// Unit: structures; energy.
    pub kills: u32,
    pub value: u64,
}

/// Parses a payload [`Telemetry::payload`] wrote, oldest first.
pub fn decode(payload: &[u8]) -> Result<Vec<Report>, RecordError> {
    let mut r = Reader(payload);
    let count = r.u8()?;
    if usize::from(count) > MAX_REPORTS {
        return Err(RecordError::TooMany(count));
    }
    let mut out = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        out.push(Report::read(&mut r)?);
    }
    if !r.0.is_empty() {
        return Err(RecordError::Long);
    }
    Ok(out)
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], RecordError> {
        let (head, rest) = self.0.split_at_checked(N).ok_or(RecordError::Short)?;
        self.0 = rest;
        head.try_into().map_err(|_| RecordError::Short)
    }

    fn u8(&mut self) -> Result<u8, RecordError> {
        Ok(u8::from_le_bytes(self.take::<1>()?))
    }

    fn u16(&mut self) -> Result<u16, RecordError> {
        Ok(u16::from_le_bytes(self.take::<2>()?))
    }

    fn u32(&mut self) -> Result<u32, RecordError> {
        Ok(u32::from_le_bytes(self.take::<4>()?))
    }
}
