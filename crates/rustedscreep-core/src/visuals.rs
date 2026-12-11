//! The debug overlays (ROADMAP P12, SPEC §4c): drawings in the game's room view of what offense
//! does, for a player who watches a fight. RoomVisual is the game's API for drawing in a room; a
//! drawing lasts one tick and changes nothing in the game (V621).
//!
//! Only a build with rustedscreep-wasm's `visuals` feature draws, as the Optional job `visuals`
//! (`visuals.enabled` turns it off in such a build). This module is pure: [`draw_offense`] fills a
//! [`Canvas`] from the sorties, the movement, and the snapshot, and the glue hands each room's text
//! to the game.
//!
//! # What is drawn
//!
//! For each sortie ([`crate::offense::sorties::Sortie`]):
//! - **The squad.** Each member that is not spawning: a red circle for an attacker, a green one
//!   for a healer, an orange one for a siege breaker (the one creep of a breaker's sortie, which
//!   dismantles structures). Above the first member, a label `home > target: phase`. The rally
//!   (where the members gather) and the landing (the first tiles inside the target room) as dashed
//!   white rings with their names.
//! - **The strike.** The structure the squad strikes: a red square on its tile with its kind
//!   above, and a red line to it from each attacker in the room.
//! - **The breaker's target.** Its breach's target ([`crate::offense::breaker_breach::Aim`]): an
//!   orange square with its kind above, and its post (the tile it dismantles from) as a dashed
//!   ring. The structures that must fall on its way, the target last, are numbered in the order it
//!   breaks them.
//! - **Paths.** The breaker's way to its post (orange, dashed) or, while it leaves, its way out
//!   (gray, dashed). For every member with a move request this tick, the tiles ahead of it on its
//!   flow field ([`Movement::path_ahead`]), at most `visuals.path_tiles` (blue, dashed). A member
//!   that steps in formation has no request, and the breaker in its target room walks its breach,
//!   so neither shows a path ahead; nothing is searched or built for a drawing.
//!
//! # The text it builds
//!
//! The engine keeps a room's drawings for the tick as one string of JSON objects, one a line, and
//! `console.addVisual(room, text)` appends a string to it unchanged (V615, V618). So the canvas
//! writes each room's text in Rust with the engine's own keys (V619: `t` for the shape, `s` for the
//! style, a rectangle's `w` and `h`), each object ending in `\n`, and the glue makes one call a
//! room. That costs one JS call per drawn room, where screeps-game-api's `RoomVisual::draw` makes
//! one call and one serde conversion per shape and panics if the conversion fails (V623).
//!
//! - Coordinates are tenths of a tile ([`Point`]), written as decimals with integer arithmetic, so
//!   no float is formatted.
//! - Styles are fixed JSON objects, one per ink, with the keys the shape takes (V620). An ink type
//!   per shape keeps a line's style off a circle.
//! - Labels are the bot's own text (room names, phases, structure kinds); quotes, backslashes, and
//!   control characters are escaped all the same.
//! - A room's text stops before [`ROOM_CHARS_MAX`]: the engine throws once a room's text would pass
//!   `ROOM_VISUAL_PER_ROOM_SIZE_LIMIT` characters (V616). A shape that would pass the cap is
//!   dropped whole and counted ([`Canvas::dropped`]), so every line the game gets is complete.
//!
//! Each tick's text is built afresh; the canvas keeps its strings' capacity between ticks and
//! forgets a room it did not draw in on the last tick.

use std::fmt::{self, Write as _};
use std::iter;

use rustedscreep_consts::{Position, ROOM_VISUAL_PER_ROOM_SIZE_LIMIT, RoomName};

use crate::config::VisualsConfig;
use crate::movement::{Movement, Tile};
use crate::offense::sorties::{BreakerRun, Sortie, Sorties};
use crate::offense::structure_name;
use crate::snapshot::Snapshot;

/// The most characters of one room's text: three quarters of the engine's limit
/// (`ROOM_VISUAL_PER_ROOM_SIZE_LIMIT`, 512000, V616), so drawings of the player's own (from the
/// console) keep room. The text is ASCII but for labels, and the engine counts UTF-16 code units,
/// which are never more than a string's bytes. Unit: characters.
///
/// Uses: rustedscreep_consts::ROOM_VISUAL_PER_ROOM_SIZE_LIMIT.
pub const ROOM_CHARS_MAX: usize = ROOM_VISUAL_PER_ROOM_SIZE_LIMIT as usize / 4 * 3;

/// The most structures numbered on a breaker's way: more is clutter, and a way that crosses this
/// many barriers is drawn as a path anyway.
pub const FALLS_SHOWN: usize = 30;

/// A point in a room, in tenths of a tile: tile 10's center is at 100, and 105 lies half a tile to
/// its right, on its border with tile 11.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    /// The center of tile `t`.
    pub fn tile(t: Tile) -> Self {
        Self {
            x: i32::from(t.x()) * 10,
            y: i32::from(t.y()) * 10,
        }
    }

    /// The center of `p`'s tile (its room is the caller's).
    pub fn of(p: Position) -> Self {
        Self::tile(Tile::of(p))
    }

    /// This point moved by `dx` and `dy` tenths of a tile.
    pub const fn shift(self, dx: i32, dy: i32) -> Self {
        Self {
            x: self.x.saturating_add(dx),
            y: self.y.saturating_add(dy),
        }
    }
}

/// A circle's style (V620: `radius` 0.15 and a white fill at opacity 0.5 by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CircleInk {
    Attacker,
    Healer,
    Breaker,
    /// A dashed white ring with no fill: a rally, a landing, a breaker's post.
    Ring,
}

impl CircleInk {
    pub const fn style(self) -> &'static str {
        match self {
            Self::Attacker => r##"{"radius":0.45,"fill":"#ff4444","opacity":0.5}"##,
            Self::Healer => r##"{"radius":0.45,"fill":"#44dd66","opacity":0.5}"##,
            Self::Breaker => r##"{"radius":0.45,"fill":"#ffaa00","opacity":0.6}"##,
            Self::Ring => {
                r##"{"radius":0.6,"fill":"transparent","stroke":"#ffffff","strokeWidth":0.08,"lineStyle":"dashed","opacity":0.8}"##
            }
        }
    }
}

/// A line's style (V620: `width` 0.1, white, opacity 0.5 by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineInk {
    /// From an attacker to what it strikes.
    Strike,
}

impl LineInk {
    pub const fn style(self) -> &'static str {
        match self {
            Self::Strike => r##"{"width":0.1,"color":"#ff4444","opacity":0.7}"##,
        }
    }
}

/// A rectangle's style (V620: a white fill at opacity 0.5 by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RectInk {
    /// What a squad strikes: a red outline.
    Strike,
    /// A breaker's target: an orange square.
    Target,
}

impl RectInk {
    pub const fn style(self) -> &'static str {
        match self {
            Self::Strike => {
                r##"{"fill":"transparent","stroke":"#ff4444","strokeWidth":0.12,"opacity":0.9}"##
            }
            Self::Target => {
                r##"{"fill":"#ffaa00","stroke":"#ffaa00","strokeWidth":0.12,"opacity":0.35}"##
            }
        }
    }
}

/// A polyline's style (V620: no fill, a white stroke 0.1 wide at opacity 0.5 by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolyInk {
    /// A creep's path ahead on its flow field.
    Path,
    /// A breaker's way to its post.
    Way,
    /// A breaker's way out of its target room.
    WayOut,
}

impl PolyInk {
    pub const fn style(self) -> &'static str {
        match self {
            Self::Path => {
                r##"{"stroke":"#66bbff","strokeWidth":0.1,"lineStyle":"dashed","opacity":0.7}"##
            }
            Self::Way => {
                r##"{"stroke":"#ffaa00","strokeWidth":0.12,"lineStyle":"dashed","opacity":0.8}"##
            }
            Self::WayOut => {
                r##"{"stroke":"#aaaaaa","strokeWidth":0.12,"lineStyle":"dashed","opacity":0.8}"##
            }
        }
    }
}

/// A text's style (V620: white, `font` 0.5 of a tile, centered, opacity 1 by default; with a
/// background color the text is centered on `y` rather than standing on it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextInk {
    /// A sortie's or a marker's name, on a dark background.
    Label,
    /// A structure's kind or its place in a breaker's order, in orange.
    Order,
}

impl TextInk {
    pub const fn style(self) -> &'static str {
        match self {
            Self::Label => {
                r##"{"color":"#ffffff","font":0.5,"backgroundColor":"#000000","opacity":0.8}"##
            }
            Self::Order => r##"{"color":"#ffcc66","font":0.4}"##,
        }
    }
}

/// One room's text this tick.
struct Sheet {
    room: RoomName,
    text: String,
}

/// The tick's drawings, one text a room (module docs).
#[derive(Default)]
pub struct Canvas {
    sheets: Vec<Sheet>,
    dropped: u32,
}

impl Canvas {
    /// Starts a tick: forgets the rooms not drawn in on the last tick and empties the others'
    /// text, keeping its capacity.
    pub fn begin(&mut self) {
        self.sheets.retain(|s| !s.text.is_empty());
        for s in &mut self.sheets {
            s.text.clear();
        }
        self.dropped = 0;
    }

    /// Each room drawn in this tick and its text, ready for `console.addVisual`.
    pub fn rooms(&self) -> impl Iterator<Item = (RoomName, &str)> + '_ {
        self.sheets
            .iter()
            .filter(|s| !s.text.is_empty())
            .map(|s| (s.room, s.text.as_str()))
    }

    /// Whether nothing was drawn this tick.
    pub fn is_empty(&self) -> bool {
        self.sheets.iter().all(|s| s.text.is_empty())
    }

    /// The shapes dropped this tick to keep a room's text within [`ROOM_CHARS_MAX`].
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// A circle centered on `at`.
    pub fn circle(&mut self, room: RoomName, at: Point, ink: CircleInk) {
        self.shape(room, |out| {
            write!(
                out,
                r#"{{"t":"c","x":{},"y":{},"s":{}}}"#,
                Tenths(at.x),
                Tenths(at.y),
                ink.style()
            )
        });
    }

    /// A line from `from` to `to`.
    pub fn line(&mut self, room: RoomName, from: Point, to: Point, ink: LineInk) {
        self.shape(room, |out| {
            write!(
                out,
                r#"{{"t":"l","x1":{},"y1":{},"x2":{},"y2":{},"s":{}}}"#,
                Tenths(from.x),
                Tenths(from.y),
                Tenths(to.x),
                Tenths(to.y),
                ink.style()
            )
        });
    }

    /// A rectangle with its top-left corner at `at`, `w` by `h` tenths of a tile.
    pub fn rect(&mut self, room: RoomName, at: Point, w: i32, h: i32, ink: RectInk) {
        self.shape(room, |out| {
            write!(
                out,
                r#"{{"t":"r","x":{},"y":{},"w":{},"h":{},"s":{}}}"#,
                Tenths(at.x),
                Tenths(at.y),
                Tenths(w),
                Tenths(h),
                ink.style()
            )
        });
    }

    /// A polyline through `points`; nothing with fewer than two.
    pub fn poly(&mut self, room: RoomName, points: impl IntoIterator<Item = Point>, ink: PolyInk) {
        let mut points = points.into_iter().peekable();
        let Some(first) = points.next() else { return };
        if points.peek().is_none() {
            return;
        }
        self.shape(room, |out| {
            write!(
                out,
                r#"{{"t":"p","points":[[{},{}]"#,
                Tenths(first.x),
                Tenths(first.y)
            )?;
            for p in points {
                write!(out, ",[{},{}]", Tenths(p.x), Tenths(p.y))?;
            }
            write!(out, r#"],"s":{}}}"#, ink.style())
        });
    }

    /// A text centered on `at` (standing on it without a background color, V620), escaped for
    /// JSON.
    pub fn text(&mut self, room: RoomName, at: Point, ink: TextInk, text: fmt::Arguments<'_>) {
        self.shape(room, |out| {
            out.push_str(r#"{"t":"t","text":""#);
            Escaped(out).write_fmt(text)?;
            write!(
                out,
                r#"","x":{},"y":{},"s":{}}}"#,
                Tenths(at.x),
                Tenths(at.y),
                ink.style()
            )
        });
    }

    /// Writes one shape into `room`'s text and ends its line, or drops it whole when it would
    /// take the text past [`ROOM_CHARS_MAX`].
    fn shape(&mut self, room: RoomName, write: impl FnOnce(&mut String) -> fmt::Result) {
        let i = match self.sheets.iter().position(|s| s.room == room) {
            Some(i) => i,
            None => {
                self.sheets.push(Sheet {
                    room,
                    text: String::new(),
                });
                self.sheets.len() - 1
            }
        };
        let Some(sheet) = self.sheets.get_mut(i) else {
            return;
        };
        let start = sheet.text.len();
        let written = write(&mut sheet.text).is_ok();
        sheet.text.push('\n');
        if !written || sheet.text.len() > ROOM_CHARS_MAX {
            sheet.text.truncate(start);
            self.dropped = self.dropped.saturating_add(1);
        }
    }
}

/// A coordinate or length in tenths of a tile, written as a JSON number: `125` as `12.5`, `120`
/// as `12`, `-8` as `-0.8`.
struct Tenths(i32);

impl fmt::Display for Tenths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let a = self.0.unsigned_abs();
        if a.is_multiple_of(10) {
            write!(f, "{sign}{}", a / 10)
        } else {
            write!(f, "{sign}{}.{}", a / 10, a % 10)
        }
    }
}

/// Writes text into a JSON string: quotes, backslashes, and control characters escaped.
struct Escaped<'a>(&'a mut String);

impl fmt::Write for Escaped<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for c in s.chars() {
            match c {
                '"' => self.0.push_str("\\\""),
                '\\' => self.0.push_str("\\\\"),
                c if c < ' ' => write!(self.0, "\\u{:04x}", u32::from(c))?,
                c => self.0.push(c),
            }
        }
        Ok(())
    }
}

/// Draws every sortie (module docs, "What is drawn") on `canvas`, which the caller began this tick.
/// `path` is scratch for the paths ahead.
pub fn draw_offense(
    canvas: &mut Canvas,
    sorties: &Sorties,
    movement: &Movement,
    snap: &Snapshot,
    cfg: &VisualsConfig,
    path: &mut Vec<Tile>,
) {
    let max = usize::try_from(cfg.path_tiles).unwrap_or(0);
    for s in sorties.list() {
        let breaker = s.breaker.as_deref();
        let mut first = None;
        for (handle, pos, attacker) in s.members() {
            let ink = if breaker.is_some() {
                CircleInk::Breaker
            } else if attacker {
                CircleInk::Attacker
            } else {
                CircleInk::Healer
            };
            let room = pos.room_name();
            let at = Point::of(pos);
            canvas.circle(room, at, ink);
            first.get_or_insert(pos);
            movement.path_ahead(snap, handle, max, path);
            canvas.poly(
                room,
                iter::once(at).chain(path.iter().map(|&t| Point::tile(t))),
                PolyInk::Path,
            );
        }
        if let Some(pos) = first {
            canvas.text(
                pos.room_name(),
                Point::of(pos).shift(0, -8),
                TextInk::Label,
                format_args!("{} > {}: {}", s.home, s.target, s.phase.as_str()),
            );
        }
        for (marker, name) in [(s.rally, "rally"), (s.landing, "landing")] {
            if let Some(p) = marker {
                let at = Point::of(p);
                canvas.circle(p.room_name(), at, CircleInk::Ring);
                canvas.text(
                    p.room_name(),
                    at.shift(0, 9),
                    TextInk::Label,
                    format_args!("{name}"),
                );
            }
        }
        draw_strike(canvas, s);
        if let Some(b) = breaker {
            draw_breach(canvas, s, b);
        }
    }
}

/// A squad's strike: the struck structure's square and kind, and a line from each attacker in its
/// room.
fn draw_strike(canvas: &mut Canvas, s: &Sortie) {
    let Some((t, kind)) = s.strike_tile() else {
        return;
    };
    let room = s.target;
    let at = Point::tile(t);
    canvas.rect(room, at.shift(-5, -5), 10, 10, RectInk::Strike);
    canvas.text(
        room,
        at.shift(0, -7),
        TextInk::Order,
        format_args!("{}", structure_name(kind)),
    );
    for (_, pos, attacker) in s.members() {
        if attacker && pos.room_name() == room {
            canvas.line(room, Point::of(pos), at, LineInk::Strike);
        }
    }
}

/// A breaker's target, post, the structures that must fall, and its way in or out.
fn draw_breach(canvas: &mut Canvas, s: &Sortie, b: &BreakerRun) {
    let room = s.target;
    let breach = b.breach();
    if let Some(a) = breach.aim() {
        let at = Point::tile(a.target.tile);
        canvas.rect(room, at.shift(-5, -5), 10, 10, RectInk::Target);
        canvas.text(
            room,
            at.shift(0, -7),
            TextInk::Order,
            format_args!("{}", structure_name(a.target.kind)),
        );
        canvas.circle(room, Point::tile(a.post), CircleInk::Ring);
    }
    for (i, k) in breach.falls().iter().take(FALLS_SHOWN).enumerate() {
        canvas.text(
            room,
            Point::tile(k.tile).shift(0, 2),
            TextInk::Order,
            format_args!("{}", i + 1),
        );
    }
    let Some((_, pos, _)) = s.members().find(|m| m.1.room_name() == room) else {
        return;
    };
    let from = Point::of(pos);
    let out = b.way_out();
    if out.is_empty() {
        let way = breach.way_left().iter().map(|&t| Point::tile(t));
        canvas.poly(room, iter::once(from).chain(way), PolyInk::Way);
    } else {
        let way = out.iter().map(|&t| Point::tile(t));
        canvas.poly(room, iter::once(from).chain(way), PolyInk::WayOut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room() -> RoomName {
        "W1N1".parse().expect("room")
    }

    fn t(x: u8, y: u8) -> Tile {
        Tile::new(x, y).expect("tile")
    }

    fn text_of(c: &Canvas, r: RoomName) -> String {
        c.rooms()
            .find(|(n, _)| *n == r)
            .map(|(_, s)| s.to_owned())
            .unwrap_or_default()
    }

    #[test]
    fn tenths_are_written_as_json_numbers() {
        let w = |v| Tenths(v).to_string();
        assert_eq!(w(0), "0");
        assert_eq!(w(120), "12");
        assert_eq!(w(125), "12.5");
        assert_eq!(w(-8), "-0.8");
        assert_eq!(w(-20), "-2");
        assert_eq!(w(495), "49.5");
    }

    /// Every shape is one line with the engine's keys (V619) and its ink's style.
    #[test]
    fn each_shape_is_one_line_with_the_engines_keys() {
        let r = room();
        let mut c = Canvas::default();
        c.begin();
        c.circle(r, Point::tile(t(10, 12)), CircleInk::Attacker);
        c.line(
            r,
            Point::tile(t(10, 12)),
            Point::tile(t(11, 13)).shift(5, -5),
            LineInk::Strike,
        );
        c.rect(
            r,
            Point::tile(t(3, 4)).shift(-5, -5),
            10,
            10,
            RectInk::Target,
        );
        c.poly(
            r,
            [
                Point::tile(t(1, 1)),
                Point::tile(t(2, 2)),
                Point::tile(t(3, 2)),
            ],
            PolyInk::Path,
        );
        c.text(
            r,
            Point::tile(t(5, 0)).shift(0, -8),
            TextInk::Label,
            format_args!("E1N1 > {}: {}", "W1N1", "breach"),
        );
        let text = text_of(&c, r);
        let lines: Vec<&str> = text.lines().collect();
        assert!(text.ends_with('\n'));
        assert_eq!(
            lines,
            vec![
                format!(
                    r#"{{"t":"c","x":10,"y":12,"s":{}}}"#,
                    CircleInk::Attacker.style()
                ),
                format!(
                    r#"{{"t":"l","x1":10,"y1":12,"x2":11.5,"y2":12.5,"s":{}}}"#,
                    LineInk::Strike.style()
                ),
                format!(
                    r#"{{"t":"r","x":2.5,"y":3.5,"w":1,"h":1,"s":{}}}"#,
                    RectInk::Target.style()
                ),
                format!(
                    r#"{{"t":"p","points":[[1,1],[2,2],[3,2]],"s":{}}}"#,
                    PolyInk::Path.style()
                ),
                format!(
                    r#"{{"t":"t","text":"E1N1 > W1N1: breach","x":5,"y":-0.8,"s":{}}}"#,
                    TextInk::Label.style()
                ),
            ]
        );
    }

    /// Every style is a JSON object with only the keys its shape takes (V620).
    #[test]
    fn styles_use_their_shapes_keys() {
        let keys = |style: &str| -> Vec<String> {
            assert!(style.starts_with('{') && style.ends_with('}'), "{style}");
            style
                .trim_matches(|c| c == '{' || c == '}')
                .split(',')
                .map(|kv| {
                    kv.split(':')
                        .next()
                        .expect("key")
                        .trim_matches('"')
                        .to_owned()
                })
                .collect()
        };
        let allowed = |style: &str, ok: &[&str]| {
            for k in keys(style) {
                assert!(ok.contains(&k.as_str()), "{k} in {style}");
            }
        };
        let circle = [
            "radius",
            "fill",
            "opacity",
            "stroke",
            "strokeWidth",
            "lineStyle",
        ];
        for i in [
            CircleInk::Attacker,
            CircleInk::Healer,
            CircleInk::Breaker,
            CircleInk::Ring,
        ] {
            allowed(i.style(), &circle);
        }
        allowed(
            LineInk::Strike.style(),
            &["width", "color", "opacity", "lineStyle"],
        );
        let rect = ["fill", "opacity", "stroke", "strokeWidth", "lineStyle"];
        allowed(RectInk::Strike.style(), &rect);
        allowed(RectInk::Target.style(), &rect);
        let poly = ["fill", "opacity", "stroke", "strokeWidth", "lineStyle"];
        for i in [PolyInk::Path, PolyInk::Way, PolyInk::WayOut] {
            allowed(i.style(), &poly);
        }
        let text = [
            "color",
            "font",
            "stroke",
            "strokeWidth",
            "backgroundColor",
            "backgroundPadding",
            "align",
            "opacity",
        ];
        allowed(TextInk::Label.style(), &text);
        allowed(TextInk::Order.style(), &text);
    }

    #[test]
    fn text_is_escaped_for_json() {
        let r = room();
        let mut c = Canvas::default();
        c.text(
            r,
            Point::tile(t(1, 1)),
            TextInk::Order,
            format_args!("a\"b\\c\nd"),
        );
        assert!(
            text_of(&c, r).starts_with(r#"{"t":"t","text":"a\"b\\c\u000ad","#),
            "{}",
            text_of(&c, r)
        );
    }

    #[test]
    fn a_poly_needs_two_points() {
        let r = room();
        let mut c = Canvas::default();
        c.poly(r, [], PolyInk::Path);
        c.poly(r, [Point::tile(t(1, 1))], PolyInk::Path);
        assert!(c.is_empty());
        assert_eq!(c.rooms().count(), 0);
    }

    /// Uses: rustedscreep_consts::ROOM_VISUAL_PER_ROOM_SIZE_LIMIT. A room's text stays within
    /// `ROOM_CHARS_MAX`, below the engine's limit (V616): the shape that would pass it is dropped
    /// whole and counted, every line stays complete, and another room still draws.
    #[test]
    fn a_rooms_text_stops_before_the_engines_limit() {
        assert!(ROOM_CHARS_MAX < ROOM_VISUAL_PER_ROOM_SIZE_LIMIT as usize);
        let r = room();
        let mut c = Canvas::default();
        let mut n = 0u32;
        while c.dropped() == 0 {
            c.circle(r, Point::tile(t(25, 25)), CircleInk::Ring);
            n += 1;
            assert!(n < 1_000_000, "the cap holds");
        }
        let text = text_of(&c, r);
        assert!(text.len() <= ROOM_CHARS_MAX);
        assert!(text.len() + Canvas::line_len_of_ring() > ROOM_CHARS_MAX);
        assert!(text.ends_with('\n'));
        assert_eq!(text.lines().count() as u32, n - 1);
        let other: RoomName = "W2N1".parse().expect("room");
        c.circle(other, Point::tile(t(1, 1)), CircleInk::Ring);
        assert_eq!(text_of(&c, other).lines().count(), 1);
        assert_eq!(c.dropped(), 1);
    }

    /// A tick starts empty and forgets the rooms not drawn in on the last tick.
    #[test]
    fn begin_empties_and_forgets_idle_rooms() {
        let (a, b): (RoomName, RoomName) = ("W1N1".parse().expect("a"), "W2N1".parse().expect("b"));
        let mut c = Canvas::default();
        c.circle(a, Point::tile(t(1, 1)), CircleInk::Ring);
        c.circle(b, Point::tile(t(1, 1)), CircleInk::Ring);
        c.begin();
        assert!(c.is_empty());
        c.circle(a, Point::tile(t(1, 1)), CircleInk::Ring);
        c.begin();
        assert_eq!(c.sheets.len(), 1, "b was idle for a tick");
        assert_eq!(c.sheets.first().map(|s| s.room), Some(a));
    }

    impl Canvas {
        /// The length of one ring's line at a two-digit tile, `\n` included.
        fn line_len_of_ring() -> usize {
            let mut c = Canvas::default();
            c.circle(room(), Point::tile(t(25, 25)), CircleInk::Ring);
            c.rooms().map(|(_, s)| s.len()).sum()
        }
    }
}
