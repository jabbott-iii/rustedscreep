//! The ally list (ADR-054): the players offense never targets, kept across global resets.
//!
//! The user edits it from the console (`rustedscreep.allies("add", name)`, `"remove"`, `"clear"`),
//! and one frame (`persist::frame`, owner [`crate::persist::kind::ALLIES`], schema [`SCHEMA`])
//! keeps it in the segment `PersistConfig::allies_segment`, written after each edit. Its payload is
//! the names in UTF-8, one a line (`name\n`), lowercase and sorted.
//!
//! # Matching ignores letter case
//!
//! A name matches whatever its letter case: both sides are lowercased before they are compared.
//! The server's own lookups go by a lowercased copy of each name (V506, inferred), and the MMO's
//! rules for names are not published (V507), so ignoring case spares at least every player the
//! user meant. The bot checks no other rule (length, characters) beyond what the record's line
//! format needs.
//!
//! # It fails closed
//!
//! Offense ranks no target until the list has loaded ([`Allies::trusted`]): a target chosen before
//! the list is known could be an ally. A record that is not this owner's frame, or does not parse,
//! leaves the list empty and untrusted until the user edits it (an `add`, a `remove`, or a `clear`
//! that confirms an empty list), and a segment that could not be read leaves it untrusted for the
//! global, with edits refused (they could not be kept).

use crate::signing::RecordLoad;

/// The payload layout's version (the frame's `schema`).
pub const SCHEMA: u16 = 1;

/// The most players the list holds. Unit: names.
pub const MAX_ALLIES: usize = 100;

/// The longest name the list takes. Unit: bytes of UTF-8.
pub const MAX_NAME: usize = 255;

/// Why an edit was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllyError {
    /// The record has not loaded yet: an edit now would be lost when it does.
    NotLoaded,
    /// The segment could not be read this global, so an edit could not be kept.
    Unavailable,
    /// An empty name.
    Empty,
    /// A name longer than [`MAX_NAME`] bytes.
    TooLong,
    /// A name with a control character (a line break would split it in the record).
    Control,
    /// The list holds [`MAX_ALLIES`] names already.
    Full,
}

impl AllyError {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotLoaded => "the ally list has not loaded yet; try again in a few ticks",
            Self::Unavailable => {
                "the ally list's segment could not be read this global, so an edit could not be kept"
            }
            Self::Empty => "give a player's name",
            Self::TooLong => "the name is longer than 255 bytes",
            Self::Control => "the name has a control character",
            Self::Full => "the ally list is full (100 names)",
        }
    }
}

impl core::fmt::Display for AllyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where the list stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AllyState {
    /// Waiting for the record.
    #[default]
    Loading,
    /// Loaded (or confirmed by an edit): offense may rank targets.
    Trusted,
    /// The record was refused (not this owner's frame, or it did not parse): untrusted until the
    /// user edits the list.
    Lost,
    /// The segment could not be read: untrusted for the global, and edits refused.
    Unavailable,
}

/// The ally list for one global (module docs).
#[derive(Clone, Debug, Default)]
pub struct Allies {
    /// Lowercase, sorted, each once.
    names: Vec<String>,
    state: AllyState,
    dirty: bool,
    /// Raised on every change to the names or the state, so offense knows when to rank again.
    revision: u32,
}

/// `name` lowercased, after the checks an edit makes.
fn normalize(name: &str) -> Result<String, AllyError> {
    if name.is_empty() {
        return Err(AllyError::Empty);
    }
    if name.len() > MAX_NAME {
        return Err(AllyError::TooLong);
    }
    if name.chars().any(char::is_control) {
        return Err(AllyError::Control);
    }
    Ok(name.to_lowercase())
}

impl Allies {
    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub const fn state(&self) -> AllyState {
        self.state
    }

    /// Whether offense may rank targets: the list has loaded, or the user confirmed it by an edit.
    pub fn trusted(&self) -> bool {
        self.state == AllyState::Trusted
    }

    pub const fn revision(&self) -> u32 {
        self.revision
    }

    /// Whether the record has changes not written yet.
    pub const fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// Whether `name` is an ally, whatever its letter case.
    pub fn spares(&self, name: &str) -> bool {
        if self.names.is_empty() {
            return false;
        }
        let lower = name.to_lowercase();
        self.names.binary_search(&lower).is_ok()
    }

    fn editable(&self) -> Result<(), AllyError> {
        match self.state {
            AllyState::Loading => Err(AllyError::NotLoaded),
            AllyState::Unavailable => Err(AllyError::Unavailable),
            AllyState::Trusted | AllyState::Lost => Ok(()),
        }
    }

    fn edited(&mut self) {
        self.state = AllyState::Trusted;
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
    }

    /// Adds `name` (lowercased). Returns whether it was new; an edit also confirms a lost list.
    pub fn add(&mut self, name: &str) -> Result<bool, AllyError> {
        self.editable()?;
        let lower = normalize(name)?;
        let new = match self.names.binary_search(&lower) {
            Ok(_) => false,
            Err(i) => {
                if self.names.len() >= MAX_ALLIES {
                    return Err(AllyError::Full);
                }
                self.names.insert(i, lower);
                true
            }
        };
        self.edited();
        Ok(new)
    }

    /// Removes `name`, whatever its letter case. Returns whether it was there.
    pub fn remove(&mut self, name: &str) -> Result<bool, AllyError> {
        self.editable()?;
        let lower = normalize(name)?;
        let had = match self.names.binary_search(&lower) {
            Ok(i) => {
                self.names.remove(i);
                true
            }
            Err(_) => false,
        };
        self.edited();
        Ok(had)
    }

    /// Empties the list (and confirms an empty one). Returns how many names it removed.
    pub fn clear(&mut self) -> Result<usize, AllyError> {
        self.editable()?;
        let n = self.names.len();
        self.names.clear();
        self.edited();
        Ok(n)
    }

    /// The record's load finished: a payload parses into the list, an empty segment is an empty
    /// list, and both are trusted; anything else leaves it untrusted (module docs).
    pub fn loaded(&mut self, load: RecordLoad<'_>) -> Result<(), RecordError> {
        if self.state != AllyState::Loading {
            return Ok(());
        }
        self.revision = self.revision.wrapping_add(1);
        match load {
            RecordLoad::Empty => {
                self.state = AllyState::Trusted;
                Ok(())
            }
            RecordLoad::Payload(bytes) => match decode(bytes) {
                Ok(names) => {
                    self.names = names;
                    self.state = AllyState::Trusted;
                    Ok(())
                }
                Err(e) => {
                    self.state = AllyState::Lost;
                    Err(e)
                }
            },
            RecordLoad::Refused => {
                self.state = AllyState::Lost;
                Err(RecordError::Refused)
            }
            RecordLoad::Unavailable => {
                self.state = AllyState::Unavailable;
                Err(RecordError::Unavailable)
            }
        }
    }

    /// No segment keeps the list: it starts empty and trusted, and is never written (the profile
    /// has no allies segment).
    pub fn no_record(&mut self) {
        if self.state == AllyState::Loading {
            self.state = AllyState::Trusted;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Whether the record should be written now, and if so it counts as written (the persistence
    /// glue retries a failed write itself).
    pub fn take_save(&mut self) -> bool {
        let due = self.dirty && self.state == AllyState::Trusted;
        if due {
            self.dirty = false;
        }
        due
    }

    /// Marks the record as not written, after a write that failed.
    pub fn save_failed(&mut self) {
        self.dirty = true;
    }

    /// Appends the record's payload to `out`: each name and a line feed.
    pub fn payload(&self, out: &mut Vec<u8>) {
        for n in &self.names {
            out.extend_from_slice(n.as_bytes());
            out.push(b'\n');
        }
    }
}

/// Why the record was not used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordError {
    /// The payload is not UTF-8.
    NotText,
    /// A line is empty, too long, or has a control character (its number, from 1).
    Line(u32),
    /// More than [`MAX_ALLIES`] names.
    TooMany,
    /// Not this owner's frame, or another schema.
    Refused,
    /// The segment could not be read.
    Unavailable,
}

/// Parses a payload [`Allies::payload`] wrote: the names lowercased, sorted and each once.
pub fn decode(payload: &[u8]) -> Result<Vec<String>, RecordError> {
    let text = core::str::from_utf8(payload).map_err(|_| RecordError::NotText)?;
    let mut names = Vec::new();
    let body = text.strip_suffix('\n').unwrap_or(text);
    if !body.is_empty() {
        for (i, line) in body.split('\n').enumerate() {
            let n = u32::try_from(i).unwrap_or(u32::MAX).saturating_add(1);
            let name = normalize(line).map_err(|_| RecordError::Line(n))?;
            // Sorted as it grows, each once (as an edit adds a name).
            if let Err(at) = names.binary_search(&name) {
                // A record past the cap is refused before it grows (only a hand-written one is).
                if names.len() >= MAX_ALLIES {
                    return Err(RecordError::TooMany);
                }
                names.insert(at, name);
            }
        }
    }
    Ok(names)
}
