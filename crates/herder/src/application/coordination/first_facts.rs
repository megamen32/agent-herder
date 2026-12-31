//! What herder looks up for the model that tries a question first
//! (`first_answer`): the last items of the session asked, what was said in its
//! chat, and lines of the code. Pure; the lookups are at the edge.

use super::channel::{Channel, GoalState, session::canonical};
use serde_json::Value;
use std::collections::BTreeSet;

const WORDS: usize = 5;
const ITEMS: usize = 4;
const ITEM_CHARS: usize = 1200;
const SAID_CHARS: usize = 900;
const CODE_CHARS: usize = 200;
const CODE_LINES: usize = 60;

/// Lines for the prompt, the most telling first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub items: Vec<String>,
    pub said: Vec<String>,
    pub code: Vec<String>,
}

pub(super) fn short(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect::<String>().replace('\n', "\n  ")
}

/// A name out of the code or a number: it hardly means anything else.
fn telling(word: &str) -> bool {
    let inner_capital = word.chars().zip(word.chars().skip(1)).any(|(a, b)| a.is_lowercase() && b.is_uppercase());
    inner_capital || word.contains(|c: char| "_-./".contains(c) || c.is_ascii_digit())
}

/// The words of a question to look for: names first, then the longest.
pub fn words(question: &str) -> Vec<String> {
    let part = |c: char| !(c.is_alphanumeric() || "_-./".contains(c));
    let mut words: Vec<&str> = question
        .split(part)
        .map(|word| word.trim_matches(|c: char| "_-./".contains(c)))
        .filter(|word| (4..=80).contains(&word.chars().count()))
        .collect();
    words.sort_by_key(|word| (!telling(word), std::cmp::Reverse(word.chars().count())));
    let mut seen = BTreeSet::new();
    words.into_iter().filter(|word| seen.insert(word.to_lowercase())).take(WORDS).map(Into::into).collect()
}

/// Those of them that are worth a search in the code.
pub fn names(words: &[String]) -> Vec<&str> {
    words.iter().map(String::as_str).filter(|word| telling(word)).collect()
}

fn state(state: GoalState) -> &'static str {
    match state {
        GoalState::Active => "in work",
        GoalState::Open => "open",
        GoalState::Blocked => "blocked",
        GoalState::Done => "done",
        GoalState::Cancelled => "cancelled",
    }
}

/// The last items of a member, or of whoever has its session, over all topics.
pub fn items(topics: &[(String, Channel)], member: &str, session: &str) -> Vec<String> {
    let mut found: Vec<(Option<&str>, String)> = Vec::new();
    for (topic, channel) in topics {
        let known = |id: &str| channel.members.get(id).and_then(|known| known.session.as_deref());
        let mine = |id: &str| id == member || known(id).is_some_and(|known| canonical(known) == canonical(session));
        let line = |id: &str, goal: &super::channel::Goal| {
            let note = goal.note.as_deref().map_or(String::new(), |note| format!("\n  Result: {}", short(note, ITEM_CHARS)));
            format!("- {topic}/{id} [{}]: {}{note}", state(goal.state), short(&goal.text, ITEM_CHARS))
        };
        let shared = channel.tasks.values().filter(|task| task.assignee.as_deref().is_some_and(mine));
        found.extend(shared.map(|task| (task.goal.at.as_deref(), line(&task.id, &task.goal))));
        let own = channel.goals.values().filter(|goal| goal.session.as_deref()
            .map_or_else(|| goal.thread.is_none() && mine(&goal.from), |known| canonical(known) == canonical(session)));
        found.extend(own.map(|goal| (goal.at.as_deref(), line(goal.id.as_deref().unwrap_or("own goal"), goal))));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().take(ITEMS).map(|(_, line)| line).collect()
}

/// What `search_transcripts` found in one session, for each word it was asked
/// for: every message once, in the order of the chat.
pub fn said(answers: &[Value]) -> Vec<String> {
    let mut messages: Vec<(u64, &str, &str)> = Vec::new();
    for hit in answers.iter().filter_map(|answer| answer["matches"].as_array()).flatten() {
        for message in std::iter::once(hit).chain(hit["context"].as_array().into_iter().flatten()) {
            if let (Some(number), Some(role), Some(text)) =
                (message["message_no"].as_u64(), message["role"].as_str(), message["snippet"].as_str())
            {
                messages.push((number, role, text));
            }
        }
    }
    messages.sort();
    messages.dedup_by_key(|(number, ..)| *number);
    messages.iter().map(|(_, role, text)| format!("- {role}: {}", short(text.trim(), SAID_CHARS))).collect()
}

/// The lines of `git grep`, without the name of the revision before them.
pub fn code(printed: &str, revision: &str) -> Vec<String> {
    let bare = |line: &str| line.strip_prefix(revision).and_then(|line| line.strip_prefix(':')).unwrap_or(line).to_owned();
    printed.lines().take(CODE_LINES).map(|line| short(&bare(line), CODE_CHARS)).collect()
}

#[cfg(test)]
mod tests {
    use super::super::channel::fold;
    use super::*;
    use serde_json::json;

    #[test]
    fn names_out_of_the_code_come_before_long_words() {
        let words = words("Why does `mailbox_wake` in herder-http ignore FirstAnswer when the timeout is over, mailbox_wake?");
        assert_eq!(words, ["mailbox_wake", "herder-http", "FirstAnswer", "timeout", "ignore"]);
        assert_eq!(names(&words), ["mailbox_wake", "herder-http", "FirstAnswer"]);
        assert_eq!(super::words("a b?"), [""; 0]);
        assert_eq!(super::words("Почему не будит сессию?"), ["Почему", "сессию", "будит"]);
    }

    #[test]
    fn the_last_items_of_the_session_under_any_name() {
        let t = r#"{"type":"join","from":"b","session":"session:1"}
{"type":"task","from":"b","id":"old","text":"first","state":"active","at":"2026-01-01"}
{"type":"task","from":"b","id":"new","text":"second","state":"done","note":"in PR 5","at":"2026-01-03"}"#;
        let other = r#"{"type":"join","from":"alias","session":"session:1"}
{"type":"goal","from":"alias","text":"ship","at":"2026-01-02"}
{"type":"task","from":"c","id":"foreign","text":"x","state":"active","at":"2026-01-04"}"#;
        let topics = [("t".to_owned(), fold(t)), ("u".to_owned(), fold(other))];
        assert_eq!(items(&topics, "b", "session:1"), [
            "- t/new [done]: second\n  Result: in PR 5",
            "- u/legacy:alias [in work]: ship",
            "- t/old [in work]: first",
        ]);
    }

    #[test]
    fn each_message_of_the_chat_comes_once_and_in_order() {
        let hit = |number: u64, around: u64| json!({"message_no":number,"role":"assistant","snippet":format!("m{number}"),
            "context":[{"message_no":around,"role":"user","snippet":format!("m{around}")}]});
        let answers = [json!({"matches":[hit(4, 5), hit(2, 1)]}), json!({"code":"x"}), json!({"matches":[hit(4, 3)]})];
        assert_eq!(said(&answers), ["- user: m1", "- assistant: m2", "- user: m3", "- assistant: m4", "- user: m5"]);
    }

    #[test]
    fn code_lines_lose_the_revision() {
        assert_eq!(code("FETCH_HEAD:a.rs:3:x\nb.rs:4:y", "FETCH_HEAD"), ["a.rs:3:x", "b.rs:4:y"]);
    }
}
