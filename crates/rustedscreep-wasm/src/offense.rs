//! Offense's glue (ROADMAP P10, over `rustedscreep_core::offense`): the budgets' tick (P10.1,
//! ADR-053), the ally list's record and console command, the target ranking's Optional job (P10.2,
//! ADR-054), and the `rustedscreep.offense()`, `rustedscreep.targets()` and `rustedscreep.boosts()`
//! console summaries.
//!
//! - After the threat assessment and before the scheduler's tick, [`OffenseGlue::begin`]: the
//!   owned rooms and their levels, the bucket, the CPU limit and this tick's CPU share, the last
//!   tick folded into the base load's mean, and the homes with an open threat. No JS call.
//! - Before the upgrading job, [`OffenseGlue::plan`]: each home's yield per creep life from its
//!   upgraders' last plan (`UpgradePlan::delivered`), and the upgraders' upkeep from the budget,
//!   which is 0 until a sortie launches (P10.6). No JS call.
//! - The ally list (segment `persist.allies_segment`) is requested once the config overrides have
//!   loaded and a home reaches `offense.min_level` ([`OffenseGlue::wants_allies`]); no target is
//!   ranked before it loads.
//! - In the Optional tier, the `targets` job ([`OffenseGlue::work`]): one step, marked heavy, and
//!   only when a ranking is due (`offense::Targets::due`), spending from the offense CPU share
//!   (`TickCpu::run_steps_in`, ADR-053). It reads each home's status (`Game.map.getRoomStatus`,
//!   V168, one call a home) when the homes change or `offense.score_ticks` passed since the last
//!   read, then ranks the atlas (pure Rust).
//!
//! - `rustedscreep.boosts()` ([`OffenseGlue::boosts_summary`], P10.4, ADR-056): the boost plan
//!   for the best target, made on the call from the ranking, the labs' last reads of every
//!   terminal's stock and the home's labs, and the home's energy capacity; then the combat
//!   simulation's verdict on it from the atlas's counts (P10.5, ADR-057). No JS call.
//!
//! No sortie launches yet: the sortie's state machine comes in P10.6, which judges a sortie
//! before its launch and in the target room, and spends only through the budget.

use std::fmt::Write as _;

use rustedscreep_consts::{Part, RoomName};
use rustedscreep_core::config::OffenseConfig;
use rustedscreep_core::economy::{Labs, Upgrading};
use rustedscreep_core::expansion::{RoomIntel, Scouting};
use rustedscreep_core::offense::boosts::{
    Stock, breach_for, check_stock, home_stock, plan, pooled,
};
use rustedscreep_core::offense::sim::MAX_TOWERS;
use rustedscreep_core::offense::targets::SHOWN;
use rustedscreep_core::offense::{
    AT_HAND, Allies, AllyState, Battle, OffenseBudget, PlanInput, PlanSquad, StockCheck,
    TargetEvent, TargetHome, TargetKind, Targets, allies, intel_objectives, intel_ticks, judge,
};
use rustedscreep_core::persist::frame::{DecodeError, Frame};
use rustedscreep_core::persist::{LoadError, kind};
use rustedscreep_core::scheduler::{Clock, Job, JobState, Step, TickCpu, TickRecord, Tier};
use rustedscreep_core::signing::RecordLoad;
use rustedscreep_core::snapshot::{RoomStatus, Snapshot};

use crate::route::{Status, read_status};

/// The target ranking: Optional (SPEC §3, "offense planning").
const TARGETS_JOB: Job = Job {
    name: "targets",
    tier: Tier::Optional,
};

/// The offense state of this global.
#[derive(Default)]
pub struct OffenseGlue {
    core: OffenseBudget,
    allies: Allies,
    targets: Targets,
    job: JobState,
    /// The homes at `offense.min_level` with their statuses, and the tick the statuses were read.
    homes: Vec<TargetHome>,
    statuses_at: Option<u32>,
    /// `Game.map.getRoomStatus` calls for the homes since the global started.
    status_reads: u32,
}

/// A room's status for the checks; one that could not be read, or is unknown, counts as closed.
const fn status_of(s: Option<Status>) -> RoomStatus {
    match s {
        Some(Status::Normal) => RoomStatus::Normal,
        Some(Status::Novice) => RoomStatus::Novice,
        Some(Status::Respawn) => RoomStatus::Respawn,
        Some(Status::Closed | Status::Other) | None => RoomStatus::Closed,
    }
}

const fn status_name(s: RoomStatus) -> &'static str {
    match s {
        RoomStatus::Normal => "normal",
        RoomStatus::Novice => "novice",
        RoomStatus::Respawn => "respawn",
        RoomStatus::Closed => "closed",
    }
}

impl OffenseGlue {
    /// Starts the tick (module docs). `last` is the scheduler's record of the tick before, and
    /// `threats` the owned rooms with an open threat this tick. Clears the last tick's ranking
    /// events.
    pub fn begin(
        &mut self,
        snapshot: &Snapshot,
        last: Option<&TickRecord>,
        threats: impl IntoIterator<Item = RoomName>,
        cfg: &OffenseConfig,
    ) {
        self.core.begin(snapshot, last, cfg);
        self.core.set_threats(threats);
        self.targets.begin();
    }

    /// Each home's yield from its upgraders' last plan, then the upgraders' upkeep for the sorties
    /// each home funds (module docs). Call before the upgrading job.
    pub fn plan(&mut self, upgrading: &mut Upgrading, cfg: &OffenseConfig) {
        for (room, plan, _) in upgrading.room_states() {
            self.core
                .set_income(room, plan.map_or(0, |p| p.delivered), cfg);
        }
        for home in self.core.homes() {
            let room = home.name();
            upgrading.set_offense(room, self.core.upkeep(room));
        }
    }

    /// Whether the ally list should be requested now: it has not loaded and a home has reached
    /// `offense.min_level` (until then its segment is not even requested).
    pub fn wants_allies(&self, cfg: &OffenseConfig) -> bool {
        self.allies.state() == AllyState::Loading
            && self
                .core
                .homes()
                .iter()
                .any(|h| u32::from(h.level()) >= cfg.min_level)
    }

    /// No segment keeps the ally list: it starts empty and trusted, never written.
    pub fn no_allies_record(&mut self) {
        self.allies.no_record();
    }

    /// The ally list's load finished, from `segment`. Returns whether it was used.
    pub fn allies_loaded(&mut self, segment: u8, frame: Result<Frame<'_>, LoadError>) -> bool {
        let frame = frame.and_then(|f| {
            f.header
                .expect(kind::ALLIES, allies::SCHEMA)
                .map_err(LoadError::Decode)
                .map(|()| f)
        });
        let load = match &frame {
            Ok(f) => RecordLoad::Payload(f.payload),
            Err(LoadError::Decode(DecodeError::Empty)) => RecordLoad::Empty,
            Err(LoadError::Unavailable { .. }) => RecordLoad::Unavailable,
            Err(_) => RecordLoad::Refused,
        };
        match (self.allies.loaded(load), &frame) {
            (Ok(()), Ok(f)) => {
                log::info!(
                    "rustedscreep offense: ally list loaded from segment {segment} ({} players, \
                     written at {})",
                    self.allies.names().len(),
                    f.header.written
                );
                true
            }
            (Ok(()), Err(_)) => true,
            (Err(_), Err(e @ LoadError::Unavailable { .. })) => {
                log::warn!(
                    "rustedscreep offense: the ally list in segment {segment} was not read ({e}); \
                     no target is ranked this global"
                );
                false
            }
            (Err(why), _) => {
                log::warn!(
                    "rustedscreep offense: the ally list in segment {segment} was not used \
                     ({why:?}); no target is ranked until the list is edited: \
                     rustedscreep.allies(\"add\", name) or rustedscreep.allies(\"clear\")"
                );
                false
            }
        }
    }

    /// Whether the ally list should be written now (an edit since the last write).
    pub fn take_allies_save(&mut self) -> bool {
        self.allies.take_save()
    }

    /// Appends the ally list's payload to `out`.
    pub fn allies_payload(&self, out: &mut Vec<u8>) {
        self.allies.payload(out);
    }

    /// `rustedscreep.allies(op, name)`: with no `op`, the list; `add` and `remove` a name; `clear`.
    /// An edit is written on the next tick that runs the Standard tier.
    pub fn allies_command(&mut self, op: Option<&str>, name: Option<&str>) -> String {
        let a = &mut self.allies;
        let result = match (op, name) {
            (None, _) => return allies_line(a),
            (Some("add"), Some(n)) => a.add(n).map(|new| {
                if new {
                    format!("added {}", n.to_lowercase())
                } else {
                    format!("{} was already an ally", n.to_lowercase())
                }
            }),
            (Some("remove"), Some(n)) => a.remove(n).map(|had| {
                if had {
                    format!("removed {}", n.to_lowercase())
                } else {
                    format!("{} was not an ally", n.to_lowercase())
                }
            }),
            (Some("clear"), _) => a.clear().map(|n| format!("cleared {n} players")),
            _ => {
                return String::from(
                    "rustedscreep allies: give no argument to list them, or \"add\" or \"remove\" \
                     and a player's name, or \"clear\", for example rustedscreep.allies(\"add\", \
                     \"name\")",
                );
            }
        };
        match result {
            Ok(what) => format!("rustedscreep allies: {what}; {}", allies_line(a)),
            Err(why) => format!("rustedscreep allies: not changed: {why}"),
        }
    }

    /// The Optional `targets` job (module docs): the homes' statuses when due, then a ranking
    /// when one is due. Needs the atlas loaded.
    pub fn work<C: Clock>(
        &mut self,
        tick: &mut TickCpu<'_, C>,
        scout: &Scouting,
        now: u32,
        cfg: &OffenseConfig,
    ) {
        if !scout.is_loaded() || !tick.allows(Tier::Optional) {
            return;
        }
        let same_homes = self.same_homes(cfg);
        if same_homes
            && !self
                .targets
                .due(scout.revision(), &self.homes, &self.allies, now, cfg)
        {
            return;
        }
        // The homes are rebuilt before the job, so its step does not hold the budget, whose CPU
        // share it spends from (ADR-053: every offense spend passes the budget).
        let fresh = self
            .statuses_at
            .is_some_and(|t| now < t.saturating_add(cfg.score_ticks));
        let read = !(same_homes && fresh);
        if read {
            self.homes.clear();
            self.homes.extend(
                self.core
                    .homes()
                    .iter()
                    .filter(|h| u32::from(h.level()) >= cfg.min_level)
                    .map(|h| TargetHome {
                        room: h.name(),
                        level: h.level(),
                        status: RoomStatus::Closed,
                    }),
            );
        }
        let Self {
            core,
            allies,
            targets,
            job,
            homes,
            statuses_at,
            status_reads,
        } = self;
        tick.run_steps_in(&TARGETS_JOB, job, core.share_mut(), |_, commit| {
            commit.heavy();
            if read {
                for h in homes.iter_mut() {
                    *status_reads = status_reads.saturating_add(1);
                    h.status = status_of(read_status(h.room));
                }
                *statuses_at = Some(now);
            }
            targets.rank(scout.atlas(), scout.revision(), homes, allies, now, cfg);
            Ok(Step::Done)
        });
    }

    /// Whether the homes at `offense.min_level` are the ones whose statuses were read.
    fn same_homes(&self, cfg: &OffenseConfig) -> bool {
        let mut wanted = self
            .core
            .homes()
            .iter()
            .filter(|h| u32::from(h.level()) >= cfg.min_level);
        let same = self.homes.iter().all(|t| {
            wanted
                .next()
                .is_some_and(|h| h.name() == t.room && h.level() == t.level)
        });
        same && wanted.next().is_none()
    }

    /// This tick's log lines: a new best target, and the last best's reason for leaving.
    pub fn log_events(&self, scout: &Scouting) {
        for &e in self.targets.events() {
            match e {
                TargetEvent::Dropped { room, why } => {
                    log::info!(
                        "rustedscreep offense: {room} is no longer a target ({})",
                        why.as_str()
                    );
                }
                TargetEvent::Best { room: Some(room) } => {
                    if let Some(t) = self.targets.best().filter(|t| t.room == room) {
                        log::info!(
                            "rustedscreep offense: best target {}",
                            describe(t, scout, self.core.time())
                        );
                    }
                }
                TargetEvent::Best { room: None } => {
                    log::info!("rustedscreep offense: no target");
                }
            }
        }
    }

    /// `rustedscreep.targets()`: the last ranking's tick and count, the ally list's state, the homes
    /// and their statuses, the reasons rooms were left out, and the first [`SHOWN`] targets.
    pub fn targets_summary(&self, scout: &Scouting, cfg: &OffenseConfig) -> String {
        let t = &self.targets;
        let now = self.core.time();
        let mut out = String::from("rustedscreep targets: ");
        match t.ranked_at() {
            Some(at) => {
                let _ = write!(
                    out,
                    "{} ranked at {at} ({} rankings this global, every {} ticks at most)",
                    t.list().len(),
                    t.ranks(),
                    cfg.score_ticks
                );
            }
            None if !scout.is_loaded() => out.push_str("not ranked yet (the atlas has not loaded)"),
            None => out.push_str("not ranked yet"),
        }
        let _ = write!(
            out,
            " | offense {} | allies {} ",
            if cfg.enabled { "on" } else { "off" },
            self.allies.names().len()
        );
        out.push_str(match self.allies.state() {
            AllyState::Loading => "(loading: no target is ranked until it loads)",
            AllyState::Trusted => "(loaded)",
            AllyState::Lost => "(lost: no target is ranked until it is edited)",
            AllyState::Unavailable => "(unreadable: no target is ranked this global)",
        });
        if self.homes.is_empty() {
            let _ = write!(out, " | no home at RCL {}", cfg.min_level);
        } else {
            out.push_str(" | homes");
            for h in &self.homes {
                let _ = write!(
                    out,
                    " {} (RCL {}, {})",
                    h.room,
                    h.level,
                    status_name(h.status)
                );
            }
        }
        let mut first = true;
        for (why, n) in t.skips().filter(|&(_, n)| n > 0) {
            out.push_str(if first { " | left out: " } else { ", " });
            first = false;
            let _ = write!(out, "{} {n}", why.as_str());
        }
        for (i, target) in t.list().iter().take(SHOWN).enumerate() {
            let _ = write!(out, " | {}. {}", i + 1, describe(target, scout, now));
        }
        out
    }

    /// `rustedscreep.boosts()` (P10.4, ADR-056): the best target and its home, then the boost plan
    /// for it with no energy cap (the home's balance is shown beside it; the launch, P10.6, plans
    /// within it, and sized to break the target's rampart in its ticks at the post, ADR-056
    /// amendment 1), or why none holds, then the stock check: ready, the fetches from other
    /// terminals, or the compound that is short. The stocks are the labs' last reads of each
    /// terminal (`labs.read_ticks` old at most) with the home's labs added. Last, the combat
    /// simulation's verdict on the plan from the atlas's counts (P10.5, ADR-057): the squad's ticks
    /// at its post, go or abort, and the worst defense's outcome (`offense::judge`, 1.5 to 3 ms
    /// natively for a quad against 3 towers).
    pub fn boosts_summary(&self, labs: &Labs, scout: &Scouting, cfg: &OffenseConfig) -> String {
        let mut out = String::from("rustedscreep boosts: ");
        let Some(t) = self.targets.best() else {
            out.push_str("no target (rustedscreep.targets() says why)");
            return out;
        };
        let now = self.core.time();
        let _ = write!(
            out,
            "{} ({} towers, seen {} ticks ago) from {}",
            t.room,
            t.towers,
            now.saturating_sub(t.seen),
            t.home
        );
        let rooms = labs.rooms();
        let Some(home) = rooms.iter().find(|r| r.name == t.home) else {
            out.push_str(": no terminal or lab there");
            return out;
        };
        let Some(read) = home.seen.filter(|s| s.terminal.is_some()) else {
            out.push_str(": its terminal not read yet");
            return out;
        };
        let balance = self.core.home(t.home).map_or(0, |h| h.balance(now));
        let _ = write!(
            out,
            " (capacity {}, {} labs, balance {balance})",
            home.capacity,
            home.labs.len()
        );
        let at_home = home_stock(&read.stock, &home.labs);
        let others: Vec<(RoomName, Stock)> = rooms
            .iter()
            .filter(|r| r.name != t.home)
            .filter_map(|r| {
                r.seen
                    .filter(|s| s.terminal.is_some())
                    .map(|s| (r.name, s.stock))
            })
            .collect();
        let pool = pooled(std::iter::once(&at_home).chain(others.iter().map(|(_, s)| s)));
        let input = PlanInput {
            towers: t.towers,
            capacity: home.capacity,
            labs: u32::try_from(home.labs.len()).unwrap_or(u32::MAX),
            stock: &pool,
            max_energy: u64::MAX,
            breach: breach_for(t.kind, t.ramparts, cfg),
            distance: t.distance,
        };
        let p = match plan(&input, cfg) {
            Ok(p) => p,
            Err(why) => {
                let _ = write!(out, " | no plan: {}", why.as_str());
                return out;
            }
        };
        let body = |b: &rustedscreep_core::spawning::Body, work: Part, letter: char| {
            format!(
                "T{} {letter}{} M{}",
                b.count(Part::Tough),
                b.count(work),
                b.count(Part::Move)
            )
        };
        let _ = write!(
            out,
            " | {}: {} attackers {}, {} healers {}",
            p.shape.as_str(),
            p.shape.attackers(),
            body(&p.attacker, Part::Attack, 'A'),
            p.shape.healers(),
            body(&p.healer, Part::Heal, 'H'),
        );
        out.push_str(" | boosts");
        let mut any = false;
        for l in p.loads() {
            let _ = write!(
                out,
                "{} {} {} parts ({} units, {} energy)",
                if any { "," } else { "" },
                l.compound,
                l.parts,
                l.units,
                l.energy
            );
            any = true;
        }
        if !any {
            out.push_str(" none");
        }
        let _ = write!(
            out,
            " | a tick: fire {}, loss {} then {}, heal {}, repair {}, attack {} (net {}) | minerals {}, energy {}",
            p.fire,
            p.first_loss,
            p.loss,
            p.heal,
            p.repair,
            p.attack,
            p.attack.saturating_sub(p.repair),
            p.minerals,
            p.energy
        );
        if let Some(at) = p.breach {
            let _ = write!(
                out,
                " | its rampart broken at tick {at} of {} at the post",
                p.ticks
            );
        }
        let mut fetches = Vec::new();
        match check_stock(&p, t.home, &at_home, &others, &mut fetches) {
            StockCheck::Ready => out.push_str(" | stock ready"),
            StockCheck::Fetch => {
                out.push_str(" | stock: fetch");
                for (i, f) in fetches.iter().enumerate() {
                    let _ = write!(
                        out,
                        "{} {} {} from {}",
                        if i > 0 { "," } else { "" },
                        f.amount,
                        f.compound,
                        f.from
                    );
                }
            }
            StockCheck::Short { compound, missing } => {
                let _ = write!(out, " | stock short: {missing} more {compound}");
            }
        }
        // The combat simulation's verdict on the plan, from the atlas's counts (P10.5, ADR-057).
        let squad = PlanSquad::new(&p);
        let mut fighters = Vec::new();
        squad.fighters(t.room, &mut fighters);
        let sources = scout.atlas().get(t.room).map_or(0, RoomIntel::source_count);
        let mut objectives = Vec::new();
        intel_objectives(t.kind, t.ramparts, sources, cfg, &mut objectives);
        let towers = [AT_HAND; MAX_TOWERS];
        let ticks = intel_ticks(&p, t.distance);
        let battle = Battle {
            squad: &fighters,
            towers: towers.get(..usize::from(t.towers)).unwrap_or(&towers),
            foe_fire: 0,
            objectives: &objectives,
            ticks,
        };
        let _ = write!(
            out,
            " | sim, {ticks} ticks at the post: {}",
            judge(&battle, cfg)
        );
        out
    }

    /// `rustedscreep.offense()`: the switch, the CPU share and what offense took of it on the last
    /// tick, the launch cap with the base load's mean and the bucket, then per home its level, yield,
    /// share, charges, balance, sorties out, and the first refusal a sortie of no cost would get
    /// now (or "launch ok").
    pub fn summary(&self, cfg: &OffenseConfig) -> String {
        let b = &self.core;
        let share = b.share();
        let mut out = format!(
            "rustedscreep offense: {} | CPU share {:.2} a tick ({}% of the limit), {:.2} spent and {} stops last tick | launch cap {:.2} ({}%), base load ",
            if cfg.enabled { "on" } else { "off" },
            share.cpu(),
            cfg.cpu_pct,
            share.spent(),
            share.stops(),
            b.launch_cap(cfg),
            cfg.launch_cpu_pct,
        );
        match b.load_mean(cfg) {
            Some(mean) => {
                let _ = write!(out, "mean {mean:.2}");
            }
            None => {
                let _ = write!(
                    out,
                    "mean warming ({} of {} loops)",
                    b.load_loops(),
                    cfg.cpu_mean_loops.max(1)
                );
            }
        }
        let _ = write!(out, ", bucket {} (min {})", b.bucket(), cfg.bucket_min);
        if b.homes().is_empty() {
            out.push_str(" | no owned room");
        }
        let now = b.time();
        for h in b.homes() {
            let _ = write!(
                out,
                " | {}: RCL {}, yield {} a life, share {} ({}%), spent {}, balance {}, {} out",
                h.name(),
                h.level(),
                h.income(),
                h.allowance(),
                cfg.income_pct,
                h.spent(now),
                h.balance(now),
                h.out(),
            );
            if h.threat() {
                out.push_str(", threat");
            }
            match b.check(h.name(), 0, 0.0, cfg) {
                Ok(_) => out.push_str("; launch ok"),
                Err(why) => {
                    let _ = write!(out, "; no launch: {why}");
                }
            }
        }
        out
    }
}

/// The ally list's line: its count, state, and names.
fn allies_line(a: &Allies) -> String {
    let state = match a.state() {
        AllyState::Loading => "loading",
        AllyState::Trusted => "loaded",
        AllyState::Lost => "lost, until an edit",
        AllyState::Unavailable => "unreadable this global",
    };
    let mut out = format!("{} allies ({state})", a.names().len());
    for (i, n) in a.names().iter().enumerate() {
        out.push_str(if i == 0 { ": " } else { ", " });
        out.push_str(n);
    }
    out
}

/// A target as the log and the console show it.
fn describe(t: &rustedscreep_core::offense::Target, scout: &Scouting, now: u32) -> String {
    let user = scout.atlas().user_name(t.user).unwrap_or("?");
    let held = match t.kind {
        TargetKind::Owned { level } => format!("RCL {level}"),
        TargetKind::Reserved { until } => {
            format!("reserved for {} more ticks", until.saturating_sub(now))
        }
    };
    format!(
        "{} ({user}, {held}, score {}%: value {}, cost {}; distance {} from {}; towers {}, ramparts {}, \
         creeps {}; safe mode {}; seen {} ticks ago)",
        t.room,
        t.score,
        t.value,
        t.cost,
        t.distance,
        t.home,
        t.towers,
        t.ramparts,
        t.hostiles,
        if t.safe_ready { "ready" } else { "not ready" },
        now.saturating_sub(t.seen)
    )
}
