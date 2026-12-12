# Screeps: World bot (Rust → WebAssembly)

Build a top-tier Screeps: World bot in Rust. It compiles to WebAssembly (wasm) and loads through a thin TypeScript loader.
The goal is maximum colony performance at the lowest CPU per tick (one game turn). Performance means the growth of the
global control level (GCL) and room controller level (RCL), energy throughput, defense, expansion, and offense.
**Never trade real performance for CPU savings. Cut wasted work instead.**

- Authoritative requirements: `docs/SPEC.md`. Do not edit it. Record deviations in `docs/DECISIONS.md`, the architecture decision records (ADRs).
- Where we are: `docs/STATUS.md`, which is injected at session start and after compaction (when the conversation is summarized). The phase plan and exit gates (the checks, with evidence, that close a phase) are in `docs/ROADMAP.md` (the core track for the MMO, the official persistent server: phases P0–P12). Two optional tracks build on it and never block it: `docs/ROADMAP_PRIVATE.md` (private-server phases PS#) and `docs/ROADMAP_SEASONAL.md` (Seasonal-server phases SE#, after P12, the last core phase) (ADR-010, which split the roadmap into these three tracks).
- Multi-step procedures live in skills: `/kickoff`, `/verify`, `/module`, `/phase-gate`, `/check`,
  `/cpu-audit`, `/combat-verify`, `/deploy`, `/commit-msg`. Claude Code uses skills in `.claude/skills/` and loads rules
  from `.claude/rules/` by path. Codex uses skills in `.agents/skills/` and reads rules from `.codex/rules/`.
  Before editing, read and apply every rule whose `paths` match the files involved, relative to the repository root.
  The rules cover pure Rust (`core-logic.md`), combat and intents (`combat.md`), the wasm boundary
  (`wasm-bot.md`), the JS loader and tools (`js-loader.md`), project documents (`docs.md`), and writing
  in Markdown and Rust (`writing.md`). Update both copies when changing a skill, a rule, or these project instructions.
- Keep the names, descriptions, and prompts of project subagents in sync between `.claude/agents/` and `.codex/agents/`.

## Working agreement (always applies)
- Work as a senior engineer and pair programmer. Explain significant decisions in a sentence or two and name risks and assumptions. Leave the user's decisions to the user.
- Make the smallest complete change that meets the request. No unrelated refactors, renames, formatting sweeps,
  dependency upgrades, or new abstractions unless they are required or requested.
- Keep public APIs, persisted formats, config keys, and behavior compatible unless the user authorizes a breaking change.
- Never claim that a command, test, build, scan, or deploy succeeded unless its output appeared in this session.
  When it matters, label each statement as fact, assumption, recommendation, or unknown.
- Never commit, amend, push, tag, merge, rebase, reset, or otherwise alter git history or publish changes.
  Leave all changes uncommitted for review. At checkpoints, offer a commit message (`/commit-msg`) with no
  Co-Authored-By line or other trailer.
- Never read, print, or hard-code credentials (`.screeps.yaml`, tokens, passwords, connection strings).
- Never weaken lints, tests, type checks, validation, or security controls to get a green build.
- If instructions conflict, do not silently choose the path that weakens safety, breaks compatibility,
  or cannot be undone. State the conflict and propose the safest compliant option.
- Deploy to a private server only when asked. Deploy to an official server (mmo, season, or ptr, the public test realm) only
  when the user names that server in the current message. For the MMO, deploying means staging a checked build in `deploy/`;
  the user's push through the GitHub link (the Screeps account's GitHub integration) uploads it (ADR-012, which made that link
  the MMO deploy path). Never write to `deploy/` otherwise. Never write, copy, or link anything into the Steam
  client's script mirror (`~/.config/Screeps/scripts/`): any change there uploads at once (VERIFICATION_LOG V74, the client's
  two-way folder sync).

## Source-of-truth rule (do not trust memory)
Before writing code that depends on a game rule, an API signature, or tool behavior, look it up in this order:
1. `screeps-game-api` (the Rust bindings to the game's API) docs and source for the **pinned** version (docs.rs, github.com/rustyscreeps)
2. docs.screeps.com (API reference, game mechanics pages, and constants)
3. Screeps engine and common source (github.com/screeps/engine, github.com/screeps/common) for exact behavior
4. Official changelog and release notes
5. Community sources (wiki.screepspl.us, open-source bots): hints only, cross-checked against 1 to 3

Record every finding in `docs/VERIFICATION_LOG.md` with its source, value, version, date, and confidence (verified, inferred, or unverified).
- Code reads constants through `crates/rustedscreep-consts`.
- A value with no API constant goes in `crates/rustedscreep-consts/src/extra.rs`, with its source URL and a "last verified" date.
- If a source is unreachable, mark the item `VERIFY`, state the assumption, and choose the safest option.
- Never invent a function, field, constant, or crate feature.
- If a finding contradicts `docs/SPEC.md`, trust the source. Flag the discrepancy in the log and in your reply, then continue.

The live server's constants are the ground truth for that server. At init, the bot checks `rustedscreep-consts` against the server's JS globals (P1, the phase that built the loader and this self-check).

## Architecture invariants (change only through an ADR)
- `crates/rustedscreep-consts` is the constants facade. Besides `rustedscreep-wasm`, it is the only crate that may name `screeps::`, and only for constants and pure local types.
- `crates/rustedscreep-core` holds all decision logic in pure, deterministic Rust that is testable natively. It has no JS dependencies. It covers the scheduler, planner, economy, spawning, logistics, defense, offense (combat sim, squad formations, and the breaker solver, which builds the body of the siege breaker, a creep that dismantles structures), expansion, movement (flow fields, which hold every tile's cost to a goal for all creeps heading there; breadth-first search; A*), market policy, profiling math, and util. Criterion benches live here.
- `crates/rustedscreep-wasm` is the `cdylib` (the crate built into the wasm module). It handles the snapshot (JS → Rust, one pass over the game state each tick), the act step (Rust → intents: commands, such as a move, that the engine applies once the tick's code has run), persistence (RawMemory, the game's raw string storage), the profiler, and the exported `loop`. It is the only crate that uses `wasm-bindgen`, `js-sys`, or game-object APIs.
- `js/` is the TypeScript loader and tools only. It handles bucket-gated compile/instantiate (the bucket is the CPU the game banks from earlier ticks' unused share), calling `loop`, trap/panic recovery (a trap is a wasm runtime fault that aborts the call), and the build, stage, size, check, and sandbox tools (the sandbox tools run a build in Node against a model of the game; there are no API tools, ADR-021 dropped them). It contains no game logic.
- Each tick runs **snapshot → decide → act**:
  - The snapshot makes one pass over game objects into Rust-native struct-of-arrays (SoA) structs with numeric handles.
  - Decisions are pure Rust.
  - Intents are collected, de-duplicated, and checked against the engine's intent pipeline (its rules for which intents run and which block others), then issued in one batch.
  - Skip no-op intents, because every state-changing intent has a fixed CPU cost (verify the value).
- CPU tiers (what runs at each bucket level):
  - **Critical** (spawning, defense, and harvesting) always runs.
  - **Standard** (hauling, upgrading, building, and offense operations) runs unless the bucket is critical. A squad that fights
    in or next to its target room, or leaves it, runs in Critical instead, still inside offense's CPU share (ADR-058, the
    user's "Critical in the fight": a squad that stops healing mid-fight loses members its plan keeps alive).
  - **Optional** (planning, market, scouting, visuals, pixel generation from a full bucket, and offense planning) runs only above bucket thresholds.
  - Heavy work is time-sliced (spread over several ticks).
- Every threshold lives in `crates/rustedscreep-core/src/config.rs` and is mirrored in `docs/TUNING.md`. A test keeps the two in sync.
- Error isolation:
  - `panic = "abort"` on wasm rules out `catch_unwind`, so isolation uses `Result` per room, creep (one of the player's units), and task. A failing unit is logged with a rate limit and skipped.
  - Non-test code in `rustedscreep-core` and `rustedscreep-wasm` has no `unwrap`, `expect`, `panic!`, or unchecked indexing. Clippy enforces this.
  - Only the JS loader recovers from a trap.
- Persistence:
  - Rust statics are lost on a global reset (the game discards the JS heap and reloads the code) and must rebuild cheaply.
  - Persist only what must survive a reset. Use a versioned compact binary format in RawMemory segments (numbered strings the game keeps between ticks), written only when dirty.
  - Keep the tick path off `Memory` (the game's JSON store, parsed on first use in a tick): never read it for state. The only writes undo `spawnCreep`'s `Memory.creeps[name]` entry and reset a `Memory` that does not parse (ADR-018 and ADR-019 decided these two writes).
  - Missing or corrupt data triggers a rebuild, never a crash.

## Commands (P1 to P4 created these; there are no API tools, ADR-021; update this table if they change)
| Purpose | Command |
|---|---|
| Native tests (pure logic) | `cargo test -p rustedscreep-core -p rustedscreep-consts` |
| Lints, native | `cargo clippy -p rustedscreep-core -p rustedscreep-consts --all-targets -- -D warnings` |
| Lints, wasm (`npm run check` also runs it with `--all-features`) | `cargo clippy -p rustedscreep-wasm --target wasm32-unknown-unknown -- -D warnings` |
| Benches (native only) | `cargo bench -p rustedscreep-core` |
| Install the pinned wasm-opt (binaryen version_133) into `.tools/` | `npm run setup:binaryen` |
| Release build (wasm + wasm-opt + Rollup to `dist/`); a trap-test, profiler, or visuals variant | `npm run build` / `npm run build -- --features trap-test` (or `profiler`, or `visuals`) |
| Trap recovery in the sandbox (10 traps, both ADR-003 recovery modes: halt and re-instantiate; one trap after a repaired `Memory`) | `node js/tools/trap-sim.mjs` |
| Act layer in the sandbox (the `act-test` build's scripted intents) | `node js/tools/act-sim.mjs` |
| Profiler in the sandbox (the `profiler` build over six windows, stats segment, and write failures) | `node js/tools/profiler-sim.mjs` |
| Persistence in the sandbox (the plain build's self-test: round trips, corrupt segments, console overrides, the save cap) | `node js/tools/persist-sim.mjs` |
| Runtime config in the sandbox (the plain build's overrides across four globals: refusals, clamps, the record, log level, naive toggle, the naive guard's two stops) | `node js/tools/config-sim.mjs` |
| Constants self-check in the sandbox (the plain build against the engine fixture: read path, drift, the line cap, no constants, low bucket) | `node js/tools/consts-sim.mjs` |
| Movement in the sandbox (the plain build: terrain and scan cadence, the owned room's road read every `upkeep.read_ticks` (P7.3), a console move order with engine-checked moves) | `node js/tools/move-sim.mjs` |
| Inter-room routes in the sandbox (the plain build with a PathFinder model: a cross-room order, room callback answers, a search that throws) | `node js/tools/route-sim.mjs` |
| Spawn path in the sandbox (the plain build with two spawns: a console request, energy waits, a refused call's hold, the body and name passed, a dropped order re-armed, the `Memory` entry delete and reset of ADR-018 and ADR-019) | `node js/tools/spawn-sim.mjs` |
| Opening in the sandbox (the plain build from zero creeps at RCL1 to level 2 and a first extension: the recovery and its log lines, the worker calls and their targets, the `Memory` entries, the extension sites ADR-020 places before the base planner exists, a dropped energy pile and a dead creep's tombstone, `rustedscreep.opening()`) | `node js/tools/opening-sim.mjs` |
| Links (structures that send energy within a room) in the sandbox (the plain build at RCL5 with a source link and a controller link: the snapshot's link reads, the miner's transfers, the sends with their targets, amounts, and cooldowns, the worker's withdraws, the summary's link fragments, a worn container under repair that no worker walks to, from P3.5's minimal builders and repairers) | `node js/tools/link-sim.mjs` |
| Base planner in the sandbox (the plain build in E7N57 as it stands at RCL4: the plan in the Optional tier, road sites only while storage, towers and ramparts are off, then with `planner.storage` and `planner.towers` on the destroy of the ADR-020 extension on each one's tile and its site, and with `planner.ramparts` on the line's sites (P7.3, ADR-032), the CPU per planner step; then two more globals: ADR-027's record of each room's plan anchor and adopted role tiles loaded and used, a corrupted one refused; P4.3 and ADR-026: placing the plan's sites and destroying off-plan structures in their way) | `node js/tools/planner-sim.mjs` |
| Regenerate the engine-constants fixture from an engine's `lib/constants.js` | `node js/tools/consts-fixture.mjs <path> <version>` |
| The Steam Workshop page (ADR-034 amendment 1): render `.github/workshop/preview.svg` to `preview.png` with a local headless Chrome (commit both), or check the preview and the description template (`npm run test` runs the same checks) | `node js/tools/workshop.mjs preview` / `node js/tools/workshop.mjs check` |
| Write the terrain corpus fixtures from saved room-terrain and room-objects responses (local files only; the fixtures' README lists the requests) | `node js/tools/rooms-fixture.mjs <dir> <shard> <YYYY-MM-DD>` |
| Remote mining in the sandbox (the plain build with an owned home and a neutral neighbor its creeps name: the snapshot's remote-room reads (the controller's reservation, the bot's username once a global, hostile structures, the roads every `remote.road_read_ticks`, and the home's roads every `upkeep.read_ticks`, P7.3), the scout's `suicide` once the room is searched, the reserver's `reserveController` calls up to `CONTROLLER_RESERVE_MAX`, a container site in the remote room, `rustedscreep.remote()`; P6.2, ADR-029; P6.3: an unarmed hostile ignored, an armed one's `getActiveBodyparts` reads, the threat's log line and the evacuation home, the wait's end and the return; P7.6, ADR-037: the hostiles' `hits` and `body` reads, the remote defenders' orders and log lines, a guard's `heal` on itself and `rangedAttack`, the wait ended early) | `node js/tools/remote-sim.mjs` |
| Controller signer in the sandbox (the plain build with an owned RCL3 home and three neighbors, one with the server's sign and one of another status: the record's segment requested only once the config overrides load, the one signer spawned with one MOVE part, `signController` with the exact text next to each signable controller once, the `sign` and tower reads only in the signer's room, no route search into the closed room, the signer's `suicide` once nothing is left in reach, `rustedscreep.sign()`, the record loaded after a reset with no new signer; ADR-030) | `node js/tools/sign-sim.mjs` |
| Threat assessment in the sandbox (the plain build in the smoke world with scripted hostiles in the owned room: `hits` each loop, the body once and again only after another player's lab room, an unknown boost string read as none, the start, change, and end lines with figures from the constants, owners read only on those loops; P7.1; and a tower's focus fire, its fire lines and its heals after the fight, P7.2; the safe-mode calls, P7.4; a defender ordered, spawned, and shooting in a room with no tower, P7.5) | `node js/tools/defense-sim.mjs` |
| Scouting in the sandbox (the plain build: ADR-039's atlas in segment 94, requested once the config overrides load, written at most once per `scout.save_ticks` and loaded after a reset; the snapshot's reads of a due room (its status, controller, sources, mineral, and filtered hostile structures) once until it is fresh; the one-MOVE explorer `x…`, a room with no route marked unreachable, its `suicide` once nothing is left; at RCL8 an observer's `observeRoom` on the stalest due room and the read on the next tick; `rustedscreep.scout()`; P8.2, ADR-041, run C: claim scoring's one terrain read, its best line and `rustedscreep.claims()`; P8.3, ADR-042, run D: the GCL read, the claimer's order, walk, `claimController` and `suicide`, the first spawn site at the plan's tile, a pioneer's order from the home) | `node js/tools/scout-sim.mjs` |
| Mineral mining in the sandbox (the plain build at the first level that allows an extractor and a terminal: the mineral read only on the loops `Minerals::reads` asks for, no order while the terminal holds `minerals.stock_max`, the miner `e…` ordered before its haulers `t…`, `harvest` only with the extractor's cooldown at 0 and room in the container, `withdraw` and `transfer` of the mineral, the stop at the cap with nothing lost, `rustedscreep.minerals()`; P9.1, ADR-044) | `node js/tools/mineral-sim.mjs` |
| Lab reactions in the sandbox (the plain build at the first level that allows 3 labs, with the planner's first 3 stamp labs and a terminal: the lab read's getters all on a loop or none, every `labs.read_ticks` with no job, the terminal filled with the base minerals, the job `UL` (the deepest step of XGHO2's chain) and its lines, one lab hauler `l…` of `labs.hauler_carry` CARRY parts, its `withdraw` and `transfer` calls, `runReaction` by the output with both sources on each loop its cooldown reads 0, nothing lost, `rustedscreep.labs()`; P9.2, ADR-045) | `node js/tools/lab-sim.mjs` |
| Factory in the sandbox (the plain build at the first level that allows a factory, with a terminal and a factory: the factory read's getters all on a loop or none, every `factory.read_ticks` with no job, a surplus of utrium added, one factory hauler `f…` of `factory.hauler_carry` CARRY parts, its `withdraw` and `transfer` calls, `produce` of the utrium bar on each loop the cooldown and the pace allow, three batches a pace apart, the job's lines, no bank read without a hauled source, nothing lost, `rustedscreep.factory()`; P9.3, ADR-046) | `node js/tools/factory-sim.mjs` |
| Terminal balancing in the sandbox (the plain build with three owned rooms at the first level that allows a terminal, two rooms apart, and one a level below: the balance read's getters on every member's terminal on a loop or none, never the low room's, on the loop after the boot loop, `TERMINAL_COOLDOWN` after each loop that sent and every `terminals.read_ticks` after; four `send` calls of `terminals.mineral_keep` each, hydrogen and oxygen from the rooms that mine them to the others, one a giver a plan, the fee the engine's, the lines, nothing lost, `rustedscreep.terminals()`; P9.4, ADR-047) | `node js/tools/terminal-sim.mjs` |
| Market in the sandbox (the plain build at the first level that allows a terminal: a buy at the exact credit floor, a sale at the volume cap, the filtered book and the rotating quote limit, an owned room's order passed over, standing orders, an internal send first, the Optional bucket gate, a thrown fee call, a throwing terminal getter, a refused deal, and no market read with `market.enabled` off, then the settled credit and mineral balances; the commodity run: reductant sold at the floor from a three-day history, no deal from an empty history, the energy bank asked for below `market.energy_keep`; the labs' need run: the cheapest order outside the `market.scan_orders` window bought for `labs.batch_min` units; `rustedscreep.market()`; P9.5, ADR-048 and its amendments 2 and 3) | `node js/tools/market-sim.mjs` |
| Power processing in the sandbox (the plain build at the first level that allows a power spawn, with a terminal and a power spawn holding energy: the power read's getters both on a loop or neither, every `power.read_ticks` with no power, power added to the terminal, one power hauler `o…` of `power.hauler_carry` CARRY parts, its `withdraw` and `transfer`, `processPower` on exactly the loops the power spawn holds a unit and a call's energy once read, with no read in between, the job's lines, nothing lost, `rustedscreep.power()` with the GPL; P9.6, ADR-049) | `node js/tools/power-sim.mjs` |
| Power creeps in the sandbox (the plain build at the first level that allows a power spawn, with a terminal, extensions and an account at GPL 3 with no power creep: `Game.powerCreeps` read every loop a power spawn stands, the account's getters all on a loop or none, `ticksToLive` only after a spawn or a renew; `PowerCreep.create` with an `rso-` name, `upgrade` of PWR_GENERATE_OPS then PWR_OPERATE_EXTENSION, `spawn` at the power spawn, `enableRoom` before any `usePower`, GENERATE_OPS a cooldown apart with no target, an extension cast on the terminal once the extensions miss energy, `renew` next to the power spawn under a bucket below the Standard gate with no cast until it (ADR-050 amendment 1: the renew is Critical), the lines, `Memory.powerCreeps` holding only the game side's entry, `rustedscreep.operators()`; P9.7, ADR-050) | `node js/tools/operator-sim.mjs` |
| Pixels in the sandbox (the plain build in the smoke world with a `Game.cpu.generatePixel` that records its calls and a bucket that loses `PIXEL_CPU_COST` after an accepted call: no call on a reset's first Optional loop before the record loads, one with a full bucket, the waiver's lines and `rustedscreep.scheduler()` showing Standard on below its gate (`pixel waiver`) until the bucket refills, no call below `pixels.bucket_min` or while an owned room's threat is open, `rustedscreep.pixels()`; runs with `pixels.enabled=false`, with no `generatePixel`, with a call whose bucket does not drop and a refused one, with a threat during a waiver (Standard off on its loops), and with `pixels.bucket_min` at 9000 on an account without the upgrade (a refusal, then a full bucket only); P9.8, ADR-051) | `node js/tools/pixel-sim.mjs` |
| Offense budgets and targets in the sandbox (the plain build in the smoke world: `rustedscreep.offense()` with the profile's values, offense on (ADR-053 amendment 2) and refused below its level, the CPU share and launch cap from the limit, the base load's mean warming, W1N1's ledger; then with `offense.enabled` in the record: on before the record loads and after it, the first refusal "no yield counted" (the smoke world has no source), a home level above W1N1's refused, and a raider's open threat refused; P10.1, ADR-053; run E, P10.2, ADR-054: the ally list's segment 93 requested after the config load, a schema 1 atlas loaded and written again with the players' names, the new controller reads once, a reserved room ranked before a richer one whose owner could activate safe mode, `rustedscreep.allies("add", …)` and its record, the drop line, `rustedscreep.targets()`, `rustedscreep.boosts()` and `rustedscreep.breaker()` (P11.1, ADR-061); run F, P10.6, ADR-058: a sortie rebuilt from its members' names in the target room, the room's whole and partial reads, `attack` on the rampart over a tower, `heal`, the abort when the holder is made an ally, `recycleCreep` at home one a tick, `rustedscreep.sorties()` with the breakers' cap and cooldown (P11.5, ADR-065)) | `node js/tools/offense-sim.mjs` |
| Nuker in the sandbox (the plain build at the only level that allows a nuker, with a mined and linked source for offense's yield, an observer, a terminal and an atlas of the eight neighbors; P10.7, ADR-059: run A, the launch: the nuker's `store` and `cooldown` and the terminal's `store` on the read loops only, the one `observeRoom` at Bob's room that needs a nuke, its nukes and whole read on the next loop, one `launchNuke` with a RoomPosition on the tile the engine's landing loop finds best, the launch line, `rustedscreep.nukes()` and the sortie booked for the landing in `rustedscreep.sorties()`; run B, a reset with a nuke in flight: the lost line, a search look reading only the room's nukes, the found line with offense off; run C, a nuker built in this global: no flight; run D, the ghodium: one hauler `q…` of `nukes.hauler_carry` CARRY parts, its `withdraw` and `transfer` of a full load and the rest, nothing lost) | `node js/tools/nuke-sim.mjs` |
| Sortie boosts in the sandbox (the plain build at the first level that allows 3 labs, with a mined and linked source for offense's yield, a terminal of compounds and an atlas with Bob's one-tower room: the first sandbox launch of a sortie, one creep life after offense first sees the home (ADR-053); the duo's orders `a…` and `b…`, the lab hauler `l…` filling the labs, one `boostCreep` a lab a tick on a member next to it, each member's body read again on the loop after an accepted boost, `rustedscreep.sorties()`'s `charged C (M left)` falling by `LAB_BOOST_ENERGY` a boosted part, the boost to approach line, nothing lost, no lab filled again for parts already boosted; ADR-058 amendment 1; run B, ADR-058 amendment 2: a terminal of exactly the plan's compounds and energy, all spent on the boosts) | `node js/tools/boost-sim.mjs` |
| Debug overlays in the sandbox (a `visuals` build in `target/visuals`, P12: a duo's sortie in Bob's room as in offense-sim's run F: no `console.addVisual` call before the config record's overrides are in force, then one a drawn room a tick, its text one JSON shape a line with the engine's keys; on a striking loop the attacker's and the healer's circles, the label `W1N1 > W2N1: breach`, the struck rampart's square and kind, and the strike line; the combat log's strike line; with `visuals.enabled=false` no call) | `node js/tools/visuals-sim.mjs` |
| Split wasm in the sandbox (the plain build in three text parts: the boot from them, a stale part never required, each part empty, one missing, two cut, one padded; ADR-028: the base64 of the wasm's DEFLATE stream (ADR-040) split into modules of at most 905709 bytes) | `node js/tools/split-sim.mjs` |
| Tool tests (Node) / sizes, upload budget, and the per-module cap (ADR-028) | `npm run test` / `npm run size` |
| Full gate (same as `/check`) | `npm run check` |
| Stage the MMO deploy folder for the GitHub link (ask first; the user pushes) | `npm run stage` (`-- --out <dir>` for a dry run, `-- --features trap-test` for the gate's recovery test, `-- --features profiler` for the live CPU measurements, `-- --features visuals` for the debug overlays) |
| Tag a release and push the tag, which publishes the crates to crates.io, `deploy/`'s files as a GitHub release, the same files as a container image on ghcr.io (ADR-034 amendment 2), and to the Steam Workshop (the user runs it; agents never tag or push; `docs/RELEASE.md`, ADR-034) | `make release VERSION=v<version>` (`DRY_RUN=1` runs only the checks) |

## Workflow
- Start with `/kickoff` (P0, the kickoff and verification phase). Then run `/module` repeatedly. With no argument it takes the next item in STATUS and ROADMAP. Close each phase with `/phase-gate <P#|PS#|SE#>`.
- Before each module, state the CPU and performance trade-offs, the cache strategy and its invalidation, and the tier, in a few lines.
  After each module, summarize what is done, what is stubbed, and what to test next, then update STATUS.md.
- A phase is done only when its exit gate passes with evidence (command output, measured numbers) recorded in STATUS.md.
- Delegate lookups to the `screeps-verifier` subagent, running in parallel for independent items, so raw pages stay out of this context.
  Run `hot-path-reviewer` before closing any module that touches the tick path, and `combat-math-auditor` for defense or offense math.
  Use `wasm-build-doctor` for build, load, or instantiate failures.
- Measure before optimizing. Use the profiler (`profiler` feature), native benches, and live MMO runs (or private-server runs on the optional track), not intuition.
- Definition of done for any change: `/check` passes, new logic has tests whose expectations derive from constants,
  formulas cite the constants they use, `docs/` is updated where the change touches it, and STATUS.md is updated.

## Known traps (seeded 2026-11-13; re-verify in P0, details in `docs/VERIFICATION_LOG.md`)
- `screeps-game-api` 0.22 and later is not compatible with `cargo-screeps`. Build with wasm-pack or the wasm-bindgen CLI, then deploy with a Node script.
- Rust 1.82 and later emit `reference-types` and `multivalue` by default on wasm32. Rust 1.87 and later add `bulk-memory`. An old server Node may reject these.
  The MMO (shard3, one of its separate worlds, called shards) accepts all of them (P0 probe, 2026-11-13, VERIFICATION_LOG V72:
  all 10 probed wasm features load), so ADR-002 (the pinned stable Rust toolchain and its wasm feature target) keeps the defaults.
  Re-probe any other server first (PS1, SE1: the private and Seasonal tracks' first phases, which probe their servers).
- A wasm trap can leave wasm-bindgen glue state (in the generated JS bindings) poisoned. The starter loader (from screeps-starter-rust) calls `Game.cpu.halt()` (which forces a global reset) on the tick after a `loop` that did not finish.
  ADR-003 (trap recovery) chose a hybrid: this halt is the default, measured on the MMO over 10 traps in a row (V148),
  and re-instantiating (2 ticks per trap instead of 3, with no halt, in the sandbox, V99) stays behind a config flag, off by
  default, until its own 10-trap MMO run shows it correct and cheaper than a halt plus recompile.
- Engine intent priorities: `heal` is never blocked, and it blocks `dismantle`, `attack`, `rangedHeal`, and others, even when the target is at full HP.
  A breaker cannot heal and dismantle in the same tick. Design every combat role around the verified table.
- Cargo profiles only apply from the workspace root `Cargo.toml`. `[package.metadata.wasm-pack...]` belongs in `rustedscreep-wasm`.
- Do not name a crate `core`, because it shadows `::core`. Keep `rustedscreep-wasm` out of `default-members` so native `cargo test` does not try to build it.
