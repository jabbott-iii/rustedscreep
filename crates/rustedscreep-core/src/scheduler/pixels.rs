//! Pixels (ROADMAP P9.8, ADR-051): when the bot calls `Game.cpu.generatePixel`, and the Standard
//! tier's bucket gate after its own pixel. Pure Rust: the glue reads nothing for it beyond the tick
//! context the snapshot already holds, calls the game once per pixel, and reports the outcome here.
//!
//! # What a pixel costs
//!
//! A pixel is an account resource (`Game.resources.pixel`, VERIFICATION_LOG V494) that the market
//! trades. It costs `PIXEL_CPU_COST` (10000) CPU from the bucket, the CPU the game banks from
//! earlier ticks' unused share (V38). The bucket holds at most `CPU_BUCKET_MAX` (10000), so a pixel
//! always takes a full bucket down to about 0. The bucket then refills by the CPU limit less each
//! tick's use (V37). At the free tier's 20 CPU, with the 1 to 4 CPU a tick the bot used in its live
//! readings, that is about 550 ticks.
//!
//! # When the bot calls
//!
//! [`Pixels::plan`], from the Optional job `pixels`, says yes on a tick where all of these hold
//! (it reads no clock, so a held tick costs nothing):
//! - `pixels.enabled` is on, and the game has the call (a private server has none, V36);
//! - the bucket read at the tick's start is at least `pixels.bucket_min` (a full bucket by default);
//! - no waiver runs, and `pixels.settle_ticks` have passed since the last call, which also covers
//!   an accepted call still waiting for its drop (it waits at most that long);
//! - the bucket is full, once the game has refused a call below `PIXEL_CPU_COST` for want of CPU
//!   (`ERR_NOT_ENOUGH_RESOURCES`): the account then lacks the Pixelization Deluxe Upgrade, whose
//!   9000-CPU pixel a lower `pixels.bucket_min` counts on (V493), so the rest of the global waits
//!   for 10000 instead of being refused every `settle_ticks`;
//! - no owned room has an open threat (the user's choice: a fight keeps the full bucket, so a tick
//!   can spend more than the CPU limit);
//! - no naive span runs (ADR-022: its guard ends a span once the bucket falls below
//!   `cache.naive_stop_bucket`, so a pixel would cut the measurement short).
//!
//! Then [`Pixels::affordable`], with the tick's CPU so far, checks that the charge fits: the bucket
//! is billed the tick's CPU and refilled by the limit (V37), and the charge comes on top, so a tick
//! that spends more than `bucket + limit − cost` would leave the bucket negative, and a negative
//! bucket skips the next tick. With a full bucket at 20 CPU that leaves 20 CPU for the whole tick,
//! while Optional's cap alone may be 30 (`scheduler.bucket_target`'s surplus).
//!
//! The game reports `OK` once it has scheduled the pixel, not when the CPU leaves the bucket: the
//! bucket is inferred to read lower from the next tick (V489), and a second call in one tick is
//! undocumented (V490). So the bot calls at most once a tick, and after an accepted call it waits up
//! to `pixels.settle_ticks` for the drop: the bucket reading more than `CPU_TICK_LIMIT_MAX` below
//! the call's, which no tick's own CPU can do. With no drop by then, it waits `settle_ticks` more
//! before the next call.
//!
//! # The Standard waiver
//!
//! Standard's bucket gate (`scheduler.standard_bucket_min`) would stop hauling, upgrading and
//! building after every pixel until the bucket refilled to it, about 105 ticks at today's load. The
//! user chose to keep Standard running instead. [`Pixels::begin`] starts a waiver on the first tick
//! the bucket reads below the gate after an accepted call; that first reading is its floor. While the
//! bucket stays at or above the floor and below the gate, Standard runs, capped at the CPU limit
//! less the tick's reserve, so Standard work never draws the bucket down
//! ([`super::Budget::compute_with`]). The waiver ends when the bucket reaches the gate (refilled) or
//! reads below the floor (the bot has spent more than its limit since the pixel, through Critical
//! work or the work after the decide step; the gate then applies as before).
//!
//! While an owned room has an open threat, the waiver is suspended: Standard follows its gate, so
//! a fight's Critical work has the tick to itself and the bucket refills faster. It resumes once
//! the threat ends, unless the bucket has reached the gate or fallen below the floor meanwhile.
//! Optional work still follows the real bucket, so it stays off until the bucket nears
//! `scheduler.bucket_target` again.
//!
//! # State
//!
//! Heap only. A global reset forgets a pending call and a waiver: the gate then applies as written
//! until the bucket refills, which fails safe, and the next pixel waits for a full bucket as usual.
//! A wait whose start is later than the tick (`Game.time` gone backwards, which only a private
//! server or a sandbox could do) counts as over, so it cannot hold the pixels until a reset.

use rustedscreep_consts::extra::PIXEL_CPU_COST_UPGRADED;
use rustedscreep_consts::{CPU_TICK_LIMIT_MAX, ErrorCode, PIXEL_CPU_COST};

use crate::config::{PixelsConfig, SchedulerConfig};
use crate::intents::Outcome;
use crate::snapshot::TickContext;

/// The Standard waiver after a pixel (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Waiver {
    /// The tick it started: the first tick the bucket read below the Standard gate after an
    /// accepted call.
    pub since: u32,
    /// The bucket that tick. A reading below it ends the waiver. Unit: CPU.
    pub floor: u32,
}

/// Counts since the global started, for `rustedscreep.pixels()`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PixelStats {
    /// Calls the game accepted (`OK`: the pixel is scheduled). Unit: calls.
    pub accepted: u32,
    /// Calls the game refused, answered with an unknown value, or that threw. Unit: calls.
    pub refused: u32,
    /// Accepted calls after which the bucket did not read below `pixels.bucket_min` within
    /// `pixels.settle_ticks`. Unit: calls.
    pub no_drop: u32,
    /// Ticks a call was due but an owned room had an open threat. Unit: ticks.
    pub threat_holds: u32,
    /// Ticks a call was due but a naive span ran. Unit: ticks.
    pub naive_holds: u32,
    /// Ticks a call was due but the tick's CPU left no room for the charge
    /// ([`Pixels::affordable`]). Unit: ticks.
    pub cpu_holds: u32,
    /// Waivers started. Unit: waivers.
    pub waivers: u32,
    /// Ticks Standard ran only through a waiver. Unit: ticks.
    pub waived_ticks: u32,
    /// Ticks a waiver was suspended for an open threat. Unit: ticks.
    pub suspended_ticks: u32,
    /// The last accepted call: its tick, and the bucket read at that tick's start.
    pub last: Option<(u32, u32)>,
}

/// What happened this tick, for the log. Each comes at most once a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelEvent {
    /// The game accepted a call; `bucket` is the bucket at the tick's start.
    Accepted { time: u32, bucket: u32 },
    /// The game did not accept a call.
    Refused { time: u32, outcome: Outcome },
    /// The game has no `generatePixel`: no more calls in this global.
    Unavailable { time: u32 },
    /// The game refused a call below `PIXEL_CPU_COST` for want of CPU, at `bucket`: the account
    /// lacks the upgrade, so the rest of the global waits for a full bucket.
    FullOnly { time: u32, bucket: u32 },
    /// The bucket did not read below `pixels.bucket_min` within `pixels.settle_ticks` of the call
    /// accepted at `since`.
    NoDrop { time: u32, since: u32 },
    /// A waiver started; `bucket` is its floor.
    WaiverStart { time: u32, bucket: u32 },
    /// A waiver ended at `bucket`: refilled to the gate, or fallen below the floor.
    WaiverEnd {
        time: u32,
        since: u32,
        bucket: u32,
        refilled: bool,
    },
}

/// The pixel calls and the Standard waiver (module docs).
#[derive(Debug, Default)]
pub struct Pixels {
    /// The last tick a call went out, whatever its outcome.
    last_call: Option<u32>,
    /// An accepted call whose drop has not been seen yet: its tick and the bucket at its start.
    pending: Option<(u32, u32)>,
    waiver: Option<Waiver>,
    unavailable: bool,
    /// The upgraded cost was refused: calls wait for a full bucket (module docs).
    full_only: bool,
    queued: bool,
    stats: PixelStats,
    events: Vec<PixelEvent>,
}

impl Pixels {
    /// Starts a tick from its context, with no JS call. It settles an accepted call by the bucket's
    /// drop, starts or ends the Standard waiver, and returns whether Standard's gate is waived this
    /// tick (for [`super::Scheduler::begin_with`]): not while `threat`, an owned room's open threat,
    /// suspends it.
    ///
    /// Uses: `CPU_TICK_LIMIT_MAX`. A drop is a reading more than one tick's most CPU below the
    /// call's bucket, so a tick that only spent above the limit is not taken for it.
    pub fn begin(
        &mut self,
        ctx: &TickContext,
        sched: &SchedulerConfig,
        cfg: &PixelsConfig,
        threat: bool,
    ) -> bool {
        self.events.clear();
        self.queued = false;
        let (now, bucket) = (ctx.time, ctx.bucket);
        let gate = sched.standard_bucket_min;
        if let Some((since, from)) = self.pending {
            if bucket.saturating_add(CPU_TICK_LIMIT_MAX) < from {
                self.pending = None;
                if bucket < gate {
                    self.waiver = Some(Waiver {
                        since: now,
                        floor: bucket,
                    });
                    self.stats.waivers = self.stats.waivers.saturating_add(1);
                    self.events
                        .push(PixelEvent::WaiverStart { time: now, bucket });
                }
            } else if !within(now, since, cfg.settle_ticks) {
                self.pending = None;
                // The next call waits `settle_ticks` more, so a drop later still than this is not
                // met by a second call.
                self.last_call = Some(now);
                self.stats.no_drop = self.stats.no_drop.saturating_add(1);
                self.events.push(PixelEvent::NoDrop { time: now, since });
            }
        }
        let Some(waiver) = self.waiver else {
            return false;
        };
        if bucket >= gate || bucket < waiver.floor {
            self.waiver = None;
            self.events.push(PixelEvent::WaiverEnd {
                time: now,
                since: waiver.since,
                bucket,
                refilled: bucket >= gate,
            });
            return false;
        }
        if threat {
            self.stats.suspended_ticks = self.stats.suspended_ticks.saturating_add(1);
            return false;
        }
        self.stats.waived_ticks = self.stats.waived_ticks.saturating_add(1);
        true
    }

    /// Whether the Optional job calls `generatePixel` this tick (module docs, "When the bot
    /// calls"). `bucket` is the tick's start reading, `threat` whether an owned room has an open
    /// threat, and `naive` whether a naive span runs. A call that is due but held for a threat or a
    /// naive span is counted.
    pub fn plan(
        &mut self,
        now: u32,
        bucket: u32,
        threat: bool,
        naive: bool,
        cfg: &PixelsConfig,
    ) -> bool {
        let least = if self.full_only {
            cfg.bucket_min.max(PIXEL_CPU_COST)
        } else {
            cfg.bucket_min
        };
        if !cfg.enabled
            || self.unavailable
            || bucket < least
            || self.waiver.is_some()
            || self
                .last_call
                .is_some_and(|t| within(now, t, cfg.settle_ticks))
        {
            return false;
        }
        if threat {
            self.stats.threat_holds = self.stats.threat_holds.saturating_add(1);
            return false;
        }
        if naive {
            self.stats.naive_holds = self.stats.naive_holds.saturating_add(1);
            return false;
        }
        self.queued = true;
        true
    }

    /// Whether the charge fits this tick's CPU (module docs): `spent` is the tick's CPU so far, and
    /// the work after the decide step gets a margin of `scheduler.tick_reserve_pct` of the CPU limit
    /// plus 1 for the billing's rounding up (V37). If not, the queued call is dropped and the tick
    /// counted; the job tries again on a later tick.
    ///
    /// Uses: `PIXEL_CPU_COST`, `extra::PIXEL_CPU_COST_UPGRADED`. The cost is the larger one whenever
    /// the bucket can pay it, since the bot cannot read whether the account has the upgrade (V493);
    /// below it only the upgraded cost can be charged.
    pub fn affordable(&mut self, spent: f64, ctx: &TickContext, sched: &SchedulerConfig) -> bool {
        let cost = if ctx.bucket >= PIXEL_CPU_COST {
            PIXEL_CPU_COST
        } else {
            PIXEL_CPU_COST_UPGRADED
        };
        let limit = f64::from(ctx.cpu_limit);
        let margin = limit * f64::from(sched.tick_reserve_pct.min(100)) / 100.0 + 1.0;
        let room = f64::from(ctx.bucket) + limit - f64::from(cost);
        if spent.is_finite() && spent + margin <= room {
            return true;
        }
        self.queued = false;
        self.stats.cpu_holds = self.stats.cpu_holds.saturating_add(1);
        false
    }

    /// Whether a call is queued for the act step, clearing it.
    pub fn take_queued(&mut self) -> bool {
        std::mem::take(&mut self.queued)
    }

    /// Records the act step's call: its outcome, with `bucket` the tick's start reading.
    pub fn record(&mut self, now: u32, bucket: u32, outcome: Outcome) {
        self.queued = false;
        self.last_call = Some(now);
        if outcome == Outcome::Ok {
            self.pending = Some((now, bucket));
            self.stats.accepted = self.stats.accepted.saturating_add(1);
            self.stats.last = Some((now, bucket));
            self.events.push(PixelEvent::Accepted { time: now, bucket });
        } else {
            self.stats.refused = self.stats.refused.saturating_add(1);
            self.events.push(PixelEvent::Refused { time: now, outcome });
            if outcome == Outcome::Failed(ErrorCode::NotEnough)
                && bucket < PIXEL_CPU_COST
                && !self.full_only
            {
                self.full_only = true;
                self.events.push(PixelEvent::FullOnly { time: now, bucket });
            }
        }
    }

    /// The game has no `generatePixel` (a private server, V36): no call for the rest of this
    /// global. Only the first time is an event.
    pub fn mark_unavailable(&mut self, now: u32) {
        self.queued = false;
        if !self.unavailable {
            self.unavailable = true;
            self.events.push(PixelEvent::Unavailable { time: now });
        }
    }

    /// Whether the game lacked `generatePixel` in this global.
    pub fn unavailable(&self) -> bool {
        self.unavailable
    }

    /// Whether calls wait for a full bucket, the upgraded cost having been refused.
    pub fn full_only(&self) -> bool {
        self.full_only
    }

    /// The tick of an accepted call whose drop has not been seen yet.
    pub fn pending(&self) -> Option<u32> {
        self.pending.map(|(since, _)| since)
    }

    /// The waiver running, if any.
    pub fn waiver(&self) -> Option<Waiver> {
        self.waiver
    }

    pub fn stats(&self) -> &PixelStats {
        &self.stats
    }

    /// This tick's events, in the order they happened.
    pub fn events(&self) -> &[PixelEvent] {
        &self.events
    }
}

/// Whether `now` falls in the wait of `ticks` that started at `since`. A start later than `now`
/// (the game time gone backwards) counts as over.
fn within(now: u32, since: u32, ticks: u32) -> bool {
    now >= since && now < since.saturating_add(ticks)
}

#[cfg(test)]
#[path = "pixels_tests.rs"]
mod tests;
