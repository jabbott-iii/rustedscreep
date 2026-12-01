//! Offense's glue (ROADMAP P10.1, ADR-053, over `rustedscreep_core::offense::OffenseBudget`): the
//! budgets' tick, the upgraders' upkeep for the sorties a home funds, and the `rustedscreep.offense()`
//! console summary. It makes no JS call: it reads the snapshot, the scheduler's record of the last
//! tick, this tick's threat assessment, and the upgraders' plans.
//!
//! - After the threat assessment and before the scheduler's tick, [`OffenseGlue::begin`]: the
//!   owned rooms and their levels, the bucket, the CPU limit and this tick's CPU share, the last
//!   tick folded into the base load's mean, and the homes with an open threat.
//! - Before the upgrading job, [`OffenseGlue::plan`]: each home's yield per creep life from its
//!   upgraders' last plan (`UpgradePlan::delivered`), and the upgraders' upkeep from the budget,
//!   which is 0 until a sortie launches (P10.6).
//!
//! No offense job runs yet: target selection, squads, boosts and the sortie's state machine come in
//! P10.2 to P10.6, and each spends only through the budget.

use std::fmt::Write as _;

use rustedscreep_consts::RoomName;
use rustedscreep_core::config::OffenseConfig;
use rustedscreep_core::economy::Upgrading;
use rustedscreep_core::offense::OffenseBudget;
use rustedscreep_core::scheduler::TickRecord;
use rustedscreep_core::snapshot::Snapshot;

/// The offense budgets of this global.
#[derive(Default)]
pub struct OffenseGlue {
    core: OffenseBudget,
}

impl OffenseGlue {
    /// Starts the tick (module docs). `last` is the scheduler's record of the tick before, and
    /// `threats` the owned rooms with an open threat this tick.
    pub fn begin(
        &mut self,
        snapshot: &Snapshot,
        last: Option<&TickRecord>,
        threats: impl IntoIterator<Item = RoomName>,
        cfg: &OffenseConfig,
    ) {
        self.core.begin(snapshot, last, cfg);
        self.core.set_threats(threats);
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
