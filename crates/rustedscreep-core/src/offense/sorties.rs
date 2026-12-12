//! The sorties (ROADMAP P10.6, ADR-058): the state machine of [`super::sortie`] run over the
//! snapshot. [`Sorties`] launches each sortie through the budgets (ADR-053), keeps its members by
//! name, decides its phase every tick ([`super::sortie::next`]), and orders what the phase does:
//! the members' spawn requests, the labs' boost loads and `boostCreep` calls, the other
//! terminals' sends, the moves, heals and strikes, and the spawns' recycles.
//!
//! One tick, as rustedscreep-wasm drives it:
//! 1. [`Sorties::begin`] after the snapshot: each sortie's members this tick (attackers and
//!    healers whose names carry its home and target), the deaths since the last tick, a sortie
//!    rebuilt for members no sortie knows (a global reset, the user's "Rebuild from names"), and
//!    in the boost phase the energy of the parts boosted since, drawn from the grant
//!    (ADR-058 amendment 1).
//! 2. [`Sorties::plan`] (Critical, before the spawn plan): each sortie's facts and its next phase,
//!    its members' spawn requests while the Standard tier runs, and the labs' boost loads
//!    ([`Sorties::boosts`]) and the haulers' bank for their energy ([`Sorties::banks`]).
//! 3. [`Sorties::work`] (Critical, one unit a sortie, inside the offense CPU share): the moves,
//!    heals and strikes of a squad that fights or leaves its target room (the user's "Critical in
//!    the fight"), and of every other phase only while the Standard tier runs; the
//!    [`Sorties::boost_orders`], [`Sorties::recycle_orders`] and [`Sorties::fetch_orders`] for the
//!    act step.
//! 4. [`Sorties::launch`] and [`Sorties::judge`] (Optional, heavy, inside the offense CPU share):
//!    a launch every `offense.launch_ticks`, and the verdicts: from the atlas before the fight,
//!    from the room's read in it, `offense.judge_plays` defenses a tick.
//! 5. [`Sorties::reads`]: the target rooms the next snapshot reads, and whether whole.
//!
//! Everything is heap only. A sortie's grant is lost with a reset; the budget's ledger counts the
//! home's whole share spent after one (ADR-053), and a rebuilt sortie spawns nothing more.
//!
//! # The siege breaker's sortie (P11.5, ADR-065)
//!
//! A siege breaker is a sortie of one creep (`z…`, the user's "Sortie shape, own cap"), counted
//! against `breaker.max_active`, not `offense.max_sorties`. The steps above run it too, with these
//! differences:
//! - **Launch** (`Sorties::try_breaker`): only on an attempt that launched no squad, once
//!   `breaker.cooldown_ticks` have passed since the last breaker's launch or since this global's
//!   first tick (the cooldown is heap state, so a reset starts it again), at the first ranked
//!   target no sortie of either kind holds.
//! - **Plan**: before it goes in, [`super::breaker::holds_now`] checks its body as it is against
//!   the atlas's towers ([`Sorties::judge`]), and it leaves its rally only once that holds; it is
//!   formed on its first tick in the room with a whole read, and an armed hostile creep or a
//!   hostile power creep there turns it back. A plan with boosts waits while another sortie of
//!   its home stages or boosts (one home's labs serve one sortie at a time).
//! - **Work** (`breaker_fight`, Critical like a squad's fight): the breach's strike and step
//!   (ADR-063), then its survival rules (ADR-064); the step is a raw `move`, with the creep pinned
//!   against the traffic manager. Leaving, it walks out along the way its rules priced
//!   (`breaker_leave`), unless `breaker.stuck_ticks` steps leave it in place, then home to be
//!   recycled.
//! - **Reads**: its room is read from the tick it walks on from the rally while next to the room,
//!   whole on its first tick in and while the breach or the cadence asks, otherwise without the
//!   towers and holding only what the breach and the rules name, by id ([`Sorties::read_ids`]).
//! - **Reset**: its name rebuilds it; in the room it plans its breach and rules afresh, outside it
//!   the next judgment plans again for its body as it is (the user's "Rebuild, finish, leave").

use rustedscreep_consts::{
    LAB_BOOST_ENERGY, LAB_BOOST_MINERAL, Part, Position, ROOM_SIZE, ResourceType, RoomCoordinate,
    RoomName, StructureType,
};

use super::allies::Allies;
use super::boosts::{
    LabLoad, Load, PlanInput, Shape, SquadPlan, Stock, StockCheck, assign_labs, breach_for,
    check_loads, check_stock, home_stock, plan, pooled,
};
use super::breaker::{BreakerPlan, Intel, holds_now};
use super::breaker_breach::{Breach, BreachScratch, Known, State as BreachState, View};
use super::breaker_survival::{
    Breaker, Judgment, Survival, Verdict as Rules, Why as BreakerWhy, to_read,
};
use super::budget::{Grant, OffenseBudget, Refusal};
use super::formation::{Hold, MAX_MEMBERS, Member, quad_regroup};
use super::nukes::{Cover, Nuked, booking_lead, held_by, max_lead, remove_destroyed, reserve_from};
use super::sim::{
    AT_HAND, Battle, Fighter, Judging, MAX_TOWERS, PlanSquad, Verdict, intel_objectives,
    intel_ticks, judge,
};
use super::sortie::{
    Abort, Bar, Building, Facts, Foe, Next, Phase, RoomBattle, SquadMember, Strike, StrikeScratch,
    approach_field, armed_towers, choose_strike, formed, member_cost, next, objectives,
    squad_orders, tough_gone,
};
use super::targets::{Target, TargetKind, Targets};
use super::telemetry::{End, Fight, Planned, Report, Settled, Spend};
use crate::config::{
    BreakerConfig, Config, MovementConfig, NukesConfig, OffenseConfig, ScoutConfig,
};
use crate::economy::{BoostLoad, LabMember, LabRoom, Labs};
use crate::expansion::{Atlas, Reserved, RoomIntel};
use crate::intents::{CreepIntent, IntentBuffer};
use crate::movement::{MoveTo, Movement, RouteOutcome, Tile};
use crate::scheduler::{Commit, Fault, Tier};
use crate::snapshot::{
    BodyPartRead, Controller as IntelController, CreepHandle, LabState, ObjectHandle, ObjectKey,
    ObjectKind, RoomStatus, Snapshot, StructureHandle, lab_resource,
};
use crate::spawning::{BodySpec, EnergyBudget, Role, SpawnRequest, Spawner, room_distance};

/// How hard a member's ordinary moves push past other creeps: above every economy creep's, so
/// the squad's walk is not shoved aside.
const MOVE_PRIORITY: u8 = 200;

/// A formation's steps outrank every other move (`Movement::step`).
const FORMATION_PRIORITY: u8 = u8::MAX;

/// The most squads' sorties kept, whatever the config says (`offense.max_sorties`' safe range).
const MAX_SORTIES: usize = 4;

/// The most breakers' sorties kept, whatever the config says (`breaker.max_active`'s safe range).
const MAX_BREAKERS: usize = 4;

/// One member this tick.
#[derive(Clone, Copy, Debug)]
struct Seen {
    handle: CreepHandle,
    row: usize,
    attacker: bool,
    pos: Position,
    spawning: bool,
    fatigue: u32,
    hits: Option<u32>,
    ttl: Option<u32>,
}

/// A member seen since the launch (or the rebuild), and its boosted parts charged to the grant.
#[derive(Clone, Copy, Debug)]
struct Paid {
    handle: CreepHandle,
    /// Its parts the grant has paid the boosts of ([`charge_boosts`]). Unit: parts.
    boosted: u32,
}

/// What a sortie has done, for its last line and the console.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Record {
    /// The energy its launch charged. Unit: energy.
    pub charged: u64,
    /// Members spawned, and lost before they could leave. Unit: creeps.
    pub spawned: u32,
    pub lost: u32,
    /// Members recycled. Unit: creeps.
    pub recycled: u32,
    /// Structures it saw fall while it struck them, and their build cost. Unit: structures;
    /// energy.
    pub destroyed: u32,
    pub value: u64,
}

/// One sortie (module docs).
#[derive(Debug)]
pub struct Sortie {
    pub home: RoomName,
    pub target: RoomName,
    pub shape: Shape,
    /// The launch's plan; `None` for a sortie rebuilt after a reset.
    pub plan: Option<SquadPlan>,
    pub phase: Phase,
    /// The tick the phase began, and the launch's (or the rebuild's). Unit: game tick.
    pub since: u32,
    pub launched: u32,
    grant: Option<Grant>,
    /// Where the members gather, and the first tiles inside the target room.
    pub rally: Option<Position>,
    pub landing: Option<Position>,
    /// The members the sortie sends (the plan's, or those alive at a rebuild). Unit: creeps.
    pub wanted: u32,
    /// Every member seen since the launch (or the rebuild), each charged to the grant when first
    /// seen, with its boosted parts the grant has paid.
    known: Vec<Paid>,
    /// The members seen this tick, and whether one died since the last tick.
    seen: Vec<Seen>,
    died: bool,
    /// The members went past the rally together.
    going_in: bool,
    /// A rebuilt sortie holds until the atlas's verdict on its members.
    pending: bool,
    /// What it strikes, kept while it stands and no whole read came, and its tile and kind.
    pub strike: Option<(ObjectHandle, Strike)>,
    strike_at: Option<(Tile, StructureType)>,
    /// The struck structure's game id. Its handle lapses when the room goes unread for a tick
    /// (both members stepped out of it): the snapshot releases the handle, and the structure
    /// comes back under a new one. So [`Sorties::begin`] follows the strike by this id, and a
    /// read that is not whole reads the structure by it ([`Sorties::read_ids`]); a lapsed handle
    /// is never taken for a fall.
    strike_key: Option<ObjectKey>,
    /// The tiles of barriers it broke, open though the room's grid blocks them until a rescan.
    opened: Vec<Tile>,
    /// The last whole read found objectives but no way to any of those it tried.
    no_way: bool,
    /// Members recycled (their disappearance is no loss).
    recycled: Vec<CreepHandle>,
    /// The last verdict, the tick it came, the verdict being played, and what starts the next.
    pub verdict: Option<Verdict>,
    pub judged_at: Option<u32>,
    judging: Option<Judging>,
    battle: RoomBattle,
    judge_now: bool,
    last_towers: Option<usize>,
    /// The boost's lab loads (home lab and load), fixed on entering the boost phase.
    loads: Vec<(StructureHandle, Load)>,
    /// The fetches sent this boost phase: from, compound.
    fetched: Vec<(RoomName, ResourceType)>,
    /// The shortage the last stock check found.
    short: Option<(ResourceType, u32)>,
    pub abort: Option<Abort>,
    pub record: Record,
    /// A siege breaker's state (P11.5, ADR-065); `None` for a squad's sortie.
    pub breaker: Option<Box<BreakerRun>>,
}

/// A siege breaker's state in its sortie (P11.5, ADR-065, module docs).
#[derive(Debug, Default)]
pub struct BreakerRun {
    /// The launch's plan; `None` for a breaker rebuilt after a reset.
    pub plan: Option<BreakerPlan>,
    /// The judgment before it goes in: the atlas's bound with its body as it is
    /// ([`holds_now`]); `None` until judged.
    pub ready: Option<Result<(), BreakerWhy>>,
    /// Its breach (ADR-063), and its survival rules (ADR-064) from its first tick in the room.
    breach: Breach,
    survival: Option<Survival>,
    /// The survival rules' last judgment.
    pub judgment: Option<Judgment>,
    /// Each structure's id from the last read that held it (ADR-063's contract): what a read that is
    /// not whole fetches by id.
    ids: Vec<(Known, ObjectKey)>,
    /// The way out of the target room still to walk (`Survival::way_out` when it leaves), the edge
    /// tile it entered by last.
    out: Vec<Tile>,
    /// The tile it stood on when it last ordered a step out, and the steps out in a row that left
    /// it there (the hot-path review: a creep or a new rampart on the way would hold it for good).
    out_from: Option<Tile>,
    out_stuck: u32,
    /// What its body cost, from its last read before the fight (P11.6, ADR-066).
    pub spend: Option<Spend>,
    /// What happened in its target room, from its first fight tick there (P11.6, ADR-066).
    pub fight: Option<Fight>,
}

impl BreakerRun {
    /// Its breach, for the console.
    pub fn breach(&self) -> &Breach {
        &self.breach
    }

    /// The targets it destroyed in its target room.
    pub fn kills(&self) -> u32 {
        self.survival.as_ref().map_or(0, Survival::kills)
    }

    /// The way out of its target room still to walk while it leaves, to the edge tile it entered
    /// by (empty otherwise), for a drawing (P12's `visuals`). The tile its last step went to stays
    /// first until its next step, so the first tile can be the one it stands on.
    pub fn way_out(&self) -> &[Tile] {
        &self.out
    }
}

impl Sortie {
    /// What its grant has not drawn yet ([`Grant::left`]); `None` for a sortie rebuilt after a
    /// reset, which has no grant. Unit: energy.
    pub fn grant_left(&self) -> Option<u64> {
        self.grant.as_ref().map(Grant::left)
    }

    /// Members alive now. Unit: creeps.
    pub fn known_count(&self) -> u32 {
        u32::try_from(self.known.len()).unwrap_or(u32::MAX)
    }

    /// The members seen this tick that are not spawning: each one's handle, position, and whether
    /// it is an attacker (a healer otherwise; a breaker's one member counts as neither: `false`),
    /// attackers first. For a drawing (P12's `visuals`).
    pub fn members(&self) -> impl Iterator<Item = (CreepHandle, Position, bool)> + '_ {
        self.seen
            .iter()
            .filter(|m| !m.spawning)
            .map(|m| (m.handle, m.pos, m.attacker))
    }

    /// The tile and kind of the structure the squad strikes, while it has one (in its target room).
    pub fn strike_tile(&self) -> Option<(Tile, StructureType)> {
        self.strike.and(self.strike_at)
    }

    fn members_alive(&self) -> u32 {
        u32::try_from(self.seen.len()).unwrap_or(u32::MAX)
    }

    /// Whether the squad fights or leaves its target room this tick (the user's "Critical in the
    /// fight"): a fight phase, or a member in the target room or a room next to it while it
    /// approaches or leaves.
    pub fn fighting(&self) -> bool {
        self.phase.fights()
            || (matches!(self.phase, Phase::Approach | Phase::Leave)
                && self
                    .seen
                    .iter()
                    .any(|m| room_distance(m.pos.room_name(), self.target) <= 1))
    }
}

/// What the sorties did, for the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortieEvent {
    Launched {
        home: RoomName,
        target: RoomName,
        shape: Shape,
        energy: u64,
        boosts: u32,
        ticks: u32,
    },
    /// A sortie for members no sortie knew (after a reset).
    Rebuilt {
        home: RoomName,
        target: RoomName,
        members: u32,
        phase: Phase,
    },
    Phase {
        home: RoomName,
        target: RoomName,
        from: Phase,
        to: Phase,
    },
    Aborted {
        home: RoomName,
        target: RoomName,
        phase: Phase,
        why: Abort,
    },
    /// A verdict in the room or from the atlas.
    Judged {
        home: RoomName,
        target: RoomName,
        verdict: Verdict,
    },
    Done {
        home: RoomName,
        target: RoomName,
        record: Record,
    },
    /// A combat log line (P12): the squad chose a structure to strike on a whole read, or a
    /// breaker's breach chose its target (`breaker`), other than the one it had.
    Strikes {
        home: RoomName,
        target: RoomName,
        kind: StructureType,
        at: Tile,
        breaker: bool,
    },
    /// A combat log line (P12): a structure the sortie struck fell (a rampart or wall it broke
    /// included).
    Fell {
        home: RoomName,
        target: RoomName,
        kind: StructureType,
        at: Tile,
    },
    /// A combat log line (P12): members died since the last tick (a recycled member is no loss),
    /// and how many are left.
    Lost {
        home: RoomName,
        target: RoomName,
        lost: u32,
        left: u32,
    },
}

/// One `boostCreep` for the act step: the lab and the member (V531, V532).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoostOrder {
    pub lab: StructureHandle,
    pub lab_row: u32,
    pub creep: CreepHandle,
    pub creep_row: u32,
}

/// One `recycleCreep` for the act step: the spawn and the member (V538, V539).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecycleOrder {
    pub spawn: StructureHandle,
    pub spawn_row: u32,
    pub creep: CreepHandle,
    pub creep_row: u32,
    /// The energy it returns (V541). Unit: energy.
    pub energy: u64,
}

/// One terminal `send` for the act step: another room's terminal sends a boost's compound to the
/// home (ADR-056's "Any terminal").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FetchOrder {
    pub terminal: StructureHandle,
    pub terminal_row: u32,
    pub from: RoomName,
    pub to: RoomName,
    pub compound: ResourceType,
    pub amount: u32,
}

/// Why the last launch attempt launched nothing, for the console.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NoLaunch {
    Off,
    Full,
    NoTarget,
    /// Every target was tried: the last one's reason.
    Plan(RoomName, super::boosts::NoPlan),
    Stock(RoomName, ResourceType, u32),
    Verdict(RoomName, Verdict),
    Budget(RoomName, Refusal),
    NoWay(RoomName),
    /// P10.7 (ADR-059): a nuke's target is not ranked now (no sortie can be booked there).
    Unranked(RoomName),
    /// A sortie booked for the nuke landing in this room at this tick is not due yet (or holds the
    /// slot until it is).
    Early(RoomName, u32),
    /// A nuke's target is lost after a reset and not found yet: no launch.
    Lost,
    /// A sortie booked for the nuke landing in this room at this tick would reach it after the
    /// owner's safe mode is barred no more.
    Late(RoomName, u32),
    /// P11.5 (ADR-065): `breaker.max_active` is 0.
    BreakersOff,
    /// As many breakers are out as `breaker.max_active` allows.
    BreakersFull,
    /// The cooldown since the last breaker's launch (or since this global began) ends at this tick.
    Cooldown(u32),
    /// A plan with boosts from this home, where another sortie stages or boosts: its labs and
    /// stock are that sortie's until it walks out (P11.5, ADR-065; the combat-math audit).
    Boosting(RoomName),
}

/// The sorties of one global (module docs).
#[derive(Default)]
pub struct Sorties {
    time: u32,
    list: Vec<Sortie>,
    events: Vec<SortieEvent>,
    boosts: Vec<(RoomName, BoostLoad)>,
    banks: Vec<(RoomName, StructureHandle, Position, u32)>,
    boost_orders: Vec<BoostOrder>,
    recycle_orders: Vec<RecycleOrder>,
    fetch_orders: Vec<FetchOrder>,
    reads: Vec<(RoomName, bool)>,
    next_launch: u32,
    pub last_refusal: Option<NoLaunch>,
    /// The last attempt's refusal of each ranked target it tried, best first ([`Self::refusals`]).
    refusals: Vec<NoLaunch>,
    /// Scratch.
    buildings: Vec<Building>,
    order: Vec<usize>,
    foes: Vec<Foe>,
    foe_tiles: Vec<(Tile, crate::defense::Power)>,
    towers: Vec<(Tile, u32)>,
    strike_scratch: StrikeScratch,
    path: Vec<Position>,
    avoid: Vec<RoomName>,
    grid: crate::movement::CostGrid,
    /// What the scratch's approach field was built for: room, grid version, target, quad, opened.
    field_key: Option<(RoomName, u32, Tile, bool, usize)>,
    objectives_buf: Vec<super::sim::Objective>,
    fetch_buf: Vec<super::boosts::Fetch>,
    assigned: Vec<LabLoad>,
    whole_read_at: Vec<(RoomName, u32)>,
    /// The nukes in flight this tick (P10.7, ADR-059, [`Self::set_covers`]), and the rooms a read
    /// showed no lost nuke in.
    covers: Vec<Cover>,
    cleared: Vec<RoomName>,
    /// P11.5 (ADR-065): the tick of the last breaker's launch, or this global's first tick; the
    /// next launches `breaker.cooldown_ticks` after it.
    breaker_since: Option<u32>,
    /// The last breaker launch attempt's refusal, for the console.
    pub last_breaker_refusal: Option<NoLaunch>,
    /// One breach scratch for every breaker (ADR-063's contract), made on first use.
    breach_scratch: Option<Box<BreachScratch>>,
    /// What the next snapshot reads by id in each target room, and the target rooms whose read
    /// that is not whole leaves the towers out ([`Self::read_ids`], [`Self::towerless`]).
    read_ids: Vec<(RoomName, ObjectKey)>,
    towerless: Vec<RoomName>,
    /// The reports of the breakers' sorties that ended this tick (P11.6, ADR-066).
    reports: Vec<Report>,
}

/// A creep's body from the snapshot, empty when unread.
fn body_of(snap: &Snapshot, row: usize) -> &[BodyPartRead] {
    snap.creeps.body(row).map_or(&[], |b| b.parts())
}

/// Draws the boosts' energy from a sortie's grant (ADR-058 amendment 1). A lab takes
/// `LAB_BOOST_ENERGY` for each part it boosts (V528), so each member's parts boosted since the
/// grant last paid for that member, as the snapshot reads its body, draw that much: at most what
/// the grant has left, since the labs have already spent it. A member whose body is not read this
/// tick is counted on a later tick it is, while the sortie is still in its boost phase. What the
/// grant does not draw goes back to the home's ledger when the sortie is settled
/// ([`OffenseBudget::settle`]).
///
/// Uses: rustedscreep_consts::LAB_BOOST_ENERGY.
fn charge_boosts(grant: &mut Grant, known: &mut [Paid], seen: &[Seen], snap: &Snapshot) {
    for k in known {
        let Some(m) = seen.iter().find(|m| m.handle == k.handle) else {
            continue;
        };
        let boosted = body_of(snap, m.row)
            .iter()
            .filter(|p| p.boost.is_some())
            .count();
        let boosted = u32::try_from(boosted).unwrap_or(u32::MAX);
        let new = boosted.saturating_sub(k.boosted);
        if new == 0 {
            continue;
        }
        let energy = u64::from(new).saturating_mul(u64::from(LAB_BOOST_ENERGY));
        let _ = grant.spend(energy.min(grant.left()));
        k.boosted = boosted;
    }
}

/// The boosts' loads of a sortie's plan: a squad's, or a breaker's (P11.5, ADR-065); none for a
/// sortie rebuilt after a reset.
fn plan_loads(s: &Sortie) -> impl Iterator<Item = Load> + '_ {
    s.plan.iter().flat_map(SquadPlan::loads).chain(
        s.breaker
            .iter()
            .filter_map(|b| b.plan.as_ref())
            .flat_map(BreakerPlan::loads),
    )
}

/// `load` sized to the parts it has left to boost (ADR-058 amendment 2): its planned parts less
/// those of its part type that the members' `bodies`, as read, already carry a boost on. A part
/// is boosted once and never again (V527), so what the labs need, and what the stock must still
/// hold, is only for the rest: a load sized to the whole plan would have the lab hauler fill a lab
/// again once a member has used it, and a stock that held exactly the plan read short after the
/// first boost. A part of the type boosted with another compound is counted too, as
/// [`boost_work`] counts it; no plan makes one, since a boosting lab holding another compound is
/// emptied first. A member whose body is not read counts as unboosted, which asks for as much as
/// the whole plan did and never less (the stock check may then find it short, as before this
/// change); the snapshot reads a body on any tick it is not known.
///
/// It relies on a plan having at most one load for each part type: `SquadPlan::loads` and
/// `BreakerPlan::loads` go through the boosted part types once each, and a sortie has a squad's
/// plan or a breaker's, never both.
///
/// Uses: rustedscreep_consts::{LAB_BOOST_MINERAL, LAB_BOOST_ENERGY}.
fn load_left<'b>(load: Load, bodies: impl Iterator<Item = &'b [BodyPartRead]>) -> Load {
    let done: usize = bodies
        .map(|parts| {
            parts
                .iter()
                .filter(|b| b.part == load.part && b.boost.is_some())
                .count()
        })
        .sum();
    let parts = load
        .parts
        .saturating_sub(u32::try_from(done).unwrap_or(u32::MAX));
    Load {
        parts,
        units: parts.saturating_mul(LAB_BOOST_MINERAL),
        energy: parts.saturating_mul(LAB_BOOST_ENERGY),
        ..load
    }
}

/// The home's stock while a sortie boosts (ADR-058 amendment 2): its terminal `stock` and its
/// `labs` ([`home_stock`]), and what its lab `haulers` carry. A load on its way from the terminal to
/// a lab is in neither, so a stock that held exactly the loads would read short while it is
/// carried.
///
/// `None` while a hauler carries something of a type not read: the snapshot reads the type
/// (`CreepStore::other_kind`) only on a tick the labs module reads the home, and the amount on
/// every tick. The hauler works only in the Standard tier, and `Labs::reads` asks for a read of a
/// room a sortie boosts in on the tick after each one, so the type is known on the tick after
/// each trip; on a tick the Standard tier was skipped, the terminal and the labs show the last
/// read, which already counts the load out of the terminal. The caller then keeps its last
/// answer rather than find a load in transit short (the hot-path review).
fn boost_stock(stock: &Stock, labs: &[LabState], haulers: &[LabMember]) -> Option<Stock> {
    let mut out = home_stock(stock, labs);
    for h in haulers.iter().filter(|h| h.store.other > 0) {
        let slot = h
            .store
            .other_kind
            .and_then(lab_resource)
            .and_then(|i| out.get_mut(i))?;
        *slot = slot.saturating_add(h.store.other);
    }
    Some(out)
}

/// The plan's loads ([`plan_loads`]), each sized to the parts it has left ([`load_left`]) on the
/// members seen this tick.
fn loads_left<'a>(s: &'a Sortie, snap: &'a Snapshot) -> impl Iterator<Item = Load> + 'a {
    plan_loads(s).map(move |load| load_left(load, s.seen.iter().map(|m| body_of(snap, m.row))))
}

/// The position of tile `t` in `room`.
fn tile_pos(t: Tile, room: RoomName) -> Option<Position> {
    Some(Position::new(
        RoomCoordinate::new(t.x()).ok()?,
        RoomCoordinate::new(t.y()).ok()?,
        room,
    ))
}

/// The center of `room`, for routes into it.
fn center(room: RoomName) -> Option<Position> {
    tile_pos(Tile::new(ROOM_SIZE / 2, ROOM_SIZE / 2)?, room)
}

/// Why the atlas says `e` can no longer be attacked (module docs of [`super::sortie`]). With no
/// entry (the atlas not loaded yet after a reset, or the room dropped from it) nothing is known,
/// so nothing bars the sortie: a reset must not end every sortie out (the hot-path review).
///
/// A respawn or closed room bars it; a novice one does not (ADR-054 amendment 1). The launch
/// already matched the target's status to its home's ([`super::targets::open_to`]), and the route
/// search refuses a room whose live status differs from the home's, so a mismatch cannot arise
/// unseen; comparing the atlas's status, read every `scout.refresh_ticks`, with the home's, read
/// every `offense.score_ticks`, would only abort sorties while a novice area ends (the hot-path
/// review of the amendment).
pub(super) fn atlas_bar(
    e: Option<&RoomIntel>,
    atlas: &Atlas,
    allies: &Allies,
    now: u32,
) -> Option<Bar> {
    let e = e?;
    let held = matches!(e.controller, IntelController::Foreign { .. })
        || matches!(e.reserved, Reserved::Other { until } if until > now);
    let Some(name) = e.user.and_then(|u| atlas.user_name(u)).filter(|_| held) else {
        return Some(Bar::Lost);
    };
    if allies.spares(name) {
        Some(Bar::Ally)
    } else if !matches!(e.status, RoomStatus::Normal | RoomStatus::Novice) {
        Some(Bar::Closed)
    } else if now < e.safe_until {
        Some(Bar::SafeMode)
    } else {
        None
    }
}

/// The squad of `seen` as the simulation's fighters on a 2×2 block in `room`, with each one's cost
/// (ADR-057's `PlanSquad`, for members as they are).
fn squad_fighters<'a>(
    snap: &'a Snapshot,
    seen: &[Seen],
    room: RoomName,
    out: &mut [Fighter<'a>; MAX_MEMBERS],
) -> usize {
    let mut n = 0usize;
    for (slot, m) in out.iter_mut().zip(seen.iter().filter(|m| !m.spawning)) {
        let parts = body_of(snap, m.row);
        let (x, y) = [(24, 24), (25, 24), (24, 25), (25, 25)]
            .get(n)
            .copied()
            .unwrap_or((24, 24));
        let pos = Tile::new(x, y)
            .and_then(|t| tile_pos(t, room))
            .unwrap_or(m.pos);
        let hits_max = u32::try_from(parts.len())
            .unwrap_or(u32::MAX)
            .saturating_mul(rustedscreep_consts::extra::BODYPART_HITS);
        *slot = Fighter {
            member: Member {
                pos,
                hits: m.hits.unwrap_or(hits_max).min(hits_max),
                fatigue: 0,
                parts,
            },
            strikes: m.attacker,
            cost: member_cost(parts),
        };
        n += 1;
    }
    n
}

/// A home's capacity, labs and boost stock for a plan (ADR-056's "Any terminal"): the home's
/// terminal and labs, every other terminal, and their pool.
struct HomeStock {
    capacity: u32,
    labs: u32,
    at_home: Stock,
    others: Vec<(RoomName, Stock)>,
    pool: Stock,
}

impl HomeStock {
    fn of(snap: &Snapshot, labs: &Labs, home: RoomName) -> Self {
        let rooms = labs.rooms();
        let home_room = rooms.iter().find(|r| r.name == home);
        let capacity = snap
            .rooms
            .row_of(home)
            .and_then(|row| snap.rooms.energy().get(row))
            .map_or(0, |e| e.capacity);
        let at_home = home_room
            .and_then(|r| r.seen.map(|s| home_stock(&s.stock, &r.labs)))
            .unwrap_or([0; crate::snapshot::LAB_RESOURCES.len()]);
        let others: Vec<(RoomName, Stock)> = rooms
            .iter()
            .filter(|r| r.name != home)
            .filter_map(|r| {
                r.seen
                    .filter(|s| s.terminal.is_some())
                    .map(|s| (r.name, s.stock))
            })
            .collect();
        let pool = pooled(std::iter::once(&at_home).chain(others.iter().map(|(_, s)| s)));
        Self {
            capacity,
            labs: home_room.map_or(0, |r| u32::try_from(r.labs.len()).unwrap_or(u32::MAX)),
            at_home,
            others,
            pool,
        }
    }
}

impl Sorties {
    /// Starts the tick (module docs, step 1).
    pub fn begin(&mut self, snap: &Snapshot, cfg: &OffenseConfig) {
        self.time = snap.tick.time;
        let now = self.time;
        self.events.clear();
        self.reports.clear();
        self.boost_orders.clear();
        self.recycle_orders.clear();
        self.fetch_orders.clear();
        for s in &mut self.list {
            s.seen.clear();
            s.died = false;
        }
        let creeps = &snap.creeps;
        for (row, identity) in creeps.identities().iter().enumerate() {
            let Some(id) = identity
                .filter(|id| matches!(id.role, Role::Attacker | Role::Healer | Role::Breaker))
            else {
                continue;
            };
            let breaker = id.role == Role::Breaker;
            let Some(target) = id.remote else { continue };
            if !creeps.my().get(row).copied().unwrap_or(false) {
                continue;
            }
            let (Some(&handle), Some(&pos)) =
                (creeps.handles().get(row), creeps.positions().get(row))
            else {
                continue;
            };
            let read = u32::try_from(row)
                .ok()
                .is_some_and(|r| creeps.own_hits_rows().binary_search(&r).is_ok());
            let seen = Seen {
                handle,
                row,
                attacker: id.role == Role::Attacker,
                pos,
                spawning: creeps.spawning().get(row).copied().unwrap_or(true),
                fatigue: creeps.fatigue().get(row).copied().unwrap_or(0),
                hits: read.then(|| creeps.hits().get(row).copied().unwrap_or(0)),
                ttl: creeps.ticks_to_live(row, now),
            };
            let index = match self.list.iter().position(|s| {
                s.home == id.home && s.target == target && s.breaker.is_some() == breaker
            }) {
                Some(i) => i,
                None if self.list.len() < MAX_SORTIES + MAX_BREAKERS => {
                    // A rebuilt sortie (ADR-058, option c): it holds until judged.
                    self.list.push(Sortie {
                        home: id.home,
                        target,
                        shape: Shape::Duo,
                        plan: None,
                        phase: Phase::Approach,
                        since: now,
                        launched: now,
                        grant: None,
                        rally: None,
                        landing: None,
                        wanted: 0,
                        known: Vec::new(),
                        seen: Vec::new(),
                        died: false,
                        going_in: false,
                        pending: true,
                        strike: None,
                        strike_at: None,
                        strike_key: None,
                        opened: Vec::new(),
                        no_way: false,
                        recycled: Vec::new(),
                        verdict: None,
                        judged_at: None,
                        judging: None,
                        battle: RoomBattle::default(),
                        judge_now: true,
                        last_towers: None,
                        loads: Vec::new(),
                        fetched: Vec::new(),
                        short: None,
                        abort: None,
                        record: Record::default(),
                        breaker: breaker.then(Box::default),
                    });
                    self.list.len() - 1
                }
                None => continue,
            };
            if let Some(s) = self.list.get_mut(index) {
                s.seen.push(seen);
            }
        }
        for s in &mut self.list {
            s.seen.sort_by_key(|m| (!m.attacker, m.handle.slot()));
            // The struck structure under this tick's handle, when this tick read it (its
            // `strike_key`): after a tick with no read of the room it comes back under a new one.
            if let (Some((h, kind)), Some(key)) = (s.strike, s.strike_key)
                && let Some(now_h) = snap.objects.handle_of(key)
                && now_h != h
            {
                s.strike = Some((now_h, kind));
            }
            let launched = s.plan.is_some() || s.breaker.as_ref().is_some_and(|b| b.plan.is_some());
            if !launched && s.known.is_empty() {
                // Rebuilt this tick: the members as they are. A breaker in its target room starts
                // fresh rules there (the user's "Rebuild, finish, leave", ADR-065).
                s.wanted = s.members_alive();
                let attackers = s.seen.iter().filter(|m| m.attacker).count();
                s.shape = if s.breaker.is_some() {
                    Shape::Breaker
                } else if s.seen.len() > 2 || attackers > 1 {
                    Shape::Quad
                } else {
                    Shape::Duo
                };
                if s.seen.iter().any(|m| m.pos.room_name() == s.target) {
                    s.phase = Phase::Breach;
                    s.pending = false;
                }
                self.events.push(SortieEvent::Rebuilt {
                    home: s.home,
                    target: s.target,
                    members: s.wanted,
                    phase: s.phase,
                });
            }
            let seen = &s.seen;
            let recycled = &s.recycled;
            let gone = s
                .known
                .iter()
                .filter(|k| {
                    !seen.iter().any(|m| m.handle == k.handle) && !recycled.contains(&k.handle)
                })
                .count();
            if gone > 0 {
                s.died = true;
                let gone = u32::try_from(gone).unwrap_or(u32::MAX);
                // A death in any phase is a loss; a recycled member is not (the audit's L7).
                s.record.lost = s.record.lost.saturating_add(gone);
                s.judge_now = true;
                self.events.push(SortieEvent::Lost {
                    home: s.home,
                    target: s.target,
                    lost: gone,
                    left: u32::try_from(seen.len()).unwrap_or(u32::MAX),
                });
            }
            s.known
                .retain(|k| seen.iter().any(|m| m.handle == k.handle));
            for m in seen {
                if !s.known.iter().any(|k| k.handle == m.handle) {
                    s.known.push(Paid {
                        handle: m.handle,
                        boosted: 0,
                    });
                    s.record.spawned = s.record.spawned.saturating_add(1);
                    if let (Some(grant), Some(p)) = (s.grant.as_mut(), s.plan.as_ref()) {
                        let body = if m.attacker { &p.attacker } else { &p.healer };
                        let _ = grant.spend(u64::from(body.cost()));
                    } else if let (Some(grant), Some(p)) = (
                        s.grant.as_mut(),
                        s.breaker.as_ref().and_then(|b| b.plan.as_ref()),
                    ) {
                        let _ = grant.spend(u64::from(p.body.cost()));
                    }
                }
            }
            // The boosts' energy (ADR-058 amendment 1). The labs boost only in the boost phase,
            // and the glue forgets a member's body after an accepted `boostCreep`
            // ([`Self::boost_done`]), so the boost shows in the body the next tick's snapshot
            // reads, before that tick's phase change in `plan`: counting here, in the boost
            // phase, finds each one whose member is still seen.
            if s.phase == Phase::Boost
                && let Some(grant) = s.grant.as_mut()
            {
                charge_boosts(grant, &mut s.known, seen, snap);
            }
        }
        if self.breaker_since.is_none() {
            self.breaker_since = Some(now);
        }
        let _ = cfg;
    }

    /// This tick's sorties.
    pub fn list(&self) -> &[Sortie] {
        &self.list
    }

    /// Sets this tick's nukes in flight (P10.7, ADR-059, `Nukes::covers`): a sortie booked for a
    /// landing launches before any other, no other launches at a covered target, and no squad
    /// crosses into a target before the nuke that lands there has landed (or, while a nuke's
    /// target is lost after a reset, into any target). Call after [`Self::begin`].
    pub fn set_covers(&mut self, covers: &[Cover], cleared: &[RoomName]) {
        self.covers.clear();
        self.covers.extend_from_slice(covers);
        self.cleared.clear();
        self.cleared.extend_from_slice(cleared);
    }

    /// Whether a squad bound for `target` holds outside it this tick (P10.7, ADR-059): a nuke
    /// lands there later (or a lost nuke might).
    pub fn held(&self, target: RoomName) -> bool {
        held_by(&self.covers, &self.cleared, target, self.time)
    }

    pub fn events(&self) -> &[SortieEvent] {
        &self.events
    }

    /// The reports of the breakers' sorties that ended this tick (P11.6, ADR-066).
    pub fn reports(&self) -> &[Report] {
        &self.reports
    }

    /// Takes this tick's reports out, so each is kept once ([`super::telemetry::Telemetry::add`]).
    pub fn drain_reports(&mut self) -> std::vec::Drain<'_, Report> {
        self.reports.drain(..)
    }

    /// One `work` unit a sortie.
    pub fn units(&self) -> u32 {
        u32::try_from(self.list.len()).unwrap_or(u32::MAX)
    }

    /// The labs' boost loads this tick (`economy::Labs::set_boosts`).
    pub fn boosts(&self) -> &[(RoomName, BoostLoad)] {
        &self.boosts
    }

    /// The haulers' banks for the boosts' energy (`economy::Hauling::set_banks`).
    pub fn banks(&self) -> &[(RoomName, StructureHandle, Position, u32)] {
        &self.banks
    }

    pub fn boost_orders(&self) -> &[BoostOrder] {
        &self.boost_orders
    }

    pub fn recycle_orders(&self) -> &[RecycleOrder] {
        &self.recycle_orders
    }

    pub fn fetch_orders(&self) -> &[FetchOrder] {
        &self.fetch_orders
    }

    /// Whether any member of a sortie is out (the snapshot reads members' hits and bodies).
    pub fn any(&self) -> bool {
        !self.list.is_empty()
    }

    /// The facts and the next phase of every sortie, its spawn requests while `standard` (the
    /// Standard tier runs), and the boosts' loads and banks (module docs, step 2). With
    /// `offense.enabled` off once the config record is in force (`overrides_in_force`), every
    /// sortie out leaves (`Abort::Off`). Call before the spawn plan.
    #[allow(clippy::too_many_arguments)]
    pub fn plan(
        &mut self,
        snap: &Snapshot,
        budget: &mut OffenseBudget,
        atlas: &Atlas,
        allies: &Allies,
        labs: &Labs,
        spawner: &mut Spawner,
        standard: bool,
        overrides_in_force: bool,
        cfg: &OffenseConfig,
    ) {
        let now = self.time;
        self.boosts.clear();
        self.banks.clear();
        let mut i = 0;
        while i < self.list.len() {
            let Some(s) = self.list.get_mut(i) else { break };
            // P11.6 (ADR-066): a breaker's cost from its body as read, until its boosts are done
            // (and once after a reset).
            if let Some(b) = s.breaker.as_deref_mut()
                && (matches!(s.phase, Phase::Stage | Phase::Boost | Phase::Approach)
                    || b.spend.is_none())
                && let Some(m) = s.seen.first()
            {
                let parts = body_of(snap, m.row);
                if !parts.is_empty() {
                    b.spend = Some(Spend::of_body(parts));
                }
            }
            let mut facts = facts_of(
                s,
                snap,
                budget,
                atlas,
                allies,
                labs,
                &mut self.fetch_buf,
                now,
                cfg,
            );
            // `offense.enabled` is the user's only once the config record has loaded: until then
            // a reset's default (off) would send every sortie out home.
            facts.off &= overrides_in_force;
            match next(s.phase, s.since, s.launched, now, &facts, cfg) {
                Next::Stay => {}
                Next::Go(to) => {
                    self.events.push(SortieEvent::Phase {
                        home: s.home,
                        target: s.target,
                        from: s.phase,
                        to,
                    });
                    enter(s, to, now);
                }
                Next::Abort(why) => {
                    self.events.push(SortieEvent::Aborted {
                        home: s.home,
                        target: s.target,
                        phase: s.phase,
                        why,
                    });
                    s.abort = Some(why);
                    enter(s, Phase::Leave, now);
                }
                Next::Done => {
                    let s = self.list.remove(i);
                    if let Some(b) = s.breaker.as_deref() {
                        self.reports.push(report(&s, b, now));
                    }
                    self.events.push(SortieEvent::Done {
                        home: s.home,
                        target: s.target,
                        record: s.record,
                    });
                    if let Some(grant) = s.grant {
                        budget.settle(grant);
                    }
                    continue;
                }
            }
            let Some(s) = self.list.get_mut(i) else { break };
            if s.phase == Phase::Stage && standard {
                request_members(s, spawner);
            }
            if s.phase == Phase::Boost {
                self.assigned.clear();
                boost_loads(s, labs, &mut self.assigned);
                // Each lab's load for the parts it has left to boost (ADR-058 amendment 2).
                for &(lab, load) in &s.loads {
                    let left = load_left(load, s.seen.iter().map(|m| body_of(snap, m.row)));
                    self.boosts.push((
                        s.home,
                        BoostLoad {
                            lab,
                            compound: load.compound,
                            units: left.units,
                            energy: left.energy,
                        },
                    ));
                }
                if let Some(bank) = boost_bank(s, labs, snap) {
                    self.banks.push(bank);
                }
            }
            i += 1;
        }
    }

    /// Unit `unit`'s work this tick (module docs, step 3). `standard`: the Standard tier runs, so
    /// a sortie that does not fight acts too. `trusted`: the ally list has loaded (or been edited);
    /// until then no strike is ordered (combat.md: the list is checked before every attack), while
    /// the heals and moves go on. `config`: the offense's and the breaker's settings (a breaker's
    /// survival rules weigh both, ADR-064).
    #[allow(clippy::too_many_arguments)]
    pub fn work(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        movement: &mut Movement,
        buffer: &mut IntentBuffer,
        labs: &Labs,
        standard: bool,
        trusted: bool,
        config: &Config,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), Fault> {
        let cfg = &config.offense;
        let i = usize::try_from(unit).map_err(|_| Fault::new("unit out of range", unit))?;
        let Self {
            list,
            events,
            boost_orders,
            recycle_orders,
            fetch_orders,
            buildings,
            order,
            foes,
            foe_tiles,
            towers,
            strike_scratch,
            grid,
            field_key,
            covers,
            cleared,
            time,
            breach_scratch,
            ..
        } = self;
        let s = list
            .get_mut(i)
            .ok_or(Fault::new("no sortie for the unit", unit))?;
        let hold = held_by(covers, cleared, s.target, *time);
        let fight = s.fighting();
        if !fight && !standard {
            return Ok(());
        }
        let tier = if fight {
            Tier::Critical
        } else {
            Tier::Standard
        };
        match s.phase {
            Phase::Stage => {
                for m in s.seen.iter().filter(|m| !m.spawning) {
                    movement.give_way(snap, m.handle, None);
                }
            }
            Phase::Boost => {
                boost_work(
                    s,
                    snap,
                    movement,
                    labs,
                    boost_orders,
                    fetch_orders,
                    tier,
                    mcfg,
                    commit,
                );
            }
            Phase::Approach => {
                // A breaker's target room, once the movement tracks it, stays wanted while the
                // breaker is next to it; on the tick it crosses, the movement reads the room it
                // walks into (`Movement::begin`), so its grid is there on its first tick in the
                // room, an edge tile it must step off (V151).
                if s.breaker.is_some()
                    && s.seen
                        .iter()
                        .any(|m| room_distance(m.pos.room_name(), s.target) <= 1)
                {
                    movement.want(s.target);
                }
                approach_work(s, snap, movement, buffer, tier, hold, cfg, mcfg, commit);
            }
            Phase::Breach | Phase::Clear if s.breaker.is_some() => {
                breaker_fight(
                    s,
                    snap,
                    movement,
                    buffer,
                    events,
                    buildings,
                    grid,
                    breach_scratch,
                    trusted,
                    *time,
                    config,
                    mcfg,
                    commit,
                );
            }
            Phase::Leave if s.breaker.is_some() => {
                breaker_leave(
                    s,
                    snap,
                    movement,
                    buffer,
                    events,
                    recycle_orders,
                    tier,
                    buildings,
                    *time,
                    &config.breaker,
                    mcfg,
                    commit,
                );
            }
            Phase::Breach | Phase::Clear => {
                fight_work(
                    s,
                    snap,
                    movement,
                    buffer,
                    events,
                    buildings,
                    order,
                    foes,
                    foe_tiles,
                    towers,
                    strike_scratch,
                    grid,
                    field_key,
                    trusted,
                    cfg,
                    mcfg,
                    commit,
                )?;
            }
            Phase::Leave => {
                leave_work(
                    s,
                    snap,
                    movement,
                    buffer,
                    recycle_orders,
                    tier,
                    mcfg,
                    commit,
                );
            }
        }
        Ok(())
    }

    /// A launch attempt, every `offense.launch_ticks` (module docs, step 4; ADR-058): down the
    /// ranking, the first target with a plan within its home's balance, its stock, a verdict that
    /// goes, the budget's yes and a way. When no squad launches, a siege breaker's attempt
    /// (`Self::try_breaker`, P11.5, ADR-065, the user's "Sortie shape, own cap"). A heavy unit
    /// (up to two route searches, one each).
    #[allow(clippy::too_many_arguments)]
    pub fn launch(
        &mut self,
        snap: &Snapshot,
        budget: &mut OffenseBudget,
        targets: &Targets,
        atlas: &Atlas,
        labs: &Labs,
        movement: &mut Movement,
        cfg: &OffenseConfig,
        ncfg: &NukesConfig,
        bcfg: &BreakerConfig,
        scout: &ScoutConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) {
        let now = self.time;
        if now < self.next_launch {
            return;
        }
        self.next_launch = now.saturating_add(cfg.launch_ticks.max(1));
        self.refusals.clear();
        if !cfg.enabled {
            self.last_refusal = Some(NoLaunch::Off);
            self.last_breaker_refusal = Some(NoLaunch::Off);
            return;
        }
        if self.launch_squad(
            snap, budget, targets, atlas, labs, movement, cfg, ncfg, scout, mcfg, commit,
        ) {
            return;
        }
        // While a nuke's target is lost after a reset, any ranked room may be it: no launch.
        if self.covers.iter().any(|c| c.searching) {
            self.last_breaker_refusal = Some(NoLaunch::Lost);
            return;
        }
        self.last_breaker_refusal = self
            .try_breaker(
                snap, budget, targets, atlas, labs, movement, cfg, bcfg, scout, mcfg, commit,
            )
            .err();
    }

    /// The squads' launch attempt (ADR-058, ADR-059); returns whether one launched.
    #[allow(clippy::too_many_arguments)]
    fn launch_squad(
        &mut self,
        snap: &Snapshot,
        budget: &mut OffenseBudget,
        targets: &Targets,
        atlas: &Atlas,
        labs: &Labs,
        movement: &mut Movement,
        cfg: &OffenseConfig,
        ncfg: &NukesConfig,
        scout: &ScoutConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> bool {
        let now = self.time;
        let max = usize::try_from(cfg.max_sorties)
            .unwrap_or(0)
            .min(MAX_SORTIES);
        // The breakers have their own cap (`breaker.max_active`).
        if self.list.iter().filter(|s| s.breaker.is_none()).count() >= max {
            self.last_refusal = Some(NoLaunch::Full);
            return false;
        }
        commit.heavy();
        // P10.7 (ADR-059): a sortie booked for a nuke's landing goes first; while a nuke's
        // target is lost after a reset, or a booked sortie is due within a creep life, no other
        // launches, so the slot is free for it.
        let mut refusal = NoLaunch::NoTarget;
        for ci in 0..self.covers.len() {
            let Some(c) = self.covers.get(ci).copied() else {
                break;
            };
            let Some(target) = c.target else {
                continue;
            };
            if self.list.iter().any(|s| s.target == target) || now > c.last_entry() {
                continue;
            }
            // No booking is judged before the longest lead any squad could need.
            if now.saturating_add(max_lead(cfg, ncfg)) < c.lands {
                refusal = NoLaunch::Early(target, c.lands);
                continue;
            }
            let Some(t) = targets.list().iter().find(|t| t.room == target) else {
                refusal = NoLaunch::Unranked(target);
                continue;
            };
            let after = c.after(t);
            let balance = budget.home(after.home).map_or(0, |h| h.balance(now));
            // Judged first as if on time (the lead comes from the plan), then again as it will
            // arrive when that is later: a late booking reaches the rally after the landing and
            // has less of the blocked safe mode (the reviews).
            let on_time = c.nuked(t, c.lands, ncfg.lead_ticks, cfg);
            let (mut p, mut verdict) =
                match self.plan_and_judge(&after, snap, atlas, labs, balance, Some(on_time), cfg) {
                    Ok(pv) => pv,
                    Err(r) => {
                        refusal = r;
                        continue;
                    }
                };
            let lead = booking_lead(&p, after.distance, ncfg);
            if now.saturating_add(lead) < c.lands {
                refusal = NoLaunch::Early(target, c.lands);
                continue;
            }
            let arrive = now.saturating_add(lead);
            let nuked = c.nuked(t, arrive, c.lands.saturating_sub(arrive.min(c.lands)), cfg);
            if nuked.cap == Some(0) {
                refusal = NoLaunch::Late(target, c.lands);
                continue;
            }
            if nuked != on_time {
                match self.plan_and_judge(&after, snap, atlas, labs, balance, Some(nuked), cfg) {
                    Ok(pv) => (p, verdict) = pv,
                    Err(r) => {
                        refusal = r;
                        continue;
                    }
                }
            }
            match self.commit_launch(
                &after, p, verdict, snap, budget, atlas, movement, cfg, scout, mcfg, commit,
            ) {
                Ok(()) => {
                    self.last_refusal = None;
                    return true;
                }
                Err(r) => {
                    self.last_refusal = Some(r);
                    return false;
                }
            }
        }
        if self.covers.iter().any(|c| c.searching) {
            self.last_refusal = Some(NoLaunch::Lost);
            return false;
        }
        if let Some(c) = self.covers.iter().find(|c| {
            c.target
                .is_some_and(|t| !self.list.iter().any(|s| s.target == t))
                && now >= reserve_from(c.lands, cfg, ncfg)
                && now <= c.last_entry()
        }) {
            self.last_refusal = Some(if matches!(refusal, NoLaunch::NoTarget) {
                NoLaunch::Early(c.target.unwrap_or(c.home), c.lands)
            } else {
                refusal
            });
            return false;
        }
        for t in targets.list() {
            if self.list.iter().any(|s| s.target == t.room) || self.covered(t.room) {
                continue;
            }
            match self.try_launch(
                t, snap, budget, atlas, labs, movement, cfg, scout, mcfg, commit,
            ) {
                Ok(()) => {
                    self.last_refusal = None;
                    return true;
                }
                // One route search an attempt (a PathFinder search each): the next target waits
                // for the next attempt (the hot-path review).
                Err(r @ NoLaunch::NoWay(_)) => {
                    self.refusals.push(r);
                    refusal = r;
                    break;
                }
                Err(r) => {
                    self.refusals.push(r);
                    refusal = r;
                }
            }
        }
        self.last_refusal = Some(refusal);
        false
    }

    /// Whether a nuke in flight may land in `room` before a sortie there could be over (ADR-059):
    /// no sortie launches at it.
    fn covered(&self, room: RoomName) -> bool {
        let now = self.time;
        self.covers.iter().any(|c| {
            c.may_land(room, &self.cleared)
                && if c.target.is_some() {
                    now <= c.last_entry()
                } else {
                    now < c.lands
                }
        })
    }

    /// Whether a sortie of `home` stages or boosts there: the labs it loads and the compounds it
    /// draws are its own until it walks out, and a second sortie with boosts would claim the same
    /// labs (`assign_labs` plans each sortie alone; the combat-math audit).
    fn boosting_at(&self, home: RoomName) -> bool {
        self.list
            .iter()
            .any(|s| s.home == home && matches!(s.phase, Phase::Stage | Phase::Boost))
    }

    /// A siege breaker's launch attempt (P11.5, ADR-065, SPEC §4b: "one creep at a time ...
    /// configurable cooldown ..., a max of one active breaker per target room, and a global cap.
    /// It is gated on energy reserves, boost stock, and a healthy bucket"). With a breaker
    /// allowed (`breaker.max_active` above 0 and above the breakers out) and the cooldown over
    /// (`breaker.cooldown_ticks` since the last breaker's launch, or since this global began),
    /// down the ranking: the first target no sortie of either kind holds and no nuke covers, with
    /// ADR-061's plan from the atlas ([`Intel`]) within its home's balance and the stock of every
    /// terminal, the budget's yes (which holds the energy reserve and `offense.bucket_min`,
    /// ADR-053), and a way. One route search an attempt.
    #[allow(clippy::too_many_arguments)]
    fn try_breaker(
        &mut self,
        snap: &Snapshot,
        budget: &mut OffenseBudget,
        targets: &Targets,
        atlas: &Atlas,
        labs: &Labs,
        movement: &mut Movement,
        cfg: &OffenseConfig,
        bcfg: &BreakerConfig,
        scout: &ScoutConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), NoLaunch> {
        let now = self.time;
        let max = usize::try_from(bcfg.max_active)
            .unwrap_or(0)
            .min(MAX_BREAKERS);
        if max == 0 {
            return Err(NoLaunch::BreakersOff);
        }
        if self.list.iter().filter(|s| s.breaker.is_some()).count() >= max {
            return Err(NoLaunch::BreakersFull);
        }
        let ready = self
            .breaker_since
            .map_or(now, |t| t.saturating_add(bcfg.cooldown_ticks));
        if now < ready {
            return Err(NoLaunch::Cooldown(ready));
        }
        commit.heavy();
        let cpu = f64::from(cfg.member_cpu) / 100.0;
        let mut refusal = NoLaunch::NoTarget;
        for t in targets.list() {
            if self.list.iter().any(|s| s.target == t.room) || self.covered(t.room) {
                continue;
            }
            // The squads' attempt found no way there this attempt: no second search (the
            // hot-path review).
            if self.refusals.contains(&NoLaunch::NoWay(t.room)) {
                refusal = NoLaunch::NoWay(t.room);
                continue;
            }
            // The budget's gates that do not depend on the plan (offense on, the home's level,
            // its threat, the bucket, the CPU load, its income, the reset's window) before the
            // solver runs (the hot-path review); the plan's energy is checked after it.
            if let Err(r) = budget.check(t.home, 0, cpu, cfg) {
                refusal = NoLaunch::Budget(t.room, r);
                continue;
            }
            let balance = budget.home(t.home).map_or(0, |h| h.balance(now));
            let stock = HomeStock::of(snap, labs, t.home);
            let intel = Intel::new(t.towers, t.kind, t.ramparts, t.distance, cfg, bcfg);
            let input = intel.input(stock.capacity, stock.labs, &stock.pool, balance);
            let p = match super::breaker::plan(&input, cfg, bcfg) {
                Ok(p) => p,
                Err(why) => {
                    refusal = NoLaunch::Plan(t.room, why);
                    continue;
                }
            };
            if p.loads().next().is_some() && self.boosting_at(t.home) {
                refusal = NoLaunch::Boosting(t.home);
                continue;
            }
            if let StockCheck::Short { compound, missing } = check_loads(
                p.loads(),
                t.home,
                &stock.at_home,
                &stock.others,
                &mut self.fetch_buf,
            ) {
                refusal = NoLaunch::Stock(t.room, compound, missing);
                continue;
            }
            if let Err(r) = budget.check(t.home, p.energy, cpu, cfg) {
                refusal = NoLaunch::Budget(t.room, r);
                continue;
            }
            let (rally, landing) = self
                .way(
                    snap, t.home, t.room, atlas, movement, cfg, scout, mcfg, commit,
                )
                .ok_or(NoLaunch::NoWay(t.room))?;
            let grant = budget
                .launch(t.home, p.energy, cpu, cfg)
                .map_err(|r| NoLaunch::Budget(t.room, r))?;
            self.events.push(SortieEvent::Launched {
                home: t.home,
                target: t.room,
                shape: Shape::Breaker,
                energy: p.energy,
                boosts: p.compounds(),
                ticks: p.ticks,
            });
            self.list.push(Sortie {
                home: t.home,
                target: t.room,
                shape: Shape::Breaker,
                plan: None,
                phase: Phase::Stage,
                since: now,
                launched: now,
                grant: Some(grant),
                rally: Some(rally),
                landing: Some(landing),
                wanted: 1,
                known: Vec::new(),
                seen: Vec::new(),
                died: false,
                going_in: false,
                pending: false,
                strike: None,
                strike_at: None,
                strike_key: None,
                opened: Vec::new(),
                no_way: false,
                recycled: Vec::new(),
                verdict: None,
                judged_at: Some(now),
                judging: None,
                battle: RoomBattle::default(),
                judge_now: false,
                last_towers: None,
                loads: Vec::new(),
                fetched: Vec::new(),
                short: None,
                abort: None,
                record: Record {
                    charged: p.energy,
                    ..Record::default()
                },
                breaker: Some(Box::new(BreakerRun {
                    plan: Some(p),
                    ready: Some(Ok(())),
                    ..BreakerRun::default()
                })),
            });
            self.breaker_since = Some(now);
            return Ok(());
        }
        Err(refusal)
    }

    /// The last launch attempt's refusal of each ranked target it tried, in the ranking's order;
    /// the last is [`Self::last_refusal`]. Empty when the attempt launched, tried no ranked
    /// target, or stopped before the ranking (offense off, as many out as allowed, a nuke's
    /// booking). The console shows them, since the last alone hides why the best target is refused
    /// (the live run of 2026-12-03, ADR-058).
    pub fn refusals(&self) -> &[NoLaunch] {
        if self.last_refusal.is_some() {
            &self.refusals
        } else {
            &[]
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_launch(
        &mut self,
        t: &Target,
        snap: &Snapshot,
        budget: &mut OffenseBudget,
        atlas: &Atlas,
        labs: &Labs,
        movement: &mut Movement,
        cfg: &OffenseConfig,
        scout: &ScoutConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), NoLaunch> {
        let balance = budget.home(t.home).map_or(0, |h| h.balance(self.time));
        let (p, verdict) = self.plan_and_judge(t, snap, atlas, labs, balance, None, cfg)?;
        if p.loads().next().is_some() && self.boosting_at(t.home) {
            return Err(NoLaunch::Boosting(t.home));
        }
        self.commit_launch(
            t, p, verdict, snap, budget, atlas, movement, cfg, scout, mcfg, commit,
        )
    }

    /// The plan a launch at `t` would send and its verdict from the atlas (module docs, step 4;
    /// ADR-056, ADR-057): the plan within `max_energy`, the home's labs and every terminal's
    /// stock, the stock check, and the verdict; after a nuke's landing (`nuked`, P10.7, ADR-059)
    /// the fight is capped at the blocked safe mode left, shortened by the wait at the rally, and
    /// what the landing destroyed is no payoff. No budget check and no route search. Also the
    /// nuke module's judge of a target with and without a nuke.
    #[allow(clippy::too_many_arguments)]
    pub fn plan_and_judge(
        &mut self,
        t: &Target,
        snap: &Snapshot,
        atlas: &Atlas,
        labs: &Labs,
        max_energy: u64,
        nuked: Option<Nuked>,
        cfg: &OffenseConfig,
    ) -> Result<(SquadPlan, Verdict), NoLaunch> {
        let stock = HomeStock::of(snap, labs, t.home);
        let input = PlanInput {
            towers: t.towers,
            capacity: stock.capacity,
            labs: stock.labs,
            stock: &stock.pool,
            max_energy,
            breach: breach_for(t.kind, t.ramparts, cfg),
            distance: t.distance,
        };
        let p = plan(&input, cfg).map_err(|why| NoLaunch::Plan(t.room, why))?;
        if let StockCheck::Short { compound, missing } = check_stock(
            &p,
            t.home,
            &stock.at_home,
            &stock.others,
            &mut self.fetch_buf,
        ) {
            return Err(NoLaunch::Stock(t.room, compound, missing));
        }
        let verdict = atlas_verdict(&p, t, atlas, nuked, cfg, &mut self.objectives_buf);
        if !verdict.go() {
            return Err(NoLaunch::Verdict(t.room, verdict));
        }
        Ok((p, verdict))
    }

    /// Launches the sortie of plan `p` at `t` once the budget and a way allow it (module docs,
    /// step 4).
    #[allow(clippy::too_many_arguments)]
    fn commit_launch(
        &mut self,
        t: &Target,
        p: SquadPlan,
        verdict: Verdict,
        snap: &Snapshot,
        budget: &mut OffenseBudget,
        atlas: &Atlas,
        movement: &mut Movement,
        cfg: &OffenseConfig,
        scout: &ScoutConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), NoLaunch> {
        let now = self.time;
        let cpu = f64::from(p.shape.members()) * f64::from(cfg.member_cpu) / 100.0;
        budget
            .check(t.home, p.energy, cpu, cfg)
            .map_err(|r| NoLaunch::Budget(t.room, r))?;
        let (rally, landing) = self
            .way(
                snap, t.home, t.room, atlas, movement, cfg, scout, mcfg, commit,
            )
            .ok_or(NoLaunch::NoWay(t.room))?;
        let grant = budget
            .launch(t.home, p.energy, cpu, cfg)
            .map_err(|r| NoLaunch::Budget(t.room, r))?;
        self.events.push(SortieEvent::Launched {
            home: t.home,
            target: t.room,
            shape: p.shape,
            energy: p.energy,
            boosts: p.compounds(),
            ticks: p.ticks,
        });
        self.events.push(SortieEvent::Judged {
            home: t.home,
            target: t.room,
            verdict,
        });
        self.list.push(Sortie {
            home: t.home,
            target: t.room,
            shape: p.shape,
            plan: Some(p),
            phase: Phase::Stage,
            since: now,
            launched: now,
            grant: Some(grant),
            rally: Some(rally),
            landing: Some(landing),
            wanted: p.shape.members(),
            known: Vec::new(),
            seen: Vec::new(),
            died: false,
            going_in: false,
            pending: false,
            strike: None,
            strike_at: None,
            strike_key: None,
            opened: Vec::new(),
            no_way: false,
            recycled: Vec::new(),
            verdict: Some(verdict),
            judged_at: Some(now),
            judging: None,
            battle: RoomBattle::default(),
            judge_now: false,
            last_towers: None,
            loads: Vec::new(),
            fetched: Vec::new(),
            short: None,
            abort: None,
            record: Record {
                charged: p.energy,
                ..Record::default()
            },
            breaker: None,
        });
        Ok(())
    }

    /// The rally and the landing (module docs): a route search from `from_room`'s first own spawn
    /// (or its center) into `target`, never through another towered room; the rally
    /// `offense.rally_steps` steps before the path's first tile in the target room (in the room
    /// before it), the landing two tiles after it.
    #[allow(clippy::too_many_arguments)]
    fn way(
        &mut self,
        snap: &Snapshot,
        from_room: RoomName,
        target: RoomName,
        atlas: &Atlas,
        movement: &mut Movement,
        cfg: &OffenseConfig,
        scout: &ScoutConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Option<(Position, Position)> {
        let from = snap
            .spawns
            .rows()
            .iter()
            .filter_map(|&r| snap.structures.positions().get(r as usize).copied())
            .find(|p| p.room_name() == from_room)
            .or_else(|| center(from_room))?;
        self.way_from(from, target, atlas, movement, cfg, scout, mcfg, commit)
    }

    #[allow(clippy::too_many_arguments)]
    fn way_from(
        &mut self,
        from: Position,
        target: RoomName,
        atlas: &Atlas,
        movement: &mut Movement,
        cfg: &OffenseConfig,
        scout: &ScoutConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Option<(Position, Position)> {
        let start = from.room_name();
        self.avoid.clear();
        self.avoid.extend(
            atlas
                .entries()
                .iter()
                .filter(|e| e.towers > 0 && e.room != target && e.room != start)
                .map(|e| e.room),
        );
        let to = atlas
            .get(target)
            .and_then(|e| e.controller_tile)
            .and_then(|t| tile_pos(t, target))
            .or_else(|| center(target))?;
        let limits = (
            scout.route_max_ops,
            u8::try_from(scout.route_max_rooms).unwrap_or(u8::MAX),
        );
        let outcome = movement.search_route(
            from,
            to,
            1,
            limits,
            &self.avoid,
            mcfg,
            commit,
            &mut self.path,
        );
        if outcome != Some(RouteOutcome::Found) && outcome != Some(RouteOutcome::Incomplete) {
            return None;
        }
        let first_in = self.path.iter().position(|p| p.room_name() == target)?;
        let landing = self
            .path
            .get(first_in.saturating_add(2))
            .filter(|p| p.room_name() == target)
            .or_else(|| self.path.get(first_in))
            .copied()?;
        let back = usize::try_from(cfg.rally_steps).unwrap_or(1).max(1);
        let before = first_in.checked_sub(1)?;
        let prev_room = self.path.get(before)?.room_name();
        let mut k = before.saturating_sub(back);
        // The rally stays in the room before the target, and off its edge.
        while k < before {
            match self.path.get(k) {
                Some(p) if p.room_name() == prev_room && !Tile::of(*p).is_edge() => break,
                _ => k += 1,
            }
        }
        let rally = self.path.get(k).copied().unwrap_or(from);
        Some((rally, landing))
    }

    /// The verdicts (module docs, step 4): a rebuilt or approaching sortie's from the atlas, once
    /// (again after a death); a fighting one's from the room's read, `offense.judge_plays` a
    /// tick, started every `offense.judge_ticks` and on an event. A rebuilt sortie also searches
    /// its way. Runs in the Optional tier; marks the unit heavy when it plays.
    #[allow(clippy::too_many_arguments)]
    pub fn judge(
        &mut self,
        unit: u32,
        snap: &Snapshot,
        atlas: &Atlas,
        targets: &Targets,
        movement: &mut Movement,
        cfg: &OffenseConfig,
        bcfg: &BreakerConfig,
        scout: &ScoutConfig,
        mcfg: &MovementConfig,
        commit: &mut Commit,
    ) -> Result<(), Fault> {
        let now = self.time;
        let i = usize::try_from(unit).map_err(|_| Fault::new("unit out of range", unit))?;
        let needs_way = self
            .list
            .get(i)
            .is_some_and(|s| s.rally.is_none() && s.phase == Phase::Approach);
        if needs_way {
            let (from, target) = {
                let s = self.list.get(i).ok_or(Fault::new("no sortie", unit))?;
                (s.seen.first().map(|m| m.pos), s.target)
            };
            if let Some(from) = from {
                let way = self.way_from(from, target, atlas, movement, cfg, scout, mcfg, commit);
                if let Some(s) = self.list.get_mut(i) {
                    match way {
                        Some((rally, landing)) => {
                            s.rally = Some(rally);
                            s.landing = Some(landing);
                        }
                        None => s.abort = Some(Abort::NoWay),
                    }
                }
            }
        }
        if self.list.get(i).is_some_and(|s| s.breaker.is_some()) {
            self.judge_breaker(i, snap, atlas, targets, cfg, bcfg);
            return Ok(());
        }
        let Self {
            list,
            events,
            buildings,
            order,
            foes,
            objectives_buf,
            covers,
            ..
        } = self;
        let s = list.get_mut(i).ok_or(Fault::new("no sortie", unit))?;
        match s.phase {
            // Again every `offense.judge_ticks` while it approaches: the life drained at the rally
            // shortens the fight (the audit's M3).
            Phase::Approach
                if s.judge_now
                    || s.pending
                    || s.judged_at
                        .is_none_or(|at| now >= at.saturating_add(cfg.judge_ticks.max(1))) =>
            {
                commit.heavy();
                s.judge_now = false;
                // P10.7: a covered target as its nuke's landing leaves it (the audit's H1).
                let cover = covers
                    .iter()
                    .find(|c| c.target == Some(s.target) && now <= c.last_entry())
                    .copied();
                let ranked = targets.list().iter().find(|t| t.room == s.target).copied();
                let kind = ranked.map(|t| match cover {
                    Some(c) => {
                        let after = c.after(&t);
                        (after.kind, after.ramparts, after.towers, after.distance)
                    }
                    None => (t.kind, t.ramparts, t.towers, t.distance),
                });
                let e = atlas.get(s.target);
                let (kind, ramparts, towers) = match (kind, e) {
                    (Some((k, r, t, _)), _) => (k, r, t),
                    (None, Some(e)) => (
                        match e.controller {
                            IntelController::Foreign { level } => TargetKind::Owned { level },
                            _ => TargetKind::Reserved { until: 0 },
                        },
                        e.ramparts,
                        e.towers,
                    ),
                    (None, None) => return Ok(()),
                };
                let sources = e.map_or(0, RoomIntel::source_count);
                let here = s.seen.first().map_or(s.home, |m| m.pos.room_name());
                let walk = room_distance(here, s.target).saturating_mul(u32::from(ROOM_SIZE));
                let ticks = s
                    .seen
                    .iter()
                    .filter_map(|m| m.ttl)
                    .min()
                    .unwrap_or(0)
                    .saturating_sub(walk);
                let mut fighters = [Fighter {
                    member: Member {
                        pos: Position::from_packed(0),
                        hits: 0,
                        fatigue: 0,
                        parts: &[],
                    },
                    strikes: false,
                    cost: 0,
                }; MAX_MEMBERS];
                let n = squad_fighters(snap, &s.seen, s.target, &mut fighters);
                intel_objectives(kind, ramparts, sources, cfg, objectives_buf);
                // The fight within the blocked safe mode left, from the squad's arrival at its
                // rally (about now plus its walk), and what the landing destroyed out.
                let ticks = match (cover, ranked) {
                    (Some(c), Some(t)) => {
                        let wait = c.lands.saturating_sub(now.saturating_add(walk));
                        let nuked = c.nuked(&t, now.saturating_add(walk), 0, cfg);
                        remove_destroyed(objectives_buf, &nuked.destroyed);
                        // The wait at the rally comes off the life left.
                        ticks
                            .saturating_sub(wait)
                            .min(nuked.cap.unwrap_or(u32::MAX))
                    }
                    _ => ticks,
                };
                let tower_list = [AT_HAND; MAX_TOWERS];
                let battle = Battle {
                    squad: fighters.get(..n).unwrap_or(&[]),
                    towers: tower_list.get(..usize::from(towers)).unwrap_or(&tower_list),
                    foe_fire: 0,
                    foe_repair: 0,
                    objectives: objectives_buf,
                    ticks,
                };
                let v = judge(&battle, cfg);
                s.verdict = Some(v);
                s.judged_at = Some(now);
                s.pending = false;
                events.push(SortieEvent::Judged {
                    home: s.home,
                    target: s.target,
                    verdict: v,
                });
            }
            Phase::Breach | Phase::Clear => {
                let due = s
                    .judged_at
                    .is_none_or(|at| now >= at.saturating_add(cfg.judge_ticks.max(1)));
                // A battle comes only from a whole read: a partial one holds the towers and the
                // struck structure alone, and would undercount the payoff (the hot-path review).
                let whole = snap
                    .rooms
                    .row_of(s.target)
                    .and_then(|row| snap.rooms.sortie_reads().get(row))
                    .is_some_and(|r| r.read && r.whole);
                if s.judging.is_none() && (due || s.judge_now) && whole {
                    // A fresh battle from this tick's read.
                    room_buildings(snap, s.target, buildings);
                    let from = s
                        .seen
                        .first()
                        .map(|m| Tile::of(m.pos))
                        .or_else(|| Tile::new(ROOM_SIZE / 2, ROOM_SIZE / 2))
                        .ok_or(Fault::new("no room center", unit))?;
                    objectives(buildings, from, order);
                    room_foes(snap, s.target, foes);
                    let strike = s
                        .strike
                        .and_then(|(h, _)| buildings.iter().position(|b| b.handle == h));
                    let mut members: Vec<(SquadMember<'_>, u64)> = Vec::with_capacity(MAX_MEMBERS);
                    for m in s.seen.iter().filter(|m| !m.spawning) {
                        let parts = body_of(snap, m.row);
                        let hits_max = u32::try_from(parts.len())
                            .unwrap_or(u32::MAX)
                            .saturating_mul(rustedscreep_consts::extra::BODYPART_HITS);
                        members.push((
                            SquadMember {
                                member: Member {
                                    pos: m.pos,
                                    hits: m.hits.unwrap_or(hits_max),
                                    fatigue: m.fatigue,
                                    parts,
                                },
                                attacker: m.attacker,
                            },
                            member_cost(parts),
                        ));
                    }
                    let ticks = s.seen.iter().filter_map(|m| m.ttl).min().unwrap_or(0);
                    // A reserved room's containers carry their source's yield (the audit's M2).
                    let reserved = snap
                        .rooms
                        .row_of(s.target)
                        .and_then(|row| snap.rooms.controllers().get(row))
                        .is_some_and(|c| !matches!(c, IntelController::Foreign { .. }));
                    s.battle
                        .fill(&members, buildings, strike, order, foes, ticks, reserved);
                    let mut j = Judging::default();
                    s.battle.with(|b| j.start(b, cfg));
                    s.judging = Some(j);
                    s.judge_now = false;
                }
                if let Some(j) = s.judging.as_mut() {
                    commit.heavy();
                    let done = s.battle.with(|b| j.step(b, cfg, cfg.judge_plays.max(1)));
                    if let Some(v) = done {
                        s.verdict = Some(v);
                        s.judged_at = Some(now);
                        s.judging = None;
                        events.push(SortieEvent::Judged {
                            home: s.home,
                            target: s.target,
                            verdict: v,
                        });
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// A breaker's judgment before it goes in (P11.5, ADR-065): ADR-061's bound from the atlas
    /// ([`Intel`], as at its launch) for its body as it is now, its life left, and its walk from
    /// the room it stands in ([`holds_now`]). It runs on entering the approach (the boost phase
    /// took ticks off its life), after a rebuild outside the room (the user's "Rebuild, finish,
    /// leave": it plans again with its body as it is), after a death, and every
    /// `offense.judge_ticks` while it walks. A failure ends the approach (`Facts::leave`). In the
    /// room, its survival rules judge it each tick ([`Self::work`]).
    #[allow(clippy::too_many_arguments)]
    fn judge_breaker(
        &mut self,
        i: usize,
        snap: &Snapshot,
        atlas: &Atlas,
        targets: &Targets,
        cfg: &OffenseConfig,
        bcfg: &BreakerConfig,
    ) {
        let now = self.time;
        let Some(s) = self.list.get_mut(i) else {
            return;
        };
        let due = s.judge_now
            || s.pending
            || s.judged_at
                .is_none_or(|at| now >= at.saturating_add(cfg.judge_ticks.max(1)));
        if s.phase != Phase::Approach || !due {
            return;
        }
        let Some(m) = s.seen.iter().find(|m| !m.spawning).copied() else {
            return;
        };
        let parts = body_of(snap, m.row);
        let Some(ttl) = m.ttl.filter(|_| !parts.is_empty()) else {
            return;
        };
        let ranked = targets.list().iter().find(|t| t.room == s.target);
        let (kind, ramparts, towers) = match (ranked, atlas.get(s.target)) {
            (Some(t), _) => (t.kind, t.ramparts, t.towers),
            (None, Some(e)) => (
                match e.controller {
                    IntelController::Foreign { level } => TargetKind::Owned { level },
                    _ => TargetKind::Reserved { until: 0 },
                },
                e.ramparts,
                e.towers,
            ),
            (None, None) => return,
        };
        let distance = room_distance(m.pos.room_name(), s.target);
        let intel = Intel::new(towers, kind, ramparts, distance, cfg, bcfg);
        // Only the towers, the approach, the objective and the route weigh in `holds_now`.
        let none: Stock = [0; crate::snapshot::LAB_RESOURCES.len()];
        let input = intel.input(0, 0, &none, 0);
        let hits_max = u32::try_from(parts.len())
            .unwrap_or(u32::MAX)
            .saturating_mul(rustedscreep_consts::extra::BODYPART_HITS);
        let (me, dismantle) =
            Breaker::of_body(parts, m.hits.unwrap_or(hits_max).min(hits_max), ttl);
        let held = holds_now(&input, &me, dismantle, cfg);
        if let Some(b) = s.breaker.as_deref_mut() {
            b.ready = Some(held);
        }
        s.judged_at = Some(now);
        s.pending = false;
        s.judge_now = false;
    }

    /// The target rooms the next snapshot reads (module docs, step 5): each a member of a sortie
    /// stands in, with whether the read is whole (every `offense.read_ticks`, and on the tick
    /// after the strike target fell or the read began). A breaker's room (P11.5, ADR-065) is read
    /// from the tick it walks past its rally, so its first tick in the room (an edge tile) has a
    /// whole read to plan from, and in it whole while its breach or a fresh start asks
    /// (`Breach::wants_whole`); a read that is not whole leaves its towers out
    /// ([`Self::towerless`]: its survival rules keep the towers of the last whole read) and holds
    /// by id what its breach and rules name ([`Self::read_ids`]). A squad's read that is not whole
    /// holds its struck structure by id.
    pub fn reads(&mut self, cfg: &OffenseConfig) -> &[(RoomName, bool)] {
        let next = self.time.saturating_add(1);
        self.reads.clear();
        self.read_ids.clear();
        self.towerless.clear();
        for s in &self.list {
            let last = self
                .whole_read_at
                .iter()
                .find(|(r, _)| *r == s.target)
                .map(|&(_, t)| t);
            let due = last.is_none_or(|t| next >= t.saturating_add(cfg.read_ticks.max(1)));
            let inside = s.seen.iter().any(|m| m.pos.room_name() == s.target);
            if let Some(b) = s.breaker.as_deref() {
                let near = s
                    .seen
                    .iter()
                    .any(|m| room_distance(m.pos.room_name(), s.target) <= 1);
                // P11.6 (ADR-066): after a leave its rules decided on a tick it struck, one read
                // of what it struck, by id, settles that strike (`settle_leave`).
                let pending = (s.phase == Phase::Leave)
                    .then(|| b.fight.as_ref().and_then(Fight::pending))
                    .flatten()
                    .filter(|k| b.ids.iter().any(|(x, _)| x == k));
                let reads = match s.phase {
                    Phase::Approach => (s.going_in || inside) && near,
                    Phase::Breach | Phase::Clear => near,
                    Phase::Leave => inside && pending.is_some(),
                    _ => false,
                };
                if !reads {
                    continue;
                }
                // Whole while it approaches: the room is visible, so read, only once it stands
                // there, and it goes in on a whole read (`facts_of`). In a fight, a breaker moved
                // back across its entry edge (V151) is not read whole on each return: its breach
                // and rules follow the room by id (the hot-path review).
                let whole = s.phase != Phase::Leave
                    && (s.phase == Phase::Approach
                        || b.survival.is_none()
                        || b.breach.wants_whole()
                        || due);
                self.reads.push((s.target, whole));
                if !whole {
                    self.towerless.push(s.target);
                    let breach = &b.breach;
                    self.read_ids.extend(
                        b.ids
                            .iter()
                            .filter(|(k, _)| match pending {
                                Some(p) => *k == p,
                                None => to_read(breach).any(|x| x == *k),
                            })
                            .map(|&(_, key)| (s.target, key)),
                    );
                }
                continue;
            }
            // Leave reads nothing (the hot-path review): nothing it decides needs the room.
            if s.phase == Phase::Leave || !inside {
                continue;
            }
            // Forming in Approach: the controller and the towers only.
            let whole = s.phase.fights() && (s.strike.is_none() || due);
            self.reads.push((s.target, whole));
            // A read that is not whole holds the struck structure by its id.
            if !whole
                && s.strike.is_some()
                && let Some(key) = s.strike_key
            {
                self.read_ids.push((s.target, key));
            }
        }
        for &(room, whole) in &self.reads {
            if whole {
                match self.whole_read_at.iter_mut().find(|(r, _)| *r == room) {
                    Some(entry) => entry.1 = next,
                    None => self.whole_read_at.push((room, next)),
                }
            }
        }
        let list = &self.list;
        self.whole_read_at
            .retain(|(r, _)| list.iter().any(|s| s.target == *r));
        &self.reads
    }

    /// The structures the next snapshot reads by id in a target room on a read that is not whole
    /// ([`Self::reads`]): room, id. A breaker's breach and rules name theirs (P11.5, ADR-065); a
    /// squad's is its struck structure, by the id it was chosen with (so a lapsed handle does not
    /// leave it unread).
    pub fn read_ids(&self) -> &[(RoomName, ObjectKey)] {
        &self.read_ids
    }

    /// The breakers' target rooms whose next read, not whole, leaves the towers out
    /// ([`Self::reads`]).
    pub fn towerless(&self) -> &[RoomName] {
        &self.towerless
    }

    /// The act step's result for boost order `index`: an OK call re-reads the member's body.
    /// Returns the creep's row to forget its body, when it was OK.
    pub fn boost_done(&self, index: usize, ok: bool) -> Option<usize> {
        let o = self.boost_orders.get(index)?;
        ok.then_some(o.creep_row as usize)
    }

    /// The act step's result for recycle order `index`.
    pub fn recycled(&mut self, index: usize, ok: bool) {
        if !ok {
            return;
        }
        let Some(o) = self.recycle_orders.get(index).copied() else {
            return;
        };
        if let Some(s) = self
            .list
            .iter_mut()
            .find(|s| s.known.iter().any(|k| k.handle == o.creep))
        {
            s.record.recycled = s.record.recycled.saturating_add(1);
            s.recycled.push(o.creep);
        }
    }

    /// The act step's result for fetch order `index`: an OK send is not sent again this phase.
    pub fn fetched(&mut self, index: usize, ok: bool) {
        if !ok {
            return;
        }
        let Some(o) = self.fetch_orders.get(index).copied() else {
            return;
        };
        if let Some(s) = self
            .list
            .iter_mut()
            .find(|s| s.home == o.to && s.phase == Phase::Boost)
        {
            s.fetched.push((o.from, o.compound));
        }
    }
}

/// Enters phase `to` at `now`.
fn enter(s: &mut Sortie, to: Phase, now: u32) {
    s.phase = to;
    s.since = now;
    if to == Phase::Boost {
        s.fetched.clear();
        s.loads.clear();
    }
    if to == Phase::Approach {
        s.judge_now = true;
        s.going_in = false;
        // Judged again for its body and life after the boosts (`Sorties::judge`): until then it
        // does not go in (the combat-math audit: `judge` is Optional, so under a low bucket the
        // launch's verdict would have let it in).
        if let Some(b) = s.breaker.as_deref_mut() {
            b.ready = None;
        }
    }
    if to.fights() {
        s.judge_now = true;
    }
    // A breaker leaves along the way its survival rules priced (ADR-064's `way_out`), whatever
    // ended its fight; with no trail (it never entered, or a rebuild in the room), its way home.
    if to == Phase::Leave
        && let Some(b) = s.breaker.as_deref_mut()
    {
        b.out.clear();
        b.out_from = None;
        b.out_stuck = 0;
        if let Some(way) = b.survival.as_ref().and_then(Survival::way_out) {
            b.out.extend(way);
        }
    }
}

/// The atlas's verdict on plan `p` against target `t` (ADR-057).
fn atlas_verdict(
    p: &SquadPlan,
    t: &Target,
    atlas: &Atlas,
    nuked: Option<Nuked>,
    cfg: &OffenseConfig,
    objectives_buf: &mut Vec<super::sim::Objective>,
) -> Verdict {
    let squad = PlanSquad::new(p);
    let mut fighters = Vec::new();
    squad.fighters(t.room, &mut fighters);
    let sources = atlas.get(t.room).map_or(0, RoomIntel::source_count);
    intel_objectives(t.kind, t.ramparts, sources, cfg, objectives_buf);
    let n = nuked.unwrap_or_default();
    remove_destroyed(objectives_buf, &n.destroyed);
    let towers = [AT_HAND; MAX_TOWERS];
    let battle = Battle {
        squad: &fighters,
        towers: towers.get(..usize::from(t.towers)).unwrap_or(&towers),
        foe_fire: 0,
        foe_repair: 0,
        objectives: objectives_buf,
        ticks: intel_ticks(p, t.distance)
            .saturating_sub(n.wait)
            .min(n.cap.unwrap_or(u32::MAX)),
    };
    judge(&battle, cfg)
}

/// The room's structures from the snapshot's objects (another player's, walls, containers).
pub(crate) fn room_buildings(snap: &Snapshot, room: RoomName, out: &mut Vec<Building>) {
    out.clear();
    out.extend((0..snap.objects.len()).filter_map(|i| building_of(snap, i, room)));
}

/// What a sortie could strike in `room` (ADR-054 amendment 2): the objectives ([`objectives`],
/// [`Building::objective`]) among its structures in the snapshot. Only a whole read of the room
/// holds every structure's hits, so only such a read's count is the room's. Capped at `u8::MAX`.
/// Unit: structures.
pub(crate) fn strike_count(snap: &Snapshot, room: RoomName) -> u8 {
    let n = (0..snap.objects.len())
        .filter_map(|i| building_of(snap, i, room))
        .filter(Building::objective)
        .count();
    u8::try_from(n).unwrap_or(u8::MAX)
}

/// Object row `i` as a structure of `room` ([`room_buildings`]); `None` for an object of
/// another kind or room. The room is checked before the other columns are read (the hot-path
/// review).
fn building_of(snap: &Snapshot, i: usize, room: RoomName) -> Option<Building> {
    let o = &snap.objects;
    let kind = *o.kinds().get(i)?;
    if !matches!(
        kind,
        ObjectKind::Hostile(_) | ObjectKind::Wall | ObjectKind::Container
    ) {
        return None;
    }
    let pos = *o.positions().get(i)?;
    if pos.room_name() != room {
        return None;
    }
    let handle = *o.handles().get(i)?;
    let hits = o.hits().get(i).copied().unwrap_or(0);
    let total = o.totals().get(i).copied().unwrap_or(0);
    let amount = o.amounts().get(i).copied().unwrap_or(0);
    let tile = Tile::of(pos);
    let b = match kind {
        ObjectKind::Hostile(k) => Building {
            handle,
            kind: k,
            tile,
            hits,
            hits_max: total.max(hits),
            energy: amount,
        },
        ObjectKind::Wall => Building {
            handle,
            kind: StructureType::Wall,
            tile,
            hits,
            hits_max: total.max(hits),
            energy: 0,
        },
        ObjectKind::Container => Building::of_container(handle, tile, hits),
        _ => return None,
    };
    Some(b)
}

/// The hostile creeps in `room` whose bodies the snapshot holds.
fn room_foes(snap: &Snapshot, room: RoomName, out: &mut Vec<Foe>) {
    out.clear();
    let c = &snap.creeps;
    for (row, (&pos, &mine)) in c.positions().iter().zip(c.my()).enumerate() {
        if mine || pos.room_name() != room {
            continue;
        }
        let Some(body) = c.body(row) else { continue };
        let hits = c.hits().get(row).copied().unwrap_or(0);
        out.push(Foe::of(Tile::of(pos), body.parts(), hits));
    }
}

/// A sortie's facts this tick (module docs of [`super::sortie`]).
#[allow(clippy::too_many_arguments)]
fn facts_of(
    s: &mut Sortie,
    snap: &Snapshot,
    budget: &OffenseBudget,
    atlas: &Atlas,
    allies: &Allies,
    labs: &Labs,
    fetches: &mut Vec<super::boosts::Fetch>,
    now: u32,
    cfg: &OffenseConfig,
) -> Facts {
    let mut f = Facts {
        off: !cfg.enabled,
        alive: s.members_alive(),
        out: u32::try_from(s.seen.iter().filter(|m| !m.spawning).count()).unwrap_or(0),
        wanted: s.wanted,
        died: s.died,
        threat: budget.home(s.home).is_some_and(|h| h.threat()),
        boosts: plan_loads(s).next().is_some(),
        ..Facts::default()
    };
    // The bar: the room's read while a member stands there, else the atlas.
    let read = snap
        .rooms
        .row_of(s.target)
        .and_then(|row| snap.rooms.sortie_reads().get(row))
        .filter(|r| r.read);
    f.bar = match read {
        Some(r) => match r.holder.and_then(|u| snap.rooms.user_name(u)) {
            None => Some(Bar::Lost),
            Some(name) if allies.spares(name) => Some(Bar::Ally),
            Some(_) if r.safe_mode > 0 => Some(Bar::SafeMode),
            Some(_) => None,
        },
        None => atlas_bar(atlas.get(s.target), atlas, allies, now),
    };
    if s.phase == Phase::Boost {
        if f.boosts {
            let rooms = labs.rooms();
            if let Some(home) = rooms.iter().find(|r| r.name == s.home)
                && let Some(read) = home.seen
                // A cargo of a type not read keeps the last answer (`boost_stock`).
                && let Some(at_home) = boost_stock(&read.stock, &home.labs, &home.haulers)
            {
                let others: Vec<(RoomName, Stock)> = rooms
                    .iter()
                    .filter(|r| r.name != s.home)
                    .filter_map(|r| {
                        r.seen
                            .filter(|x| x.terminal.is_some())
                            .map(|x| (r.name, x.stock))
                    })
                    .collect();
                // The stock for the parts left to boost (ADR-058 amendment 2).
                s.short = match check_loads(loads_left(s, snap), s.home, &at_home, &others, fetches)
                {
                    StockCheck::Short { compound, missing } => Some((compound, missing)),
                    _ => None,
                };
            }
            f.short = s.short;
            f.boosted = boosted(s, snap);
        } else {
            f.boosted = true;
        }
    }
    if s.phase == Phase::Approach
        && let Some(b) = s.breaker.as_deref()
    {
        // A breaker (P11.5, ADR-065): its judgment before it goes in, and in the room it goes in
        // alone, so it is formed on its first tick there (an edge tile) with a whole read, which
        // must show no armed defender and no power creep (ADR-061's contract). With no whole read
        // there yet, it waits on the edge, which returns it (V151), and its room is read whole on
        // the next tick it stands there (the hot-path review: an unread room passed the check).
        f.no_way = s.abort == Some(Abort::NoWay);
        f.leave = if s.pending {
            None
        } else {
            b.ready.and_then(Result::err)
        };
        let here = s.seen.first().map_or(s.home, |m| m.pos.room_name());
        let walk = room_distance(here, s.target).saturating_mul(u32::from(ROOM_SIZE));
        f.life_short = s
            .seen
            .iter()
            .filter_map(|m| m.ttl)
            .min()
            .is_some_and(|t| t <= walk);
        f.formed = !s.seen.is_empty()
            && s.seen
                .iter()
                .all(|m| !m.spawning && m.pos.room_name() == s.target)
            && read.is_some_and(|r| r.whole);
        f.defended = f.formed && (read.is_some_and(|r| r.power_creeps) || armed_in(snap, s.target));
        if f.formed {
            f.strike = Some(Strike::Barrier);
        }
    } else if s.phase == Phase::Approach {
        f.no_way = s.abort == Some(Abort::NoWay);
        f.verdict = if s.pending {
            None
        } else {
            s.verdict.and_then(|v| v.abort)
        };
        let here = s.seen.first().map_or(s.home, |m| m.pos.room_name());
        let walk = room_distance(here, s.target).saturating_mul(u32::from(ROOM_SIZE));
        let ttl = s.seen.iter().filter_map(|m| m.ttl).min();
        f.life_short = ttl.is_some_and(|t| t <= walk);
        f.formed = in_formation(s, snap);
        // In the room before it formed, a member whose TOUGH is gone ends it (the audit's M3).
        f.tough = s.seen.iter().filter(|m| !m.spawning).any(|m| {
            m.pos.room_name() == s.target
                && m.hits.is_some_and(|hits| {
                    tough_gone(&Member {
                        pos: m.pos,
                        hits,
                        fatigue: 0,
                        parts: body_of(snap, m.row),
                    })
                })
        });
        if f.formed {
            f.strike = Some(Strike::Objective);
        }
    }
    if s.phase.fights()
        && let Some(b) = s.breaker.as_deref()
    {
        // A breaker: its survival rules leave from its work (ADR-064); here only what ends the
        // fight with no rule: every economy structure gone, or no way to any.
        f.no_way = b.breach.state() == BreachState::NoWay;
        f.strike = (b.breach.state() != BreachState::Done).then_some(Strike::Barrier);
    } else if s.phase.fights() {
        f.no_way = s.no_way;
        f.verdict = s.verdict.and_then(|v| v.abort);
        f.tough = s.seen.iter().filter(|m| !m.spawning).any(|m| {
            let parts = body_of(snap, m.row);
            m.hits.is_some_and(|hits| {
                tough_gone(&Member {
                    pos: m.pos,
                    hits,
                    fatigue: 0,
                    parts,
                })
            })
        });
        // The strike is chosen in the work, after this: with none kept, the room is cleared only
        // when a whole read this tick shows no objective left; otherwise the phase stays.
        let kept = if s.phase == Phase::Breach {
            Strike::Barrier
        } else {
            Strike::Objective
        };
        f.strike = match s.strike {
            Some((_, k)) => Some(k),
            None if read.is_some_and(|r| r.whole) && !has_objective(snap, s.target) => None,
            None => Some(kept),
        };
    }
    let _ = cfg;
    f
}

/// Whether this tick's read of `room` shows an objective (module docs of [`super::sortie`]): one
/// of another player's structures, or a container, that the squad strikes.
fn has_objective(snap: &Snapshot, room: RoomName) -> bool {
    let mut buildings = Vec::new();
    room_buildings(snap, room, &mut buildings);
    buildings.iter().any(Building::objective)
}

/// Whether this tick's read of `room` holds another player's creep with an ATTACK or
/// RANGED_ATTACK part (P11.5, ADR-065): fire a siege breaker's plan does not count. Every part
/// counts, with hits or not, so a damaged defender still counts.
fn armed_in(snap: &Snapshot, room: RoomName) -> bool {
    let c = &snap.creeps;
    c.positions()
        .iter()
        .zip(c.my())
        .enumerate()
        .any(|(row, (pos, &mine))| {
            !mine
                && pos.room_name() == room
                && c.body(row).is_some_and(|b| {
                    b.parts()
                        .iter()
                        .any(|p| matches!(p.part, Part::Attack | Part::RangedAttack))
                })
        })
}

/// Whether every member stands formed in the target room.
fn in_formation(s: &Sortie, snap: &Snapshot) -> bool {
    if s.seen.is_empty()
        || s.seen
            .iter()
            .any(|m| m.spawning || m.pos.room_name() != s.target)
    {
        return false;
    }
    let mut members = [Member {
        pos: Position::from_packed(0),
        hits: 0,
        fatigue: 0,
        parts: &[],
    }; MAX_MEMBERS];
    let mut n = 0;
    for (slot, m) in members.iter_mut().zip(&s.seen) {
        *slot = Member {
            pos: m.pos,
            hits: m.hits.unwrap_or(0),
            fatigue: m.fatigue,
            parts: body_of(snap, m.row),
        };
        n += 1;
    }
    let edge = s.seen.iter().any(|m| Tile::of(m.pos).is_edge());
    !edge && formed(members.get(..n).unwrap_or(&[]))
}

/// Whether every member carries every planned boost on the parts it has of each load's type.
fn boosted(s: &Sortie, snap: &Snapshot) -> bool {
    if plan_loads(s).next().is_none() {
        return true;
    }
    s.seen.iter().all(|m| {
        if m.spawning {
            return false;
        }
        let Some(body) = snap.creeps.body(m.row) else {
            return false;
        };
        plan_loads(s).all(|load| {
            body.parts()
                .iter()
                .filter(|b| b.part == load.part)
                .all(|b| b.boost == Some(load.compound))
        })
    })
}

/// The members a staging sortie still lacks, requested this tick (attackers first).
fn request_members(s: &mut Sortie, spawner: &mut Spawner) {
    // P11.5 (ADR-065): a breaker's sortie sends its one breaker.
    if let Some(p) = s.breaker.as_ref().and_then(|b| b.plan) {
        let left = s.grant.as_ref().map_or(0, Grant::left);
        if s.seen.is_empty() && u64::from(p.body.cost()) <= left {
            let _ = spawner.request(SpawnRequest {
                home: s.home,
                role: Role::Breaker,
                remote: Some(s.target),
                body: BodySpec::Exact(p.body),
                budget: EnergyBudget::Capacity,
                priority: super::PRIORITY_OFFENSE,
            });
        }
        return;
    }
    let Some(p) = s.plan else { return };
    let attackers = u32::try_from(s.seen.iter().filter(|m| m.attacker).count()).unwrap_or(0);
    let healers = u32::try_from(s.seen.len())
        .unwrap_or(0)
        .saturating_sub(attackers);
    let left = s.grant.as_ref().map_or(0, Grant::left);
    let mut ask = |role: Role, body: crate::spawning::Body| {
        if u64::from(body.cost()) > left {
            return;
        }
        let _ = spawner.request(SpawnRequest {
            home: s.home,
            role,
            remote: Some(s.target),
            body: BodySpec::Exact(body),
            budget: EnergyBudget::Capacity,
            priority: super::PRIORITY_OFFENSE,
        });
    };
    if attackers < p.shape.attackers() {
        ask(Role::Attacker, p.attacker);
    } else if healers < p.shape.healers() {
        ask(Role::Healer, p.healer);
    }
}

/// The boost phase's lab loads (ADR-056's `assign_labs`), fixed on the first tick they can be.
fn boost_loads(s: &mut Sortie, labs: &Labs, scratch: &mut Vec<LabLoad>) {
    if plan_loads(s).next().is_none() {
        return;
    }
    let Some(home) = labs.rooms().iter().find(|r| r.name == s.home) else {
        return;
    };
    let stands = |h: StructureHandle| home.labs.iter().any(|l| l.handle == h);
    if !s.loads.is_empty() && s.loads.iter().all(|(h, _)| stands(*h)) {
        return;
    }
    s.loads.clear();
    if assign_labs(plan_loads(s), &home.labs, scratch) {
        for l in scratch.iter() {
            if let Some(lab) = home.labs.get(l.lab) {
                s.loads.push((lab.handle, l.load));
            }
        }
    }
}

/// The haulers' bank for the boosts' energy: the energy the boosting labs still take for the parts
/// left to boost ([`load_left`]), beyond what the home's terminal holds
/// (`economy::Hauling::set_banks`).
fn boost_bank(
    s: &Sortie,
    labs: &Labs,
    snap: &Snapshot,
) -> Option<(RoomName, StructureHandle, Position, u32)> {
    let home = labs.rooms().iter().find(|r| r.name == s.home)?;
    let terminal = home.seen?.terminal?;
    let need: u32 = s
        .loads
        .iter()
        .map(|(h, load)| {
            let have = home
                .labs
                .iter()
                .find(|l| l.handle == *h)
                .map_or(0, |l| l.energy);
            load_left(*load, s.seen.iter().map(|m| body_of(snap, m.row)))
                .energy
                .saturating_sub(have)
        })
        .sum();
    let want = need.saturating_sub(terminal.energy).min(terminal.free);
    (want > 0).then_some((s.home, terminal.handle, terminal.at, want))
}

/// The boost phase's work (module docs): the fetches from the other terminals, then each member's
/// walk to the next lab it needs and that lab's `boostCreep` once it holds the member's share.
#[allow(clippy::too_many_arguments)]
fn boost_work(
    s: &mut Sortie,
    snap: &Snapshot,
    movement: &mut Movement,
    labs: &Labs,
    orders: &mut Vec<BoostOrder>,
    fetch_orders: &mut Vec<FetchOrder>,
    tier: Tier,
    mcfg: &MovementConfig,
    commit: &mut Commit,
) {
    let rooms = labs.rooms();
    // The fetches (ADR-056's "Any terminal"): each once a phase.
    if plan_loads(s).next().is_some() {
        let home = rooms.iter().find(|r| r.name == s.home);
        if let Some(home) = home
            && let Some(read) = home.seen
            // No fetch while a cargo's type is not read (`boost_stock`).
            && let Some(at_home) = boost_stock(&read.stock, &home.labs, &home.haulers)
        {
            let others: Vec<(RoomName, Stock)> = rooms
                .iter()
                .filter(|r| r.name != s.home)
                .filter_map(|r| {
                    r.seen
                        .filter(|x| x.terminal.is_some())
                        .map(|x| (r.name, x.stock))
                })
                .collect();
            let mut fetches = Vec::new();
            if check_loads(loads_left(s, snap), s.home, &at_home, &others, &mut fetches)
                == StockCheck::Fetch
            {
                for f in fetches {
                    if s.fetched.contains(&(f.from, f.compound)) {
                        continue;
                    }
                    let Some(t) = rooms
                        .iter()
                        .find(|r| r.name == f.from)
                        .and_then(|r| r.seen)
                        .and_then(|x| x.terminal)
                    else {
                        continue;
                    };
                    let Some(row) = snap.structures.row_of(t.handle) else {
                        continue;
                    };
                    commit.intents(1);
                    fetch_orders.push(FetchOrder {
                        terminal: t.handle,
                        terminal_row: u32::try_from(row).unwrap_or(u32::MAX),
                        from: f.from,
                        to: s.home,
                        compound: f.compound,
                        amount: f.amount,
                    });
                }
            }
        }
    }
    let home: Option<&LabRoom> = rooms.iter().find(|r| r.name == s.home);
    let mut used: Vec<StructureHandle> = Vec::new();
    for m in s.seen.iter().filter(|m| !m.spawning) {
        let Some(body) = snap.creeps.body(m.row) else {
            movement.give_way(snap, m.handle, None);
            continue;
        };
        // The first load this member still needs.
        let need = s.loads.iter().find(|(_, load)| {
            body.parts()
                .iter()
                .any(|b| b.part == load.part && b.boost.is_none())
        });
        let Some(&(lab, load)) = need else {
            movement.give_way(snap, m.handle, None);
            continue;
        };
        let Some(state) = home.and_then(|h| h.labs.iter().find(|l| l.handle == lab)) else {
            continue;
        };
        let near = state.at.room_name() == m.pos.room_name()
            && Tile::of(state.at).range(Tile::of(m.pos)) <= 1;
        if !near {
            let _ = movement.request(
                snap,
                m.handle,
                MoveTo {
                    target: state.at,
                    range: 1,
                    priority: MOVE_PRIORITY,
                    tier,
                },
                mcfg,
                commit,
            );
            continue;
        }
        let parts = u32::try_from(
            body.parts()
                .iter()
                .filter(|b| b.part == load.part && b.boost.is_none())
                .count(),
        )
        .unwrap_or(u32::MAX);
        let ready = state.kind == Some(load.compound)
            && state.amount >= parts.saturating_mul(rustedscreep_consts::LAB_BOOST_MINERAL)
            && state.energy >= parts.saturating_mul(rustedscreep_consts::LAB_BOOST_ENERGY);
        movement.give_way(snap, m.handle, Some((state.at, 1)));
        if ready && !used.contains(&lab) {
            used.push(lab);
            commit.intents(1);
            orders.push(BoostOrder {
                lab,
                lab_row: state.row,
                creep: m.handle,
                creep_row: u32::try_from(m.row).unwrap_or(u32::MAX),
            });
        }
    }
}

/// The approach's work (module docs): to the rally, together through it once all stand there,
/// then form inside the target room. Healers heal the squad on the way.
#[allow(clippy::too_many_arguments)]
fn approach_work(
    s: &mut Sortie,
    snap: &Snapshot,
    movement: &mut Movement,
    buffer: &mut IntentBuffer,
    tier: Tier,
    hold: bool,
    cfg: &OffenseConfig,
    mcfg: &MovementConfig,
    commit: &mut Commit,
) {
    if s.pending {
        for m in s.seen.iter().filter(|m| !m.spawning) {
            movement.give_way(snap, m.handle, None);
        }
        return;
    }
    walk_heals(s, snap, buffer, commit);
    let (Some(rally), Some(landing)) = (s.rally, s.landing) else {
        return;
    };
    let range = u8::try_from(cfg.rally_range).unwrap_or(u8::MAX);
    let rallied = s.seen.iter().all(|m| {
        !m.spawning
            && (m.pos.room_name() == s.target
                || (m.pos.room_name() == rally.room_name()
                    && Tile::of(m.pos).range(Tile::of(rally)) <= range))
    });
    // P10.7 (ADR-059): a nuke that lands in the target kills every creep there, the squad's
    // too, so it waits at the rally until the landing.
    // A siege breaker goes in only once judged ready since it entered the approach (P11.5,
    // ADR-065): its body and life after the boosts.
    let ready = s
        .breaker
        .as_deref()
        .is_none_or(|b| matches!(b.ready, Some(Ok(()))));
    if hold {
        s.going_in = false;
    } else if rallied && ready {
        s.going_in = true;
    }
    let inside = s.seen.iter().all(|m| m.pos.room_name() == s.target);
    // Held while inside (a cover seen late): out to the rally rather than forming there.
    if inside && !hold && s.seen.iter().all(|m| !Tile::of(m.pos).is_edge()) {
        regroup(s, snap, movement, tier, mcfg, commit);
        return;
    }
    for m in s.seen.iter().filter(|m| !m.spawning) {
        let (goal, r) = if s.going_in {
            (landing, 2)
        } else {
            (rally, range)
        };
        let _ = movement.request(
            snap,
            m.handle,
            MoveTo {
                target: goal,
                range: r,
                priority: MOVE_PRIORITY,
                tier,
            },
            mcfg,
            commit,
        );
    }
}

/// Members walk to a formation again (module docs): a quad's (or three's) members to the block
/// `quad_regroup` finds, a duo's healer next to its attacker.
fn regroup(
    s: &Sortie,
    snap: &Snapshot,
    movement: &mut Movement,
    tier: Tier,
    mcfg: &MovementConfig,
    commit: &mut Commit,
) {
    let mut members = [Member {
        pos: Position::from_packed(0),
        hits: 0,
        fatigue: 0,
        parts: &[],
    }; MAX_MEMBERS];
    let mut n = 0;
    for (slot, m) in members.iter_mut().zip(&s.seen) {
        *slot = Member {
            pos: m.pos,
            hits: m.hits.unwrap_or(0),
            fatigue: m.fatigue,
            parts: body_of(snap, m.row),
        };
        n += 1;
    }
    let members = members.get(..n).unwrap_or(&[]);
    if formed(members) {
        for m in &s.seen {
            movement.pin(snap, m.handle);
        }
        return;
    }
    if n >= 3 {
        let room = s.target;
        let taken = |t: Tile| {
            snap.creeps
                .positions()
                .iter()
                .zip(snap.creeps.my())
                .any(|(p, &mine)| !mine && p.room_name() == room && Tile::of(*p) == t)
        };
        let tiles = movement
            .room_grid(room, mcfg, commit)
            .and_then(|(g, _)| quad_regroup(members, 0, g, taken));
        let mut go = |m: &Seen, to: Position, range: u8, commit: &mut Commit| {
            let _ = movement.request(
                snap,
                m.handle,
                MoveTo {
                    target: to,
                    range,
                    priority: MOVE_PRIORITY,
                    tier,
                },
                mcfg,
                commit,
            );
        };
        match tiles {
            Some(tiles) => {
                for (m, t) in s.seen.iter().zip(tiles) {
                    if let Some(to) = t.and_then(|t| tile_pos(t, room)) {
                        go(m, to, 0, commit);
                    }
                }
            }
            None => {
                // No block near the lead: all close on it.
                if let Some(lead) = s.seen.first() {
                    for m in s.seen.iter().skip(1) {
                        go(m, lead.pos, 1, commit);
                    }
                }
            }
        }
    } else if let (Some(a), Some(b)) = (s.seen.first(), s.seen.get(1)) {
        movement.pin(snap, a.handle);
        let _ = movement.request(
            snap,
            b.handle,
            MoveTo {
                target: a.pos,
                range: 1,
                priority: MOVE_PRIORITY,
                tier,
            },
            mcfg,
            commit,
        );
    }
}

/// While walking, each healer heals the member with the most loss in reach (`heal` next to it,
/// `rangedHeal` within 3), itself first on a tie.
fn walk_heals(s: &Sortie, snap: &Snapshot, buffer: &mut IntentBuffer, commit: &mut Commit) {
    // A breaker has no HEAL part, and a `heal` would block its `dismantle` (V44 to V46).
    if s.breaker.is_some() {
        return;
    }
    let hurt: Vec<(CreepHandle, Position, u32)> = s
        .seen
        .iter()
        .filter(|m| !m.spawning)
        .filter_map(|m| {
            let max = u32::try_from(body_of(snap, m.row).len())
                .unwrap_or(0)
                .saturating_mul(rustedscreep_consts::extra::BODYPART_HITS);
            let hits = m.hits?;
            (hits < max).then_some((m.handle, m.pos, max - hits))
        })
        .collect();
    if hurt.is_empty() {
        return;
    }
    for h in s.seen.iter().filter(|m| !m.attacker && !m.spawning) {
        let best = hurt
            .iter()
            .filter(|(_, p, _)| p.room_name() == h.pos.room_name())
            .map(|&(c, p, loss)| (c, Tile::of(p).range(Tile::of(h.pos)), loss))
            .filter(|&(_, r, _)| r <= 3)
            .max_by_key(|&(c, r, loss)| (loss, c == h.handle, core::cmp::Reverse(r)));
        if let Some((target, r, _)) = best {
            let intent = if r <= 1 {
                CreepIntent::Heal { target }
            } else {
                CreepIntent::RangedHeal { target }
            };
            let _ = buffer.push(snap, h.handle, intent, commit);
        }
    }
}

/// The fight's work (module docs of [`super::sortie`]): the strike target, the squad's orders,
/// and their intents and moves. Records what fell. Whatever stops the strike (no member in the
/// room yet, no grid, no strike before the next whole read), the healers still heal
/// ([`walk_heals`]): a Critical fight never stops its heals (ADR-058).
#[allow(clippy::too_many_arguments)]
fn fight_work(
    s: &mut Sortie,
    snap: &Snapshot,
    movement: &mut Movement,
    buffer: &mut IntentBuffer,
    events: &mut Vec<SortieEvent>,
    buildings: &mut Vec<Building>,
    order: &mut Vec<usize>,
    foes: &mut Vec<Foe>,
    foe_tiles: &mut Vec<(Tile, crate::defense::Power)>,
    towers: &mut Vec<(Tile, u32)>,
    scratch: &mut StrikeScratch,
    grid: &mut crate::movement::CostGrid,
    field_key: &mut Option<(RoomName, u32, Tile, bool, usize)>,
    trusted: bool,
    cfg: &OffenseConfig,
    mcfg: &MovementConfig,
    commit: &mut Commit,
) -> Result<(), Fault> {
    let room = s.target;
    // The room's terrain and scans are read for rooms creeps move in; ask for them, since a squad
    // that only heals and holds makes no request.
    movement.want(room);
    let read = snap
        .rooms
        .row_of(room)
        .and_then(|row| snap.rooms.sortie_reads().get(row).copied())
        .unwrap_or_default();
    room_buildings(snap, room, buildings);
    // A struck structure gone since the last tick fell (a partial read reads it by id).
    if let Some((h, kind)) = s.strike
        && read.read
        && !buildings.iter().any(|b| b.handle == h)
    {
        match kind {
            Strike::Objective => s.record.destroyed = s.record.destroyed.saturating_add(1),
            // Its tile is open now, though the room's grid blocks it until the next rescan.
            Strike::Barrier => {
                if let Some((t, _)) = s.strike_at
                    && !s.opened.contains(&t)
                {
                    s.opened.push(t);
                }
                movement.invalidate(room);
            }
        }
        if let Some((at, kind)) = s.strike_at {
            events.push(SortieEvent::Fell {
                home: s.home,
                target: s.target,
                kind,
                at,
            });
        }
        s.strike = None;
        s.strike_at = None;
        s.strike_key = None;
        s.judge_now = true;
    }
    let mut members = [SquadMember {
        member: Member {
            pos: Position::from_packed(0),
            hits: 0,
            fatigue: 0,
            parts: &[],
        },
        attacker: false,
    }; MAX_MEMBERS];
    let mut n = 0;
    for (slot, m) in members
        .iter_mut()
        .zip(s.seen.iter().filter(|m| !m.spawning))
    {
        let parts = body_of(snap, m.row);
        let max = u32::try_from(parts.len())
            .unwrap_or(0)
            .saturating_mul(rustedscreep_consts::extra::BODYPART_HITS);
        *slot = SquadMember {
            member: Member {
                pos: m.pos,
                hits: m.hits.unwrap_or(max),
                fatigue: m.fatigue,
                parts,
            },
            attacker: m.attacker,
        };
        n += 1;
    }
    let members = members.get(..n).unwrap_or(&[]);
    let in_room = n > 0
        && members
            .iter()
            .all(|m| m.member.pos.room_name() == room && !Tile::of(m.member.pos).is_edge());
    if !in_room || !read.read {
        // Members outside (a rebuild with the squad split, or a crossing) walk in; those inside off
        // the edge hold for them.
        walk_heals(s, snap, buffer, commit);
        for m in s.seen.iter().filter(|m| !m.spawning) {
            let inside = m.pos.room_name() == room && !Tile::of(m.pos).is_edge();
            match s.landing {
                Some(l) if !inside => {
                    let _ = movement.request(
                        snap,
                        m.handle,
                        MoveTo {
                            target: l,
                            range: 2,
                            priority: MOVE_PRIORITY,
                            tier: Tier::Critical,
                        },
                        mcfg,
                        commit,
                    );
                }
                _ => movement.pin(snap, m.handle),
            }
        }
        return Ok(());
    }
    // The way starts at a quad's anchor (its block's top-left tile, as `quad_anchor` gives it,
    // also for three left), or at a duo's attacker (the audit's L3).
    let plain_members: [Member<'_>; MAX_MEMBERS] = {
        let mut out = [Member {
            pos: Position::from_packed(0),
            hits: 0,
            fatigue: 0,
            parts: &[],
        }; MAX_MEMBERS];
        for (o, m) in out.iter_mut().zip(members) {
            *o = m.member;
        }
        out
    };
    let anchor = if n >= 3 {
        super::formation::quad_anchor(plain_members.get(..n).unwrap_or(&[])).map(|(a, _)| a)
    } else {
        members
            .iter()
            .find(|m| m.attacker)
            .or(members.first())
            .map(|m| Tile::of(m.member.pos))
    };
    let Some(anchor) = anchor else {
        // A quad not on one block: regroup before choosing.
        walk_heals(s, snap, buffer, commit);
        regroup(s, snap, movement, Tier::Critical, mcfg, commit);
        return Ok(());
    };
    let attack: u32 = members
        .iter()
        .filter(|m| m.attacker)
        .map(|m| m.member.power().melee_damage())
        .sum();
    let version = match movement.room_grid(room, mcfg, commit) {
        Some((g, v)) => {
            grid.copy_from(g);
            v
        }
        None => {
            walk_heals(s, snap, buffer, commit);
            return Ok(());
        }
    };
    // The barriers broken since the room's last scan are walkable again, unless one stands there
    // again or another obstacle does.
    if !s.opened.is_empty() {
        let p = crate::movement::profile(mcfg);
        let terrain = movement.room_terrain(room);
        for &t in &s.opened {
            let stands = buildings
                .iter()
                .any(|b| b.tile == t && (b.barrier() || b.kind.is_obstacle()));
            let cost = terrain.map(|tg| match tg.kind(t) {
                crate::movement::TerrainKind::Swamp => p.swamp,
                crate::movement::TerrainKind::Plain => p.plain,
                crate::movement::TerrainKind::Wall => crate::movement::BLOCKED,
            });
            if !stands && let Some(c) = cost {
                grid.set_cost(t, c);
            }
        }
    }
    let grid: &crate::movement::CostGrid = grid;
    let quad = n >= 3;
    // The strike is chosen only on a whole read: a partial read holds the towers and the struck
    // structure alone.
    if read.whole {
        let first = members.first().map_or(anchor, |m| Tile::of(m.member.pos));
        objectives(buildings, first, order);
        let plain = crate::movement::profile(mcfg).plain;
        let chosen = choose_strike(
            buildings,
            order,
            grid,
            quad,
            anchor,
            attack.max(1),
            plain,
            scratch,
        );
        // Objectives stand but no way reaches any of those tried: the squad cannot strike (the
        // audit's H2); it leaves on the next tick rather than wait under fire.
        s.no_way = chosen.is_none() && !order.is_empty();
        let was = s.strike.map(|(h, _)| h);
        s.strike = chosen.and_then(|(i, k)| buildings.get(i).map(|b| (b.handle, k)));
        s.strike_at = chosen.and_then(|(i, _)| buildings.get(i).map(|b| (b.tile, b.kind)));
        s.strike_key = s.strike.and_then(|(h, _)| snap.objects.key_of(h));
        if let (Some((h, _)), Some((at, kind))) = (s.strike, s.strike_at)
            && was != Some(h)
        {
            events.push(SortieEvent::Strikes {
                home: s.home,
                target: s.target,
                kind,
                at,
                breaker: false,
            });
        }
        // `choose_strike` used the scratch's field.
        *field_key = None;
        commit.heavy();
    }
    let target = s
        .strike
        .and_then(|(h, _)| buildings.iter().find(|b| b.handle == h).copied());
    let (Some((strike, _)), Some(target)) = (s.strike, target) else {
        walk_heals(s, snap, buffer, commit);
        for m in s.seen.iter().filter(|m| !m.spawning) {
            movement.pin(snap, m.handle);
        }
        return Ok(());
    };
    room_foes(snap, room, foes);
    foe_tiles.clear();
    foe_tiles.extend(foes.iter().map(|f| (f.tile, f.power)));
    armed_towers(buildings, towers);
    if s.last_towers.is_some_and(|t| t != towers.len()) {
        s.judge_now = true;
    }
    s.last_towers = Some(towers.len());
    // The field toward the strike, kept while the grid, the target and the opened tiles stay.
    let key = (room, version, target.tile, quad, s.opened.len());
    if *field_key != Some(key) {
        approach_field(grid, quad, target.tile, scratch);
        *field_key = Some(key);
    }
    let taken = |t: Tile| {
        snap.creeps
            .positions()
            .iter()
            .zip(snap.creeps.my())
            .zip(snap.creeps.handles())
            .any(|((p, &mine), h)| {
                p.room_name() == room
                    && Tile::of(*p) == t
                    && (!mine || !s.seen.iter().any(|m| m.handle == *h))
            })
    };
    let orders = squad_orders(
        members,
        target.tile,
        towers,
        foe_tiles,
        grid,
        scratch,
        taken,
        cfg,
    );
    // No heal is ordered while nothing can hurt the squad and no member carries a loss: it would
    // be a billed no-op.
    let quiet = !buildings.iter().any(|b| b.kind == StructureType::Tower)
        && foe_tiles.is_empty()
        && members.iter().all(|m| m.member.hits >= m.member.hits_max());
    // Heals and strikes.
    for (k, m) in s.seen.iter().filter(|m| !m.spawning).enumerate() {
        if !quiet
            && let Some(Some(h)) = orders.heals.get(k)
            && let Some(t) = s
                .seen
                .iter()
                .filter(|x| !x.spawning)
                .nth(usize::from(h.target))
        {
            let intent = if h.ranged {
                CreepIntent::RangedHeal { target: t.handle }
            } else {
                CreepIntent::Heal { target: t.handle }
            };
            let _ = buffer.push(snap, m.handle, intent, commit);
        }
        if trusted && orders.strikes.get(k).copied().unwrap_or(false) {
            let _ = buffer.push(
                snap,
                m.handle,
                CreepIntent::Attack { target: strike },
                commit,
            );
        }
    }
    // Moves.
    if orders.hold == Some(Hold::Apart) {
        regroup(s, snap, movement, Tier::Critical, mcfg, commit);
        return Ok(());
    }
    for (k, m) in s.seen.iter().filter(|m| !m.spawning).enumerate() {
        match orders.moves.get(k).copied().flatten() {
            Some(d) => {
                if let Some(to) = Tile::of(m.pos).step(d) {
                    let _ = movement.step(
                        snap,
                        m.handle,
                        to,
                        FORMATION_PRIORITY,
                        Tier::Critical,
                        mcfg,
                        commit,
                    );
                }
            }
            None => movement.pin(snap, m.handle),
        }
    }
    Ok(())
}

/// The leave's work (module docs): every member walks to its home's nearest spawn and, next to
/// it, is recycled (one a spawn a tick); healers heal on the way.
#[allow(clippy::too_many_arguments)]
fn leave_work(
    s: &mut Sortie,
    snap: &Snapshot,
    movement: &mut Movement,
    buffer: &mut IntentBuffer,
    orders: &mut Vec<RecycleOrder>,
    tier: Tier,
    mcfg: &MovementConfig,
    commit: &mut Commit,
) {
    walk_heals(s, snap, buffer, commit);
    // A room holds at most 3 spawns (`CONTROLLER_STRUCTURES`), so no allocation.
    let mut spawn_buf: [Option<(StructureHandle, u32, Position)>; 3] = [None; 3];
    let found = snap
        .spawns
        .handles()
        .iter()
        .zip(snap.spawns.rows())
        .filter_map(|(&h, &r)| {
            let p = snap.structures.positions().get(r as usize).copied()?;
            (p.room_name() == s.home).then_some((h, r, p))
        });
    for (slot, f) in spawn_buf.iter_mut().zip(found) {
        *slot = Some(f);
    }
    let spawns = spawn_buf.iter().flatten().copied();
    let Some((_, _, first)) = spawns.clone().next() else {
        return;
    };
    for m in s.seen.iter().filter(|m| !m.spawning) {
        let here = Tile::of(m.pos);
        let next_to = spawns
            .clone()
            .filter(|(_, _, p)| p.room_name() == m.pos.room_name())
            .find(|(_, _, p)| Tile::of(*p).range(here) <= 1);
        if let Some((spawn, spawn_row, _)) = next_to
            && !orders.iter().any(|o| o.spawn == spawn)
        {
            let parts = body_of(snap, m.row);
            orders.push(RecycleOrder {
                spawn,
                spawn_row,
                creep: m.handle,
                creep_row: u32::try_from(m.row).unwrap_or(u32::MAX),
                energy: super::sortie::recycle_energy(parts, m.ttl.unwrap_or(0)),
            });
            commit.intents(1);
            movement.pin(snap, m.handle);
            continue;
        }
        let goal = spawns
            .clone()
            .filter(|(_, _, p)| p.room_name() == m.pos.room_name())
            .min_by_key(|(_, _, p)| Tile::of(*p).range(here))
            .map_or(first, |(_, _, p)| p);
        let _ = movement.request(
            snap,
            m.handle,
            MoveTo {
                target: goal,
                range: 1,
                priority: MOVE_PRIORITY,
                tier,
            },
            mcfg,
            commit,
        );
    }
}

/// A siege breaker's fight (P11.5, ADR-065): ADR-063's breach and ADR-064's survival rules on this
/// tick's read of the target room, then the orders. The `dismantle` goes only while the ally list
/// is trusted (combat.md), and before the rules judge, so they weigh only a strike that was sent.
/// The step goes as a raw `move`, with the creep pinned against the traffic manager: the breach
/// steps onto tiles the room's grid still blocks (a rampart that just fell), which the traffic
/// manager never enters. When the rules say leave, the sortie aborts and the breaker takes its
/// first step out on this tick; its strike, sent already, costs the walk nothing (V48).
///
/// Out of the room in a fight phase, it was moved back across the edge after a tick it could not
/// step off it (V151: a creep that ends a tick on an edge tile is moved to the next room): on that
/// edge it holds, and the edge brings it in again. Elsewhere it walks to the landing. With no read
/// or no grid this tick, it holds.
#[allow(clippy::too_many_arguments)]
fn breaker_fight(
    s: &mut Sortie,
    snap: &Snapshot,
    movement: &mut Movement,
    buffer: &mut IntentBuffer,
    events: &mut Vec<SortieEvent>,
    buildings: &mut Vec<Building>,
    grid: &mut crate::movement::CostGrid,
    scratch: &mut Option<Box<BreachScratch>>,
    trusted: bool,
    now: u32,
    config: &Config,
    mcfg: &MovementConfig,
    commit: &mut Commit,
) {
    let room = s.target;
    movement.want(room);
    let Some(m) = s.seen.iter().find(|m| !m.spawning).copied() else {
        return;
    };
    if m.pos.room_name() != room {
        let at = Tile::of(m.pos);
        let back = at
            .side()
            .and_then(|d| m.pos.room_name().checked_add(d.room_offset()))
            == Some(room);
        match s.landing {
            Some(l) if !back => {
                let _ = movement.request(
                    snap,
                    m.handle,
                    MoveTo {
                        target: l,
                        range: 2,
                        priority: MOVE_PRIORITY,
                        tier: Tier::Critical,
                    },
                    mcfg,
                    commit,
                );
            }
            _ => movement.pin(snap, m.handle),
        }
        return;
    }
    let read = snap
        .rooms
        .row_of(room)
        .and_then(|row| snap.rooms.sortie_reads().get(row).copied())
        .unwrap_or_default();
    let Some(run) = s.breaker.as_deref_mut() else {
        return;
    };
    // A read that holds nothing would make everything the breach follows look gone (ADR-063).
    if !read.read {
        movement.pin(snap, m.handle);
        return;
    }
    match movement.room_grid(room, mcfg, commit) {
        Some((g, _)) => grid.copy_from(g),
        None => {
            movement.pin(snap, m.handle);
            return;
        }
    }
    room_buildings(snap, room, buildings);
    let parts = body_of(snap, m.row);
    let hits_max = u32::try_from(parts.len())
        .unwrap_or(u32::MAX)
        .saturating_mul(rustedscreep_consts::extra::BODYPART_HITS);
    let (me, dismantle) = Breaker::of_body(
        parts,
        m.hits.unwrap_or(hits_max).min(hits_max),
        m.ttl.unwrap_or(0),
    );
    let at = Tile::of(m.pos);
    let view = View {
        at,
        fatigue: m.fatigue,
        dismantle,
        buildings,
        whole: read.whole,
        grid,
        terrain: movement.room_terrain(room),
        profile: crate::movement::profile(mcfg),
    };
    // A whole read plans (one to three searches, ADR-063's bench: about 0.1 to 0.26 ms natively,
    // against about 20 ns a tick between plans): a heavy unit for the slicer, as a squad's.
    if read.whole {
        commit.heavy();
    }
    let scratch = scratch.get_or_insert_with(Box::default);
    let aimed = run.breach.aim().map(|a| a.target);
    let mut orders = run.breach.tick(&view, &config.breaker, scratch);
    if let Some(a) = run.breach.aim()
        && aimed != Some(a.target)
    {
        events.push(SortieEvent::Strikes {
            home: s.home,
            target: s.target,
            kind: a.target.kind,
            at: a.target.tile,
            breaker: true,
        });
    }
    if let Some(f) = orders.fell {
        events.push(SortieEvent::Fell {
            home: s.home,
            target: s.target,
            kind: f.known.kind,
            at: f.known.tile,
        });
    }
    // The strike first: one not sent is neither weighed by the rules nor taken for a fall.
    if let Some(d) = orders.dismantle {
        let sent = trusted
            && buffer
                .push(
                    snap,
                    m.handle,
                    CreepIntent::Dismantle { target: d.handle },
                    commit,
                )
                .is_ok();
        if !sent {
            run.breach.unsent(false, true);
            orders.dismantle = None;
        }
    }
    let survival = run.survival.get_or_insert_with(Survival::default);
    let judgment = survival.judge(&view, &me, &run.breach, &orders, now, config);
    run.judgment = Some(judgment);
    if let Some(f) = orders.fell
        && !matches!(f.known.kind, StructureType::Rampart | StructureType::Wall)
    {
        s.record.destroyed = s.record.destroyed.saturating_add(1);
        s.record.value = s
            .record
            .value
            .saturating_add(u64::from(f.known.kind.construction_cost().unwrap_or(0)));
    }
    // P11.6 (ADR-066): the fight's tally, from this read and the strike sent.
    let strike = orders.dismantle.map(|d| {
        let target = run.breach.aim().is_some_and(|a| a.target == d.known);
        (d.known, target, dismantle)
    });
    let tough = me.tough_left();
    run.fight
        .get_or_insert_with(|| Fight::begin(now, me.hits, tough))
        .tick(now, me.hits, tough, orders.fell, buildings, strike);
    // What the next read holds by id: the structures the breach and the rules name, each by the
    // id of the read that last held it (ADR-063's and ADR-064's contracts). The passing
    // candidates' ids are kept too, from the whole read that planned them: one usually comes into
    // reach on a read that is not whole, which does not hold it (the combat-math audit).
    let breach = &run.breach;
    for k in to_read(breach).chain(breach.passing().iter().copied()) {
        let key = k
            .find(buildings)
            .and_then(|b| snap.objects.key_of(b.handle));
        match (run.ids.iter_mut().find(|(o, _)| *o == k), key) {
            (Some(entry), Some(key)) => entry.1 = key,
            (None, Some(key)) => run.ids.push((k, key)),
            _ => {}
        }
    }
    run.ids
        .retain(|(k, _)| breach.passing().contains(k) || to_read(breach).any(|x| x == *k));
    if let Rules::Leave(why) = judgment.verdict {
        let abort = Abort::Breaker(why);
        events.push(SortieEvent::Aborted {
            home: s.home,
            target: s.target,
            phase: s.phase,
            why: abort,
        });
        s.abort = Some(abort);
        enter(s, Phase::Leave, now);
        if !breaker_step_out(s, snap, movement, buffer, &config.breaker, commit) {
            movement.pin(snap, m.handle);
        }
        return;
    }
    if let Some(to) = orders.step {
        let sent = at.direction_to(to).is_some_and(|direction| {
            buffer
                .push(snap, m.handle, CreepIntent::Move { direction }, commit)
                .is_ok()
        });
        if !sent {
            run.breach.unsent(true, false);
        }
    }
    movement.pin(snap, m.handle);
}

/// A breaker's next step out of its target room along the way its survival rules priced
/// (the `out` field of [`BreakerRun`]): the farthest tile of it next to the breaker, as a raw
/// `move` as in the fight, since the way may cross tiles the grid still blocks. Returns whether
/// the way still leads it (a step ordered, or held by its fatigue); with no tile of the way next to
/// it (pushed off it, out of the room, or no way known), or after `breaker.stuck_ticks` steps in a
/// row that left it where it stood (a creep or a new structure on the way), the caller walks it
/// home.
fn breaker_step_out(
    s: &mut Sortie,
    snap: &Snapshot,
    movement: &mut Movement,
    buffer: &mut IntentBuffer,
    cfg: &BreakerConfig,
    commit: &mut Commit,
) -> bool {
    let Some(m) = s.seen.iter().find(|m| !m.spawning).copied() else {
        return false;
    };
    let Some(run) = s.breaker.as_deref_mut() else {
        return false;
    };
    if m.pos.room_name() != s.target {
        run.out.clear();
        return false;
    }
    let at = Tile::of(m.pos);
    // A tick it was too tired to step leaves the count as it is.
    if let Some(from) = run.out_from.take() {
        run.out_stuck = if from == at {
            run.out_stuck.saturating_add(1)
        } else {
            0
        };
    }
    if run.out_stuck >= cfg.stuck_ticks.max(1) {
        run.out.clear();
        return false;
    }
    let Some(i) = run.out.iter().rposition(|t| t.range(at) <= 1) else {
        run.out.clear();
        return false;
    };
    let Some(&to) = run.out.get(i) else {
        return false;
    };
    // The tile it steps to stays first until it stands there, so a step that fails is tried again.
    run.out.drain(..i);
    let Some(direction) = at.direction_to(to) else {
        return false;
    };
    if m.fatigue == 0
        && buffer
            .push(snap, m.handle, CreepIntent::Move { direction }, commit)
            .is_ok()
    {
        run.out_from = Some(at);
    }
    movement.pin(snap, m.handle);
    true
}

/// A breaker's leave (P11.5, ADR-065): out of its target room along its way out
/// ([`breaker_step_out`]), then home, where a spawn recycles it as it does the squads
/// ([`leave_work`], ADR-058's "Leave and recycle").
#[allow(clippy::too_many_arguments)]
fn breaker_leave(
    s: &mut Sortie,
    snap: &Snapshot,
    movement: &mut Movement,
    buffer: &mut IntentBuffer,
    events: &mut Vec<SortieEvent>,
    orders: &mut Vec<RecycleOrder>,
    tier: Tier,
    buildings: &mut Vec<Building>,
    now: u32,
    bcfg: &BreakerConfig,
    mcfg: &MovementConfig,
    commit: &mut Commit,
) {
    settle_leave(s, snap, events, buildings, now);
    if !breaker_step_out(s, snap, movement, buffer, bcfg, commit) {
        leave_work(s, snap, movement, buffer, orders, tier, mcfg, commit);
    }
}

/// P11.6 (ADR-066; ADR-065's audit L5): the strike a breaker sent on its last fight tick, which no
/// fight tick will settle once it leaves, settled on its first tick out by this tick's read of its
/// target room: one that holds the struck structure by id while it stands (the fight's read, or
/// the one [`Sorties::reads`] asks for after a leave its rules decided). A fall counts in the
/// record as a fight tick's does. With no such read (it already stands outside the room), the
/// strike stays unsettled.
fn settle_leave(
    s: &mut Sortie,
    snap: &Snapshot,
    events: &mut Vec<SortieEvent>,
    buildings: &mut Vec<Building>,
    now: u32,
) {
    let Some(run) = s.breaker.as_deref_mut() else {
        return;
    };
    let Some(fight) = run.fight.as_mut() else {
        return;
    };
    let Some(k) = fight.pending() else { return };
    let read = snap
        .rooms
        .row_of(s.target)
        .and_then(|row| snap.rooms.sortie_reads().get(row).copied())
        .unwrap_or_default();
    if !(read.read && (read.whole || run.ids.iter().any(|(x, _)| *x == k))) {
        fight.drop_pending();
        return;
    }
    room_buildings(snap, s.target, buildings);
    let settled = fight.settle_by_id(buildings, now);
    if let Some(Settled::Fell(kind)) = settled {
        events.push(SortieEvent::Fell {
            home: s.home,
            target: s.target,
            kind,
            at: k.tile,
        });
    }
    if let Some(Settled::Fell(kind)) = settled
        && !matches!(kind, StructureType::Rampart | StructureType::Wall)
    {
        s.record.destroyed = s.record.destroyed.saturating_add(1);
        s.record.value = s
            .record
            .value
            .saturating_add(u64::from(kind.construction_cost().unwrap_or(0)));
    }
}

/// The report of a breaker's sortie `s` that ended at `now` (P11.6, ADR-066): its end, its cost,
/// the launch's plan, its fight with a strike no read settled left out, and what fell.
fn report(s: &Sortie, b: &BreakerRun, now: u32) -> Report {
    Report {
        home: s.home,
        target: s.target,
        launched: s.launched,
        ended: now,
        end: End::of(s.abort, s.phase == Phase::Leave),
        died: s.record.lost > 0,
        spend: b.spend,
        plan: b.plan.as_ref().map(Planned::of),
        fight: b.fight.map(|mut f| {
            f.drop_pending();
            f
        }),
        kills: s.record.destroyed,
        value: u32::try_from(s.record.value).unwrap_or(u32::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{ObjectKey, ObjectRow, ObjectStatic, SortieRead, TickContext};

    fn room(name: &str) -> RoomName {
        name.parse().expect("room")
    }

    fn at(r: RoomName, x: u8, y: u8) -> Position {
        Position::new(
            RoomCoordinate::new(x).expect("x"),
            RoomCoordinate::new(y).expect("y"),
            r,
        )
    }

    /// A snapshot of the target room read whole, with `kinds` as its objects.
    fn read_room(target: RoomName, kinds: &[ObjectKind]) -> Snapshot {
        let mut snap = Snapshot::default();
        snap.begin(TickContext::default());
        let row = snap
            .rooms
            .push(target, crate::snapshot::Controller::Foreign { level: 3 });
        snap.rooms.set_sortie(
            row,
            SortieRead {
                read: true,
                whole: true,
                holder: None,
                safe_mode: 0,
                ..SortieRead::default()
            },
        );
        for (i, &kind) in kinds.iter().enumerate() {
            let x = 10 + u8::try_from(i).expect("small");
            snap.objects
                .push(
                    ObjectKey(1 + i as u128),
                    || {
                        Ok(ObjectStatic {
                            kind,
                            pos: at(target, x, 10),
                        })
                    },
                    ObjectRow {
                        amount: 0,
                        total: 1_000,
                        hits: 1_000,
                    },
                )
                .expect("pushed");
        }
        snap
    }

    /// A whole read shows an objective while another player's spawn or a container stands; walls,
    /// ramparts and roads are no objective, so a room of only those is cleared.
    #[test]
    fn a_whole_read_shows_what_is_left() {
        let target = room("E5N5");
        let left = read_room(
            target,
            &[
                ObjectKind::Wall,
                ObjectKind::Hostile(StructureType::Rampart),
                ObjectKind::Hostile(StructureType::Spawn),
            ],
        );
        assert!(has_objective(&left, target));
        let container = read_room(target, &[ObjectKind::Container]);
        assert!(has_objective(&container, target));
        let cleared = read_room(
            target,
            &[
                ObjectKind::Wall,
                ObjectKind::Hostile(StructureType::Rampart),
            ],
        );
        assert!(!has_objective(&cleared, target));
        assert!(
            !has_objective(&left, room("E6N5")),
            "another room's objects"
        );
    }

    /// The live run of 2026-12-03 (ADR-058): with no compounds and no balance, the best target, with
    /// no tower, is refused over the energy cap, and the next, with one, short of compounds (no
    /// unboosted squad holds a tower, ADR-056). An attempt keeps each ranked target's refusal in
    /// the ranking's order, the last also as `last_refusal`; the stock is named before the energy
    /// (ADR-056 amendment 2), so the towered room reads short of compounds whatever the balance.
    #[test]
    fn an_attempt_keeps_each_ranked_targets_refusal() {
        use super::super::targets::TargetHome;
        use crate::config::{MOVEMENT_MMO, NUKES_MMO, OFFENSE_MMO, SCOUT_MMO};
        use crate::signing::RecordLoad;
        use crate::snapshot::RoomEnergy;
        use rustedscreep_consts::{SPAWN_ENERGY_CAPACITY, extension_energy_capacity};

        let home = room("E7N57");
        let open = room("E8N57");
        let towered = room("E6N57");
        let level = 6;
        let now = 3_000_000;
        let cfg = OffenseConfig {
            enabled: true,
            ..OFFENSE_MMO
        };
        let mut atlas = Atlas::default();
        for (name, towers) in [(open, 0), (towered, 1)] {
            let mut e = RoomIntel::new(name, now);
            e.known = true;
            e.controller = IntelController::Foreign { level: 5 };
            e.controller_tile = Tile::new(25, 25);
            e.sources = [Tile::new(10, 10), None, None, None];
            e.user = atlas.intern("bob");
            e.towers = towers;
            atlas.put(e);
        }
        let mut allies = Allies::default();
        allies.loaded(RecordLoad::Empty).expect("empty");
        let homes = [TargetHome {
            room: home,
            level,
            status: RoomStatus::Normal,
        }];
        let mut targets = Targets::default();
        targets.rank(&atlas, 1, &homes, &allies, now, &cfg);
        let ranked: Vec<RoomName> = targets.list().iter().map(|t| t.room).collect();
        assert_eq!(ranked, [open, towered], "the room with no tower first");

        let mut snap = Snapshot::default();
        snap.begin(TickContext::from_raw(now, 20, 500.0, 10_000));
        let row = snap.rooms.push(home, IntelController::Mine { level });
        let capacity = StructureType::Spawn.controller_structures(u32::from(level))
            * SPAWN_ENERGY_CAPACITY
            + StructureType::Extension.controller_structures(u32::from(level))
                * extension_energy_capacity(u32::from(level));
        snap.rooms.set_energy(
            row,
            RoomEnergy {
                available: capacity,
                capacity,
            },
        );
        snap.finish();
        // A home with no income has no balance; no labs and no terminal, so no compounds.
        let mut budget = OffenseBudget::default();
        budget.begin(&snap, None, &cfg);
        assert_eq!(budget.home(home).map_or(0, |h| h.balance(now)), 0);
        let mut sorties = Sorties::default();
        sorties.begin(&snap, &cfg);
        let mut movement = Movement::default();
        let mut commit = Commit::default();
        sorties.launch(
            &snap,
            &mut budget,
            &targets,
            &atlas,
            &Labs::default(),
            &mut movement,
            &cfg,
            &NUKES_MMO,
            &crate::config::BREAKER_MMO,
            &SCOUT_MMO,
            &MOVEMENT_MMO,
            &mut commit,
        );
        let expected = [
            NoLaunch::Plan(open, super::super::boosts::NoPlan::Energy),
            NoLaunch::Plan(towered, super::super::boosts::NoPlan::Stock),
        ];
        assert_eq!(sorties.refusals(), expected);
        assert_eq!(sorties.last_refusal, expected.last().copied());
        assert!(sorties.list().is_empty());

        // The next attempt with offense off clears them: it tries no target.
        let off = OffenseConfig {
            enabled: false,
            ..cfg
        };
        let mut later = Snapshot::default();
        later.begin(TickContext::from_raw(
            now + cfg.launch_ticks,
            20,
            500.0,
            10_000,
        ));
        later.finish();
        sorties.begin(&later, &off);
        sorties.launch(
            &later,
            &mut budget,
            &targets,
            &atlas,
            &Labs::default(),
            &mut movement,
            &off,
            &NUKES_MMO,
            &crate::config::BREAKER_MMO,
            &SCOUT_MMO,
            &MOVEMENT_MMO,
            &mut commit,
        );
        assert_eq!(sorties.last_refusal, Some(NoLaunch::Off));
        assert!(sorties.refusals().is_empty());
    }

    /// ADR-058 amendment 1: the boosts' energy comes out of the grant. Each part a lab boosts
    /// draws `LAB_BOOST_ENERGY` on the tick the member's body shows it, once (the same body read
    /// again draws nothing, nor does a tick its body is not read), and at most what the grant has
    /// left. Settling then gives back only what the labs did not use, so the home's ledger keeps
    /// the boosts' energy spent. A boost that shows on the tick `plan` moves the phase on is
    /// drawn, and none outside the boost phase. The sortie is the rebuild's, given a grant and the
    /// boost phase by hand: a launch with boosts needs the labs to hold a stock, which this test
    /// leaves out.
    ///
    /// Uses: rustedscreep_consts::{LAB_BOOST_ENERGY, CREEP_LIFE_TIME}.
    #[test]
    fn the_boosts_draw_their_energy_from_the_grant() {
        use crate::config::{OFFENSE_MMO, SCHEDULER_MMO};
        use crate::scheduler::{Budget, TickRecord, TickStats};
        use crate::snapshot::{BodyRead, CreepRow};
        use crate::spawning::Identity;
        use rustedscreep_consts::CREEP_LIFE_TIME;

        let home = room("E2N2");
        let target = room("E3N2");
        let now = 3_000_000;
        let cfg = OffenseConfig {
            enabled: true,
            cpu_mean_loops: 1,
            ..OFFENSE_MMO
        };
        let tough = Some(ResourceType::CatalyzedGhodiumAlkalide);
        let attack = Some(ResourceType::CatalyzedUtriumAcid);
        let heal = Some(ResourceType::CatalyzedLemergiumAlkalide);
        let walk = Some(ResourceType::CatalyzedZynthiumAlkalide);
        // A member's body: TOUGH ×2, then 3 of `work`, then MOVE ×5, each run with its boost.
        let body = |work: Part, boosts: [Option<ResourceType>; 3]| -> Vec<BodyPartRead> {
            [(Part::Tough, 2), (work, 3), (Part::Move, 5)]
                .into_iter()
                .zip(boosts)
                .flat_map(|((part, n), boost)| std::iter::repeat_n(BodyPartRead { part, boost }, n))
                .collect()
        };
        // One tick: the home owned at level 8, and the attacker and the healer at home, each with
        // its body as read (`None`: not read this tick).
        let tick = |time: u32, members: [Option<&[BodyPartRead]>; 2]| -> Snapshot {
            let mut snap = Snapshot::default();
            snap.begin(TickContext::from_raw(time, 20, 500.0, 10_000));
            snap.rooms
                .push(home, crate::snapshot::Controller::Mine { level: 8 });
            for (i, (role, parts)) in [Role::Attacker, Role::Healer]
                .into_iter()
                .zip(members)
                .enumerate()
            {
                let n = u8::try_from(i).expect("two");
                let identity = Identity {
                    role,
                    home,
                    remote: Some(target),
                    serial: u64::from(n) + 1,
                };
                let row = CreepRow {
                    pos: at(home, 20 + n, 20),
                    my: true,
                    spawning: false,
                    fatigue: 0,
                };
                snap.creeps
                    .push_named(ObjectKey(100 + u128::from(n)), row, || Some(identity))
                    .expect("member");
                if let Some(parts) = parts {
                    let r = snap.creeps.len() - 1;
                    snap.creeps.set_body(r, BodyRead::of(parts).expect("body"));
                }
            }
            snap.finish();
            snap
        };
        // The home first seen a creep life ago, so its balance is open (ADR-053), with one loop in
        // the base load's mean and an income for its share.
        let mut budget = OffenseBudget::default();
        budget.begin(&tick(now - CREEP_LIFE_TIME, [None, None]), None, &cfg);
        let ctx = TickContext::from_raw(now - 1, 20, 500.0, 10_000);
        let last = TickRecord {
            time: now - 1,
            loop_index: 1,
            budget: Budget::compute(&ctx, &SCHEDULER_MMO, 1),
            stats: TickStats::default(),
            spent: 2.0,
            committed: 0.0,
            optional: 0.0,
            clock_broken: false,
        };
        budget.begin(&tick(now, [None, None]), Some(&last), &cfg);
        budget.set_income(home, 10_000_000, &cfg);

        let a0 = body(Part::Attack, [None; 3]);
        let h0 = body(Part::Heal, [None; 3]);
        let mut sorties = Sorties::default();
        sorties.begin(&tick(now, [Some(&a0), Some(&h0)]), &cfg);
        // The boosts as planned: both members' TOUGH, the attacker's ATTACK and the healer's HEAL
        // (10 parts), and 2 parts more that the labs never boost.
        let per = u64::from(LAB_BOOST_ENERGY);
        let funded = 12 * per;
        let grant = budget.launch(home, funded, 0.0, &cfg).expect("launched");
        let s = sorties.list.first_mut().expect("the rebuilt sortie");
        s.phase = Phase::Boost;
        s.grant = Some(grant);
        let left = |sorties: &Sorties| {
            sorties
                .list
                .first()
                .and_then(|s| s.grant.as_ref())
                .map(Grant::left)
        };

        // The attacker's TOUGH boosted: 2 parts drawn.
        let a1 = body(Part::Attack, [tough, None, None]);
        sorties.begin(&tick(now + 1, [Some(&a1), Some(&h0)]), &cfg);
        assert_eq!(left(&sorties), Some(funded - 2 * per));
        // Read again with the same boosts: nothing more.
        sorties.begin(&tick(now + 2, [Some(&a1), Some(&h0)]), &cfg);
        assert_eq!(left(&sorties), Some(funded - 2 * per));
        // The attacker's ATTACK (3) and the healer's TOUGH and HEAL (5) on one tick.
        let a2 = body(Part::Attack, [tough, attack, None]);
        let h2 = body(Part::Heal, [tough, heal, None]);
        sorties.begin(&tick(now + 3, [Some(&a2), Some(&h2)]), &cfg);
        assert_eq!(left(&sorties), Some(funded - 10 * per));
        // The healer's body not read on a tick, then read again: nothing drawn twice.
        sorties.begin(&tick(now + 4, [Some(&a2), None]), &cfg);
        assert_eq!(left(&sorties), Some(funded - 10 * per));
        sorties.begin(&tick(now + 5, [Some(&a2), Some(&h2)]), &cfg);
        assert_eq!(left(&sorties), Some(funded - 10 * per));

        // Settling gives back the 2 parts the labs never boosted; the boosts' energy stays spent.
        let spent_before = budget.home(home).expect("home").spent(now);
        let grant = sorties
            .list
            .first_mut()
            .and_then(|s| s.grant.take())
            .expect("its grant");
        budget.settle(grant);
        let spent = budget.home(home).expect("home").spent(now);
        assert_eq!(spent_before - spent, 2 * per, "only the unused boosts back");

        // A boost that shows on the tick the phase moves on is still drawn: `begin` counts it
        // before `plan` changes the phase. With no plan, so no loads, `plan` finds every member
        // boosted and goes on. The attacker's 5 MOVE boosted against a grant of 6 parts' energy.
        let grant = budget.launch(home, 6 * per, 0.0, &cfg).expect("launched");
        if let Some(s) = sorties.list.first_mut() {
            s.grant = Some(grant);
        }
        let a3 = body(Part::Attack, [tough, attack, walk]);
        let snap = tick(now + 6, [Some(&a3), Some(&h2)]);
        sorties.begin(&snap, &cfg);
        let mut allies = Allies::default();
        allies
            .loaded(crate::signing::RecordLoad::Empty)
            .expect("empty");
        let mut spawner = Spawner::default();
        spawner.begin(&snap, &crate::config::SPAWN_MMO);
        sorties.plan(
            &snap,
            &mut budget,
            &Atlas::default(),
            &allies,
            &Labs::default(),
            &mut spawner,
            true,
            true,
            &cfg,
        );
        assert_ne!(sorties.list.first().map(|s| s.phase), Some(Phase::Boost));
        assert_eq!(left(&sorties), Some(per));
        // Outside the boost phase nothing is drawn: no lab boosts there.
        let h3 = body(Part::Heal, [tough, heal, walk]);
        sorties.begin(&tick(now + 7, [Some(&a3), Some(&h3)]), &cfg);
        assert_eq!(left(&sorties), Some(per));
        // A boost past what the grant has left draws what is left, not nothing: the labs have
        // already spent it. Back in the boost phase by hand, the healer's 5 MOVE against 1 part's
        // energy left.
        if let Some(s) = sorties.list.first_mut() {
            s.phase = Phase::Boost;
        }
        sorties.begin(&tick(now + 8, [Some(&a3), Some(&h3)]), &cfg);
        assert_eq!(left(&sorties), Some(0));
    }

    /// ADR-058 amendment 2: a boost load asks only for the parts it has left to boost. Its
    /// planned parts less those of its type the members' bodies already carry a boost on (with
    /// another compound too, since a part is boosted only once, V527); a part of another type
    /// does not count, a body not read counts as unboosted, and a load never goes below 0. The
    /// units and energy follow the parts.
    ///
    /// Uses: rustedscreep_consts::{LAB_BOOST_MINERAL, LAB_BOOST_ENERGY}.
    #[test]
    fn a_load_asks_only_for_the_parts_left_to_boost() {
        let xgho2 = ResourceType::CatalyzedGhodiumAlkalide;
        let planned = 14;
        let load = Load {
            compound: xgho2,
            part: Part::Tough,
            parts: planned,
            units: planned * LAB_BOOST_MINERAL,
            energy: planned * LAB_BOOST_ENERGY,
        };
        let part = |part: Part, boost: Option<ResourceType>| BodyPartRead { part, boost };
        let run = |n: usize, p: BodyPartRead| std::iter::repeat_n(p, n);
        // The attacker with its 7 TOUGH boosted, and a MOVE part carrying the same compound (a
        // state `BOOSTS` never allows, kept to check the part-type filter); the healer with 2
        // TOUGH on another compound, which no lab can boost again, and 5 not boosted.
        let attacker: Vec<BodyPartRead> = run(7, part(Part::Tough, Some(xgho2)))
            .chain(run(1, part(Part::Move, Some(xgho2))))
            .chain(run(6, part(Part::Move, None)))
            .collect();
        let healer: Vec<BodyPartRead> = run(2, part(Part::Tough, Some(ResourceType::GhodiumOxide)))
            .chain(run(5, part(Part::Tough, None)))
            .collect();
        let left = load_left(load, [attacker.as_slice(), healer.as_slice()].into_iter());
        let parts = planned - 7 - 2;
        assert_eq!(
            (left.parts, left.units, left.energy),
            (parts, parts * LAB_BOOST_MINERAL, parts * LAB_BOOST_ENERGY)
        );
        assert_eq!((left.compound, left.part), (xgho2, Part::Tough));
        // A body not read counts as unboosted: the whole load.
        let none: [&[BodyPartRead]; 2] = [&[], &[]];
        assert_eq!(load_left(load, none.into_iter()), load);
        // Every planned part boosted, and more: nothing left, never below 0.
        let all: Vec<BodyPartRead> =
            run(planned as usize + 1, part(Part::Tough, Some(xgho2))).collect();
        let left = load_left(load, std::iter::once(all.as_slice()));
        assert_eq!((left.parts, left.units, left.energy), (0, 0, 0));
    }

    /// ADR-058 amendment 2: the boost phase's stock counts what the lab hauler carries, as well as
    /// the terminal and the labs, so a stock that holds exactly the loads does not read short
    /// while a load is on its way. A hauler's energy adds nothing, and a cargo whose type the
    /// snapshot did not read gives no stock at all.
    ///
    /// Uses: rustedscreep_consts::{LAB_BOOST_MINERAL, CARRY_CAPACITY}.
    #[test]
    fn the_boost_stock_counts_what_the_lab_hauler_carries() {
        use crate::snapshot::{CreepRow, CreepStore, LAB_RESOURCES, StructureStatic};
        use rustedscreep_consts::CARRY_CAPACITY;
        let home = room("W1N1");
        // The handles only: the stock reads the labs' and the haulers' contents.
        let mut snap = Snapshot::default();
        snap.begin(TickContext::default());
        let lab = snap
            .structures
            .push(ObjectKey(1), || {
                Ok(StructureStatic {
                    kind: StructureType::Lab,
                    pos: at(home, 1, 10),
                })
            })
            .expect("lab");
        let creep = snap
            .creeps
            .push(
                ObjectKey(2),
                CreepRow {
                    pos: at(home, 2, 10),
                    my: true,
                    spawning: false,
                    fatigue: 0,
                },
            )
            .expect("hauler");
        let xgho2 = ResourceType::CatalyzedGhodiumAlkalide;
        let uh2o = ResourceType::UtriumAcid;
        let load = 14 * LAB_BOOST_MINERAL;
        let in_lab = 5 * LAB_BOOST_MINERAL;
        let mut terminal: Stock = [0; LAB_RESOURCES.len()];
        terminal[lab_resource(uh2o).unwrap()] = load;
        let labs = [LabState {
            handle: lab,
            row: 0,
            at: at(home, 1, 10),
            kind: Some(xgho2),
            amount: in_lab,
            cooldown: 0,
            energy: 0,
        }];
        let hauler = |other: u32, other_kind: Option<ResourceType>| LabMember {
            handle: creep,
            serial: 1,
            row: 0,
            at: at(home, 2, 10),
            spawning: false,
            store: CreepStore {
                energy: CARRY_CAPACITY,
                capacity: 10 * CARRY_CAPACITY,
                other,
                other_kind,
            },
        };
        // The rest of the XGHO2 load on its way, and a hauler with only energy.
        let haulers = [hauler(load - in_lab, Some(xgho2)), hauler(0, None)];
        let got = boost_stock(&terminal, &labs, &haulers).expect("every type read");
        let mut want = terminal;
        want[lab_resource(xgho2).unwrap()] = load;
        assert_eq!(got, want);
        // With no hauler, only the terminal and the lab: the XGHO2 reads short of its load.
        let without = boost_stock(&terminal, &labs, &[]).expect("no cargo");
        assert_eq!(without[lab_resource(xgho2).unwrap()], in_lab);
        // Energy has no place in a stock: the hauler's energy above added nothing.
        assert!(lab_resource(ResourceType::Energy).is_none());
        // A cargo whose type was not read this tick: no answer, rather than a load in transit
        // counted nowhere.
        let unread = [hauler(load - in_lab, None)];
        assert_eq!(boost_stock(&terminal, &labs, &unread), None);
    }

    /// The duo of the two plan-level tests of ADR-058 amendment 2 below: each member TOUGH ×2,
    /// then ATTACK or HEAL ×3, then MOVE ×5, with only the TOUGH parts boosted, by `tough`.
    fn tough_duo(tough: ResourceType) -> SquadPlan {
        let body = |work: Part| {
            let parts: Vec<Part> = [(Part::Tough, 2), (work, 3), (Part::Move, 5)]
                .into_iter()
                .flat_map(|(part, n)| std::iter::repeat_n(part, n))
                .collect();
            crate::spawning::Body::new(&parts).expect("body")
        };
        SquadPlan {
            shape: Shape::Duo,
            attacker: body(Part::Attack),
            healer: body(Part::Heal),
            boosts: super::super::boosts::Boosts {
                tough: Some(tough),
                attack: None,
                heal: None,
                moves: None,
            },
            fire: 0,
            repair: 0,
            first_loss: 0,
            loss: 0,
            heal: 0,
            attack: 0,
            minerals: 0,
            energy: 0,
            ticks: 0,
            breach: None,
        }
    }

    /// A member's body as read: `body` with its TOUGH parts carrying `boost`.
    fn tough_read(body: &crate::spawning::Body, boost: Option<ResourceType>) -> Vec<BodyPartRead> {
        body.parts()
            .iter()
            .map(|&part| BodyPartRead {
                part,
                boost: boost.filter(|_| part == Part::Tough),
            })
            .collect()
    }

    /// The home's labs module read on a tick ([`boost_tick`]): the terminal's stock of one
    /// compound, and the first lab's amount of it and energy (the other two labs empty).
    #[derive(Clone, Copy)]
    struct HomeRead {
        compound: ResourceType,
        terminal: u32,
        lab: u32,
        lab_energy: u32,
    }

    /// One tick of a duo's boost phase at `home` (owned at level 8), for the plan-level tests
    /// of ADR-058 amendment 2: the attacker and the healer at home with their bodies as read,
    /// the home's terminal and 3 labs, and a lab hauler carrying `cargo` (its amount, and its
    /// type, `None` as the snapshot gives it on a tick the labs module does not read the home).
    /// With `read`, the labs module's read of the home.
    fn boost_tick(
        time: u32,
        home: RoomName,
        target: RoomName,
        members: [&[BodyPartRead]; 2],
        read: Option<HomeRead>,
        cargo: (u32, Option<ResourceType>),
    ) -> Snapshot {
        use crate::snapshot::{BodyRead, CreepRow, CreepStore, LabTerminal, StructureStatic};
        use crate::spawning::Identity;
        use rustedscreep_consts::{CARRY_CAPACITY, TERMINAL_CAPACITY};
        let mut snap = Snapshot::default();
        snap.begin(TickContext::from_raw(time, 20, 500.0, 10_000));
        snap.rooms
            .push(home, crate::snapshot::Controller::Mine { level: 8 });
        let creep = |pos: Position| CreepRow {
            pos,
            my: true,
            spawning: false,
            fatigue: 0,
        };
        for (i, (role, parts)) in [Role::Attacker, Role::Healer]
            .into_iter()
            .zip(members)
            .enumerate()
        {
            let n = u8::try_from(i).expect("two");
            let identity = Identity {
                role,
                home,
                remote: Some(target),
                serial: u64::from(n) + 1,
            };
            snap.creeps
                .push_named(
                    ObjectKey(100 + u128::from(n)),
                    creep(at(home, 20 + n, 21)),
                    || Some(identity),
                )
                .expect("member");
            let r = snap.creeps.len() - 1;
            snap.creeps.set_body(r, BodyRead::of(parts).expect("body"));
        }
        let hauler = Identity {
            role: Role::LabHauler,
            home,
            remote: None,
            serial: 3,
        };
        snap.creeps
            .push_named(ObjectKey(110), creep(at(home, 28, 22)), || Some(hauler))
            .expect("hauler");
        let r = snap.creeps.len() - 1;
        snap.creeps.set_store(
            r,
            CreepStore {
                energy: 0,
                capacity: 10 * CARRY_CAPACITY,
                other: cargo.0,
                other_kind: cargo.1,
            },
        );
        let terminal_at = at(home, 30, 24);
        let terminal = snap
            .structures
            .push(ObjectKey(120), || {
                Ok(StructureStatic {
                    kind: StructureType::Terminal,
                    pos: terminal_at,
                })
            })
            .expect("terminal");
        if let Some(r) = read {
            snap.labs.push(home);
            assert!(snap.labs.set_terminal(LabTerminal {
                handle: terminal,
                at: terminal_at,
                free: TERMINAL_CAPACITY - r.terminal,
                energy: 0,
            }));
            snap.labs.set_stock(home, r.compound, r.terminal);
        }
        for i in 0..3u8 {
            let pos = at(home, 24 + i, 20);
            let lab = snap
                .structures
                .push(ObjectKey(130 + u128::from(i)), || {
                    Ok(StructureStatic {
                        kind: StructureType::Lab,
                        pos,
                    })
                })
                .expect("lab");
            let row = u32::try_from(snap.structures.len() - 1).expect("small");
            if let Some(r) = read {
                let (amount, energy) = if i == 0 {
                    (r.lab, r.lab_energy)
                } else {
                    (0, 0)
                };
                assert!(snap.labs.push_lab(LabState {
                    handle: lab,
                    row,
                    at: pos,
                    kind: (amount > 0).then_some(r.compound),
                    amount,
                    cooldown: 0,
                    energy,
                }));
            }
        }
        snap.finish();
        snap
    }

    /// One tick of the two plan-level tests: `begin` for the sorties and the labs, then `plan`.
    /// The budget is new (no threat), the atlas has no entry for the target (no bar), and the
    /// ally list is loaded empty.
    fn boost_step(sorties: &mut Sorties, labs: &mut Labs, snap: &Snapshot, cfg: &OffenseConfig) {
        let mut allies = Allies::default();
        allies
            .loaded(crate::signing::RecordLoad::Empty)
            .expect("empty");
        let mut spawner = Spawner::default();
        spawner.begin(snap, &crate::config::SPAWN_MMO);
        sorties.begin(snap, cfg);
        labs.begin(snap, &crate::config::LABS_MMO);
        sorties.plan(
            snap,
            &mut OffenseBudget::default(),
            &Atlas::default(),
            &allies,
            labs,
            &mut spawner,
            true,
            true,
            cfg,
        );
    }

    /// Whether this tick's `plan` aborted a sortie, and why.
    fn aborted(sorties: &Sorties) -> Option<Abort> {
        sorties.events().iter().find_map(|e| match e {
            SortieEvent::Aborted { why, .. } => Some(*why),
            _ => None,
        })
    }

    /// ADR-058 amendment 2, through `Sorties::plan`: once a member is boosted, the lab's load
    /// for the lab hauler is what the other member still takes, and a home whose stock was
    /// exactly the plan's does not read short; once both are, the sortie goes on to its
    /// approach. Before the amendment the load stayed whole, so the lab read short of it again,
    /// and the stock check aborted the sortie on the first boost.
    ///
    /// Uses: rustedscreep_consts::{LAB_BOOST_MINERAL, LAB_BOOST_ENERGY}.
    #[test]
    fn a_partial_boost_leaves_the_rest_of_the_load_and_no_shortage() {
        let home = room("E2N2");
        let target = room("E3N2");
        let now = 3_000_000;
        let cfg = OffenseConfig {
            enabled: true,
            ..crate::config::OFFENSE_MMO
        };
        let xgho2 = ResourceType::CatalyzedGhodiumAlkalide;
        let plan = tough_duo(xgho2);
        let attacker_tough = u32::try_from(plan.attacker.count(Part::Tough)).expect("small");
        let all = plan.parts(Part::Tough);
        let a0 = tough_read(&plan.attacker, None);
        let h0 = tough_read(&plan.healer, None);
        let a1 = tough_read(&plan.attacker, Some(xgho2));
        let h1 = tough_read(&plan.healer, Some(xgho2));
        let mut sorties = Sorties::default();
        let mut labs = Labs::default();
        sorties.begin(
            &boost_tick(now, home, target, [&a0, &h0], None, (0, None)),
            &cfg,
        );
        let s = sorties.list.first_mut().expect("the rebuilt sortie");
        s.phase = Phase::Boost;
        s.since = now;
        s.plan = Some(plan);
        let phase = |sorties: &Sorties| sorties.list.first().map(|s| s.phase);
        let load = |sorties: &Sorties| {
            sorties
                .boosts()
                .iter()
                .map(|(_, b)| (b.compound, b.units, b.energy))
                .collect::<Vec<_>>()
        };
        // The home holds exactly the plan: its whole load in the first lab, nothing in the
        // terminal.
        let read = |parts: u32| HomeRead {
            compound: xgho2,
            terminal: 0,
            lab: parts * LAB_BOOST_MINERAL,
            lab_energy: parts * LAB_BOOST_ENERGY,
        };
        let snap = boost_tick(
            now + 1,
            home,
            target,
            [&a0, &h0],
            Some(read(all)),
            (0, None),
        );
        boost_step(&mut sorties, &mut labs, &snap, &cfg);
        assert_eq!(aborted(&sorties), None);
        assert_eq!(phase(&sorties), Some(Phase::Boost));
        assert_eq!(
            load(&sorties),
            [(xgho2, all * LAB_BOOST_MINERAL, all * LAB_BOOST_ENERGY)]
        );
        // The attacker boosted: the lab used its share, and the load is the healer's.
        let left = all - attacker_tough;
        let snap = boost_tick(
            now + 2,
            home,
            target,
            [&a1, &h0],
            Some(read(left)),
            (0, None),
        );
        boost_step(&mut sorties, &mut labs, &snap, &cfg);
        assert_eq!(aborted(&sorties), None, "a partial boost reads short");
        assert_eq!(phase(&sorties), Some(Phase::Boost));
        assert_eq!(
            load(&sorties),
            [(xgho2, left * LAB_BOOST_MINERAL, left * LAB_BOOST_ENERGY)]
        );
        // Both boosted, the lab empty: on to the approach.
        let snap = boost_tick(now + 3, home, target, [&a1, &h1], Some(read(0)), (0, None));
        boost_step(&mut sorties, &mut labs, &snap, &cfg);
        assert_eq!(aborted(&sorties), None);
        assert_eq!(phase(&sorties), Some(Phase::Approach));
    }

    /// ADR-058 amendment 2, through `Sorties::plan`: a load the lab hauler carries counts as the
    /// home's stock, and on a tick the labs module does not read the home (the snapshot then
    /// gives the cargo no type) the stock check keeps its last answer. On the next read, a load
    /// that is really gone reads short and aborts the sortie.
    ///
    /// Uses: rustedscreep_consts::LAB_BOOST_MINERAL.
    #[test]
    fn a_load_in_transit_does_not_read_short() {
        let home = room("E2N2");
        let target = room("E3N2");
        let now = 3_000_000;
        let cfg = OffenseConfig {
            enabled: true,
            ..crate::config::OFFENSE_MMO
        };
        let xgho2 = ResourceType::CatalyzedGhodiumAlkalide;
        let plan = tough_duo(xgho2);
        let units = plan.parts(Part::Tough) * LAB_BOOST_MINERAL;
        let a0 = tough_read(&plan.attacker, None);
        let h0 = tough_read(&plan.healer, None);
        let mut sorties = Sorties::default();
        let mut labs = Labs::default();
        sorties.begin(
            &boost_tick(now, home, target, [&a0, &h0], None, (0, None)),
            &cfg,
        );
        let s = sorties.list.first_mut().expect("the rebuilt sortie");
        s.phase = Phase::Boost;
        s.since = now;
        s.plan = Some(plan);
        let phase = |sorties: &Sorties| sorties.list.first().map(|s| s.phase);
        // The terminal and the labs empty: the whole load is on the hauler.
        let empty = HomeRead {
            compound: xgho2,
            terminal: 0,
            lab: 0,
            lab_energy: 0,
        };
        let snap = boost_tick(
            now + 1,
            home,
            target,
            [&a0, &h0],
            Some(empty),
            (units, Some(xgho2)),
        );
        boost_step(&mut sorties, &mut labs, &snap, &cfg);
        assert_eq!(
            aborted(&sorties),
            None,
            "the load on the hauler is not counted"
        );
        assert_eq!(phase(&sorties), Some(Phase::Boost));
        // A tick the home is not read: the cargo has no type, and the last answer stands.
        let snap = boost_tick(now + 2, home, target, [&a0, &h0], None, (units, None));
        boost_step(&mut sorties, &mut labs, &snap, &cfg);
        assert_eq!(
            aborted(&sorties),
            None,
            "a cargo of a type not read is short"
        );
        assert_eq!(phase(&sorties), Some(Phase::Boost));
        // Read again with the load gone from the hauler and found nowhere: short, abort.
        let snap = boost_tick(now + 3, home, target, [&a0, &h0], Some(empty), (0, None));
        boost_step(&mut sorties, &mut labs, &snap, &cfg);
        assert_eq!(
            aborted(&sorties),
            Some(Abort::Short {
                compound: xgho2,
                missing: units
            })
        );
        assert_eq!(phase(&sorties), Some(Phase::Leave));
    }
}
