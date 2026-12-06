//! The siege breaker's breach (ROADMAP P11.3, SPEC §4b, ADR-063): what the breaker does each tick
//! in its target room. [`Breach`] keeps a plan made with P11.2's targeting
//! ([`super::breaker_target`]): the target, the way to the tile it is struck from (its post), and
//! what must fall on that way, in order. Each tick [`Breach::tick`] takes the room as the snapshot
//! read it and orders at most one `dismantle` and one step. Pure Rust: the sorties call it each tick
//! a breaker spends in its target room (P11.5, ADR-065, [`super::sorties`]).
//!
//! # One tick
//!
//! 1. **What fell.** A structure the breach follows that the read no longer holds is gone (see
//!    "Reads" for which absences count). The one it struck on the last tick fell to the strike
//!    ([`Orders::fell`]). The tile of each one that fell is open now, though the room's grid blocks
//!    it until the movement's next scan, so the breach keeps it open for its own searches. When the
//!    target is gone, the plan ends and the breach waits for a whole read to choose the next one.
//! 2. **Where it stands.** A step it ordered either moved it onto the way's next tile, or failed and
//!    left it where it was ("A step that fails"). Anywhere else, it is off its way: it takes no step
//!    until a whole read plans again.
//! 3. **The plan**, on every whole read (a read of every structure in the room): P11.2's search
//!    from the breaker's tile, on the room's grid with the tiles it opened walkable, and its choice,
//!    which keeps the current target unless another's way is `breaker.retarget_pct` cheaper
//!    (ADR-062's "Switch when much cheaper"). The way's tiles and what must fall on them come from
//!    [`super::breaker_target::in_the_way`]: on each tile of the way the grid blocks, its ramparts
//!    and walls (and any other obstacle it can break), ramparts first; then the rampart on the
//!    target's tile; then the target. A whole read shows what partial reads cannot: a new rampart,
//!    a cheaper way, a structure rebuilt. So the plan is made again on each one, and the margin
//!    keeps the target from flipping.
//! 4. **The orders** ("What it strikes", "Dismantle and step in one tick").
//! 5. **What the next read must hold** ([`Breach::keep`]).
//!
//! # What it strikes
//!
//! SPEC §4b: "dismantle the blocking rampart first, then the structure". The breaker strikes the
//! first structure, in the plan's order, that must fall and stands within range 1 of it (`dismantle`
//! reaches the 8 tiles around the breaker and its own, V593, V595). So a rampart over a wall falls
//! before the wall, and the target's rampart before the target: a rampart takes every strike at
//! what stands under it until it falls (V520).
//!
//! When nothing that must fall is in reach (the breaker is walking), it strikes in passing (the
//! user's "Economy in reach"): of the economy structures within range 1 that no rampart shields,
//! the one that falls soonest at its dismantle (`ceil(hits / dismantle)` ticks,
//! [`super::breaker_target::break_ticks`]), then the lower tile index. The candidates are the
//! targets next to the way at the plan, other than what must fall. Towers, the controller, and the
//! other defensive structures are never struck in passing (SPEC §4b leaves them out). A strike in
//! passing costs the walk nothing (next section). With no live WORK part, it orders no `dismantle`.
//!
//! The targeting takes the nearest structure by the way, and a structure next to the way is at
//! most as far by the way as the tile it stands next to. So at a plan, a candidate is seldom
//! farther than the target, and strikes in passing come in three cases:
//! - **A tie at the post.** Structures next to the post that the target won a tie against are
//!   struck on the tick its fall is seen, before the whole read that plans again.
//! - **The margin.** After the room changed (a rampart over a structure fell), the margin can keep
//!   a target whose way is now dearer than a structure next to it.
//! - **Between whole reads**, until the next plan takes the nearer structure as its target.
//!
//! A plan with no target (its target just fell) takes the structure struck on the last tick as the
//! current target, so the margin keeps it and its damage is not left for later.
//!
//! # Dismantle and step in one tick
//!
//! `move` has no entry in the engine's intent-priority table, and `dismantle` is blocked only by
//! `attackController`, `rangedHeal`, and `heal` (V44 to V46), none of which a breaker orders. The
//! engine moves every creep only after the tick's other intents (V48), and `dismantle` checks its
//! range in the intent's processing (V595), so a strike lands from the tile the breaker stood on at
//! the tick's start, even on the tick it steps away.
//!
//! The breaker steps onto the way's next tile when its fatigue is 0 and nothing that must fall
//! stands there. On a tile the grid blocks, that is once its last structure has fallen; the grid
//! may still block it, so the step is ordered from the plan, not from the grid.
//!
//! # A step that fails
//!
//! A step can fail for a reason no read shows: a creep stands on the tile and does not move away
//! (V52, V525), or a rampart was built there since the movement's last scan. The breaker cannot
//! dismantle a creep. The user's "Wait, then go around": after `breaker.stuck_ticks` failed steps
//! into one tile in a row, it takes no more steps into it, and the next whole read plans with that
//! tile closed: the search gives no way through it, whatever stands there
//! ([`super::breaker_target::TargetScratch::close`]).
//!
//! Since walls can be dismantled, closing a tile almost always leaves some way, often through a
//! wall of millions of hits that would outlast the breaker. So the way around is taken only if it
//! costs at most `breaker.detour_steps` plain steps more than the open way, the way with no tile
//! closed (the user's "Cap in steps"); otherwise the plan keeps its way and the breaker waits,
//! stepping into the tile each tick so it passes on the tick the tile frees. Either plan may
//! choose another target, by the margin as always.
//!
//! A way around, once taken, holds: every later plan closes its tile again, until the target
//! falls. Otherwise the next whole read, with the tile open again, would find the way back
//! through the blocked tile cheaper from the first steps around and walk the breaker back to it,
//! and it would pace between the two ways for as long as the tile stays held. Each plan weighs the
//! closed tiles together against the open way with the same cap, and drops them all when the way
//! with them closed costs more (the room changed: a new rampart on the way around). Walking along
//! the way around never makes it fail the cap: each step lowers the way around's cost by the
//! step's cost, and the open way's by at most that (for the same target in an unchanged room).
//!
//! A whole read costs far more than a search ("Reads"), and a defender may stand in a broken gap
//! for the rest of the fight. So the breach asks for a whole read for a blocked tile only once:
//! after the way around it was refused, it counts failed steps as before, and every `stuck_ticks`
//! of them it closes the tile again for the caller's own next whole read, which weighs the way
//! around again. A step that lands ends the count and the refusal. So a plan costs one search, two
//! while a way around holds or a tile is weighed, and three to weigh a tile with a way around
//! already holding; and a blocked tile costs at most one whole read the caller did not plan.

//! # Reads
//!
//! A whole read every tick would cost about 6 JS calls a structure (the sorties' read, ADR-058).
//! So, as the sorties do, most reads are partial and hold only some structures. The breach follows
//! each structure by its tile and type ([`Known`]), since the snapshot gives a structure a new
//! handle after a read that left it out, and no two structures of one type share a tile.
//!
//! Each tick the breach names what the next read must hold ([`Breach::keep`]): what must fall and
//! the passing candidates within range 1 of the breaker's tile or of the tile it steps to. Those
//! are all it can strike next tick. A partial read that lacks one of them shows it is gone; a
//! structure the breach did not name is gone only when a whole read lacks it. [`Breach::wants_whole`]
//! asks for a whole read when the breach needs one to plan: before its first plan, after its
//! target fell, off its way, and after a step failed `breaker.stuck_ticks` times into a tile whose
//! way around it has not refused ("A step that fails").
//!
//! # Left out
//!
//! The breach does not judge whether the fight pays or the breaker survives (P11.4's survival
//! rules), does not walk the breaker to the room (P11.5), and does not count damage (P11.6's
//! telemetry). A new rampart on a tile the grid shows open is found only by a failed step or the
//! movement's next scan, since a read's structures do not say whether a rampart is public (V313);
//! a new wall or another obstacle is blocked from the next whole read on. Nor does it check the
//! target room's safe mode or the ally list before it orders a strike: P11.5's launch controller
//! gates the breaker's orders on both, as the squads' fight does (ADR-058).

use rustedscreep_consts::{ROOM_AREA, StructureType};

use super::breaker_target::{
    Choice, TargetScratch, break_ticks, choose, in_the_way, is_target, search, shielded,
};
use super::sortie::Building;
use crate::config::BreakerConfig;
use crate::movement::{BLOCKED, CostGrid, CostProfile, TerrainGrid, TerrainKind, Tile};
use crate::snapshot::ObjectHandle;

/// A structure the breach follows from one read to the next (module docs, "Reads"): its tile and
/// type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Known {
    pub tile: Tile,
    pub kind: StructureType,
}

impl Known {
    pub fn of(b: &Building) -> Self {
        Self {
            tile: b.tile,
            kind: b.kind,
        }
    }

    /// Its building in `buildings`, if the read holds it.
    pub fn find(self, buildings: &[Building]) -> Option<&Building> {
        buildings
            .iter()
            .find(|b| b.tile == self.tile && b.kind == self.kind)
    }

    /// Whether the grid blocks its tile while it stands (V313): a rampart, a wall, or another
    /// obstacle. A public rampart does not, but a read does not say which ramparts are public.
    fn blocks(self) -> bool {
        matches!(self.kind, StructureType::Rampart | StructureType::Wall) || self.kind.is_obstacle()
    }
}

/// The breaker's target as the last plan chose it (module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Aim {
    pub target: Known,
    /// The tile it is dismantled from.
    pub post: Tile,
    /// The way's cost at the plan, in the grid's step cost ([`super::breaker_target`]).
    pub cost: u64,
    /// Where the breaker stood at the plan: the way's start.
    pub from: Tile,
}

/// Where the breach stands (module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// It follows its plan.
    Working,
    /// It has no plan (none yet, or its target fell) and waits for a whole read.
    #[default]
    Waiting,
    /// The last whole read held no target: every economy structure in the room is gone.
    Done,
    /// Targets stand, but no way reaches any of them at the breaker's dismantle.
    NoWay,
}

/// A structure the breaker strikes this tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Strike {
    /// Its handle in this tick's read.
    pub handle: ObjectHandle,
    pub known: Known,
    /// Struck in passing (module docs, "What it strikes"), not because it must fall.
    pub passing: bool,
}

/// What the breaker struck on the last tick, gone in this read: it fell to the strike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fell {
    pub known: Known,
    /// It was struck in passing.
    pub passing: bool,
    /// It was the plan's target.
    pub target: bool,
}

/// What the breach orders this tick, and what it saw fall.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Orders {
    pub dismantle: Option<Strike>,
    /// The tile to step onto, next to the breaker's.
    pub step: Option<Tile>,
    pub fell: Option<Fell>,
    pub state: State,
}

/// The room as this tick's snapshot read it, and the breaker in it. Build one only on a tick the
/// snapshot read the room: a read that holds nothing would make everything the breach follows look
/// gone.
#[derive(Clone, Copy)]
pub struct View<'a> {
    /// The breaker's tile.
    pub at: Tile,
    /// Its fatigue: it steps only at 0.
    pub fatigue: u32,
    /// Its dismantle a tick now: `DISMANTLE_POWER` a live WORK part, times its boost (V316, V537).
    /// Unit: hit points.
    pub dismantle: u32,
    /// The room's structures in this read (the sorties' `room_buildings`): every one on a whole
    /// read; on another, at least each one [`Breach::keep`] named on the last tick that still
    /// stands.
    pub buildings: &'a [Building],
    pub whole: bool,
    /// The room's grid (the movement's), which still blocks a structure broken since its last scan.
    pub grid: &'a CostGrid,
    /// The room's terrain, for the ground of a tile opened since; `None` prices it as plain.
    pub terrain: Option<&'a TerrainGrid>,
    /// The movement profile's step costs.
    pub profile: CostProfile,
}

/// The plan's scratch, kept between plans: P11.2's search tables, a copy of the room's grid, and
/// the way and the order of what must fall.
pub struct BreachScratch {
    target: TargetScratch,
    grid: CostGrid,
    tiles: Vec<Tile>,
    order: Vec<usize>,
    /// The tiles within range 1 of the way, for the passing candidates.
    near: Box<[bool; ROOM_AREA]>,
}

impl Default for BreachScratch {
    fn default() -> Self {
        Self {
            target: TargetScratch::default(),
            grid: CostGrid::default(),
            tiles: Vec::new(),
            order: Vec::new(),
            near: Box::new([false; ROOM_AREA]),
        }
    }
}

/// One breaker's breach (module docs).
#[derive(Clone, Debug, Default)]
pub struct Breach {
    aim: Option<Aim>,
    /// The way's tiles from the plan's start (left out), the post last.
    way: Vec<Tile>,
    /// The way's tiles walked: the breaker stands on `way[walked - 1]`, or on the start at 0.
    walked: usize,
    /// What must fall, in order, the target last.
    falls: Vec<Known>,
    /// The passing candidates (module docs).
    passing: Vec<Known>,
    /// The tiles of structures that fell, open though the room's grid may block them.
    opened: Vec<Tile>,
    /// The step ordered on the last tick: from, to.
    stepped: Option<(Tile, Tile)>,
    /// The tile a step failed to enter, and the failed steps into it in a row.
    stuck: Option<(Tile, u32)>,
    /// The tile the next plan weighs closing.
    closing: Option<Tile>,
    /// The tiles closed in every plan since a way around each was taken, until the target falls
    /// or the ways around them cost more than the cap (module docs, "A step that fails").
    detour: Vec<Tile>,
    /// The tile whose way around the last plan refused: the breaker keeps stepping into it, and
    /// only the caller's own whole reads weigh the way around again (module docs, "A step that
    /// fails").
    refused: Option<Tile>,
    /// What it struck on the last tick.
    struck: Option<Strike>,
    /// What it struck on the last tick, still standing: the plan keeps it as the current target
    /// when it has none (module docs, "What it strikes").
    striking: Option<Known>,
    /// What the next read must hold (module docs, "Reads").
    keep: Vec<Known>,
    /// It stands off its way.
    off: bool,
    /// The next whole read must plan.
    replan: bool,
    state: State,
}

impl Breach {
    pub fn aim(&self) -> Option<Aim> {
        self.aim
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The way's tiles still to walk, the post last; empty at the post or with no plan.
    pub fn way_left(&self) -> &[Tile] {
        self.way.get(self.walked..).unwrap_or(&[])
    }

    /// What must still fall, in order, the target last; empty with no plan.
    pub fn falls(&self) -> &[Known] {
        &self.falls
    }

    /// What the next read must hold (module docs, "Reads").
    pub fn keep(&self) -> &[Known] {
        &self.keep
    }

    /// The passing candidates (module docs, "What it strikes"): economy structures within range 1
    /// of the way that it strikes in passing; the caller keeps their ids for the tick one comes
    /// into reach (`keep`).
    pub fn passing(&self) -> &[Known] {
        &self.passing
    }

    /// Whether the breach needs a whole read next tick to plan (module docs, "Reads").
    pub fn wants_whole(&self) -> bool {
        self.replan || self.state == State::Waiting
    }

    /// What the caller did not send of this tick's [`Orders`] (P11.5, ADR-065, this module's
    /// contract): a step not sent does not count as a failed step on the next tick, and a strike not
    /// sent is not taken for the one that felled what the next read lacks. Call it after
    /// [`Self::tick`], on the same tick.
    pub fn unsent(&mut self, step: bool, strike: bool) {
        if step {
            self.stepped = None;
        }
        if strike {
            self.struck = None;
        }
    }

    /// The breaker's tick (module docs, "One tick").
    pub fn tick(&mut self, v: &View<'_>, cfg: &BreakerConfig, s: &mut BreachScratch) -> Orders {
        let fell = self.forget_fallen(v);
        self.follow(v.at, cfg);
        if v.whole {
            self.plan(v, cfg, s);
        }
        let dismantle = self.strike(v);
        let step = self.step(v);
        self.struck = dismantle;
        self.stepped = step.map(|t| (v.at, t));
        self.fill_keep(v.at, step);
        Orders {
            dismantle,
            step,
            fell,
            state: self.state,
        }
    }

    /// Step 1 (module docs): forgets what is gone, opens its tile, and ends the plan when the target
    /// is gone. Returns what fell to the last tick's strike.
    fn forget_fallen(&mut self, v: &View<'_>) -> Option<Fell> {
        let keep = &self.keep;
        let gone = |k: &Known| (v.whole || keep.contains(k)) && k.find(v.buildings).is_none();
        let target = self.aim.map(|a| a.target);
        let struck = self.struck.take();
        let fell = struck.filter(|st| gone(&st.known)).map(|st| Fell {
            known: st.known,
            passing: st.passing,
            target: target == Some(st.known),
        });
        self.striking = struck.filter(|st| !gone(&st.known)).map(|st| st.known);
        for k in self.falls.iter().chain(&self.passing) {
            if gone(k) && k.blocks() && !k.tile.is_edge() && !self.opened.contains(&k.tile) {
                self.opened.push(k.tile);
            }
        }
        self.falls.retain(|k| !gone(k));
        self.passing.retain(|k| !gone(k));
        if target.is_some_and(|t| !self.falls.contains(&t)) {
            self.end_plan();
            self.detour.clear();
            self.state = State::Waiting;
        }
        fell
    }

    /// Step 2 (module docs): where the breaker stands against its plan, and a failed step's count.
    fn follow(&mut self, at: Tile, cfg: &BreakerConfig) {
        let stepped = self.stepped.take();
        let Some(aim) = self.aim else {
            return;
        };
        match stepped {
            Some((_, to)) if at == to => {
                self.walked = self.walked.saturating_add(1);
                self.stuck = None;
                self.closing = None;
                self.refused = None;
            }
            Some((from, to)) if at == from => {
                let n = match self.stuck {
                    Some((t, n)) if t == to => n.saturating_add(1),
                    _ => 1,
                };
                self.stuck = Some((to, n));
                if n >= cfg.stuck_ticks.max(1) {
                    // Go around on the next whole read; count again after it. A whole read is
                    // asked for only the first time: once the way around was refused, the
                    // caller's own whole reads weigh it again.
                    self.closing = Some(to);
                    self.stuck = Some((to, 0));
                    if self.refused != Some(to) {
                        self.replan = true;
                    }
                }
            }
            _ => {}
        }
        let here = match self.walked.checked_sub(1) {
            None => Some(aim.from),
            Some(i) => self.way.get(i).copied(),
        };
        if here != Some(at) {
            self.off = true;
            self.replan = true;
        }
    }

    /// Step 3 (module docs): plans from the breaker's tile on a whole read. The current target is
    /// the plan's, or with none the structure it struck on the last tick, so a structure struck in
    /// passing after the target fell is not left half broken.
    ///
    /// Uses: none directly; a detour's cap is `breaker.detour_steps` plain steps, each the profile's
    /// plain cost (`MOVE_COST_PLAIN` by default, V54).
    fn plan(&mut self, v: &View<'_>, cfg: &BreakerConfig, s: &mut BreachScratch) {
        let current = self
            .aim
            .map(|a| a.target)
            .or(self.striking)
            .and_then(|k| k.find(v.buildings))
            .map(|b| b.handle);
        self.open_tiles(v, &mut s.grid);
        let closing = self
            .closing
            .take()
            .filter(|&t| t != v.at && !self.detour.contains(&t));
        self.end_plan();
        self.passing.clear();
        self.replan = false;
        // The open way, with no tile closed: what every way around is measured against.
        s.target.close([]);
        let Some(open) = choose_from(v, current, cfg, s) else {
            self.detour.clear();
            self.state = if v.buildings.iter().any(is_target) {
                State::NoWay
            } else {
                State::Done
            };
            return;
        };
        self.lay(v, &open, s);
        let mut choice = open;
        // The ways around (module docs, "A step that fails"): each closed tile holds while the
        // way with all of them closed costs at most `breaker.detour_steps` plain steps more than
        // the open way.
        let cap = u64::from(cfg.detour_steps).saturating_mul(u64::from(v.profile.plain.max(1)));
        let within = |c: &Choice| c.cost <= open.cost.saturating_add(cap);
        if !self.detour.is_empty() {
            s.target.close(self.detour.iter().copied());
            match choose_from(v, current, cfg, s) {
                Some(c) if within(&c) => {
                    choice = c;
                    self.lay(v, &c, s);
                }
                _ => {
                    // The open way's tables are gone, but its way is laid.
                    self.detour.clear();
                }
            }
        }
        if let Some(t) = closing {
            s.target
                .close(self.detour.iter().copied().chain(std::iter::once(t)));
            match choose_from(v, current, cfg, s) {
                Some(around) if within(&around) => {
                    choice = around;
                    self.detour.push(t);
                    self.refused = None;
                    self.lay(v, &around, s);
                }
                _ => self.refused = Some(t),
            }
        }
        let Some(target) = v.buildings.get(choice.index) else {
            self.state = State::Waiting;
            return;
        };
        self.aim = Some(Aim {
            target: Known::of(target),
            post: choice.post,
            cost: choice.cost,
            from: v.at,
        });
        // The passing candidates: the targets within range 1 of the way, its start included, that
        // no rampart shields and that are not on the list of what must fall.
        s.near.fill(false);
        for t in std::iter::once(v.at).chain(self.way.iter().copied()) {
            for n in std::iter::once(t).chain(t.neighbors().map(|(_, n)| n)) {
                if let Some(cell) = s.near.get_mut(n.index()) {
                    *cell = true;
                }
            }
        }
        for b in v.buildings {
            let k = Known::of(b);
            if is_target(b)
                && s.near.get(b.tile.index()).copied().unwrap_or(false)
                && !self.falls.contains(&k)
                && !shielded(v.buildings, b.tile)
            {
                self.passing.push(k);
            }
        }
        self.state = State::Working;
    }

    /// Clears the plan; the passing candidates, what it opened and its failed steps stay, so the
    /// tick after the target falls can strike in passing.
    fn end_plan(&mut self) {
        self.aim = None;
        self.way.clear();
        self.walked = 0;
        self.falls.clear();
        self.off = false;
    }

    /// The way and what must fall for `c`, from the search it came from: the scratch's tables
    /// and grid must still be that search's.
    fn lay(&mut self, v: &View<'_>, c: &Choice, s: &mut BreachScratch) {
        in_the_way(
            v.buildings,
            c,
            &s.grid,
            &s.target,
            &mut s.tiles,
            &mut s.order,
        );
        self.way.clear();
        self.way.extend_from_slice(&s.tiles);
        self.falls.clear();
        self.falls.extend(
            s.order
                .iter()
                .filter_map(|&i| v.buildings.get(i))
                .map(Known::of),
        );
    }

    /// Copies the room's grid into `grid` with each opened tile walkable at its ground's cost,
    /// unless something that blocks stands there again; forgets the opened tiles the grid shows
    /// open (a scan since) or a read shows blocked again. A wall or another obstacle the read shows
    /// on a tile the grid has open (built since its scan) blocks the tile, so the search prices
    /// breaking it; a rampart is left as the grid has it, since a read does not say whether it is
    /// public (V313).
    ///
    /// Uses: none directly; the profile's costs are `MOVE_COST_PLAIN` and `MOVE_COST_SWAMP` by
    /// default (V54).
    fn open_tiles(&mut self, v: &View<'_>, grid: &mut CostGrid) {
        grid.copy_from(v.grid);
        let stands = |t: Tile| {
            v.buildings
                .iter()
                .any(|b| b.tile == t && Known::of(b).blocks())
        };
        self.opened.retain(|&t| !v.grid.walkable(t) && !stands(t));
        let p = v.profile.sanitized();
        for &t in &self.opened {
            let cost = match v.terrain.map(|g| g.kind(t)) {
                Some(TerrainKind::Wall) => continue,
                Some(TerrainKind::Swamp) => p.swamp,
                Some(TerrainKind::Plain) | None => p.plain,
            };
            grid.set_cost(t, cost);
        }
        for b in v.buildings {
            if b.kind != StructureType::Rampart && Known::of(b).blocks() && grid.walkable(b.tile) {
                grid.set_cost(b.tile, BLOCKED);
            }
        }
    }

    /// Step 4 (module docs, "What it strikes").
    fn strike(&self, v: &View<'_>) -> Option<Strike> {
        if v.dismantle == 0 {
            return None;
        }
        let reach = |k: &&Known| k.tile.range(v.at) <= 1;
        for k in self.falls.iter().filter(reach) {
            if let Some(b) = k.find(v.buildings) {
                return Some(Strike {
                    handle: b.handle,
                    known: *k,
                    passing: false,
                });
            }
        }
        let mut best: Option<((u64, usize), Strike)> = None;
        for k in self.passing.iter().filter(reach) {
            let Some(b) = k.find(v.buildings) else {
                continue;
            };
            if b.hits == 0 || shielded(v.buildings, k.tile) {
                continue;
            }
            let key = (
                break_ticks(u64::from(b.hits), v.dismantle).unwrap_or(u64::MAX),
                k.tile.index(),
            );
            if best.is_none_or(|(x, _)| key < x) {
                best = Some((
                    key,
                    Strike {
                        handle: b.handle,
                        known: *k,
                        passing: true,
                    },
                ));
            }
        }
        best.map(|(_, st)| st)
    }

    /// Step 4 (module docs, "Dismantle and step in one tick"): the way's next tile, once nothing
    /// that must fall stands on it and it is not about to be closed for a whole read it asked for.
    /// Into a tile whose way around was refused it keeps stepping, so it passes on the tick the
    /// tile frees.
    fn step(&self, v: &View<'_>) -> Option<Tile> {
        if self.aim.is_none() || self.off || v.fatigue > 0 {
            return None;
        }
        let next = *self.way.get(self.walked)?;
        (next.range(v.at) == 1
            && (self.closing != Some(next) || self.refused == Some(next))
            && !self.falls.iter().any(|k| k.tile == next))
        .then_some(next)
    }

    /// Step 5 (module docs, "Reads").
    fn fill_keep(&mut self, at: Tile, step: Option<Tile>) {
        let near = |t: Tile| t.range(at) <= 1 || step.is_some_and(|s| t.range(s) <= 1);
        self.keep.clear();
        for k in self.falls.iter().chain(&self.passing) {
            if near(k.tile) {
                self.keep.push(*k);
            }
        }
    }
}

/// P11.2's search from the breaker's tile on the scratch's grid, and its choice.
fn choose_from(
    v: &View<'_>,
    current: Option<ObjectHandle>,
    cfg: &BreakerConfig,
    s: &mut BreachScratch,
) -> Option<Choice> {
    search(
        v.buildings,
        &s.grid,
        v.at,
        v.dismantle,
        v.profile.plain,
        &mut s.target,
    );
    choose(v.buildings, current, &s.grid, cfg.retarget_pct, &s.target)
}
