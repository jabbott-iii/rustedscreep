//! Tests of [`super::Pixels`] (ROADMAP P9.8, ADR-051). Expected values derive from
//! `PIXEL_CPU_COST`, `CPU_BUCKET_MAX`, `CPU_TICK_LIMIT_MAX`, `extra::PIXEL_CPU_COST_UPGRADED` and
//! the MMO profile's scheduler and pixel settings.

use rustedscreep_consts::extra::PIXEL_CPU_COST_UPGRADED;
use rustedscreep_consts::{CPU_BUCKET_MAX, CPU_TICK_LIMIT_MAX, ErrorCode, PIXEL_CPU_COST};

use super::*;
use crate::config::{PIXELS_MMO, SCHEDULER_MMO};
use crate::scheduler::{Budget, Tier};

/// `Game.cpu.limit` on shard3's free tier (V35, measured in V72): a server value, not a constant.
const LIMIT: u32 = 20;
/// CPU a tick's Critical, Standard and Optional work use in this model: the 1 to 4 CPU a tick of
/// the live readings (STATUS, `rustedscreep.scheduler()`), split by tier.
const CRITICAL_USE: u32 = 1;
const STANDARD_USE: u32 = 2;
const OPTIONAL_USE: u32 = 1;

const START: u32 = 1_000;

/// The tick context the engine gives at `bucket`: `tickLimit = min(CPU_TICK_LIMIT_MAX, bucket +
/// limit)` (V37).
fn ctx(time: u32, bucket: u32) -> TickContext {
    let tick_limit = (bucket + LIMIT).min(CPU_TICK_LIMIT_MAX);
    TickContext::from_raw(time, LIMIT, f64::from(tick_limit), bucket as i32)
}

/// One loop of the bot in a model of the engine. Returns whether a call went out.
struct Model {
    pixels: Pixels,
    time: u32,
    bucket: i64,
    calls: Vec<(u32, u32)>,
    /// Ticks Standard ran, and those it ran only through the waiver (the gate alone would have
    /// stopped it).
    standard: u32,
    waived: u32,
    ticks: u32,
    threat: bool,
    /// CPU the Optional work uses this tick, before the pixel job.
    optional_use: u32,
}

impl Model {
    fn new(bucket: u32) -> Self {
        Self {
            pixels: Pixels::default(),
            time: START,
            bucket: i64::from(bucket),
            calls: Vec::new(),
            standard: 0,
            waived: 0,
            ticks: 0,
            threat: false,
            optional_use: OPTIONAL_USE,
        }
    }

    fn bucket(&self) -> u32 {
        u32::try_from(self.bucket).expect("the bucket never goes negative")
    }

    /// One tick: the begin, the budget, the work each tier runs, the Optional job's plan and CPU
    /// check, the engine's answer (OK with a bucket of at least `PIXEL_CPU_COST`, V38) and the
    /// refill (V37).
    fn step(&mut self, cfg: &PixelsConfig) {
        let sched = SCHEDULER_MMO;
        let bucket = self.bucket();
        let ctx = ctx(self.time, bucket);
        let waive = self.pixels.begin(&ctx, &sched, cfg, self.threat);
        let budget = Budget::compute_with(&ctx, &sched, 10, waive);
        let plain = Budget::compute(&ctx, &sched, 10);
        let mut used = CRITICAL_USE;
        if budget.allows(Tier::Standard) {
            used += STANDARD_USE;
            self.standard += 1;
            if !plain.allows(Tier::Standard) {
                assert!(budget.standard_waived);
                let cap = budget.cap(Tier::Standard).expect("on");
                assert!(
                    cap < f64::from(LIMIT),
                    "a waived Standard stays below the limit"
                );
                self.waived += 1;
            }
        }
        let mut charged = 0;
        if budget.allows(Tier::Optional) {
            used += self.optional_use;
            if self.pixels.plan(self.time, bucket, self.threat, false, cfg)
                && self.pixels.affordable(f64::from(used), &ctx, &sched)
            {
                assert!(self.pixels.take_queued());
                self.calls.push((self.time, bucket));
                let outcome = if bucket >= PIXEL_CPU_COST {
                    charged = PIXEL_CPU_COST;
                    Outcome::Ok
                } else {
                    Outcome::Failed(ErrorCode::NotEnough)
                };
                self.pixels.record(self.time, bucket, outcome);
            }
        }
        self.bucket = (self.bucket + i64::from(LIMIT) - i64::from(used) - i64::from(charged))
            .min(i64::from(CPU_BUCKET_MAX));
        assert!(
            self.bucket >= 0,
            "tick {}: bucket {}",
            self.time,
            self.bucket
        );
        self.time += 1;
        self.ticks += 1;
    }
}

/// The ROADMAP P9 gate in a test: a call goes out only with the bucket at or above
/// `pixels.bucket_min`, at every bucket from empty to full, for the default and the lowest value.
#[test]
fn nothing_below_the_configured_bucket() {
    for bucket_min in [PIXELS_MMO.bucket_min, PIXEL_CPU_COST_UPGRADED] {
        let cfg = PixelsConfig {
            bucket_min,
            ..PIXELS_MMO
        };
        for bucket in 0..=CPU_BUCKET_MAX {
            let mut p = Pixels::default();
            let call = p.plan(START, bucket, false, false, &cfg);
            assert_eq!(call, bucket >= bucket_min, "{bucket_min} {bucket}");
            assert_eq!(p.take_queued(), call);
        }
    }
    assert_eq!(PIXELS_MMO.bucket_min, CPU_BUCKET_MAX);
    const { assert!(PIXEL_CPU_COST <= CPU_BUCKET_MAX && PIXEL_CPU_COST_UPGRADED < PIXEL_CPU_COST) };
}

/// An accepted call is the only one until the bucket drops. A reading only one tick's most CPU
/// (`CPU_TICK_LIMIT_MAX`) below the call's is no drop. With no drop in `pixels.settle_ticks`, the
/// miss is counted and the next call waits `settle_ticks` more.
#[test]
fn one_call_then_a_wait_for_the_drop() {
    let cfg = PIXELS_MMO;
    let sched = SCHEDULER_MMO;
    let full = CPU_BUCKET_MAX;
    let mut p = Pixels::default();
    assert!(!p.begin(&ctx(START, full), &sched, &cfg, false));
    assert!(p.plan(START, full, false, false, &cfg));
    assert!(p.take_queued());
    p.record(START, full, Outcome::Ok);
    assert_eq!(
        p.events(),
        &[PixelEvent::Accepted {
            time: START,
            bucket: full
        }]
    );
    assert_eq!(p.pending(), Some(START));
    let spent = full - CPU_TICK_LIMIT_MAX;
    for t in START + 1..START + cfg.settle_ticks {
        let bucket = if t % 2 == 0 { full } else { spent };
        assert!(!p.begin(&ctx(t, bucket), &sched, &cfg, false));
        assert!(p.events().is_empty());
        assert_eq!(p.pending(), Some(START));
        assert!(!p.plan(t, full, false, false, &cfg), "{t}");
    }
    let t = START + cfg.settle_ticks;
    assert!(!p.begin(&ctx(t, full), &sched, &cfg, false));
    assert_eq!(
        p.events(),
        &[PixelEvent::NoDrop {
            time: t,
            since: START
        }]
    );
    assert_eq!(p.stats().no_drop, 1);
    for t in t..t + cfg.settle_ticks {
        assert!(!p.plan(t, full, false, false, &cfg), "{t}");
    }
    assert!(p.plan(t + cfg.settle_ticks, full, false, false, &cfg));
}

/// Uses: PIXEL_CPU_COST, CPU_BUCKET_MAX. The charge must fit the tick: at a full bucket a tick may
/// spend the limit less the margin (`tick_reserve_pct` of it, plus 1), and no more. In the model, a
/// pixel tick whose Optional work spends Optional's whole cap holds the pixel, where a call would
/// have left the bucket negative; the pixel comes once a tick has room.
#[test]
fn a_tick_that_spends_too_much_holds_the_pixel() {
    let sched = SCHEDULER_MMO;
    let full = CPU_BUCKET_MAX;
    let margin = f64::from(LIMIT * sched.tick_reserve_pct) / 100.0 + 1.0;
    let room = f64::from(full + LIMIT - PIXEL_CPU_COST) - margin;
    let mut p = Pixels::default();
    let c = ctx(START, full);
    assert!(p.affordable(room, &c, &sched));
    assert!(p.plan(START, full, false, false, &PIXELS_MMO));
    assert!(!p.affordable(room + 0.01, &c, &sched));
    assert!(!p.take_queued());
    assert!(!p.affordable(f64::INFINITY, &c, &sched));
    assert_eq!(p.stats().cpu_holds, 2);

    let cfg = PIXELS_MMO;
    let cap = Budget::compute(&c, &sched, 10)
        .cap(Tier::Optional)
        .expect("Optional runs at a full bucket");
    let mut m = Model::new(full);
    m.optional_use = cap as u32;
    assert!(f64::from(CRITICAL_USE + STANDARD_USE + m.optional_use) > room);
    m.step(&cfg);
    assert!(m.calls.is_empty());
    assert_eq!(m.pixels.stats().cpu_holds, 1);
    m.optional_use = OPTIONAL_USE;
    while m.calls.is_empty() {
        assert!(m.time < START + CPU_BUCKET_MAX, "no pixel");
        m.step(&cfg);
    }
    assert_eq!(m.calls.len(), 1);
}

/// A drop that shows a tick late (V489 infers the next tick, unconfirmed) still starts the waiver.
#[test]
fn a_late_drop_still_starts_the_waiver() {
    let cfg = PIXELS_MMO;
    let sched = SCHEDULER_MMO;
    let full = CPU_BUCKET_MAX;
    let mut p = Pixels::default();
    assert!(p.plan(START, full, false, false, &cfg));
    p.record(START, full, Outcome::Ok);
    assert!(!p.begin(&ctx(START + 1, full), &sched, &cfg, false));
    let floor = full + 2 * LIMIT - PIXEL_CPU_COST - 2 * (CRITICAL_USE + STANDARD_USE);
    assert!(p.begin(&ctx(START + 2, floor), &sched, &cfg, false));
    assert_eq!(
        p.events(),
        &[PixelEvent::WaiverStart {
            time: START + 2,
            bucket: floor
        }]
    );
    assert_eq!(
        p.waiver(),
        Some(Waiver {
            since: START + 2,
            floor
        })
    );
    assert_eq!(p.pending(), None);
}

/// The scenario of ADR-051 at today's load: from a full bucket, one pixel; Standard runs on every
/// tick while the bucket refills, through the waiver exactly while the bucket is below the gate;
/// Optional waits for the real bucket; and the next pixel comes only once the bucket is full again.
/// The bucket never goes negative (the model asserts it).
#[test]
fn standard_runs_while_the_bucket_refills_from_a_pixel() {
    let cfg = PIXELS_MMO;
    let sched = SCHEDULER_MMO;
    let mut m = Model::new(CPU_BUCKET_MAX);
    m.step(&cfg);
    assert_eq!(m.calls, vec![(START, CPU_BUCKET_MAX)]);
    // The pixel's tick ran every tier; from the next, Optional is off (bucket below its minimum).
    let floor =
        CPU_BUCKET_MAX + LIMIT - PIXEL_CPU_COST - (CRITICAL_USE + STANDARD_USE + OPTIONAL_USE);
    assert_eq!(m.bucket(), floor);
    let rise = LIMIT - (CRITICAL_USE + STANDARD_USE);
    let waived = (sched.standard_bucket_min - floor).div_ceil(rise);
    while m.pixels.waiver().is_some() || m.pixels.pending().is_some() {
        m.step(&cfg);
        assert_eq!(m.standard, m.ticks, "Standard ran on every tick");
    }
    assert_eq!(m.waived, waived);
    assert_eq!(m.pixels.stats().waived_ticks, waived);
    assert_eq!(m.pixels.stats().waivers, 1);
    assert!(matches!(
        m.pixels.events(),
        [PixelEvent::WaiverEnd {
            refilled: true,
            since,
            ..
        }] if *since == START + 1
    ));
    assert!(m.bucket() >= sched.standard_bucket_min);
    // On to the next pixel: none until the bucket is full again, and then exactly one.
    let first_end = m.time;
    while m.calls.len() < 2 {
        assert!(m.time < first_end + CPU_BUCKET_MAX, "no second pixel");
        m.step(&cfg);
    }
    let (t, bucket) = m.calls[1];
    assert!(bucket >= cfg.bucket_min);
    assert_eq!(m.pixels.stats().accepted, 2);
    assert_eq!(m.pixels.stats().refused, 0);
    assert!(t > first_end);
    assert_eq!(m.standard, m.ticks);
    assert!(m.calls.iter().all(|&(_, b)| b >= cfg.bucket_min));
}

/// A bucket below the waiver's floor means the bot spends more than its limit: the waiver ends and
/// the gate applies as before.
#[test]
fn the_waiver_ends_below_its_floor() {
    let cfg = PIXELS_MMO;
    let sched = SCHEDULER_MMO;
    let full = CPU_BUCKET_MAX;
    let mut p = Pixels::default();
    assert!(p.plan(START, full, false, false, &cfg));
    p.record(START, full, Outcome::Ok);
    let floor = LIMIT;
    assert!(p.begin(&ctx(START + 1, floor), &sched, &cfg, false));
    assert!(p.begin(&ctx(START + 2, floor), &sched, &cfg, false));
    assert!(!p.begin(&ctx(START + 3, floor - 1), &sched, &cfg, false));
    assert_eq!(
        p.events(),
        &[PixelEvent::WaiverEnd {
            time: START + 3,
            since: START + 1,
            bucket: floor - 1,
            refilled: false
        }]
    );
    assert_eq!(p.waiver(), None);
    assert!(!p.begin(&ctx(START + 4, floor + 1), &sched, &cfg, false));
    assert_eq!(p.stats().waived_ticks, 2);
    let b = Budget::compute_with(&ctx(START + 4, floor + 1), &sched, 10, false);
    assert!(!b.allows(Tier::Standard));
}

/// No pixel while a waiver runs, even where an override lets one be afforded: with
/// `scheduler.standard_bucket_min` at `CPU_BUCKET_MAX` and `pixels.bucket_min` at the upgraded cost,
/// a bucket between the two is waived and could pay for a pixel, but none goes out until the waiver
/// ends.
#[test]
fn no_pixel_while_a_waiver_runs() {
    let sched = SchedulerConfig {
        standard_bucket_min: CPU_BUCKET_MAX,
        ..SCHEDULER_MMO
    };
    let cfg = PixelsConfig {
        bucket_min: PIXEL_CPU_COST_UPGRADED,
        ..PIXELS_MMO
    };
    let full = CPU_BUCKET_MAX;
    let mut p = Pixels::default();
    assert!(p.plan(START, full, false, false, &cfg));
    p.record(START, full, Outcome::Ok);
    // Below `pixels.bucket_min`, so the drop shows; the bucket then climbs back above it.
    let floor = PIXEL_CPU_COST_UPGRADED - 1;
    assert!(p.begin(&ctx(START + 1, floor), &sched, &cfg, false));
    let mut t = START + 2;
    while t < START + 3 * cfg.settle_ticks {
        let bucket = floor + (t - START - 1);
        assert!(bucket < sched.standard_bucket_min && bucket >= cfg.bucket_min);
        assert!(p.begin(&ctx(t, bucket), &sched, &cfg, false), "{t}");
        assert!(!p.plan(t, bucket, false, false, &cfg), "{t}");
        t += 1;
    }
    assert!(!p.begin(&ctx(t, full), &sched, &cfg, false));
    assert!(p.plan(t, full, false, false, &cfg));
}

/// A pixel that leaves the bucket at or above the gate (a large CPU limit, or the upgraded cost)
/// needs no waiver; the call is settled all the same.
#[test]
fn a_drop_above_the_gate_needs_no_waiver() {
    let cfg = PIXELS_MMO;
    let sched = SCHEDULER_MMO;
    let full = CPU_BUCKET_MAX;
    let mut p = Pixels::default();
    assert!(p.plan(START, full, false, false, &cfg));
    p.record(START, full, Outcome::Ok);
    assert!(!p.begin(
        &ctx(START + 1, sched.standard_bucket_min),
        &sched,
        &cfg,
        false
    ));
    assert!(p.events().is_empty());
    assert_eq!((p.pending(), p.waiver()), (None, None));
    assert_eq!(p.stats().waivers, 0);
}

/// An open threat or a naive span holds a due call, and each held tick is counted; neither counts
/// on a tick no call was due.
#[test]
fn a_threat_or_a_naive_span_holds_a_pixel() {
    let cfg = PIXELS_MMO;
    let full = CPU_BUCKET_MAX;
    let mut p = Pixels::default();
    assert!(!p.plan(START, full, true, false, &cfg));
    assert!(!p.plan(START + 1, full, false, true, &cfg));
    assert!(!p.plan(START + 2, full - 1, true, true, &cfg));
    assert!(!p.take_queued());
    assert_eq!((p.stats().threat_holds, p.stats().naive_holds), (1, 1));
    assert!(p.plan(START + 3, full, false, false, &cfg));

    let mut m = Model::new(CPU_BUCKET_MAX);
    m.threat = true;
    for _ in 0..cfg.settle_ticks {
        m.step(&cfg);
    }
    assert!(m.calls.is_empty());
    m.threat = false;
    m.step(&cfg);
    assert_eq!(m.calls.len(), 1);
}

/// Off, the job calls nothing. A game with no `generatePixel` stops the calls for the global, with
/// one event. A refused call waits `pixels.settle_ticks` like an accepted one, but starts no wait
/// for a drop.
#[test]
fn off_unavailable_or_refused() {
    let full = CPU_BUCKET_MAX;
    let off = PixelsConfig {
        enabled: false,
        ..PIXELS_MMO
    };
    let mut p = Pixels::default();
    assert!(!p.plan(START, full, false, false, &off));

    let cfg = PIXELS_MMO;
    p.mark_unavailable(START);
    p.mark_unavailable(START);
    assert_eq!(p.events(), &[PixelEvent::Unavailable { time: START }]);
    assert!(p.unavailable());
    assert!(!p.plan(START + cfg.settle_ticks, full, false, false, &cfg));

    let mut p = Pixels::default();
    assert!(p.plan(START, full, false, false, &cfg));
    let refused = Outcome::Failed(ErrorCode::NotEnough);
    p.record(START, full, refused);
    assert_eq!(
        p.events(),
        &[PixelEvent::Refused {
            time: START,
            outcome: refused
        }]
    );
    assert_eq!((p.pending(), p.stats().refused), (None, 1));
    for t in START + 1..START + cfg.settle_ticks {
        assert!(!p.plan(t, full, false, false, &cfg), "{t}");
    }
    assert!(p.plan(START + cfg.settle_ticks, full, false, false, &cfg));
}

/// A global reset forgets the waiver: a fresh state at a low bucket waives nothing, so the gate
/// applies as written (fails safe).
#[test]
fn a_reset_forgets_the_waiver() {
    let sched = SCHEDULER_MMO;
    let mut p = Pixels::default();
    for bucket in [0, LIMIT, sched.standard_bucket_min - 1] {
        assert!(!p.begin(&ctx(START, bucket), &sched, &PIXELS_MMO, false));
    }
    assert!(p.events().is_empty());
}

/// Uses: PIXEL_CPU_COST, extra::PIXEL_CPU_COST_UPGRADED. A refusal for want of CPU below
/// `PIXEL_CPU_COST` shows the account lacks the upgrade: one event, and from then on calls wait for
/// a full bucket. An account with the upgrade, a refusal at a full bucket, or another error code
/// changes nothing.
#[test]
fn a_refused_upgraded_cost_waits_for_a_full_bucket() {
    let cfg = PixelsConfig {
        bucket_min: PIXEL_CPU_COST_UPGRADED,
        ..PIXELS_MMO
    };
    let low = PIXEL_CPU_COST_UPGRADED;
    let not_enough = Outcome::Failed(ErrorCode::NotEnough);
    let mut p = Pixels::default();
    assert!(p.plan(START, low, false, false, &cfg));
    p.record(START, low, not_enough);
    assert_eq!(
        p.events(),
        &[
            PixelEvent::Refused {
                time: START,
                outcome: not_enough
            },
            PixelEvent::FullOnly {
                time: START,
                bucket: low
            }
        ]
    );
    assert!(p.full_only());
    let t = START + cfg.settle_ticks;
    assert!(!p.plan(t, PIXEL_CPU_COST - 1, false, false, &cfg));
    assert!(p.plan(t, PIXEL_CPU_COST, false, false, &cfg));

    for (bucket, outcome) in [
        (low, Outcome::Ok),
        (PIXEL_CPU_COST, not_enough),
        (low, Outcome::Failed(ErrorCode::Busy)),
        (low, Outcome::Unknown),
    ] {
        let mut p = Pixels::default();
        assert!(p.plan(START, bucket, false, false, &cfg));
        p.record(START, bucket, outcome);
        assert!(!p.full_only(), "{bucket} {outcome:?}");
        assert!(
            !p.events()
                .iter()
                .any(|e| matches!(e, PixelEvent::FullOnly { .. }))
        );
    }
}

/// A wait whose start is later than the tick (the game time gone backwards) counts as over: a
/// refused call's and an accepted call's alike.
#[test]
fn a_wait_from_a_later_tick_is_over() {
    let cfg = PIXELS_MMO;
    let sched = SCHEDULER_MMO;
    let full = CPU_BUCKET_MAX;
    let mut p = Pixels::default();
    assert!(p.plan(START, full, false, false, &cfg));
    p.record(START, full, Outcome::Failed(ErrorCode::Busy));
    assert!(!p.plan(START + 1, full, false, false, &cfg));
    assert!(p.plan(START - 1, full, false, false, &cfg));

    let mut p = Pixels::default();
    assert!(p.plan(START, full, false, false, &cfg));
    p.record(START, full, Outcome::Ok);
    let back = START - 1;
    assert!(!p.begin(&ctx(back, full), &sched, &cfg, false));
    assert_eq!(
        p.events(),
        &[PixelEvent::NoDrop {
            time: back,
            since: START
        }]
    );
    assert_eq!(p.pending(), None);
    assert!(p.plan(back + cfg.settle_ticks, full, false, false, &cfg));
}

/// An open threat suspends the waiver: Standard follows its gate on those ticks, the ticks are
/// counted, and the waiver resumes after the threat unless the bucket left its range. In the model,
/// a threat during the refill turns Standard off on exactly its ticks, and the ticks below the gate
/// split into waived and suspended ones.
#[test]
fn a_threat_suspends_the_waiver() {
    let cfg = PIXELS_MMO;
    let sched = SCHEDULER_MMO;
    let full = CPU_BUCKET_MAX;
    let mut p = Pixels::default();
    assert!(p.plan(START, full, false, false, &cfg));
    p.record(START, full, Outcome::Ok);
    let floor = LIMIT;
    assert!(p.begin(&ctx(START + 1, floor), &sched, &cfg, false));
    assert!(!p.begin(&ctx(START + 2, floor + 1), &sched, &cfg, true));
    assert!(p.waiver().is_some());
    assert!(p.events().is_empty());
    let plain = Budget::compute_with(&ctx(START + 2, floor + 1), &sched, 10, false);
    assert!(!plain.allows(Tier::Standard));
    assert!(p.begin(&ctx(START + 3, floor + 2), &sched, &cfg, false));
    assert_eq!((p.stats().waived_ticks, p.stats().suspended_ticks), (2, 1));
    // A fall below the floor during a threat still ends it.
    assert!(!p.begin(&ctx(START + 4, floor - 1), &sched, &cfg, true));
    assert!(matches!(
        p.events(),
        [PixelEvent::WaiverEnd {
            refilled: false,
            ..
        }]
    ));
    assert_eq!(p.waiver(), None);

    let mut m = Model::new(CPU_BUCKET_MAX);
    m.step(&cfg);
    let threat_ticks = 5;
    let mut off = 0;
    for _ in 0..threat_ticks {
        m.threat = true;
        let before = m.standard;
        m.step(&cfg);
        assert!(m.pixels.waiver().is_some());
        off += u32::from(m.standard == before);
    }
    assert_eq!(off, threat_ticks, "Standard off on every threat tick");
    m.threat = false;
    while m.pixels.waiver().is_some() {
        m.step(&cfg);
    }
    let st = *m.pixels.stats();
    assert_eq!(st.suspended_ticks, threat_ticks);
    assert_eq!(st.waived_ticks, m.waived);
    // Every tick below the gate after the drop was waived or suspended.
    assert_eq!(st.waived_ticks + st.suspended_ticks, m.ticks - 2);
}
