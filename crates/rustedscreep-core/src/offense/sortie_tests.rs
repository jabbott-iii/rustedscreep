//! Tests of the sortie's state machine and its pure pieces (P10.6, ADR-058). Expected values come
//! from the constants and the config, never bare literals, except the tiles of each scenario.

use rustedscreep_consts::extra::BODYPART_HITS;
use rustedscreep_consts::{
    ATTACK_POWER, CONTAINER_HITS, CREEP_LIFE_TIME, CREEP_PART_MAX_ENERGY, LAB_BOOST_ENERGY,
    MOVE_COST_PLAIN, MOVE_COST_ROAD, MOVE_COST_SWAMP, Part, Position, REPAIR_POWER, ROOM_AREA,
    ROOM_SIZE, ResourceType, RoomCoordinate, RoomName, StructureType, TOWER_ENERGY_COST,
    TOWER_POWER_ATTACK,
};

use super::formation::{MAX_MEMBERS, Member};
use super::sim::{Judging, Why, judge};
use super::sortie::*;
use crate::config::{OFFENSE_MMO, OffenseConfig};
use crate::movement::{CostGrid, CostProfile, Footprint, TerrainGrid, Tile};
use crate::snapshot::{
    BodyPartRead, ObjectHandle, ObjectKey, ObjectKind, ObjectRow, ObjectStatic, Snapshot,
    TickContext,
};

const ROOM: &str = "E5N5";

/// The movement profile's plain step cost (`MOVE_COST_PLAIN`), for the breach grid.
const PLAIN: u8 = MOVE_COST_PLAIN as u8;

fn room() -> RoomName {
    ROOM.parse().expect("room")
}

fn tile(x: u8, y: u8) -> Tile {
    Tile::new(x, y).expect("tile")
}

fn at(t: Tile) -> Position {
    Position::new(
        RoomCoordinate::new(t.x()).expect("x"),
        RoomCoordinate::new(t.y()).expect("y"),
        room(),
    )
}

fn plain(part: Part) -> BodyPartRead {
    BodyPartRead { part, boost: None }
}

fn body(runs: &[(Part, usize)]) -> Vec<BodyPartRead> {
    runs.iter()
        .flat_map(|&(p, n)| std::iter::repeat_n(plain(p), n))
        .collect()
}

fn full(parts: &[BodyPartRead]) -> u32 {
    u32::try_from(parts.len()).expect("small") * BODYPART_HITS
}

fn rates() -> CostProfile {
    let c = |v: u32| u8::try_from(v).expect("small");
    CostProfile {
        road: c(MOVE_COST_ROAD),
        plain: c(MOVE_COST_PLAIN),
        swamp: c(MOVE_COST_SWAMP),
    }
}

/// An open room's grid with `blocked` tiles blocked (the room's grid blocks every structure that
/// is an obstacle, and another player's rampart).
fn grid(blocked: &[Tile]) -> CostGrid {
    let raw = vec![0u8; ROOM_AREA];
    let terrain = TerrainGrid::from_row_major(&raw).expect("length");
    let mut g = CostGrid::default();
    g.build(
        &terrain,
        blocked.iter().map(|&t| (t, Footprint::Blocked)),
        rates(),
    );
    g
}

/// Object handles for the buildings of a test: pushed into a snapshot's objects.
struct Handles {
    snap: Snapshot,
    next: u128,
}

impl Handles {
    fn new() -> Self {
        let mut snap = Snapshot::default();
        snap.begin(TickContext::default());
        Self { snap, next: 1 }
    }

    fn handle(&mut self, t: Tile) -> ObjectHandle {
        self.next += 1;
        self.snap
            .objects
            .push(
                ObjectKey(self.next),
                || {
                    Ok(ObjectStatic {
                        kind: ObjectKind::Hostile(StructureType::Extension),
                        pos: at(t),
                    })
                },
                ObjectRow::default(),
            )
            .expect("pushed")
    }

    fn building(&mut self, kind: StructureType, t: Tile, hits: u32) -> Building {
        Building {
            handle: self.handle(t),
            kind,
            tile: t,
            hits,
            hits_max: hits,
            energy: if kind == StructureType::Tower {
                TOWER_ENERGY_COST
            } else {
                0
            },
        }
    }
}

fn cfg() -> OffenseConfig {
    OFFENSE_MMO
}

// ----- The state machine ---------------------------------------------------------------------

/// Facts of a whole squad of `n` members out, with nothing wrong.
fn calm(n: u32) -> Facts {
    Facts {
        alive: n,
        out: n,
        wanted: n,
        ..Facts::default()
    }
}

/// Stage's exit: every member out goes to Boost with boosts, to Approach without; fewer wait.
#[test]
fn stage_leaves_once_every_member_is_out() {
    let c = cfg();
    let mut f = calm(4);
    assert_eq!(
        next(Phase::Stage, 0, 0, 1, &f, &c),
        Next::Go(Phase::Approach)
    );
    f.boosts = true;
    assert_eq!(next(Phase::Stage, 0, 0, 1, &f, &c), Next::Go(Phase::Boost));
    f.out = 3;
    assert_eq!(next(Phase::Stage, 0, 0, 1, &f, &c), Next::Stay);
    // Before the first member exists, a stage waits rather than ends.
    let none = Facts {
        wanted: 4,
        ..Facts::default()
    };
    assert_eq!(next(Phase::Stage, 0, 0, 1, &none, &c), Next::Stay);
}

/// Uses: `offense.stage_ticks`, `offense.boost_ticks`. Each phase's time limit, counted from the
/// launch for Stage and from the phase's start for Boost.
#[test]
fn stage_and_boost_time_out() {
    let c = cfg();
    let mut f = calm(4);
    f.out = 2;
    let launched = 100;
    assert_eq!(
        next(
            Phase::Stage,
            launched,
            launched,
            launched + c.stage_ticks - 1,
            &f,
            &c
        ),
        Next::Stay
    );
    assert_eq!(
        next(
            Phase::Stage,
            launched,
            launched,
            launched + c.stage_ticks,
            &f,
            &c
        ),
        Next::Abort(Abort::StageTime)
    );
    let f = calm(4);
    let since = 5_000;
    assert_eq!(
        next(Phase::Boost, since, 0, since + c.boost_ticks - 1, &f, &c),
        Next::Stay
    );
    assert_eq!(
        next(Phase::Boost, since, 0, since + c.boost_ticks, &f, &c),
        Next::Abort(Abort::BoostTime)
    );
    let mut done = calm(4);
    done.boosted = true;
    assert_eq!(
        next(Phase::Boost, since, 0, since + c.boost_ticks, &done, &c),
        Next::Go(Phase::Approach),
        "boosted on the last tick still goes"
    );
    let mut short = calm(4);
    short.short = Some((ResourceType::CatalyzedGhodiumAlkalide, 30));
    assert_eq!(
        next(Phase::Boost, since, 0, since + 1, &short, &c),
        Next::Abort(Abort::Short {
            compound: ResourceType::CatalyzedGhodiumAlkalide,
            missing: 30
        })
    );
}

/// The aborts before the fight: a barred target, a death, a threat at home (not once on the way),
/// and in Approach a missing way, a verdict and too little life.
#[test]
fn the_aborts_before_the_fight() {
    let c = cfg();
    for phase in [Phase::Stage, Phase::Boost, Phase::Approach] {
        for bar in [Bar::Ally, Bar::SafeMode, Bar::Closed, Bar::Lost] {
            let mut f = calm(2);
            f.bar = Some(bar);
            assert_eq!(
                next(phase, 0, 0, 1, &f, &c),
                Next::Abort(Abort::Target(bar))
            );
        }
        let mut f = calm(2);
        f.died = true;
        assert_eq!(next(phase, 0, 0, 1, &f, &c), Next::Abort(Abort::Death));
        let mut f = calm(2);
        f.threat = true;
        let expect = if phase == Phase::Approach {
            Next::Stay
        } else {
            Next::Abort(Abort::Threat)
        };
        assert_eq!(next(phase, 0, 0, 1, &f, &c), expect, "{phase:?}");
    }
    let mut f = calm(2);
    f.no_way = true;
    assert_eq!(
        next(Phase::Approach, 0, 0, 1, &f, &c),
        Next::Abort(Abort::NoWay)
    );
    let mut f = calm(2);
    f.verdict = Some(Why::Loss);
    assert_eq!(
        next(Phase::Approach, 0, 0, 1, &f, &c),
        Next::Abort(Abort::Verdict(Why::Loss))
    );
    let mut f = calm(2);
    f.life_short = true;
    assert_eq!(
        next(Phase::Approach, 0, 0, 1, &f, &c),
        Next::Abort(Abort::Life)
    );
    // A squad already formed in the room fights rather than turning back for its life.
    f.formed = true;
    f.strike = Some(Strike::Objective);
    assert_eq!(
        next(Phase::Approach, 0, 0, 1, &f, &c),
        Next::Go(Phase::Clear)
    );
}

/// P11.5 (ADR-065): a siege breaker's approach ends when its judgment before it goes in fails
/// (`Facts::leave`), wherever it stands, and when it enters a room an armed defender or a power
/// creep holds (`Facts::defended`, set only once it is in the room); formed with neither, it
/// breaches.
#[test]
fn a_breaker_turns_back_when_not_ready_or_defended() {
    use super::breaker_survival::Why as BreakerWhy;
    let c = cfg();
    let mut f = calm(1);
    f.leave = Some(BreakerWhy::Life);
    assert_eq!(
        next(Phase::Approach, 0, 0, 1, &f, &c),
        Next::Abort(Abort::Breaker(BreakerWhy::Life))
    );
    f.formed = true;
    f.strike = Some(Strike::Barrier);
    assert_eq!(
        next(Phase::Approach, 0, 0, 1, &f, &c),
        Next::Abort(Abort::Breaker(BreakerWhy::Life)),
        "formed or not"
    );
    f.leave = None;
    f.defended = true;
    assert_eq!(
        next(Phase::Approach, 0, 0, 1, &f, &c),
        Next::Abort(Abort::Defended)
    );
    f.defended = false;
    assert_eq!(
        next(Phase::Approach, 0, 0, 1, &f, &c),
        Next::Go(Phase::Breach)
    );
}

/// The approach's exit follows the strike: a barrier to Breach, an objective to Clear, nothing
/// to Leave; the fight phases move between Breach and Clear the same way.
#[test]
fn the_fight_follows_the_strike() {
    let c = cfg();
    let mut f = calm(4);
    f.formed = true;
    for (strike, phase) in [
        (Some(Strike::Barrier), Phase::Breach),
        (Some(Strike::Objective), Phase::Clear),
        (None, Phase::Leave),
    ] {
        f.strike = strike;
        assert_eq!(next(Phase::Approach, 0, 0, 1, &f, &c), Next::Go(phase));
    }
    for from in [Phase::Breach, Phase::Clear] {
        for (strike, to) in [
            (Some(Strike::Barrier), Phase::Breach),
            (Some(Strike::Objective), Phase::Clear),
            (None, Phase::Leave),
        ] {
            f.strike = strike;
            let expect = if to == from { Next::Stay } else { Next::Go(to) };
            assert_eq!(next(from, 0, 0, 1, &f, &c), expect, "{from:?} {strike:?}");
        }
    }
}

/// A cleared room leaves as cleared, not on a verdict: a battle with nothing left to strike
/// destroys nothing, which would read as an abort.
#[test]
fn a_cleared_room_leaves_without_an_abort() {
    let c = cfg();
    for phase in [Phase::Breach, Phase::Clear] {
        let mut f = calm(4);
        f.strike = None;
        f.verdict = Some(Why::Nothing);
        f.tough = true;
        assert_eq!(next(phase, 0, 0, 1, &f, &c), Next::Go(Phase::Leave));
        f.bar = Some(Bar::Ally);
        assert_eq!(
            next(phase, 0, 0, 1, &f, &c),
            Next::Abort(Abort::Target(Bar::Ally))
        );
    }
}

/// The fight's aborts: a barred target, a member's TOUGH gone, the verdict; a death alone is not
/// one (it starts a verdict), and a threat at home does not call the squad back.
#[test]
fn the_aborts_in_the_fight() {
    let c = cfg();
    for phase in [Phase::Breach, Phase::Clear] {
        let mut f = calm(4);
        f.strike = Some(Strike::Objective);
        f.died = true;
        f.threat = true;
        let stay = if phase == Phase::Clear {
            Next::Stay
        } else {
            Next::Go(Phase::Clear)
        };
        assert_eq!(next(phase, 0, 0, 1, &f, &c), stay);
        let mut b = f;
        b.bar = Some(Bar::SafeMode);
        assert_eq!(
            next(phase, 0, 0, 1, &b, &c),
            Next::Abort(Abort::Target(Bar::SafeMode))
        );
        let mut t = f;
        t.tough = true;
        assert_eq!(next(phase, 0, 0, 1, &t, &c), Next::Abort(Abort::Tough));
        let mut v = f;
        v.verdict = Some(Why::Nothing);
        assert_eq!(
            next(phase, 0, 0, 1, &v, &c),
            Next::Abort(Abort::Verdict(Why::Nothing))
        );
    }
}

/// Turning `offense.enabled` off sends every sortie out home, in every phase but Leave.
#[test]
fn turning_offense_off_leaves() {
    let c = cfg();
    for phase in [
        Phase::Stage,
        Phase::Boost,
        Phase::Approach,
        Phase::Breach,
        Phase::Clear,
    ] {
        let mut f = calm(2);
        f.off = true;
        f.strike = Some(Strike::Objective);
        assert_eq!(
            next(phase, 0, 0, 1, &f, &c),
            Next::Abort(Abort::Off),
            "{phase:?}"
        );
    }
    let mut f = calm(2);
    f.off = true;
    assert_eq!(next(Phase::Leave, 0, 0, 1, &f, &c), Next::Stay);
}

/// No member left ends any phase but a stage still waiting for its first spawn; Leave stays
/// while members walk home.
#[test]
fn no_member_left_ends_the_sortie() {
    let c = cfg();
    for phase in [
        Phase::Boost,
        Phase::Approach,
        Phase::Breach,
        Phase::Clear,
        Phase::Leave,
    ] {
        let f = Facts {
            wanted: 4,
            ..Facts::default()
        };
        assert_eq!(next(phase, 0, 0, 1, &f, &c), Next::Done, "{phase:?}");
    }
    assert_eq!(next(Phase::Leave, 0, 0, 1, &calm(1), &c), Next::Stay);
}

// ----- What is struck first -------------------------------------------------------------------

/// The user's "Towers, spawns, value": towers nearest first, spawns nearest first, then the rest
/// by build cost a hit; barriers, roads and the controller are never objectives.
///
/// Uses: `StructureType::construction_cost` (CONSTRUCTION_COST), `initial_hits`.
#[test]
fn objectives_come_in_the_users_order() {
    let mut h = Handles::new();
    let from = tile(10, 10);
    let hits = |k: StructureType| k.initial_hits().expect("hits");
    let b = vec![
        h.building(
            StructureType::Extension,
            tile(12, 10),
            hits(StructureType::Extension),
        ),
        h.building(
            StructureType::Tower,
            tile(30, 30),
            hits(StructureType::Tower),
        ),
        h.building(StructureType::Lab, tile(40, 10), hits(StructureType::Lab)),
        h.building(
            StructureType::Spawn,
            tile(11, 11),
            hits(StructureType::Spawn),
        ),
        h.building(
            StructureType::Tower,
            tile(14, 10),
            hits(StructureType::Tower),
        ),
        h.building(StructureType::Rampart, tile(12, 12), 10_000),
        h.building(StructureType::Wall, tile(13, 13), 10_000),
        Building::of_container(h.handle(tile(20, 20)), tile(20, 20), CONTAINER_HITS),
        h.building(StructureType::Road, tile(15, 15), 5_000),
        h.building(StructureType::Controller, tile(25, 25), 1),
    ];
    let mut order = Vec::new();
    objectives(&b, from, &mut order);
    let kinds: Vec<StructureType> = order.iter().map(|&i| b[i].kind).collect();
    // Towers (the nearer first), the spawn, then by build cost a hit: a lab's (its cost over its
    // hits) passes an extension's, which passes a container's.
    let per_hit = |k: StructureType, hits: u32| {
        u64::from(k.construction_cost().expect("cost")) * 1_000 / u64::from(hits)
    };
    assert!(
        per_hit(StructureType::Lab, hits(StructureType::Lab))
            > per_hit(StructureType::Extension, hits(StructureType::Extension))
    );
    assert!(
        per_hit(StructureType::Extension, hits(StructureType::Extension))
            > per_hit(StructureType::Container, CONTAINER_HITS)
    );
    assert_eq!(
        kinds,
        vec![
            StructureType::Tower,
            StructureType::Tower,
            StructureType::Spawn,
            StructureType::Lab,
            StructureType::Extension,
            StructureType::Container,
        ]
    );
    assert_eq!(b[order[0]].tile, tile(14, 10), "the nearer tower first");
}

/// Uses: ATTACK_POWER, MOVE_COST_PLAIN. Breaking costs a plain step for each tick it takes, and one
/// step more, at most 254: a tick spent breaking is priced as a tick spent walking (the audit's M1).
#[test]
fn a_barrier_costs_its_ticks_to_break() {
    let attack = 20 * ATTACK_POWER;
    let plain = u8::try_from(MOVE_COST_PLAIN).expect("small");
    let p = u32::from(plain);
    let cost = |hits: u32| u32::from(barrier_cost(hits, attack, plain));
    assert_eq!(cost(attack), 2 * p);
    assert_eq!(cost(attack + 1), 3 * p);
    assert_eq!(cost(1), 2 * p);
    assert_eq!(cost(u32::MAX), 254);
    assert_eq!(barrier_cost(1, 0, plain), 254);
    // Breaking for `t` ticks costs as much as walking `t + 1` plain tiles.
    for t in 1..=10 {
        assert_eq!(cost(t * attack), (t + 1) * p);
    }
}

/// A rampart on the objective's tile shields it (V520): it is struck first.
#[test]
fn a_rampart_on_the_objective_is_struck_first() {
    let mut h = Handles::new();
    let spawn = h.building(StructureType::Spawn, tile(25, 25), 5_000);
    let rampart = h.building(StructureType::Rampart, tile(25, 25), 100_000);
    let b = vec![spawn, rampart];
    let g = grid(&[tile(25, 25)]);
    let mut order = Vec::new();
    objectives(&b, tile(10, 25), &mut order);
    let mut s = StrikeScratch::default();
    let got = choose_strike(
        &b,
        &order,
        &g,
        false,
        tile(10, 25),
        ATTACK_POWER,
        PLAIN,
        &mut s,
    );
    assert_eq!(got, Some((1, Strike::Barrier)));
}

/// A wall line across the room with two weak walls side by side: the squad behind it breaks a weak
/// one (a quad's block, two tiles wide, crosses where its costlier tile is cheapest); with every
/// wall strong and a gap in the line it walks around and strikes the objective.
#[test]
fn a_wall_line_is_breached_where_it_is_cheapest() {
    for quad in [false, true] {
        let mut h = Handles::new();
        let mut b = vec![h.building(StructureType::Spawn, tile(25, 40), 5_000)];
        let mut blocked = vec![tile(25, 40)];
        for x in 1..ROOM_SIZE - 1 {
            // Two weak walls side by side, so a quad's 2×2 block fits through them too.
            let hits = if (30..=31).contains(&x) {
                1_000
            } else {
                3_000_000
            };
            b.push(h.building(StructureType::Wall, tile(x, 20), hits));
            blocked.push(tile(x, 20));
        }
        let g = grid(&blocked);
        let mut order = Vec::new();
        let from = tile(25, 10);
        objectives(&b, from, &mut order);
        let mut s = StrikeScratch::default();
        let attack = 10 * ATTACK_POWER;
        let got =
            choose_strike(&b, &order, &g, quad, from, attack, PLAIN, &mut s).expect("a strike");
        assert_eq!(got.1, Strike::Barrier, "quad {quad}");
        let wall = b[got.0];
        assert_eq!(wall.kind, StructureType::Wall);
        assert!(
            (30..=31).contains(&wall.tile.x()),
            "quad {quad}: {:?}",
            wall.tile
        );
        // With every wall strong and a gap three tiles wide, the way around costs nothing to
        // break.
        let gap: Vec<Building> = b
            .iter()
            .copied()
            .filter(|w| !(w.kind == StructureType::Wall && (39..=41).contains(&w.tile.x())))
            .map(|mut w| {
                if w.kind == StructureType::Wall {
                    w.hits = 3_000_000;
                }
                w
            })
            .collect();
        let open: Vec<Tile> = blocked
            .iter()
            .copied()
            .filter(|t| !(t.y() == 20 && (39..=41).contains(&t.x())))
            .collect();
        let g = grid(&open);
        let mut order = Vec::new();
        objectives(&gap, from, &mut order);
        let got =
            choose_strike(&gap, &order, &g, quad, from, attack, PLAIN, &mut s).expect("a strike");
        assert_eq!(got.1, Strike::Objective, "quad {quad}");
        assert_eq!(gap[got.0].kind, StructureType::Spawn);
    }
}

// ----- The squad's tick -----------------------------------------------------------------------

/// A duo next to its target: the attacker strikes it, the healer heals the member carrying the
/// loss (ADR-055 amendment 1), and the duo holds (arrived) without trading places when nothing
/// gains from it.
#[test]
fn a_duo_strikes_and_heals_at_its_target() {
    let c = cfg();
    let att = body(&[(Part::Tough, 2), (Part::Attack, 10), (Part::Move, 12)]);
    let heal = body(&[(Part::Heal, 6), (Part::Move, 6)]);
    let target = tile(25, 20);
    let members = [
        SquadMember {
            member: Member {
                pos: at(tile(25, 21)),
                hits: full(&att) - 300,
                fatigue: 0,
                parts: &att,
            },
            attacker: true,
        },
        SquadMember {
            member: Member {
                pos: at(tile(25, 22)),
                hits: full(&heal),
                fatigue: 0,
                parts: &heal,
            },
            attacker: false,
        },
    ];
    let g = grid(&[target]);
    let mut s = StrikeScratch::default();
    assert!(approach_field(&g, false, target, &mut s));
    let o = squad_orders(&members, target, &[], &[], &g, &s, |_| false, &c);
    assert_eq!(o.strikes[..2], [true, false]);
    let h = o.heals[1].expect("the healer heals");
    assert_eq!(h.target, 0, "the member carrying the loss first");
    assert!(!h.ranged);
    assert!(o.heals[0].is_none(), "an attacker never heals");
    assert_eq!(o.hold, Some(super::formation::Hold::Arrived));
}

/// A duo two tiles off its target steps toward it as a train.
#[test]
fn a_duo_away_from_its_target_steps_toward_it() {
    let c = cfg();
    let att = body(&[(Part::Attack, 10), (Part::Move, 10)]);
    let heal = body(&[(Part::Heal, 5), (Part::Move, 5)]);
    let target = tile(25, 10);
    let members = [
        SquadMember {
            member: Member {
                pos: at(tile(25, 14)),
                hits: full(&att),
                fatigue: 0,
                parts: &att,
            },
            attacker: true,
        },
        SquadMember {
            member: Member {
                pos: at(tile(25, 15)),
                hits: full(&heal),
                fatigue: 0,
                parts: &heal,
            },
            attacker: false,
        },
    ];
    let g = grid(&[target]);
    let mut s = StrikeScratch::default();
    assert!(approach_field(&g, false, target, &mut s));
    let o = squad_orders(&members, target, &[], &[], &g, &s, |_| false, &c);
    assert!(o.moves[0].is_some() && o.moves[1].is_some(), "{o:?}");
    assert_eq!(o.strikes[..2], [false, false]);
}

/// Uses: BODYPART_HITS. TOUGH is gone once the hits are at most the other parts'.
#[test]
fn tough_is_gone_once_its_hits_are_spent() {
    let parts = body(&[(Part::Tough, 4), (Part::Attack, 10), (Part::Move, 10)]);
    let others = full(&parts) - 4 * BODYPART_HITS;
    let m = |hits| Member {
        pos: at(tile(5, 5)),
        hits,
        fatigue: 0,
        parts: &parts,
    };
    assert!(!tough_gone(&m(others + 1)));
    assert!(tough_gone(&m(others)));
    let no_tough = body(&[(Part::Attack, 2), (Part::Move, 2)]);
    assert!(!tough_gone(&Member {
        pos: at(tile(5, 5)),
        hits: 1,
        fatigue: 0,
        parts: &no_tough,
    }));
}

/// The formation's shapes: a duo on adjacent tiles, a quad on one 2×2 block.
#[test]
fn formed_shapes() {
    let p = body(&[(Part::Move, 1)]);
    let m = |x, y| Member {
        pos: at(tile(x, y)),
        hits: full(&p),
        fatigue: 0,
        parts: &p,
    };
    assert!(formed(&[m(5, 5), m(6, 6)]));
    assert!(!formed(&[m(5, 5), m(7, 5)]));
    assert!(formed(&[m(5, 5), m(6, 5), m(5, 6), m(6, 6)]));
    assert!(!formed(&[m(5, 5), m(6, 5), m(5, 6), m(7, 6)]));
    assert!(formed(&[m(5, 5), m(6, 5), m(6, 6)]), "three on one block");
}

// ----- Costs and the battle -------------------------------------------------------------------

/// Uses: BODYPART_COST (`Part::cost`), CREEP_PART_MAX_ENERGY, CREEP_LIFE_TIME, LAB_BOOST_ENERGY
/// (V541, V542). The engine floors each resource's total once (`_die.js`, the audit's L1): a body
/// of 25 MOVE and 25 ATTACK at 1000 ticks left returns the floor of the exact sum, which a floor
/// per part would undercount.
#[test]
fn a_recycle_returns_the_life_left() {
    let parts = vec![
        BodyPartRead {
            part: Part::Tough,
            boost: Some(ResourceType::CatalyzedGhodiumAlkalide),
        },
        plain(Part::Attack),
        plain(Part::Move),
    ];
    assert_eq!(
        member_cost(&parts),
        u64::from(Part::Tough.cost() + Part::Attack.cost() + Part::Move.cost() + LAB_BOOST_ENERGY)
    );
    let life = u64::from(CREEP_LIFE_TIME);
    // The exact sum in units of 1 / life, floored once.
    let exact = |body: &[BodyPartRead], ttl: u32| {
        let ttl = u64::from(ttl);
        let cap = u64::from(CREEP_PART_MAX_ENERGY) * life;
        let sum: u64 = body
            .iter()
            .map(|p| {
                (u64::from(p.part.cost()) * ttl).min(cap)
                    + if p.boost.is_some() {
                        u64::from(LAB_BOOST_ENERGY) * ttl
                    } else {
                        0
                    }
            })
            .sum();
        sum / life
    };
    for ttl in [
        0,
        1,
        CREEP_LIFE_TIME / 3,
        CREEP_LIFE_TIME / 2,
        CREEP_LIFE_TIME,
    ] {
        assert_eq!(recycle_energy(&parts, ttl), exact(&parts, ttl), "ttl {ttl}");
    }
    let big = body(&[(Part::Move, 25), (Part::Attack, 25)]);
    let per_part: u64 = big
        .iter()
        .map(|p| (u64::from(p.part.cost()) * 1_000 / life).min(u64::from(CREEP_PART_MAX_ENERGY)))
        .sum();
    assert_eq!(recycle_energy(&big, 1_000), exact(&big, 1_000));
    assert!(
        recycle_energy(&big, 1_000) > per_part,
        "the total is floored once"
    );
}

/// Uses: REPAIR_POWER and the `BOOSTS` table's repair multipliers. A foe's repair counts each live
/// WORK part, boosted ones by their multiplier rounded up.
#[test]
fn a_foes_repair_counts_its_live_work_parts() {
    let parts = vec![
        plain(Part::Work),
        BodyPartRead {
            part: Part::Work,
            boost: Some(ResourceType::CatalyzedLemergiumAcid),
        },
        plain(Part::Move),
    ];
    let m = match ResourceType::CatalyzedLemergiumAcid.boost() {
        Some(rustedscreep_consts::Boost::BuildAndRepair(m)) => m,
        other => panic!("{other:?}"),
    };
    let boosted = (REPAIR_POWER as f32 * m).ceil() as u32;
    let f = Foe::of(tile(5, 5), &parts, full(&parts));
    assert_eq!(f.repair, REPAIR_POWER + boosted);
    // With the first part destroyed, only the boosted WORK part repairs.
    let f = Foe::of(tile(5, 5), &parts, full(&parts) - BODYPART_HITS);
    assert_eq!(f.repair, boosted);
}

/// The battle from a read counts the towers with the energy to fire and the foes' repair, puts the
/// strike target first, and judges as `judge` does when played in slices.
#[test]
fn the_battle_from_a_read() {
    let c = cfg();
    let mut h = Handles::new();
    let att = body(&[(Part::Tough, 2), (Part::Attack, 20), (Part::Move, 22)]);
    let heal = body(&[(Part::Heal, 10), (Part::Move, 10)]);
    let members = [
        (
            SquadMember {
                member: Member {
                    pos: at(tile(20, 20)),
                    hits: full(&att),
                    fatigue: 0,
                    parts: &att,
                },
                attacker: true,
            },
            member_cost(&att),
        ),
        (
            SquadMember {
                member: Member {
                    pos: at(tile(20, 21)),
                    hits: full(&heal),
                    fatigue: 0,
                    parts: &heal,
                },
                attacker: false,
            },
            member_cost(&heal),
        ),
    ];
    let mut dry = h.building(StructureType::Tower, tile(30, 30), 3_000);
    dry.energy = TOWER_ENERGY_COST - 1;
    let wet = h.building(StructureType::Tower, tile(25, 25), 3_000);
    let rampart = h.building(StructureType::Rampart, tile(20, 19), 50_000);
    let ext = h.building(StructureType::Extension, tile(22, 22), 1_000);
    let b = vec![dry, wet, rampart, ext];
    let worker = body(&[(Part::Work, 5), (Part::Move, 5)]);
    let foes = [Foe::of(tile(10, 10), &worker, full(&worker))];
    let mut order = Vec::new();
    objectives(&b, tile(20, 20), &mut order);
    let mut battle = RoomBattle::default();
    battle.fill(&members, &b, Some(2), &order, &foes, CREEP_LIFE_TIME, false);
    assert_eq!(battle.towers(), 1, "only the tower with energy");
    let whole = battle.with(|bt| {
        assert_eq!(bt.foe_repair, 5 * REPAIR_POWER);
        assert_eq!(bt.objectives[0].kind, StructureType::Rampart);
        assert_eq!(bt.objectives[0].value, 0);
        assert!(bt.squad[0].strikes && !bt.squad[1].strikes);
        judge(bt, &c)
    });
    let mut j = Judging::default();
    battle.with(|bt| j.start(bt, &c));
    let sliced = loop {
        if let Some(v) = battle.with(|bt| j.step(bt, &c, c.judge_plays)) {
            break v;
        }
    };
    assert_eq!(sliced, whole);
    let _ = TOWER_POWER_ATTACK;
}

// ----- Scenarios: every phase against a simulated target, and an abort ------------------------

/// A small world for the scenarios: a duo whose members spawn, boost, walk, fight a rampart and a
/// spawn behind it (its hits taken by the squad's strikes as the engine would: `ATTACK_POWER` a
/// live part, the rampart taking the hit for the spawn on its tile, V520), and walk home.
struct Scenario {
    cfg: OffenseConfig,
    now: u32,
    phase: Phase,
    since: u32,
    launched: u32,
    spawned: u32,
    boosted: bool,
    walk_left: u32,
    in_room: bool,
    pos: [Tile; 2],
    hits: [u32; 2],
    buildings: Vec<Building>,
    log: Vec<Phase>,
    aborted: Option<Abort>,
    tower: Option<Building>,
}

impl Scenario {
    fn new(cfg: OffenseConfig, tower: bool) -> Self {
        let mut h = Handles::new();
        let spawn = h.building(StructureType::Spawn, tile(25, 25), 5_000);
        let rampart = h.building(StructureType::Rampart, tile(25, 25), 9_000);
        let tower = tower.then(|| h.building(StructureType::Tower, tile(25, 30), 3_000));
        // The handles stay valid: the snapshot that issued them is dropped, but a handle is a plain
        // value and the scenario only compares them.
        let mut buildings = vec![spawn, rampart];
        buildings.extend(tower);
        Self {
            cfg,
            now: 1_000,
            phase: Phase::Stage,
            since: 1_000,
            launched: 1_000,
            spawned: 0,
            boosted: false,
            walk_left: 60,
            in_room: false,
            pos: [tile(25, 10), tile(25, 9)],
            hits: [0; 2],
            buildings,
            log: vec![Phase::Stage],
            aborted: None,
            tower,
        }
    }

    /// Runs until the sortie ends or `limit` ticks pass, with the duo `bodies`.
    fn run(&mut self, bodies: [&[BodyPartRead]; 2], limit: u32) {
        let mut scratch = StrikeScratch::default();
        for _ in 0..limit {
            self.now += 1;
            // The world moves on: a member spawns every 150 ticks, boosts land, the walk shortens.
            if self.phase == Phase::Stage && (self.now - self.launched).is_multiple_of(150) {
                self.spawned = (self.spawned + 1).min(2);
                if self.spawned == 2 {
                    self.hits = [full(bodies[0]), full(bodies[1])];
                }
            }
            if self.phase == Phase::Boost && self.now - self.since > 20 {
                self.boosted = true;
            }
            if self.phase == Phase::Approach {
                self.walk_left = self.walk_left.saturating_sub(1);
                self.in_room = self.walk_left == 0;
            }
            let members: Vec<SquadMember<'_>> = (0..usize::try_from(self.spawned).unwrap_or(0))
                .map(|i| SquadMember {
                    member: Member {
                        pos: at(self.pos[i]),
                        hits: self.hits[i],
                        fatigue: 0,
                        parts: bodies[i],
                    },
                    attacker: i == 0,
                })
                .collect();
            let alive = members.iter().filter(|m| m.member.hits > 0).count() as u32;
            let mut f = Facts {
                alive: if self.phase == Phase::Stage {
                    self.spawned
                } else {
                    alive
                },
                out: self.spawned,
                wanted: 2,
                boosts: true,
                boosted: self.boosted,
                formed: self.in_room,
                ..Facts::default()
            };
            // The strike and the verdict in the room.
            let blocked: Vec<Tile> = self.buildings.iter().map(|b| b.tile).collect();
            let g = grid(&blocked);
            let mut order = Vec::new();
            let strike = if self.in_room {
                objectives(&self.buildings, self.pos[0], &mut order);
                let attack = members[0].member.power().melee_damage();
                choose_strike(
                    &self.buildings,
                    &order,
                    &g,
                    false,
                    self.pos[0],
                    attack,
                    PLAIN,
                    &mut scratch,
                )
            } else {
                None
            };
            if self.in_room {
                f.strike = strike.map(|(_, k)| k);
                let costs: Vec<(SquadMember<'_>, u64)> = members
                    .iter()
                    .map(|m| (*m, member_cost(m.member.parts)))
                    .collect();
                let mut battle = RoomBattle::default();
                battle.fill(
                    &costs,
                    &self.buildings,
                    strike.map(|(i, _)| i),
                    &order,
                    &[],
                    CREEP_LIFE_TIME,
                    false,
                );
                f.verdict = battle.with(|b| judge(b, &self.cfg)).abort;
            }
            if self.phase == Phase::Leave {
                // Walking home and recycled after 30 ticks.
                if self.now - self.since > 30 {
                    f.alive = 0;
                }
            }
            match next(
                self.phase,
                self.since,
                self.launched,
                self.now,
                &f,
                &self.cfg,
            ) {
                Next::Stay => {}
                Next::Go(to) => {
                    self.phase = to;
                    self.since = self.now;
                    self.log.push(to);
                }
                Next::Abort(why) => {
                    self.aborted = Some(why);
                    self.phase = Phase::Leave;
                    self.since = self.now;
                    self.log.push(Phase::Leave);
                }
                Next::Done => return,
            }
            // The fight: the squad's orders, then the engine's strike.
            if self.phase.fights()
                && let Some((i, _)) = strike
            {
                let target = self.buildings[i];
                assert!(approach_field(&g, false, target.tile, &mut scratch));
                let o = squad_orders(
                    &members,
                    target.tile,
                    &[],
                    &[],
                    &g,
                    &scratch,
                    |_| false,
                    &self.cfg,
                );
                for (k, d) in o.moves.iter().enumerate().take(2) {
                    if let Some(d) = d {
                        self.pos[k] = self.pos[k].step(*d).expect("in room");
                    }
                }
                if o.strikes[0] {
                    let damage = members[0].member.power().melee_damage();
                    // A rampart on the struck tile takes the hit (V520).
                    let hit = self
                        .buildings
                        .iter()
                        .position(|b| b.kind == StructureType::Rampart && b.tile == target.tile)
                        .unwrap_or(i);
                    let b = &mut self.buildings[hit];
                    b.hits = b.hits.saturating_sub(damage);
                    if b.hits == 0 {
                        self.buildings.remove(hit);
                    }
                }
            }
        }
        panic!("the scenario did not end in {limit} ticks: {:?}", self.log);
    }
}

/// The gate's scenario (ROADMAP P10): a duo staged, boosted, walked in, breaching the rampart on
/// the spawn, clearing the spawn, and leaving home, every phase in order, with no abort.
#[test]
fn a_sortie_runs_every_phase() {
    let att = body(&[(Part::Attack, 20), (Part::Move, 20)]);
    let heal = body(&[(Part::Heal, 10), (Part::Move, 10)]);
    let mut s = Scenario::new(cfg(), false);
    s.run([&att, &heal], 5_000);
    assert_eq!(s.aborted, None);
    assert_eq!(
        s.log,
        vec![
            Phase::Stage,
            Phase::Boost,
            Phase::Approach,
            Phase::Breach,
            Phase::Clear,
            Phase::Leave
        ]
    );
    assert!(s.buildings.is_empty(), "the rampart and the spawn fell");
}

/// The abort: a tower that out-repairs the duo's strike (one ATTACK part against
/// `TOWER_POWER_REPAIR`) leaves nothing of value destroyed: the verdict aborts on arrival and the
/// squad leaves without a strike.
#[test]
fn a_sortie_aborts_on_its_verdict() {
    let att = body(&[(Part::Attack, 1), (Part::Move, 1)]);
    let heal = body(&[(Part::Heal, 1), (Part::Move, 1)]);
    let mut s = Scenario::new(cfg(), true);
    s.run([&att, &heal], 5_000);
    assert_eq!(s.aborted, Some(Abort::Verdict(Why::Nothing)));
    assert_eq!(
        s.log,
        vec![Phase::Stage, Phase::Boost, Phase::Approach, Phase::Leave]
    );
    assert!(s.tower.is_some());
    assert_eq!(s.buildings.len(), 3, "nothing fell");
    let _ = MAX_MEMBERS;
}

// ----- From the combat-math audit (2026-12-02) --------------------------------------------------

/// The audit's H1: a quad arrives where a member can strike, from every side. For each of the 8
/// directions a quad starts 10 tiles off a target; stepping on the squad's orders, it holds as
/// arrived only with a member next to the target.
#[test]
fn a_quad_strikes_from_every_side() {
    let c = cfg();
    let att = body(&[(Part::Attack, 5), (Part::Move, 5)]);
    let heal = body(&[(Part::Heal, 5), (Part::Move, 5)]);
    let target = tile(25, 25);
    let g = grid(&[target]);
    for (dx, dy) in [
        (-1i16, -1i16),
        (0, -1),
        (1, -1),
        (1, 0),
        (1, 1),
        (0, 1),
        (-1, 1),
        (-1, 0),
    ] {
        let ax = u8::try_from(25 + dx * 10).expect("in room");
        let ay = u8::try_from(25 + dy * 10).expect("in room");
        let mut tiles = [
            tile(ax, ay),
            tile(ax + 1, ay),
            tile(ax, ay + 1),
            tile(ax + 1, ay + 1),
        ];
        let mut s = StrikeScratch::default();
        assert!(approach_field(&g, true, target, &mut s));
        let mut arrived = false;
        for _ in 0..40 {
            let members: Vec<SquadMember<'_>> = tiles
                .iter()
                .enumerate()
                .map(|(k, &t)| SquadMember {
                    member: Member {
                        pos: at(t),
                        hits: if k < 2 { full(&att) } else { full(&heal) },
                        fatigue: 0,
                        parts: if k < 2 { &att } else { &heal },
                    },
                    attacker: k < 2,
                })
                .collect();
            let o = squad_orders(&members, target, &[], &[], &g, &s, |_| false, &c);
            if o.hold == Some(super::formation::Hold::Arrived) {
                arrived = true;
                break;
            }
            for (t, d) in tiles.iter_mut().zip(o.moves) {
                if let Some(d) = d {
                    *t = t.step(d).expect("in room");
                }
            }
        }
        assert!(arrived, "from ({dx}, {dy})");
        assert!(
            tiles.iter().any(|t| t.range(target) <= 1),
            "from ({dx}, {dy}): {tiles:?}"
        );
    }
}

/// The audit's H2: a spawn enclosed by extensions is reached through one of them, struck as an
/// objective (it is worth its build cost too), rather than left unreachable.
#[test]
fn an_enclosed_objective_is_reached_through_what_stands_around_it() {
    let mut h = Handles::new();
    let spawn_at = tile(25, 25);
    let mut b = vec![h.building(StructureType::Spawn, spawn_at, 5_000)];
    let mut blocked = vec![spawn_at];
    for (_, t) in spawn_at.neighbors() {
        b.push(h.building(StructureType::Extension, t, 1_000));
        blocked.push(t);
    }
    let g = grid(&blocked);
    let from = tile(25, 10);
    let mut order = Vec::new();
    objectives(&b, from, &mut order);
    assert_eq!(b[order[0]].kind, StructureType::Spawn);
    for quad in [false, true] {
        let mut s = StrikeScratch::default();
        let (i, k) = choose_strike(&b, &order, &g, quad, from, 10 * ATTACK_POWER, PLAIN, &mut s)
            .expect("a strike");
        assert_eq!(
            (b[i].kind, k),
            (StructureType::Extension, Strike::Objective),
            "quad {quad}"
        );
        assert_eq!(b[i].tile.range(spawn_at), 1);
    }
}

/// The audit's L4: a rampart on what is returned is struck first, not only on the first
/// objective: here every extension around the spawn stands under a rampart.
#[test]
fn a_rampart_on_a_structure_in_the_way_is_struck_first() {
    let mut h = Handles::new();
    let spawn_at = tile(25, 25);
    let mut b = vec![h.building(StructureType::Spawn, spawn_at, 5_000)];
    let mut blocked = vec![spawn_at];
    for (_, t) in spawn_at.neighbors() {
        b.push(h.building(StructureType::Extension, t, 1_000));
        b.push(h.building(StructureType::Rampart, t, 30_000));
        blocked.push(t);
    }
    let g = grid(&blocked);
    let from = tile(25, 10);
    let mut order = Vec::new();
    objectives(&b, from, &mut order);
    let mut s = StrikeScratch::default();
    let (i, k) = choose_strike(
        &b,
        &order,
        &g,
        false,
        from,
        10 * ATTACK_POWER,
        PLAIN,
        &mut s,
    )
    .expect("a strike");
    assert_eq!((b[i].kind, k), (StructureType::Rampart, Strike::Barrier));
}

/// The audit's L5: a wall without hits (a novice area's border, V552) is never broken: a line of
/// strong walls with one such wall is crossed at a strong one.
#[test]
fn a_wall_without_hits_is_never_broken() {
    let mut h = Handles::new();
    let mut b = vec![h.building(StructureType::Spawn, tile(25, 40), 5_000)];
    let mut blocked = vec![tile(25, 40)];
    for x in 1..ROOM_SIZE - 1 {
        let mut w = h.building(StructureType::Wall, tile(x, 20), 300_000);
        if x == 25 {
            w.hits = 0;
            w.hits_max = 0;
        }
        b.push(w);
        blocked.push(tile(x, 20));
    }
    let g = grid(&blocked);
    let from = tile(25, 10);
    let mut order = Vec::new();
    objectives(&b, from, &mut order);
    let mut s = StrikeScratch::default();
    let (i, k) = choose_strike(
        &b,
        &order,
        &g,
        false,
        from,
        10 * ATTACK_POWER,
        PLAIN,
        &mut s,
    )
    .expect("a strike");
    assert_eq!(k, Strike::Barrier);
    assert!(b[i].hits > 0, "struck {:?}", b[i].tile);
}

/// The audit's M2: in a reserved room a container is worth its source's yield too, as in the
/// atlas's battle (`reserved_value(1)`); in an owned room its build cost.
///
/// Uses: CONSTRUCTION_COST, `offense::targets::reserved_value`.
#[test]
fn a_reserved_containers_value_matches_the_atlas() {
    let mut h = Handles::new();
    let att = body(&[(Part::Attack, 5), (Part::Move, 5)]);
    let members = [(
        SquadMember {
            member: Member {
                pos: at(tile(20, 20)),
                hits: full(&att),
                fatigue: 0,
                parts: &att,
            },
            attacker: true,
        },
        member_cost(&att),
    )];
    let b = vec![Building::of_container(
        h.handle(tile(21, 20)),
        tile(21, 20),
        CONTAINER_HITS,
    )];
    for (reserved, want) in [
        (true, super::targets::reserved_value(1)),
        (
            false,
            u64::from(StructureType::Container.construction_cost().expect("cost")),
        ),
    ] {
        let mut battle = RoomBattle::default();
        battle.fill(&members, &b, Some(0), &[0], &[], CREEP_LIFE_TIME, reserved);
        assert_eq!(
            battle.with(|bt| bt.objectives[0].value),
            want,
            "reserved {reserved}"
        );
    }
}

/// The audit's M3 and H2: in the room before it formed, a member's TOUGH gone aborts the
/// approach; in the fight, objectives no way reaches abort it.
#[test]
fn the_audits_aborts() {
    let c = cfg();
    let mut f = calm(4);
    f.tough = true;
    assert_eq!(
        next(Phase::Approach, 0, 0, 1, &f, &c),
        Next::Abort(Abort::Tough)
    );
    for phase in [Phase::Breach, Phase::Clear] {
        let mut f = calm(4);
        f.strike = Some(Strike::Objective);
        f.no_way = true;
        assert_eq!(next(phase, 0, 0, 1, &f, &c), Next::Abort(Abort::NoWay));
    }
}

/// ADR-054 amendment 1: the atlas bars a sortie at a respawn or closed room, never at a novice or
/// normal one (the launch matched the statuses, and the route search refuses a mismatch live).
#[test]
fn a_novice_target_is_not_barred_by_the_atlas() {
    use super::allies::Allies;
    use super::sorties::atlas_bar;
    use crate::expansion::{Atlas, RoomIntel};
    use crate::signing::RecordLoad;
    use crate::snapshot::{Controller, RoomStatus};

    let now = 1_000_000;
    let mut atlas = Atlas::default();
    let mut e = RoomIntel::new(room(), now);
    e.known = true;
    e.controller = Controller::Foreign { level: 4 };
    e.user = atlas.intern("bob");
    let mut allies = Allies::default();
    allies.loaded(RecordLoad::Empty).expect("empty");
    let bar = |status: RoomStatus| {
        let e = RoomIntel { status, ..e };
        atlas_bar(Some(&e), &atlas, &allies, now)
    };
    assert_eq!(bar(RoomStatus::Normal), None);
    assert_eq!(bar(RoomStatus::Novice), None);
    assert_eq!(bar(RoomStatus::Respawn), Some(Bar::Closed));
    assert_eq!(bar(RoomStatus::Closed), Some(Bar::Closed));
}
