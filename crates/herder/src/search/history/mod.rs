//! What agents did in a span of time, read from the stores the harnesses keep themselves.
//!
//! The search index holds only what herder has read. A harness that keeps its own history on this
//! machine is asked directly for the hours in question, so old sessions need no indexing at all:
//! nothing runs while nobody asks, and the cost of a question follows the span it names.
//!
//! `window` reads the span, `pick` decides which sessions answer, both pure. `sqlite` and `rollout`
//! are the edges of the two kinds of store.
mod indexed;
mod pick;
pub(crate) mod rollout;
mod sqlite;
mod window;

#[cfg(test)]
mod pick_tests;
#[cfg(test)]
mod rollout_tests;
#[cfg(test)]
mod sqlite_tests;

pub use indexed::indexed;
pub use pick::{Found, Query, Quote, pick, result_limit};
pub use window::{Window, iso};

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::{Duration, Instant},
};

/// An answer is due in 20 s, and the other harnesses are waited for as well.
const READ_TIME: Duration = Duration::from_secs(12);
/// Bounds the memory of one answer: a busy day of all agents is about a tenth of it.
const MAX_ENTRIES: usize = 120_000;
const MAX_TEXT: usize = 96 * 1024 * 1024;
/// A longer message is searched by its beginning.
const ENTRY_TEXT: usize = 64 * 1024;
/// What a tool was told to do, not what it printed.
const TOOL_TEXT: usize = 4 * 1024;

pub const TOOL: &str = "tool";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub session: String,
    pub at_ms: i64,
    /// `user`, `assistant` or [`TOOL`].
    pub role: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Meta {
    pub title: Option<String>,
    pub cwd: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct History {
    pub entries: Vec<Entry>,
    pub sessions: BTreeMap<String, Meta>,
    /// Reading stopped here for lack of time or space; what came later was not read.
    pub stopped_at_ms: Option<i64>,
    /// Sessions of the span whose record is gone or cannot be read.
    pub unread: usize,
    /// Which of an index's sessions these are.
    pub unknown: BTreeSet<String>,
    /// Of these, the ones being read right now.
    pub reading: usize,
    /// Sessions herder has not read that lived at another time, by the list of their account.
    pub elsewhere: usize,
}

/// Where a harness keeps its own history on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Store {
    /// A database that grew from OpenCode's.
    Sqlite(PathBuf),
    /// A Codex home: its thread list and rollout files.
    Rollouts(PathBuf),
}

impl Store {
    /// Whether the store holds any of these sessions. A store of another machine or account must not
    /// answer for this one.
    pub fn knows(&self, ids: &[String]) -> bool {
        match self {
            Self::Sqlite(path) => sqlite::knows(path, ids),
            Self::Rollouts(home) => rollout::knows(home, ids),
        }
        .unwrap_or(false)
    }

    pub fn read(&self, window: Window) -> Result<History, &'static str> {
        let budget = Budget::new(READ_TIME);
        match self {
            Self::Sqlite(path) => sqlite::read(path, window, budget),
            Self::Rollouts(home) => rollout::read(home, window, budget),
        }
    }
}

/// Time and space left for one read.
struct Budget {
    clock: Instant,
    time: Duration,
    entries: usize,
    text: usize,
}

impl Budget {
    fn new(time: Duration) -> Self {
        Self { clock: Instant::now(), time, entries: 0, text: 0 }
    }
    fn take(&mut self, entries: &[Entry]) {
        self.entries += entries.len();
        self.text += entries.iter().map(|entry| entry.text.len()).sum::<usize>();
    }
    fn spent(&self) -> bool {
        exhausted(self.clock.elapsed(), self.time, self.entries, self.text)
    }
}

fn exhausted(elapsed: Duration, time: Duration, entries: usize, text: usize) -> bool {
    elapsed >= time || entries >= MAX_ENTRIES || text >= MAX_TEXT
}

/// The beginning of a text, cut at a character.
fn clip(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit)]
}

fn tool_text(name: &str, input: &str) -> String {
    format!("{name} {}", clip(input, TOOL_TEXT))
}

#[test]
fn table_a_read_ends_when_time_or_space_is_spent() {
    let second = Duration::from_secs(1);
    assert!(!exhausted(Duration::ZERO, second, 0, 0));
    assert!(exhausted(second, second, 0, 0));
    assert!(exhausted(Duration::ZERO, second, MAX_ENTRIES, 0));
    assert!(exhausted(Duration::ZERO, second, 0, MAX_TEXT));
}

#[test]
fn table_a_text_is_cut_at_a_character() {
    for (text, limit, expected) in [("abc", 9, "abc"), ("abc", 2, "ab"), ("дом", 3, "д"), ("", 0, "")] {
        assert_eq!(clip(text, limit), expected);
    }
}
