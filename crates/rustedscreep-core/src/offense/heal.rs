//! Heal distribution in a formation (ROADMAP P10.3, ADR-055): which member each healer heals this
//! tick, before the tick's damage is known.
//!
//! # Why a healer heals before the damage lands
//!
//! The engine adds up a tick's damage, takes off what boosted TOUGH parts save, then adds the
//! tick's heals, caps the hits at the creep's maximum, and only then kills a creep at 0 hits or
//! fewer (V287). So a heal ordered this tick offsets this tick's damage, even on a member at full
//! hits: healing in advance (pre-healing) is how a squad survives a tower volley. A `heal` on a
//! full creep still counts as the healer's action (V45, V355), but a healer has nothing better for
//! its HEAL parts, and `heal` blocks neither moving nor `rangedAttack` (V44, V356). It does block
//! `attack` and `dismantle` on the same creep, so a member that strikes this tick is not a healer
//! here (the caller's `healers` flags).
//!
//! # What a healer can give
//!
//! `heal` reaches a creep within range 1, itself included (V354, V355), for `HEAL_POWER` a live
//! HEAL part; `rangedHeal` reaches range 3 for `RANGED_HEAL_POWER` a part, boosts counting for
//! both (V288). Neither reaches into another room. A `rangedHeal` also blocks the healer's
//! `rangedAttack` (V44, V356), so of plans that tie on everything else the plan takes the one with
//! the fewest ranged heals. In a duo or a quad every member is next to every other, so heals are
//! adjacent unless the formation came apart.
//!
//! # How the plan is chosen
//!
//! `incoming[i]` is the damage member `i` would take this tick if the enemy chose it, such as the
//! sum of every tower's and foe's shot that reaches it ([`super::formation::exposure`]). Towers and
//! foes choose their targets after the heals are ordered, so the plan guards each member as if it
//! were the one shot: it tries every way to give each healer one target in reach (at most 4
//! healers with 4 targets each, 256 plans) and keeps the best by, in order:
//!
//! 1. the most members alive after their own `incoming` damage, less what TOUGH saves
//!    ([`damage_taken`]), plus their heals, capped at their maximum;
//! 2. the least loss left on the member that carries the most: each member's loss is its maximum
//!    less its hits at the tick's start plus its heals (capped at the maximum), and the plan
//!    compares the largest of them. So a member that already lost hits is healed before anyone is
//!    healed in advance, and two healers split their heals only where that lowers the largest
//!    loss (ADR-055 amendment 1, the user's "Most damaged first");
//! 3. the most effective hits ([`effective_hits`]: the least damage that kills in one tick) left to
//!    the weakest member alive, so the member nearest death is the one healed;
//! 4. the most heal that restores lost hits rather than spilling over the maximum;
//! 5. the fewest `rangedHeal` orders;
//! 6. the first plan found (healers in member order, each trying its targets in member order).
//!
//! # Why a loss comes before the weakest member
//!
//! Criterion 2 came with the combat simulation (P10.5, ADR-057). Without it, the weakest member by
//! effective hits, often the smaller healer, kept its heals for itself while a member the towers
//! shot carried its loss into the next tick. Against towers that aim after seeing the heals, a
//! one-tower duo's attacker then lost 180 hits a tick until it died (ADR-056's risk). The boost
//! plan's healers are sized to heal one tick's loss on the member that carries it
//! ([`super::boosts`]' condition 2), so the heals must go there first.
//!
//! With no member carrying a loss every plan ties on criterion 2, and criteria 3 to 6 pre-heal as
//! before. With no damage anywhere every plan ties on the first four, and the first plan of those
//! with no ranged heal sends each healer's heal to the first member next to it (itself included).
//!
//! # Cost
//!
//! A plan worse than the best so far on criteria 1 and 2 cannot win, so its effective hits (a
//! binary search over [`damage_taken`]) are not computed. The rest are computed at most once per
//! member and set of healers on it.

use rustedscreep_consts::CREEP_RANGED_ACTION_RANGE;

use super::formation::{MAX_MEMBERS, Member};
use crate::defense::{damage_taken, effective_hits};

/// One healer's order this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealOrder {
    /// The member healed, an index into the members.
    pub target: u8,
    /// `rangedHeal` (range 2 or 3) rather than `heal` (range 1 or itself).
    pub ranged: bool,
    /// The hits it restores, before the cap. Unit: hit points.
    pub amount: u32,
}

/// The heals of one tick and what they leave.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HealPlan {
    /// Each member's heal order, in the members' order; `None` for a member that does not heal.
    pub orders: [Option<HealOrder>; MAX_MEMBERS],
    /// Members alive after their `incoming` damage and the heals. Unit: creeps.
    pub alive: u32,
    /// The effective hits left to the weakest member alive, 0 with none alive. Unit: hit points.
    pub weakest: u32,
}

/// A plan's merits, compared field by field (module docs): members alive, the largest loss left
/// (negated, so less is greater), the weakest one's effective hits, the heal that restores lost
/// hits, and the ranged heals (negated, so fewer is greater).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Score {
    alive: u32,
    less_loss: i64,
    weakest: u32,
    useful: i64,
    fewer_ranged: i64,
}

/// The best heals for this tick (module docs). `healers[i]` says whether member `i` may heal this
/// tick (it has live HEAL parts and does not strike); `incoming[i]` is the damage member `i` would
/// take if chosen. Slices shorter than the members count as `false` and 0; members past
/// [`MAX_MEMBERS`] are left out.
///
/// Uses: rustedscreep_consts::{HEAL_POWER, RANGED_HEAL_POWER} (through
/// `defense::Power::heal_adjacent` and `heal_at_range`), CREEP_RANGED_ACTION_RANGE,
/// rustedscreep_consts::extra::BODYPART_HITS (through [`Member::hits_max`]), [`damage_taken`],
/// [`effective_hits`].
pub fn plan_heals(members: &[Member<'_>], healers: &[bool], incoming: &[u32]) -> HealPlan {
    let members = members.get(..members.len().min(MAX_MEMBERS)).unwrap_or(&[]);
    let n = members.len();
    // Each member's hits after its incoming damage (may be below 0) and its maximum.
    let mut after = [0i64; MAX_MEMBERS];
    let mut max = [0i64; MAX_MEMBERS];
    for (i, m) in members.iter().enumerate() {
        let hit = incoming.get(i).copied().unwrap_or(0);
        if let (Some(a), Some(x)) = (after.get_mut(i), max.get_mut(i)) {
            *a = i64::from(m.hits) - i64::from(damage_taken(m.parts, m.hits, hit));
            *x = i64::from(m.hits_max());
        }
    }
    // Each healer's options: (target, ranged, amount), targets in member order.
    let mut options = [[None::<(u8, bool, u32)>; MAX_MEMBERS]; MAX_MEMBERS];
    let mut counts = [0usize; MAX_MEMBERS];
    for (h, healer) in members.iter().enumerate() {
        if !healers.get(h).copied().unwrap_or(false) {
            continue;
        }
        let power = healer.power();
        if power.heal == 0 {
            continue;
        }
        for (t, target) in members.iter().enumerate() {
            if target.pos.room_name() != healer.pos.room_name() {
                continue;
            }
            let range = healer.pos.get_range_to(target.pos);
            let option = if range <= 1 {
                (false, power.heal_adjacent())
            } else if range <= u32::from(CREEP_RANGED_ACTION_RANGE) {
                (true, power.heal_at_range())
            } else {
                continue;
            };
            let (Some(row), Some(count), Ok(target)) =
                (options.get_mut(h), counts.get_mut(h), u8::try_from(t))
            else {
                continue;
            };
            if let Some(cell) = row.get_mut(*count) {
                *cell = Some((target, option.0, option.1));
                *count += 1;
            }
        }
    }
    // The effective hits of member `t` healed by the healers in `mask`, computed once each.
    let mut cache = [[None::<u32>; 1 << MAX_MEMBERS]; MAX_MEMBERS];
    let mut choice = [0usize; MAX_MEMBERS];
    let mut best: Option<(Score, [usize; MAX_MEMBERS])> = None;
    loop {
        let mut heal = [0i64; MAX_MEMBERS];
        let mut masks = [0usize; MAX_MEMBERS];
        let mut ranged = 0i64;
        for (h, &c) in choice.iter().enumerate() {
            if let Some(Some((t, at_range, amount))) = options.get(h).and_then(|row| row.get(c)) {
                ranged += i64::from(*at_range);
                let t = usize::from(*t);
                if let (Some(sum), Some(mask)) = (heal.get_mut(t), masks.get_mut(t)) {
                    *sum += i64::from(*amount);
                    *mask |= 1 << h;
                }
            }
        }
        // Criteria 1, 2 and 4 first: a plan worse than the best on 1 and 2 cannot win.
        let mut alive = 0u32;
        let mut largest_loss = 0i64;
        let mut useful = 0i64;
        for (t, m) in members.iter().enumerate() {
            let (a, x, gain) = (
                after.get(t).copied().unwrap_or(0),
                max.get(t).copied().unwrap_or(0),
                heal.get(t).copied().unwrap_or(0),
            );
            useful += gain.min(x - a).max(0);
            largest_loss = largest_loss.max(x - (i64::from(m.hits) + gain).min(x));
            if (a + gain).min(x) > 0 {
                alive += 1;
            }
        }
        let lead = (alive, -largest_loss);
        if best.is_none_or(|(k, _)| lead >= (k.alive, k.less_loss)) {
            let mut weakest = u32::MAX;
            for (t, m) in members.iter().enumerate() {
                let (a, x, gain, mask) = (
                    after.get(t).copied().unwrap_or(0),
                    max.get(t).copied().unwrap_or(0),
                    heal.get(t).copied().unwrap_or(0),
                    masks.get(t).copied().unwrap_or(0),
                );
                let end = (a + gain).min(x);
                if end <= 0 {
                    continue;
                }
                let eff = match cache.get_mut(t).and_then(|row| row.get_mut(mask)) {
                    Some(Some(e)) => *e,
                    Some(cell) => {
                        let e = effective_hits(m.parts, u32::try_from(end).unwrap_or(u32::MAX));
                        *cell = Some(e);
                        e
                    }
                    None => 0,
                };
                weakest = weakest.min(eff);
            }
            if alive == 0 {
                weakest = 0;
            }
            let key = Score {
                alive,
                less_loss: -largest_loss,
                weakest,
                useful,
                fewer_ranged: -ranged,
            };
            if best.is_none_or(|(k, _)| key > k) {
                best = Some((key, choice));
            }
        }
        // The next plan: count up in mixed radix, the last healer fastest. A healer with no option
        // stays at 0.
        let mut carried = true;
        for (h, c) in choice.iter_mut().enumerate().take(n).rev() {
            let count = counts.get(h).copied().unwrap_or(0);
            if *c + 1 < count {
                *c += 1;
                carried = false;
                break;
            }
            *c = 0;
        }
        if carried {
            break;
        }
    }
    let mut plan = HealPlan::default();
    if let Some((score, choice)) = best {
        plan.alive = score.alive;
        plan.weakest = score.weakest;
        for (h, (order, &c)) in plan.orders.iter_mut().zip(&choice).enumerate() {
            if let Some(Some((target, ranged, amount))) = options.get(h).and_then(|row| row.get(c))
            {
                *order = Some(HealOrder {
                    target: *target,
                    ranged: *ranged,
                    amount: *amount,
                });
            }
        }
    }
    plan
}
