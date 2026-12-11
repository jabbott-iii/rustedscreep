//! The debug overlays' glue (ROADMAP P12, SPEC §4c, over `rustedscreep_core::visuals`): the
//! Optional job `visuals`, which draws the sorties' squads, the siege breakers' targets, and the
//! offense creeps' paths in the game's room view.
//!
//! With the `visuals` feature, the job runs after the market and before the pixel job (which stays
//! last, since its call is sized to the CPU the tick has spent): only with `visuals.enabled` on, the
//! config record's overrides in force at the tick's start (so `visuals.enabled=false` in the record
//! holds after a reset, as the market's and the pixel job's waits do), and the Optional tier
//! running, as one unit of the scheduler's slicer, so its CPU counts in the tick's `spent` that
//! `rustedscreep.scheduler()` shows (the summary has no per-job figure). Its unit starts the
//! canvas, draws every sortie in pure Rust (`visuals::draw_offense`), then makes one `console.addVisual(room, text)` call a drawn room: a
//! string is appended to the room's drawings unchanged (V615, V618), so one call carries a room's
//! whole overlay. No sortie, no call. The call is bound with `catch`: past the engine's limit a room
//! throws (V616; the canvas stays well below it, `visuals::ROOM_CHARS_MAX`), and a throw is the
//! unit's fault, logged at the scheduler's rate, never a trap. The canvas and its strings are kept
//! for the next tick with the room name's buffer, so a tick allocates only each room name's and
//! text's JS string.
//!
//! Without the feature, `Visuals` is a zero-sized type whose `work` does nothing: no JS call, and
//! none of the drawing code is linked.

pub use imp::Visuals;

#[cfg(feature = "visuals")]
mod imp {
    use js_sys::JsString;
    use rustedscreep_core::config::Config;
    use rustedscreep_core::movement::{Movement, Tile};
    use rustedscreep_core::offense::sorties::Sorties;
    use rustedscreep_core::scheduler::{Clock, Fault, Job, JobState, TickCpu, Tier};
    use rustedscreep_core::snapshot::Snapshot;
    use rustedscreep_core::visuals::{Canvas, draw_offense};
    use std::fmt::Write as _;
    use wasm_bindgen::{JsValue, prelude::wasm_bindgen};

    #[wasm_bindgen]
    extern "C" {
        /// `console.addVisual(roomName, data)` (V96, V615): a string is appended to the room's
        /// drawings for the tick unchanged. `catch`: past the room's limit it throws (V616), which
        /// becomes an `Err` here instead of a trap.
        #[wasm_bindgen(js_namespace = console, js_name = addVisual, catch)]
        fn add_visual(room: &JsString, data: &JsString) -> Result<(), JsValue>;
    }

    /// The overlays: Optional (SPEC §2 lists visuals there); its name for a fault.
    const VISUALS_JOB: Job = Job {
        name: "visuals",
        tier: Tier::Optional,
    };

    /// The canvas kept between ticks, the paths' and the room name's scratch, and the job's slicer
    /// state.
    #[derive(Default)]
    pub struct Visuals {
        canvas: Canvas,
        path: Vec<Tile>,
        name: String,
        job: JobState,
    }

    impl Visuals {
        /// The Optional job (module docs).
        pub fn work<C: Clock>(
            &mut self,
            tick: &mut TickCpu<'_, C>,
            snapshot: &Snapshot,
            sorties: &Sorties,
            movement: &Movement,
            overrides_in_force: bool,
            cfg: &Config,
        ) {
            if !cfg.visuals.enabled
                || !overrides_in_force
                || !tick.allows(Tier::Optional)
                || sorties.list().is_empty()
            {
                return;
            }
            let Self {
                canvas,
                path,
                name,
                job,
            } = self;
            tick.run_units(&VISUALS_JOB, job, 1, |_, _| {
                canvas.begin();
                draw_offense(canvas, sorties, movement, snapshot, &cfg.visuals, path);
                let mut threw = 0u32;
                for (room, text) in canvas.rooms() {
                    name.clear();
                    // A `String`'s `write_fmt` does not fail.
                    let _ = write!(name, "{room}");
                    if add_visual(&JsString::from(name.as_str()), &JsString::from(text)).is_err() {
                        threw = threw.saturating_add(1);
                    }
                }
                if threw > 0 {
                    return Err(Fault::new("console.addVisual threw", threw));
                }
                Ok(())
            });
        }
    }
}

#[cfg(not(feature = "visuals"))]
mod imp {
    use rustedscreep_core::config::Config;
    use rustedscreep_core::movement::Movement;
    use rustedscreep_core::offense::sorties::Sorties;
    use rustedscreep_core::scheduler::{Clock, TickCpu};
    use rustedscreep_core::snapshot::Snapshot;

    /// Zero-sized without the `visuals` feature.
    #[derive(Default)]
    pub struct Visuals;

    impl Visuals {
        /// Draws nothing without the feature.
        #[inline(always)]
        pub fn work<C: Clock>(
            &mut self,
            _tick: &mut TickCpu<'_, C>,
            _snapshot: &Snapshot,
            _sorties: &Sorties,
            _movement: &Movement,
            _overrides_in_force: bool,
            _cfg: &Config,
        ) {
        }
    }
}
