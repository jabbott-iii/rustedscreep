//! The offense budgets (ROADMAP P10.1, ADR-053): each home's energy ledger over a rolling creep
//! life, the CPU share a tick, and the launch check. The module docs of [`crate::offense`] give the
//! rules; this file holds the bookkeeping.
//!
//! It costs no JS call. Each tick [`OffenseBudget::begin`] walks the snapshot's owned rooms and each
//! home's charges (a few, one per sortie launched in the last creep life); the rest runs only when
//! a sortie launches or settles, or when the console asks.

use core::fmt;

use rustedscreep_consts::{CREEP_LIFE_TIME, RoomName};

use crate::config::OffenseConfig;
use crate::scheduler::{CpuLoad, Share, TickRecord};
use crate::snapshot::{Controller, Snapshot};

/// One creep life, the window the energy limit rolls over. Unit: ticks.
const LIFE: u32 = CREEP_LIFE_TIME;

/// Why a home cannot fund a sortie now, in the order [`OffenseBudget::check`] tests them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refusal {
    /// `offense.enabled` is off.
    Off,
    /// The room is not an owned room this tick.
    NotHome,
    /// The home's controller level is below `offense.min_level`.
    Level { level: u8, min: u32 },
    /// The home has an open threat: defense comes first.
    Threat,
    /// The bucket read at the tick's start is below `offense.bucket_min`. Unit: CPU.
    Bucket { bucket: u32, min: u32 },
    /// The base load's mean does not hold `offense.cpu_mean_loops` loops yet (a new global).
    Warming { loops: u32, of: u32 },
    /// The base load's mean plus the sortie's estimate is above `offense.launch_cpu_pct` of the
    /// CPU limit. Unit: CPU a tick.
    Cpu { projected: f64, cap: f64 },
    /// The home's share of its yield is 0: the upgraders' plan counts no energy reaching its
    /// controller.
    NoIncome,
    /// The sortie costs more than the home's whole share of a creep life, so it cannot be funded at
    /// this share. Unit: energy.
    Exceeds { need: u64, allowance: u64 },
    /// The home was first seen in this global less than a creep life ago (after a global reset, or
    /// a new home): its charges before then are unknown, so it funds nothing before this tick.
    Opens { at: u32 },
    /// The charges of the last creep life leave less than the sortie's cost. Unit: energy.
    Short { have: u64, need: u64 },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Off => f.write_str("offense off"),
            Self::NotHome => f.write_str("not an owned room"),
            Self::Level { level, min } => write!(f, "RCL {level} below {min}"),
            Self::Threat => f.write_str("a threat is open"),
            Self::Bucket { bucket, min } => write!(f, "bucket {bucket} below {min}"),
            Self::Warming { loops, of } => write!(f, "base load mean at {loops} of {of} loops"),
            Self::Cpu { projected, cap } => {
                write!(f, "CPU {projected:.2} a tick above the launch cap {cap:.2}")
            }
            Self::NoIncome => f.write_str("no yield counted"),
            Self::Exceeds { need, allowance } => {
                write!(f, "{need} energy above the share of {allowance} a life")
            }
            Self::Opens { at } => write!(f, "opens at tick {at}"),
            Self::Short { have, need } => write!(f, "{have} energy left of {need} needed"),
        }
    }
}

/// One charge on a home's ledger: a sortie's cost, less what it gave back when it settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Charge {
    /// The grant it came from ([`Grant`]).
    id: u32,
    /// `Game.time` of the launch.
    at: u32,
    /// Unit: energy.
    energy: u64,
}

/// One owned room's offense ledger.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Home {
    name: RoomName,
    level: u8,
    threat: bool,
    /// Its yield per creep life, as last set ([`OffenseBudget::set_income`]). Unit: energy.
    income: u64,
    /// `income × offense.income_pct / 100`. Unit: energy a creep life.
    allowance: u64,
    /// The first tick it may fund a sortie: a creep life after it was first seen in this global.
    opens: u32,
    /// The launches of the last creep life, oldest first.
    charges: Vec<Charge>,
    /// The ids of its grants launched and not settled: its sorties staged or out. Kept by id, so a
    /// grant from an earlier ledger of the same room (dropped while the room was not owned) cannot
    /// end one of this ledger's sorties.
    open: Vec<u32>,
    seen: bool,
}

impl Home {
    pub fn name(&self) -> RoomName {
        self.name
    }

    pub fn level(&self) -> u8 {
        self.level
    }

    /// Whether the home has an open threat this tick.
    pub fn threat(&self) -> bool {
        self.threat
    }

    /// Its yield per creep life, as last set. Unit: energy.
    pub fn income(&self) -> u64 {
        self.income
    }

    /// Its share of that yield: the most its charges may sum to over a creep life. Unit: energy.
    pub fn allowance(&self) -> u64 {
        self.allowance
    }

    /// The first tick it may fund a sortie in this global.
    pub fn opens(&self) -> u32 {
        self.opens
    }

    /// Sorties it funded that are staged or out.
    pub fn out(&self) -> u32 {
        u32::try_from(self.open.len()).unwrap_or(u32::MAX)
    }

    /// What its charges of the creep life up to `now` sum to. Unit: energy.
    ///
    /// Uses: rustedscreep_consts::CREEP_LIFE_TIME. A charge counts on the ticks `at` to
    /// `at + CREEP_LIFE_TIME − 1`, so a sortie launched at tick `t` frees its share at
    /// `t + CREEP_LIFE_TIME`. A charge from a later tick (a game time gone backwards) still counts.
    pub fn spent(&self, now: u32) -> u64 {
        self.charges
            .iter()
            .filter(|c| now.saturating_sub(c.at) < LIFE)
            .fold(0u64, |sum, c| sum.saturating_add(c.energy))
    }

    /// What the charges of its sorties staged or out sum to: the energy its upgraders leave out of
    /// their budget ([`OffenseBudget::upkeep`]). A settled sortie no longer counts. Neither does a
    /// charge older than a creep life, which [`OffenseBudget::begin`] drops at the tick's start, so
    /// a sortie out that long (its creeps have all spawned) holds nothing back. Unit: energy.
    pub fn held(&self) -> u64 {
        self.charges
            .iter()
            .filter(|c| self.open.contains(&c.id))
            .fold(0u64, |sum, c| sum.saturating_add(c.energy))
    }

    /// What it may still charge at `now`: its allowance less [`Self::spent`], and 0 before
    /// [`Self::opens`]. Unit: energy.
    pub fn balance(&self, now: u32) -> u64 {
        if now < self.opens {
            0
        } else {
            self.allowance.saturating_sub(self.spent(now))
        }
    }
}

/// A sortie's funding: what its launch charged its home, less what its creeps' spawns (and, from
/// P10.4, its boosts) have drawn ([`Self::spend`]). Only [`OffenseBudget::launch`] makes one, and
/// it is neither `Clone` nor `Copy`, so a sortie's creeps can draw no more than its launch charged.
/// Give it back with [`OffenseBudget::settle`] when the sortie ends, which returns what it did not
/// spend and ends the upgraders' upkeep for it.
#[must_use = "a grant holds its home's upkeep until it is settled (OffenseBudget::settle)"]
#[derive(Debug, PartialEq, Eq)]
pub struct Grant {
    home: RoomName,
    id: u32,
    funded: u64,
    left: u64,
}

impl Grant {
    /// The home that funds it.
    pub fn home(&self) -> RoomName {
        self.home
    }

    /// What its launch charged. Unit: energy.
    pub fn funded(&self) -> u64 {
        self.funded
    }

    /// What it has not spent yet. Unit: energy.
    pub fn left(&self) -> u64 {
        self.left
    }

    /// Draws `cost` from the grant: true, with that much less left, when the grant covers it;
    /// false, with nothing drawn, when it does not. Unit: energy.
    pub fn spend(&mut self, cost: u64) -> bool {
        if cost <= self.left {
            self.left -= cost;
            true
        } else {
            false
        }
    }
}

/// The offense budgets for one global (module docs of [`crate::offense`]). Heap only.
#[derive(Debug, Default)]
pub struct OffenseBudget {
    /// The owned rooms, by packed name.
    homes: Vec<Home>,
    load: CpuLoad,
    share: Share,
    time: u32,
    bucket: u32,
    cpu_limit: u32,
    next_id: u32,
}

impl OffenseBudget {
    /// Starts the tick, with no JS call: the tick's time, bucket, and CPU limit; the last finished
    /// tick folded into the base load's mean (`last`, the scheduler's record of the tick before);
    /// this tick's CPU share; the owned rooms and their levels (a room no longer owned drops its
    /// ledger, and a new one opens a creep life from now); each home's threat cleared until
    /// [`Self::set_threats`]; the charges older than a creep life dropped; and each allowance
    /// recomputed with `offense.income_pct` in force.
    pub fn begin(&mut self, snap: &Snapshot, last: Option<&TickRecord>, cfg: &OffenseConfig) {
        let now = snap.tick.time;
        self.time = now;
        self.bucket = snap.tick.bucket;
        self.cpu_limit = snap.tick.cpu_limit;
        if let Some(rec) = last {
            self.load.add(rec, cfg.cpu_mean_loops);
        }
        self.share = Share::new(pct_of(f64::from(self.cpu_limit), cfg.cpu_pct));
        for h in &mut self.homes {
            h.seen = false;
            h.threat = false;
        }
        let rooms = &snap.rooms;
        for row in rooms.owned() {
            let (Some(&name), Some(&Controller::Mine { level })) =
                (rooms.names().get(row), rooms.controllers().get(row))
            else {
                continue;
            };
            match self
                .homes
                .binary_search_by_key(&name.packed_repr(), |h| h.name.packed_repr())
            {
                Ok(i) => {
                    if let Some(h) = self.homes.get_mut(i) {
                        h.level = level;
                        h.seen = true;
                    }
                }
                Err(i) => self.homes.insert(
                    i,
                    Home {
                        name,
                        level,
                        threat: false,
                        income: 0,
                        allowance: 0,
                        opens: now.saturating_add(LIFE),
                        charges: Vec::new(),
                        open: Vec::new(),
                        seen: true,
                    },
                ),
            }
        }
        self.homes.retain(|h| h.seen);
        for h in &mut self.homes {
            h.charges.retain(|c| now.saturating_sub(c.at) < LIFE);
            h.allowance = share_of(h.income, cfg.income_pct);
        }
    }

    /// Marks the homes with an open threat this tick (the threat assessment's open rooms).
    pub fn set_threats(&mut self, rooms: impl IntoIterator<Item = RoomName>) {
        for room in rooms {
            if let Some(h) = self.home_mut(room) {
                h.threat = true;
            }
        }
    }

    /// Sets `room`'s yield per creep life (`economy::UpgradePlan::delivered`: what reaches its
    /// controller's stores, remote rooms' energy included) and its allowance from it. It holds
    /// until set again; a home with none set has no allowance. Unit: energy.
    pub fn set_income(&mut self, room: RoomName, income: u64, cfg: &OffenseConfig) {
        if let Some(h) = self.home_mut(room) {
            h.income = income;
            h.allowance = share_of(income, cfg.income_pct);
        }
    }

    /// The energy `room`'s upgraders leave out of their budget this creep life: what its sorties
    /// staged or out were charged ([`Home::held`]), so 0 while none is out
    /// (`economy::Upgrading::set_offense`; ADR-053 amendment 1, the user's "Only its charges").
    /// It changes only at a launch, a settle, or a charge's aging out, never with the yield, so
    /// the upgraders' plan does not feed back into it. Unit: energy.
    pub fn upkeep(&self, room: RoomName) -> u64 {
        self.home(room).map_or(0, Home::held)
    }

    /// Whether `room` may fund a sortie that costs `energy` and adds `cpu` to the base load, with
    /// the first [`Refusal`] if not, tested in its order: the switch, the room, its level, its
    /// threat, the bucket, the base load's mean and the launch cap, its allowance, the sortie's
    /// cost against it, the reset's window, and the charges of the last creep life. Units: energy;
    /// CPU a tick.
    ///
    /// Uses: rustedscreep_consts::CREEP_LIFE_TIME (through [`Home::balance`]). The launch cap is
    /// `Game.cpu.limit × offense.launch_cpu_pct / 100`: the limit is what the bucket gains each
    /// tick (V35, V37), so a steady load above it drains the bucket. A `cpu` that is not a
    /// number reads as infinite (refused); a negative one as 0.
    pub fn check(
        &self,
        room: RoomName,
        energy: u64,
        cpu: f64,
        cfg: &OffenseConfig,
    ) -> Result<&Home, Refusal> {
        if !cfg.enabled {
            return Err(Refusal::Off);
        }
        let h = self.home(room).ok_or(Refusal::NotHome)?;
        if u32::from(h.level) < cfg.min_level {
            return Err(Refusal::Level {
                level: h.level,
                min: cfg.min_level,
            });
        }
        if h.threat {
            return Err(Refusal::Threat);
        }
        if self.bucket < cfg.bucket_min {
            return Err(Refusal::Bucket {
                bucket: self.bucket,
                min: cfg.bucket_min,
            });
        }
        let Some(mean) = self.load.mean(cfg.cpu_mean_loops) else {
            return Err(Refusal::Warming {
                loops: self.load.loops(),
                of: cfg.cpu_mean_loops.max(1),
            });
        };
        let added = if cpu.is_nan() {
            f64::INFINITY
        } else {
            cpu.max(0.0)
        };
        let projected = mean + added;
        let cap = self.launch_cap(cfg);
        if projected > cap {
            return Err(Refusal::Cpu { projected, cap });
        }
        if h.allowance == 0 {
            return Err(Refusal::NoIncome);
        }
        if energy > h.allowance {
            return Err(Refusal::Exceeds {
                need: energy,
                allowance: h.allowance,
            });
        }
        if self.time < h.opens {
            return Err(Refusal::Opens { at: h.opens });
        }
        let have = h.balance(self.time);
        if energy > have {
            return Err(Refusal::Short { have, need: energy });
        }
        Ok(h)
    }

    /// Launches a sortie from `room` that costs `energy` and adds `cpu` a tick ([`Self::check`]):
    /// charges the cost to the home's ledger now, counts the sortie as out (so the upgraders leave
    /// its charge out, [`Self::upkeep`]), and returns its [`Grant`]. Units: energy; CPU a tick.
    pub fn launch(
        &mut self,
        room: RoomName,
        energy: u64,
        cpu: f64,
        cfg: &OffenseConfig,
    ) -> Result<Grant, Refusal> {
        self.check(room, energy, cpu, cfg)?;
        let (id, now) = (self.next_id, self.time);
        self.next_id = self.next_id.wrapping_add(1);
        let h = self.home_mut(room).ok_or(Refusal::NotHome)?;
        h.charges.push(Charge {
            id,
            at: now,
            energy,
        });
        h.open.push(id);
        Ok(Grant {
            home: room,
            id,
            funded: energy,
            left: energy,
        })
    }

    /// Ends a sortie: what its grant did not spend comes off its charge (while the charge is still
    /// within its creep life), and the sortie no longer counts as out. A grant whose home is gone,
    /// or that came from an earlier ledger of the same room, changes nothing.
    pub fn settle(&mut self, grant: Grant) {
        let Some(h) = self.home_mut(grant.home) else {
            return;
        };
        h.open.retain(|&id| id != grant.id);
        if let Some(c) = h.charges.iter_mut().find(|c| c.id == grant.id) {
            c.energy = c.energy.saturating_sub(grant.left);
        }
    }

    /// This tick's CPU share for offense work, for [`crate::scheduler::TickCpu::run_units_in`] and
    /// [`crate::scheduler::TickCpu::run_steps_in`]: `offense.cpu_pct` of `Game.cpu.limit`.
    pub fn share_mut(&mut self) -> &mut Share {
        &mut self.share
    }

    /// This tick's CPU share and what offense work took of it (the last tick's, between ticks).
    pub fn share(&self) -> &Share {
        &self.share
    }

    /// The launch cap: `Game.cpu.limit × offense.launch_cpu_pct / 100`. Unit: CPU a tick.
    pub fn launch_cap(&self, cfg: &OffenseConfig) -> f64 {
        pct_of(f64::from(self.cpu_limit), cfg.launch_cpu_pct)
    }

    /// The base load's mean, once it holds `offense.cpu_mean_loops` loops. Unit: CPU a tick.
    pub fn load_mean(&self, cfg: &OffenseConfig) -> Option<f64> {
        self.load.mean(cfg.cpu_mean_loops)
    }

    /// Loops folded into the base load's mean in this global.
    pub fn load_loops(&self) -> u32 {
        self.load.loops()
    }

    /// The owned rooms' ledgers, by packed name.
    pub fn homes(&self) -> &[Home] {
        &self.homes
    }

    /// `Game.time` and the bucket at this tick's start.
    pub fn time(&self) -> u32 {
        self.time
    }

    pub fn bucket(&self) -> u32 {
        self.bucket
    }

    pub fn home(&self, room: RoomName) -> Option<&Home> {
        self.homes
            .binary_search_by_key(&room.packed_repr(), |h| h.name.packed_repr())
            .ok()
            .and_then(|i| self.homes.get(i))
    }

    fn home_mut(&mut self, room: RoomName) -> Option<&mut Home> {
        self.homes
            .binary_search_by_key(&room.packed_repr(), |h| h.name.packed_repr())
            .ok()
            .and_then(|i| self.homes.get_mut(i))
    }
}

/// `income × pct / 100`, with `pct` capped at 100. Unit: energy.
fn share_of(income: u64, pct: u32) -> u64 {
    income.saturating_mul(u64::from(pct.min(100))) / 100
}

/// `value × pct / 100`, with `pct` capped at 100.
fn pct_of(value: f64, pct: u32) -> f64 {
    value * f64::from(pct.min(100)) / 100.0
}
