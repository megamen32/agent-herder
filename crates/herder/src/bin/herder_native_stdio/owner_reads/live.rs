//! The hours of a web account's sessions, asked of the account itself.
use super::dated::Source;
use herder::search::history::{Entry, History, Window};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

/// A round may take 9 s and the whole answer has 20.
const ROUNDS: Duration = Duration::from_secs(8);

/// A longer span would have an account read the whole life of its sessions.
const LONGEST_MS: i64 = 3 * 24 * 60 * 60 * 1000;

/// Pure: whether the span is short enough to ask an account for.
pub(super) fn fits(window: Window, now_ms: i64) -> bool {
    window.to_ms.min(now_ms).saturating_sub(window.from_ms) <= LONGEST_MS
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: String,
    at_ms: i64,
    role: String,
    text: String,
}

#[derive(Deserialize)]
struct Reply {
    entries: Vec<Row>,
    read: BTreeSet<String>,
    pending: BTreeSet<String>,
}

/// Puts what the `alive` sessions did in the span in place of what the index knows of them. An
/// adapter that cannot tell leaves the answer to the index.
pub(super) fn read<E>(
    history: &mut History,
    alive: &BTreeSet<String>,
    window: Window,
    started: Instant,
    native: &impl Fn(&str, Value) -> Result<Value, E>,
) -> Source {
    let (mut left, mut source) = (alive.clone(), Source::Index);
    while !left.is_empty() && started.elapsed() < ROUNDS {
        let ask = json!({"options":{"ids":left,"fromMs":window.from_ms,"toMs":window.to_ms}});
        let Some(reply) = native("listHistory", ask).ok().and_then(|reply| serde_json::from_value::<Reply>(reply).ok()) else { break };
        source = Source::Account;
        let news = !reply.read.is_empty();
        left.retain(|id| reply.pending.contains(id));
        take(history, reply);
        if !news {
            break;
        }
    }
    source
}

/// Pure: a reply put into the history.
fn take(history: &mut History, reply: Reply) {
    history.entries.retain(|entry| !reply.read.contains(&entry.session));
    let news = reply.entries.into_iter().filter(|row| reply.read.contains(&row.id));
    history.entries.extend(news.map(|row| Entry { session: row.id, at_ms: row.at_ms, role: row.role, text: row.text }));
    history.entries.sort_by_key(|entry| entry.at_ms);
    history.unknown.retain(|id| !reply.read.contains(id));
    history.unknown.extend(reply.pending.iter().cloned());
    history.unread = history.unknown.len();
    history.reading = reply.pending.len();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_a_few_days_are_asked_of_an_account() {
        let day = LONGEST_MS / 3;
        for (from_ms, to_ms, expected) in [(0, day, true), (0, 3 * day, true), (0, 4 * day, false), (9 * day, i64::MAX, true), (0, i64::MAX, false)] {
            assert_eq!(fits(Window { from_ms, to_ms }, 10 * day), expected, "{from_ms}..{to_ms}");
        }
    }

    #[test]
    fn a_reply_replaces_what_the_index_knew() {
        let entry = |id: &str, at_ms, text: &str| Entry { session: id.into(), at_ms, role: "user".into(), text: text.into() };
        let mut history = History {
            entries: vec![entry("read", 1, "a part"), entry("other", 2, "kept")],
            unknown: ["read", "gone"].map(str::to_owned).into(),
            unread: 2,
            ..History::default()
        };
        let row = |id: &str, at_ms, text: &str| Row { id: id.into(), at_ms, role: "user".into(), text: text.into() };
        take(
            &mut history,
            Reply {
                entries: vec![row("read", 3, "second"), row("read", 1, "first"), row("stray", 1, "not claimed as read")],
                read: ["read".to_owned()].into(),
                pending: ["slow".to_owned()].into(),
            },
        );
        assert_eq!(history.entries, [entry("read", 1, "first"), entry("other", 2, "kept"), entry("read", 3, "second")]);
        assert_eq!(history.unknown, ["gone", "slow"].map(str::to_owned).into());
        assert_eq!((history.unread, history.reading), (2, 1));
    }
}
