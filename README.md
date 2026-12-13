<h1 align="center">
  <img src=".github/banner.svg" width="100%" alt="rustedscreep: a Screeps: World bot in Rust, compiled to WebAssembly">
</h1>

rustedscreep is a bot for [Screeps: World](https://screeps.com), the MMO strategy game in which you write the code
that runs your units, called creeps, instead of steering them by hand. The bot is written in Rust and compiled to
WebAssembly (wasm), and a small TypeScript loader runs it on the game's servers.

Its goal is to grow its colony as fast as the game allows, at the lowest CPU per tick. A tick is one game turn, and
the game rations each player's CPU time per tick, so CPU spent on wasted work is CPU the colony cannot use.

## Status

Version 1.0. The bot was built one phase of the [roadmap](docs/ROADMAP.md) at a time, P0 to P12, and tested live on
shard3 of the official MMO server, with 20 CPU per tick (the limit of an account without a subscription). All thirteen
phases have passed, the last (P12) on 2026-12-13, so the roadmap's core track is complete. A phase closes when its
exit gate passes: a list of checks, each with recorded evidence.

Some of it has been checked only by native tests and sandbox runs, because the test room has not met the situation
live:

- **No squad has fought yet.** The first squads aborted because their target room was in safe mode (a period in which
  other players' creeps cannot harm anything in the room), and the other rooms in reach have towers that no squad
  holds without boosts (mineral compounds that strengthen body parts), which the test room cannot make yet. The siege
  breaker's live run was skipped.
- **Most of P9's late-game features, and the nuker,** wait for higher room levels, or more rooms, than the test room
  has.

The optional tracks for private and Seasonal servers ([`ROADMAP_PRIVATE.md`](docs/ROADMAP_PRIVATE.md),
[`ROADMAP_SEASONAL.md`](docs/ROADMAP_SEASONAL.md)) have not started. [`docs/STATUS.md`](docs/STATUS.md) has the
details.

What it does today:

- **Runs a room from its first spawn.** With no creeps, it spawns workers that harvest, fill the spawn, upgrade the
  room controller, and build. As the room controller level (RCL) rises, static miners take over the sources, and
  haulers, links, and upgraders take over moving the energy. Each creep's body is sized to its job.
- **Plans the whole base:** spawns, extensions, roads, towers, the rampart line, and, once the room's level allows
  them and it has a use for them, the terminal, labs, factory, power spawn, and observer. It places construction
  sites from the plan and keeps the ramparts and walls repaired.
- **Mines neighboring rooms it does not own** (remote mining): it scouts them, picks the ones that pay, and sends
  reservers, miners, and haulers. When armed hostiles show up, it sends remote defenders if a combat simulation says
  they win and the fight pays; otherwise its creeps come home.
- **Attacks other players** (P10, on by default, `offense.enabled`): within energy and CPU budgets, it ranks the
  rooms nearby that other players hold, skipping the players on an ally list (`rustedscreep.allies("add", name)`),
  plans a squad and its boosts, and launches only when a combat simulation says the attack pays. The squad stages,
  boosts, approaches, breaches (breaks through the ramparts), clears, then leaves. It launches at the best-ranked
  target with no further approval, so an attack hits a real player: turn it off with
  `rustedscreep.configSet("offense.enabled", false)`. At RCL8 it also builds a nuker (a structure that fires a nuke
  at a room in range) and fires it only at a ranked target that a squad cannot take without one, with a squad timed
  to arrive after the nuke lands. It also sends a siege breaker (P11): one armored creep that dismantles its way to the
  nearest economy structure (a spawn, extension, storage, lab, or another structure a colony runs on) under tower
  fire, sized by a body solver against the target's towers, and pulled out when it would not survive. At most one
  breaker is out at a time, 5000 ticks apart (`breaker.max_active`, `breaker.cooldown_ticks`). Every strike, fall,
  and loss in a fight gets a log line.
- **Defends:** it assesses each hostile creep from its body and boosts, and its towers fire, focused by a combat
  simulation, and heal. When the towers cannot win, it spawns ranged defenders. It activates safe mode (a period in
  which other players' creeps cannot harm anything in the room) when a core structure would fall or an enemy claimer
  nears the room controller.
- **Expands:** an explorer creep, and observers (structures that see a distant room) once a room reaches RCL8, keep
  an atlas of the rooms nearby: what it last saw in each. The bot ranks the rooms it could claim and plans the best
  few. When the global control level (GCL, which caps how many rooms a player may own) and the CPU allow another
  room, it sends a claimer (a creep that takes over the room's controller), then pioneers (workers from the nearest
  home) to build the new room's first spawn. No claim has run live yet, since no route leaves the test room.
- **Runs the late game:** it mines minerals into the terminal, runs lab reactions toward the compounds that boost
  creeps (make their body parts stronger), compresses surplus minerals into bars (a denser form of the same
  mineral) in the factory, shares the base minerals between terminals, processes power (a resource that raises the
  account's global power level), drives power creeps (the account's hero units), and turns CPU it has banked but
  cannot use into pixels (an account resource the market trades).
- **Trades on the market** (on by default, `market.enabled`): from a room with a terminal it buys each of the seven
  base minerals up to 3000 units, which the labs need, and sells any above 30000, within price, volume, and credit
  limits. Below 500 units of a base mineral, the least the labs start a reaction with, it buys at any price, held back
  only by the credit floor, the credits a purchase must leave in the account (`market.buy_needed`,
  `market.credit_floor`). It also sells commodities, such as the factory's bars, at no less than
  80% of their recent median price, and has its haulers bring the energy a deal needs. It spends credits, so check
  the limits for your account, or turn it off with `rustedscreep.configSet("market.enabled", false)`.
- **Signs controllers** in reach with a link to this repository.
- **Spends CPU by tiers.** Critical work (spawning, defense, and harvesting) always runs. Standard work (hauling,
  upgrading, building, and moving the squads) stops when the bucket (the CPU the game banks from earlier ticks) is
  critically low; a squad fighting in or next to its target's room runs as Critical work, since a squad that stops
  healing mid-fight loses members. Optional work (planning, scouting, the market, pixels, the signer, and choosing
  targets) runs only when the bucket has CPU to spare.

Built but off by default (see [Settings](#settings)):

- the storage: the planner can place it, but `planner.storage` is off;
- room visuals (P12): debug overlays in the game's room view of the squads, a siege breaker's target, and their
  paths. They are drawn only by a build with the `visuals` feature (`npm run stage -- --features visuals`); the
  released files are a plain build without them.

Not built yet:

- power creeps in attacks: P10's optional part was scoped to the nuker alone, so power creeps keep the late-game
  work P9 gave them.

## Run it on the MMO

You need a Screeps: World account and a room. The bot does not choose its first room: spawn in the game (pick a room
and place your first spawn) before or after you load the code. The bot is tested only on shard3. Its wasm uses
features (such as reference types and bulk memory) that only shard3's runtime has been checked for.

There are two ways to load it. Either way, the bot takes over a whole code branch.

### With the GitHub link (how this repository deploys)

The game can sync a code branch from a folder of a GitHub repository. Every push to the repository's `main` then
uploads that folder's files, so a push is a deploy.

1. **Fork this repository.** Its `deploy/` folder holds the last checked build, as the MMO runs it.
2. **Link the fork.** In the game client, open Account → GitHub. Under "Sync from repository", enter your fork as the
   repository and `deploy` as the folder, and press Sync. The client warns: "All your scripts in Screeps account will
   be overwritten with this action!" It means it: the sync replaces your `default` branch with exactly the files in
   `deploy/`, and deletes every other module, including ones you added in the in-game editor.
3. **Make `default` the active branch,** since that is the branch the sync writes.

The code runs within seconds of a push. Every push to `main` reloads the code, even one that leaves `deploy/` as it
was: the game discards the bot's JavaScript environment (a global reset), and the next tick unpacks and compiles
the wasm again, for about 115 to 125 CPU from the bucket (the last two deploys' boot ticks).

### With the files of a release

Each [release](https://github.com/jabbott-iii/rustedscreep/releases) holds the same files as `deploy/` at its tag:
`main.js`, `rustedscreep_wasm.js`, and, when the wasm needs more than one module, `rustedscreep_wasm_1.js` and so on.
The release notes give their SHA-256 sums.

Upload them together as one branch's modules. Each file becomes the module named after it without `.js` (`main`,
`rustedscreep_wasm`, `rustedscreep_wasm_1`), and `main` is the entry module. The modules are text: `main.js` decodes the
wasm from the others' base64 when the bot boots.

The Steam client's local folder is one way to upload them. The client uploads every top-level `.js` file in
`<app data>/scripts/screeps.com/<branch>/` (on Linux, `~/.config/Screeps/scripts/screeps.com/<branch>/`) as soon as
the folder changes, and deletes the modules of files you remove. So far only the GitHub link has delivered these files
to the MMO.

The files together take up most of the MMO's code limit, about 2 MB for all of a branch's modules, so the branch has
no room for another large module.

### Check that it booted

The first tick with the new code prints a boot line in the game's console, like:

```text
rustedscreep boot: build f24faa96f537-dirty-8ea89287 | Game.time 84448704 | wasm String(base64, 1721084 chars in 2 parts) 1290811 B crc32 8ea89287 (stage 8ea89287: match) | ...
```

The build ID starts with the commit the build came from. `match` says the wasm decoded from the modules has the
checksum (CRC-32) that the build recorded, so it arrived intact. The loader compiles the wasm only once the bucket
holds at least 480 CPU, so with a low bucket the boot waits until it refills. Then type `rustedscreep.status()` in
the console to see the build, the loader's phase, and any incidents.

## Commands in the game's console

| Command | What it shows or does |
| :- | :- |
| `rustedscreep.status()` | The build ID, the loader's phase, its recovery mode, and recent incidents |
| `rustedscreep.scheduler()` | The last tick's CPU: what each tier was allowed and what ran |
| `rustedscreep.opening()` | Each owned room's workers and their tasks, and its next spawn request |
| `rustedscreep.spawner()` | The spawn queue: requests, orders, and creeps by home and role |
| `rustedscreep.planner()` | Each room's base plan and its placement |
| `rustedscreep.remote()` | The rooms it mines remotely, with their figures and creeps |
| `rustedscreep.sign()` | The controller signer's record and its current trip |
| `rustedscreep.scout()` | What the bot knows of the rooms near its homes, the explorer, and the observers' looks |
| `rustedscreep.claims()` | The rooms the bot could claim next, best first, with each one's score and base plan |
| `rustedscreep.minerals()` | Each owned room's mineral mining: whether it mines (or why not), its mineral, container and terminal as last read, its miner's and haulers' plan, and its counters |
| `rustedscreep.labs()` | Lab reactions: the target compounds and their goals, then each owned room's labs (what they do or why not, whether the room wants labs built), its terminal's stock and labs as last read, its source labs and outputs, its job, its lab hauler, and its counters |
| `rustedscreep.factory()` | The factory: its settings and the pace of a batch, then each owned room's factory (what it does or why not, whether the room wants one built), its terminal's and factory's stocks as last read, its job with its batches and next batch, whether the terminal takes the haulers' energy, its factory hauler, and its counters |
| `rustedscreep.power()` | Power processing: its settings and the account's global power level (GPL), then each owned room's power spawn (what it does or why not, whether the room wants one built), its terminal's power and its power spawn's power and energy as last read, the calls since power came, whether the power spawn takes spare energy, its power hauler, and its counters |
| `rustedscreep.movement()` | Movement's rooms, grids, flow fields, and traffic |
| `rustedscreep.consts()` | The constants self-check: this build's game constants against the server's |
| `rustedscreep.persist()` | The RawMemory segments it uses |
| `rustedscreep.snapshot()`, `rustedscreep.act()` | The tick's snapshot tables, and its intents (the commands the bot gave) |
| `rustedscreep.config()` | Every setting, with the value in force |
| `rustedscreep.configSet(key, value)` | Changes a setting, from the next tick |
| `rustedscreep.configUnset(key)`, `rustedscreep.configReset()` | Removes one change, or all of them |
| `rustedscreep.spawn(room, role)`, `rustedscreep.moveTo(room, x, y, range)` | A one-off spawn or move order, for testing; called with nothing, it cancels |

### Settings

`rustedscreep.config()` lists every key. For example, `rustedscreep.configSet("log.level", "debug")` prints more of
the log, and `rustedscreep.configSet("sign.enabled", false)` stops sending controller signers. A value outside a key's safe
range is clamped to it, and anything else invalid is refused. Changes are kept in a RawMemory segment, so they survive
a global reset, and come back a tick or two after one. [`docs/TUNING.md`](docs/TUNING.md) gives each setting's
default, unit, reason, and safe range.

The signer's text is `SIGN_TEXT` in
[`crates/rustedscreep-core/src/signing/mod.rs`](crates/rustedscreep-core/src/signing/mod.rs). To sign with your own,
change it and build the bot yourself.

## What it uses in your account

- **A whole code branch.** The GitHub link deletes any module that is not in `deploy/`.
- **RawMemory segments 92 to 99** (the game's numbered strings that survive between ticks): the siege breakers'
  telemetry (92), the ally list (93), the atlas of rooms near its homes (94), the signer's record (95),
  the base planner's record (96), the settings (97), a self-test (98), and the profiler's statistics (99, in a
  profiler build only).
- **Almost none of `Memory`.** The bot never reads `Memory` (the game's JSON store, which costs CPU to parse) for its
  state. It removes the `Memory.creeps` entry that the game adds for each creep it spawns, and resets a `Memory` that
  does not parse. The loader keeps its record of incidents in `Memory.rustedscreepLoader`.
- **Your email,** through `Game.notify`, when the bot crashes, at most one batch an hour.

## When it crashes

A room, creep, or task that fails is logged and skipped, and the rest of the tick goes on. A panic or another runtime
fault in the wasm is worse: it traps, which aborts the whole wasm call. The loader catches the trap, logs it, sends a
notification, and halts (`Game.cpu.halt()`), so that the next tick starts with a fresh JavaScript environment and a
fresh wasm.

Three incidents in a row make the loader wait before it boots again: 100 ticks, doubling with each further incident,
up to 3200. The streak is kept in `Memory`, so it carries over to a new build. Once `rustedscreep.status()` shows the
fixed build, clear it in the console:

```js
delete Memory.rustedscreepLoader
```

## On a private server

Untested. The private-server track ([`docs/ROADMAP_PRIVATE.md`](docs/ROADMAP_PRIVATE.md)) starts by checking that a
server's runtime accepts the wasm. Releases also go to the Steam Workshop of Screeps: World, whose "Server Mods & Bots"
section is for private servers. Whether a private server runs the bot from there is not checked yet.

## Build it from source

The build runs on Linux x86_64. You need:

- [rustup](https://rustup.rs). `rust-toolchain.toml` pins Rust 1.100.0 with the `wasm32-unknown-unknown` target, and
  rustup installs it the first time you run `cargo` here.
- Node 18.19 or later, then the build's packages:

  ```bash
  npm ci
  ```

- The wasm-bindgen command-line tool at exactly the version in `Cargo.lock`:

  ```bash
  cargo install wasm-bindgen-cli --version 0.2.130 --locked
  ```

- wasm-opt from binaryen version_133, downloaded into `.tools/` and checked against its pinned SHA-256:

  ```bash
  npm run setup:binaryen
  ```

Then:

| Command | What it does |
| :- | :- |
| `npm run build` | Builds the wasm and the loader into `dist/`, and runs them once in a model of the game |
| `npm run check` | The full gate: formatting, both lints, the tests, the build, the sizes, and every sandbox simulation |
| `npm run stage` | Builds and writes the deployable files to `deploy/` (`-- --out <dir>` writes them elsewhere) |
| `cargo test -p rustedscreep-core -p rustedscreep-consts` | The native tests of the bot's logic |
| `cargo bench -p rustedscreep-core` | The benchmarks of the planner and the combat simulation |

With the GitHub link, commit `deploy/` and push to `main` to deploy. Otherwise upload `deploy/`'s files as above.

## Repository layout

| Path | Contents |
| :- | :- |
| `crates/rustedscreep-consts` | The game's constants and pure types, re-exported from `screeps-game-api`, with the values it lacks ([README](crates/rustedscreep-consts/README.md)) |
| `crates/rustedscreep-core` | All of the bot's decisions, in pure Rust that tests natively ([README](crates/rustedscreep-core/README.md)) |
| `crates/rustedscreep-wasm` | The wasm module: the snapshot of the game, the intents, persistence, and the exported `loop` ([README](crates/rustedscreep-wasm/README.md)) |
| `js/src` | The TypeScript loader: it boots the wasm, calls `loop` each tick, and recovers from traps |
| `js/tools` | The build, stage, size, and check tools, and the sandbox simulations that run a build against a model of the game |
| `deploy/` | The staged build that the GitHub link uploads |
| `docs/` | The design, the roadmap, the decisions, and the evidence |
| `.claude/` | The Claude Code setup this project is built with ([`KIT_README.md`](KIT_README.md)) |

## Documentation

| Document | Contents |
| :- | :- |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | The tick's data flow, the crates and modules, caches, CPU tiers, persistence, and failure handling |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | The phases, each with the checks that close it. [`ROADMAP_PRIVATE.md`](docs/ROADMAP_PRIVATE.md) and [`ROADMAP_SEASONAL.md`](docs/ROADMAP_SEASONAL.md) are optional tracks for private and Seasonal servers |
| [`docs/STATUS.md`](docs/STATUS.md) | Where the work stands, with the evidence for each step |
| [`docs/DECISIONS.md`](docs/DECISIONS.md) | Architecture decision records: why things are the way they are |
| [`docs/VERIFICATION_LOG.md`](docs/VERIFICATION_LOG.md) | Every game rule and number the code relies on, with its source |
| [`docs/TUNING.md`](docs/TUNING.md) | Every setting, with its default, unit, reason, and safe range |
| [`docs/TEST_PLAN.md`](docs/TEST_PLAN.md) | The tests, the sandbox simulations, and the live checks |
| [`docs/RELEASE.md`](docs/RELEASE.md) | Making a release |
| [`docs/SPEC.md`](docs/SPEC.md) | The original requirements |

## Releases

A version tag, `v<version>`, publishes a release ([`docs/RELEASE.md`](docs/RELEASE.md)):

- the three crates on crates.io: [rustedscreep-consts](https://crates.io/crates/rustedscreep-consts),
  [rustedscreep-core](https://crates.io/crates/rustedscreep-core), and
  [rustedscreep-wasm](https://crates.io/crates/rustedscreep-wasm);
- `deploy/`'s files on a [GitHub release](https://github.com/jabbott-iii/rustedscreep/releases);
- the same files as a container image, `ghcr.io/jabbott-iii/rustedscreep:<version>`, with the files in
  `/rustedscreep` (it runs nothing; copy them out, for example with `COPY --from=` in another Dockerfile);
- the same files as an item in the Steam Workshop of Screeps: World.

## License

MIT: see [`LICENSE`](LICENSE).
