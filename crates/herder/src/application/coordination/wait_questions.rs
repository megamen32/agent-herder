//! The existing mailbox fold is the only source of question/answer waits.
use super::channel::{Channel, Tag, validate_member, visible};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MAX_ROWS: usize = 200;

pub(super) fn project(topic: &str, channel: &Channel, now_ms: i64) -> Vec<Value> {
    let mut replies = BTreeMap::<u64, BTreeSet<&str>>::new();
    for letter in &channel.posts {
        if let Some(seq) = letter.reply_to {
            replies.entry(seq).or_default().insert(letter.from.as_str());
        }
    }
    let mut rows = Vec::new();
    for letter in &channel.posts {
        if letter.tag != Some(Tag::Question) || !visible(letter, now_ms)
            || validate_member(&letter.from).is_err()
            || replies.get(&letter.seq).is_some_and(|senders| senders.iter().any(|from| *from != letter.from)) {
            continue;
        }
        let question: String = letter.text.lines().next().unwrap_or("").trim()
            .chars().filter(|c| !c.is_control()).take(160).collect();
        if question.is_empty() { continue; }
        let to: BTreeSet<_> = letter.to.iter().filter(|name| validate_member(name).is_ok() && *name != &letter.from).take(16).collect();
        let at = letter.at.as_deref().filter(|at| chrono::DateTime::parse_from_rfc3339(at).is_ok());
        rows.push(json!({"topic":topic,"seq":letter.seq,"from":letter.from,"to":to,"at":at,"question":question}));
    }
    newest(&mut rows);
    rows
}

pub(super) fn newest(rows: &mut Vec<Value>) {
    fn time(row: &Value) -> Option<i64> {
        chrono::DateTime::parse_from_rfc3339(row["at"].as_str()?).ok().map(|t| t.timestamp_millis())
    }
    rows.sort_by(|a,b| time(b).cmp(&time(a))
        .then_with(|| a["topic"].as_str().cmp(&b["topic"].as_str()))
        .then_with(|| b["seq"].as_u64().cmp(&a["seq"].as_u64())));
    rows.truncate(MAX_ROWS);
}
