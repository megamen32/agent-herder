//! The hours of a web account's sessions, asked of the account itself.
use super::dated::Source;
use herder::search::history::{Entry, History, Window};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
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
    #[serde(default)]
    next: BTreeMap<String, u64>,
}

/// What the account has said so far.
#[derive(Default)]
struct Told {
    /// Whether it answered at all.
    heard: bool,
    rows: Vec<Row>,
    read: BTreeSet<String>,
    left: BTreeSet<String>,
    after: BTreeMap<String, u64>,
}

/// Pure: one more answer, or none, and whether to ask again.
fn heard(mut told: Told, reply: Option<Reply>, elapsed: Duration) -> (Told, bool) {
    let Some(reply) = reply else { return (told, false) };
    let news = !reply.read.is_empty() || !reply.next.is_empty();
    told.heard = true;
    told.rows.extend(reply.entries);
    told.left = reply.pending;
    told.read.extend(reply.read);
    told.after.extend(reply.next);
    let again = news && !told.left.is_empty() && elapsed < ROUNDS;
    (told, again)
}

/// Pure: puts what was told in place of what the index knows of these sessions. One that could have
/// worked then and was not read to the end stays unknown, whatever the index holds of it.
fn settle(history: &mut History, alive: &BTreeSet<String>, told: Told) -> Source {
    if !told.heard {
        return Source::Index;
    }
    history.entries.retain(|entry| !told.read.contains(&entry.session) && !told.after.contains_key(&entry.session));
    history.entries.extend(told.rows.into_iter().map(|row| Entry { session: row.id, at_ms: row.at_ms, role: row.role, text: row.text }));
    history.entries.sort_by_key(|entry| entry.at_ms);
    history.unknown.extend(alive.iter().cloned());
    history.unknown.retain(|id| !told.read.contains(id));
    history.unread = history.unknown.len();
    history.reading = told.left.len();
    Source::Account
}

/// Asks the account about the `alive` sessions. An adapter that cannot tell leaves the answer to the
/// index.
pub(super) fn read<E>(
    history: &mut History,
    alive: &BTreeSet<String>,
    window: Window,
    started: Instant,
    native: &impl Fn(&str, Value) -> Result<Value, E>,
) -> Source {
    let mut told = Told { left: alive.clone(), ..Told::default() };
    let mut again = !alive.is_empty() && started.elapsed() < ROUNDS;
    while again {
        let ask = json!({"options":{"ids":told.left,"fromMs":window.from_ms,"toMs":window.to_ms,"after":told.after}});
        let reply = native("listHistory", ask).ok().and_then(|reply| serde_json::from_value(reply).ok());
        (told, again) = heard(told, reply, started.elapsed());
    }
    settle(history, alive, told)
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

    fn names(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn row(id: &str, at_ms: i64, text: &str) -> Row {
        Row { id: id.into(), at_ms, role: "user".into(), text: text.into() }
    }

    #[test]
    fn table_an_account_is_asked_again_while_it_has_news_and_there_is_time() {
        let reply = |read: &[&str], pending: &[&str], next: &[(&str, u64)]| {
            Some(Reply { entries: vec![], read: names(read), pending: names(pending), next: next.iter().map(|(id, n)| ((*id).to_owned(), *n)).collect() })
        };
        for (reply, elapsed, expected) in [
            (reply(&["a"], &["b"], &[]), Duration::ZERO, true),
            (reply(&[], &["b"], &[("b", 5)]), Duration::ZERO, true),
            (reply(&["a"], &["b"], &[]), ROUNDS, false),
            (reply(&["a", "b"], &[], &[]), Duration::ZERO, false),
            (reply(&[], &["a", "b"], &[]), Duration::ZERO, false),
            (None, Duration::ZERO, false),
        ] {
            assert_eq!(heard(Told::default(), reply, elapsed).1, expected);
        }
    }

    #[test]
    fn what_was_told_replaces_what_the_index_knew() {
        let entry = |id: &str, at_ms, text: &str| Entry { session: id.into(), at_ms, role: "user".into(), text: text.into() };
        let known = || History {
            entries: vec![entry("read", 1, "a part"), entry("refused", 2, "a part too")],
            unknown: names(&["read", "gone"]),
            unread: 2,
            ..History::default()
        };
        let alive = names(&["read", "slow", "refused"]);
        let mut history = known();
        let told = Told { heard: true, rows: vec![row("read", 3, "second"), row("read", 1, "first")], read: names(&["read"]), left: names(&["slow"]), ..Told::default() };
        assert_eq!(settle(&mut history, &alive, told), Source::Account);
        assert_eq!(history.entries, [entry("read", 1, "first"), entry("refused", 2, "a part too"), entry("read", 3, "second")]);
        assert_eq!(history.unknown, names(&["gone", "slow", "refused"]), "the account could not read one that the index has a part of");
        assert_eq!((history.unread, history.reading), (3, 1));

        let mut history = known();
        assert_eq!(settle(&mut history, &alive, Told::default()), Source::Index);
        assert_eq!(history, known());
    }
}
