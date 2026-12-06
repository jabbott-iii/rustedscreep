//! The act step (Rust → intents; ROADMAP P1 module 7). After the scheduler's tick, the intent
//! buffer (`rustedscreep_core::intents`) walks each creep's plan blockers first, and each intent it
//! issues becomes one call of a `Creep` method on this tick's JS object, which the snapshot kept
//! row for row (`JsWorld`).
//!
//! The methods are bound here, not through screeps-game-api's typed methods: those convert the
//! return code with `result_from_i8(..).unwrap()`, so a code the crate does not list for the method
//! would panic and trap (VERIFICATION_LOG V111). These bindings read the return value as an `f64`
//! (an `undefined` arrives as NaN) and catch a JS exception (`catch`), so one bad call is counted
//! and logged as a fault, and the tick goes on.
//!
//! JS calls per tick: one per issued intent, plus nothing when there is none. The glue behind each
//! call is checked in V112.

use std::fmt::Write as _;

use rustedscreep_core::config::SchedulerConfig;
use rustedscreep_core::intents::{
    ActLog, CreepIntent, ERROR_CODES, IntentBuffer, Issue, IssueStats, Outcome, Rejected, SayText,
    TargetRow, error_name,
};
use rustedscreep_core::scheduler::{Commit, Fault, FaultRecord, Scheduler};
use rustedscreep_core::snapshot::Snapshot;
use screeps::{ErrorCode, ResourceType};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};

use crate::snapshot::JsWorld;

#[wasm_bindgen]
extern "C" {
    /// A creep, for its action methods (engine `src/game/creeps.js` at a90d26f, V108).
    type Actor;

    #[wasm_bindgen(method, catch, js_name = move)]
    fn move_direction(this: &Actor, direction: u8) -> Result<f64, JsValue>;

    /// `move(creep)`, the same JS method with a creep argument (V108).
    #[wasm_bindgen(method, catch, js_name = move)]
    fn move_toward(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    #[wasm_bindgen(method, catch, js_name = say)]
    fn say(this: &Actor, message: &str, public: bool) -> Result<f64, JsValue>;

    #[wasm_bindgen(method, catch, js_name = drop)]
    fn drop_resource(
        this: &Actor,
        resource: ResourceType,
        amount: Option<u32>,
    ) -> Result<f64, JsValue>;

    #[wasm_bindgen(method, catch, js_name = transfer)]
    fn transfer(
        this: &Actor,
        target: &JsValue,
        resource: ResourceType,
        amount: Option<u32>,
    ) -> Result<f64, JsValue>;

    #[wasm_bindgen(method, catch, js_name = withdraw)]
    fn withdraw(
        this: &Actor,
        target: &JsValue,
        resource: ResourceType,
        amount: Option<u32>,
    ) -> Result<f64, JsValue>;

    #[wasm_bindgen(method, catch, js_name = heal)]
    fn heal(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    #[wasm_bindgen(method, catch, js_name = rangedHeal)]
    fn ranged_heal(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// `rangedAttack(target)` (P7.5): OK, or ERR_NOT_OWNER, ERR_BUSY, ERR_NO_BODYPART,
    /// ERR_INVALID_TARGET, ERR_NOT_IN_RANGE (V339); bound here, not through the crate's method,
    /// which unwraps the return code (V111, V341).
    #[wasm_bindgen(method, catch, js_name = rangedAttack)]
    fn ranged_attack(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// `attack(target)` (P10.6, V546): a structure of a sortie's target room. Bound on the plain
    /// JS object, since the crate's bound (`Attackable`) leaves out `Structure` (V545).
    #[wasm_bindgen(method, catch, js_name = attack)]
    fn attack(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// `dismantle(target)` (P11.5, ADR-065, V593 to V595): a structure in a siege breaker's target
    /// room. Bound on the plain JS object, as `attack` is, since the crate's typed bound
    /// (`Dismantleable`) needs the target's type at compile time (V600).
    #[wasm_bindgen(method, catch, js_name = dismantle)]
    fn dismantle(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    #[wasm_bindgen(method, catch, js_name = repair)]
    fn repair(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    #[wasm_bindgen(method, catch, js_name = upgradeController)]
    fn upgrade_controller(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    #[wasm_bindgen(method, catch, js_name = pull)]
    fn pull(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// `harvest(source)` (P2.4, V182).
    #[wasm_bindgen(method, catch, js_name = harvest)]
    fn harvest(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// `build(site)` (P2.4, V185).
    #[wasm_bindgen(method, catch, js_name = build)]
    fn build(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// `pickup(resource)` (P2.4, V190).
    #[wasm_bindgen(method, catch, js_name = pickup)]
    fn pickup(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// `reserveController(controller)` (P6.2, V263).
    #[wasm_bindgen(method, catch, js_name = reserveController)]
    fn reserve_controller(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// `claimController(controller)` (P8.3, V374).
    #[wasm_bindgen(method, catch, js_name = claimController)]
    fn claim_controller(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// `suicide()` (P6.2, V108).
    #[wasm_bindgen(method, catch, js_name = suicide)]
    fn suicide(this: &Actor) -> Result<f64, JsValue>;

    /// `signController(controller, text)` (ADR-030, V275, V277): the text crosses as a JS string.
    #[wasm_bindgen(method, catch, js_name = signController)]
    fn sign_controller(this: &Actor, target: &JsValue, text: &str) -> Result<f64, JsValue>;

    /// A power creep's `usePower(power, target)` (P9.7, V475): the power's id, and the target or
    /// `undefined` for a power with no range. The crate's `use_power` panics on a code it does not
    /// list (V485).
    #[wasm_bindgen(method, catch, js_name = usePower)]
    fn use_power(this: &Actor, power: u32, target: &JsValue) -> Result<f64, JsValue>;

    /// A power creep's `renew(target)` (P9.7, V471).
    #[wasm_bindgen(method, catch, js_name = renew)]
    fn renew(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;

    /// A power creep's `enableRoom(controller)` (P9.7, V474).
    #[wasm_bindgen(method, catch, js_name = enableRoom)]
    fn enable_room(this: &Actor, target: &JsValue) -> Result<f64, JsValue>;
}

/// The job name act faults are logged under.
const JOB: &str = "act";

/// The act layer's state for one global: the intent buffer, the counters, and a `say` the console
/// asked for.
#[derive(Default)]
pub struct Act {
    pub buffer: IntentBuffer,
    log: ActLog,
    pending_say: Option<SayText>,
    /// Actor rows whose move the game refused this tick (an error code or a throw), for movement,
    /// each with whether it was `ERR_NO_BODYPART` on a `move(direction)`.
    refused_moves: Vec<(u32, bool)>,
}

impl Act {
    /// Opens the buffer for this tick's snapshot and starts the counters.
    pub fn begin(&mut self, snapshot: &Snapshot) {
        self.buffer.begin(snapshot);
        self.log.begin(snapshot.tick.time);
        self.refused_moves.clear();
    }

    /// The actor rows whose move the game refused in this tick's act step (an error code or a
    /// throw: nothing was recorded, V108), so movement does not count them as blocked; with
    /// whether the refusal was `ERR_NO_BODYPART` on a `move(direction)` (the creep cannot move).
    pub fn refused_moves(&self) -> &[(u32, bool)] {
        &self.refused_moves
    }

    /// Queues the `say` the console asked for, for every own creep (a spawning one is refused and
    /// counted). `say` is free (V34), so it costs JS calls but no intent CPU.
    pub fn queue_console_say(&mut self, snapshot: &Snapshot, commit: &mut Commit) {
        let Some(text) = self.pending_say.take() else {
            return;
        };
        let creeps = &snapshot.creeps;
        for (&handle, &my) in creeps.handles().iter().zip(creeps.my()) {
            if my {
                let intent = CreepIntent::Say {
                    text,
                    public: false,
                };
                // A refusal is counted by the buffer; nothing else to do.
                let _ = self.buffer.push(snapshot, handle, intent, commit);
            }
        }
    }

    /// This tick's call counters, for the profiler (`issued` JS calls, `billed` intents).
    pub fn issues(&self) -> &IssueStats {
        self.log.issues()
    }

    /// This tick's call counters, for the spawn orders issued before the creep intents (P2.3).
    pub fn log_mut(&mut self) -> &mut ActLog {
        &mut self.log
    }

    /// For the `rustedscreep.say(text)` console command: every own creep says `text` (cut to what
    /// the engine shows) on the next tick, visible only to the bot's owner.
    pub fn request_say(&mut self, text: &str) -> String {
        let text = SayText::new(text);
        self.pending_say = Some(text);
        // Plain quotes, not `{:?}`: Debug escaping links Unicode tables into the release wasm.
        format!(
            "rustedscreep: every own creep says \"{}\" on the next tick",
            text.as_str()
        )
    }
}

/// Issues the tick's intents: the core walks each creep's plan blockers first and calls back once
/// per intent it still issues (`IntentBuffer::issue`), and each call here is one JS call. Call
/// after the scheduler's tick has ended; `TickCpu` holds `&mut Scheduler` until then, so this cannot
/// run inside the decide step. A call that throws is a fault whose unit is the actor's handle slot
/// (stable for the creep's life); an issue whose JS object is missing (the snapshot keeps them
/// aligned, so this would be a bug) is a fault whose unit is the row, and no call is made. Faults
/// are rate-limited like a job's.
pub fn issue(
    act: &mut Act,
    snapshot: &Snapshot,
    js: &JsWorld,
    sched: &mut Scheduler,
    cfg: &SchedulerConfig,
) {
    let Act {
        buffer,
        log,
        refused_moves,
        ..
    } = act;
    buffer.issue(log, |issue| {
        let outcome = issue_one(issue, snapshot, js, sched, cfg);
        let is_move = matches!(
            issue.intent,
            CreepIntent::Move { .. } | CreepIntent::MoveToward { .. }
        );
        if is_move && let Some(o) = outcome.filter(|o| !o.recorded()) {
            let no_move_part = matches!(issue.intent, CreepIntent::Move { .. })
                && o == Outcome::Failed(ErrorCode::NoBodypart);
            refused_moves.push((issue.actor, no_move_part));
        }
        outcome
    });
}

/// One issue's JS call and its outcome (see [`issue`]).
fn issue_one(
    issue: &Issue,
    snapshot: &Snapshot,
    js: &JsWorld,
    sched: &mut Scheduler,
    cfg: &SchedulerConfig,
) -> Option<Outcome> {
    {
        let Some(actor) = js.creeps.get(issue.actor as usize) else {
            fault(
                sched,
                cfg,
                snapshot,
                "no JS object for the actor row",
                issue.actor,
            );
            return None;
        };
        match call(actor.unchecked_ref(), issue, js) {
            Some(Ok(value)) => Some(Outcome::from_return(value)),
            Some(Err(_)) => {
                let slot = snapshot
                    .creeps
                    .handles()
                    .get(issue.actor as usize)
                    .map_or(issue.actor, |h| h.slot());
                fault(sched, cfg, snapshot, threw(&issue.intent), slot);
                Some(Outcome::Threw)
            }
            None => {
                fault(
                    sched,
                    cfg,
                    snapshot,
                    "no JS object for the target row",
                    issue.actor,
                );
                None
            }
        }
    }
}

/// One JS call for `issue`, or `None` when the target's JS object is missing.
fn call(actor: &Actor, issue: &Issue, js: &JsWorld) -> Option<Result<f64, JsValue>> {
    let target = || -> Option<&JsValue> {
        match issue.target? {
            TargetRow::Creep(row) => js.creeps.get(row as usize).map(AsRef::as_ref),
            TargetRow::Structure(row) => js.structures.get(row as usize).map(AsRef::as_ref),
            TargetRow::Object(row) => js.objects.get(row as usize).map(AsRef::as_ref),
        }
    };
    Some(match issue.intent {
        CreepIntent::Move { direction } => actor.move_direction(direction as u8),
        CreepIntent::MoveToward { .. } => actor.move_toward(target()?),
        CreepIntent::Say { text, public } => actor.say(text.as_str(), public),
        CreepIntent::Drop { resource, amount } => actor.drop_resource(resource, amount),
        CreepIntent::Transfer {
            resource, amount, ..
        } => actor.transfer(target()?, resource, amount),
        CreepIntent::Withdraw {
            resource, amount, ..
        }
        | CreepIntent::WithdrawObject {
            resource, amount, ..
        } => actor.withdraw(target()?, resource, amount),
        CreepIntent::Harvest { .. } => actor.harvest(target()?),
        CreepIntent::Build { .. } => actor.build(target()?),
        CreepIntent::Pickup { .. } => actor.pickup(target()?),
        CreepIntent::Heal { .. } => actor.heal(target()?),
        CreepIntent::RangedHeal { .. } => actor.ranged_heal(target()?),
        CreepIntent::RangedAttack { .. } => actor.ranged_attack(target()?),
        CreepIntent::Attack { .. } => actor.attack(target()?),
        CreepIntent::Dismantle { .. } => actor.dismantle(target()?),
        CreepIntent::Repair { .. } | CreepIntent::RepairObject { .. } => actor.repair(target()?),
        CreepIntent::UpgradeController { .. } => actor.upgrade_controller(target()?),
        CreepIntent::Pull { .. } => actor.pull(target()?),
        CreepIntent::ReserveController { .. } => actor.reserve_controller(target()?),
        CreepIntent::ClaimController { .. } => actor.claim_controller(target()?),
        CreepIntent::Suicide => actor.suicide(),
        CreepIntent::SignController { .. } => {
            actor.sign_controller(target()?, rustedscreep_core::signing::SIGN_TEXT)
        }
        CreepIntent::UsePower { power, target: t } => {
            let undefined = JsValue::UNDEFINED;
            let target = match t {
                Some(_) => target()?,
                None => &undefined,
            };
            actor.use_power(power as u32, target)
        }
        CreepIntent::Renew { .. } => actor.renew(target()?),
        CreepIntent::EnableRoom { .. } => actor.enable_room(target()?),
    })
}

/// The fault text for a call that threw.
const fn threw(intent: &CreepIntent) -> &'static str {
    match intent {
        CreepIntent::Move { .. } => "the move call threw",
        CreepIntent::MoveToward { .. } => "the move (toward a creep) call threw",
        CreepIntent::Say { .. } => "the say call threw",
        CreepIntent::Drop { .. } => "the drop call threw",
        CreepIntent::Transfer { .. } => "the transfer call threw",
        CreepIntent::Withdraw { .. } | CreepIntent::WithdrawObject { .. } => {
            "the withdraw call threw"
        }
        CreepIntent::Harvest { .. } => "the harvest call threw",
        CreepIntent::Build { .. } => "the build call threw",
        CreepIntent::Pickup { .. } => "the pickup call threw",
        CreepIntent::Heal { .. } => "the heal call threw",
        CreepIntent::RangedHeal { .. } => "the rangedHeal call threw",
        CreepIntent::RangedAttack { .. } => "the rangedAttack call threw",
        CreepIntent::Attack { .. } => "the attack call threw",
        CreepIntent::Dismantle { .. } => "the dismantle call threw",
        CreepIntent::Repair { .. } | CreepIntent::RepairObject { .. } => "the repair call threw",
        CreepIntent::UpgradeController { .. } => "the upgradeController call threw",
        CreepIntent::Pull { .. } => "the pull call threw",
        CreepIntent::ReserveController { .. } => "the reserveController call threw",
        CreepIntent::ClaimController { .. } => "the claimController call threw",
        CreepIntent::Suicide => "the suicide call threw",
        CreepIntent::SignController { .. } => "the signController call threw",
        CreepIntent::UsePower { .. } => "the usePower call threw",
        CreepIntent::Renew { .. } => "the renew call threw",
        CreepIntent::EnableRoom { .. } => "the enableRoom call threw",
    }
}

fn fault(
    sched: &mut Scheduler,
    cfg: &SchedulerConfig,
    snapshot: &Snapshot,
    what: &'static str,
    row: u32,
) {
    let record = FaultRecord {
        time: snapshot.tick.time,
        job: JOB,
        fault: Fault::new(what, row),
    };
    sched.faults_mut().record(record, cfg);
}

/// One line for `rustedscreep.act()`: the last tick's buffer and call counters, totals since the
/// global started, and the last call that did not return OK.
pub fn summary(act: &Act) -> String {
    let log = &act.log;
    let t = log.totals();
    if t.ticks == 0 {
        return String::from("rustedscreep act: no tick finished yet in this global");
    }
    let b = log.buffer();
    let i = log.issues();
    let mut text = format!(
        "rustedscreep act at tick {}: queued {} (replaced {}), refused {}",
        log.time(),
        b.queued,
        b.replaced,
        b.rejected_total(),
    );
    for reason in Rejected::ALL {
        let n = b.rejected(reason);
        if n > 0 {
            let _ = write!(text, ", {} {n}", reason.as_str());
        }
    }
    let _ = write!(
        text,
        " | blocked {} | issued {}: ok {} (billed {}), failed {}",
        b.blocked,
        i.issued,
        i.ok,
        i.billed,
        i.failed_total(),
    );
    for code in ERROR_CODES {
        let n = i.failed(code);
        if n > 0 {
            let _ = write!(text, ", {} {n}", error_name(code));
        }
    }
    let _ = write!(
        text,
        ", unknown {}, threw {}, missing {} | since boot: ticks {}, queued {}, refused {}, blocked {}, \
         issued {}, ok {}, billed {}, failed {}, unknown {}, threw {}, missing {}",
        i.unknown,
        i.threw,
        i.missing,
        t.ticks,
        t.queued,
        t.rejected,
        t.blocked,
        t.issued,
        t.ok,
        t.billed,
        t.failed,
        t.unknown,
        t.threw,
        t.missing,
    );
    if let Some(f) = log.last_failure() {
        let what = match f.outcome {
            Outcome::Failed(code) => error_name(code),
            Outcome::Unknown => "unknown return",
            Outcome::Threw => "threw",
            Outcome::Ok => "ok",
        };
        let _ = write!(
            text,
            " | last failure at tick {}: {} {what}",
            f.time,
            f.action.as_str()
        );
    }
    text
}
