//! The model picker level a work chat goes on with: the settings win, then the level the person's own turn ran on.
use super::{ChatRecord, live::Voice};
use crate::adapters::chatgpt::{Role, autopilot_commands::turn_model, passive::{ConversationSnapshot, snapshot_complete}};
use serde::{Deserialize, Serialize};

/// The level of a person's turn, kept in the record: a read holds the last 180 messages, and a long run pushes the turn out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatLevel {
    pub run_key: String,
    /// The person's turns of the run so far (`Run::human`). Their next turn may choose another level.
    pub turns: usize,
    pub label: String,
}

/// Pure: how the messages to this chat go out, given what the page shows now.
pub fn chat_voice<'a>(settings: Voice<'a>, record: &'a ChatRecord, page: Option<&ConversationSnapshot>) -> Voice<'a> {
    let seen = page.and_then(|page| human_model(record, page));
    Voice { model: settings.model.or(seen).or_else(|| remembered(record)), seen, ..settings }
}

fn remembered(record: &ChatRecord) -> Option<&str> {
    let run = record.runtime.run.as_ref()?;
    record.runtime.level.as_ref()
        .filter(|level| level.run_key == run.state.run_key && level.turns == run.human.len())
        .map(|level| level.label.as_str())
}

/// Pure: the record that remembers `seen` as the level of the person's latest turn.
pub fn remember(mut record: ChatRecord, seen: Option<&str>) -> ChatRecord {
    if let (Some(label), Some(run)) = (seen, &record.runtime.run) {
        record.runtime.level = Some(ChatLevel { run_key: run.state.run_key.clone(), turns: run.human.len(), label: label.to_owned() });
    }
    record
}

fn human_model(record: &ChatRecord, page: &ConversationSnapshot) -> Option<&'static str> {
    let command = &record.active.as_ref()?.start.command_id;
    let run = record.runtime.run.as_ref()?;
    let messages = &page.messages;
    if command.is_empty() || !snapshot_complete(page.omitted, page.contiguous_tail_start.as_deref(), Some(command), messages) {
        return None;
    }
    let start = messages.iter().position(|m| &m.id == command)?;
    // Only trust the suffix when every non-herder user turn is accounted for by
    // the run. An unconfirmed send, a queued command or a gap leaves it ambiguous.
    let mut people = messages.iter().enumerate().skip(start)
        .filter(|(_, m)| m.role == Role::User && !record.runtime.own_ids.contains(&m.id));
    let first = people.next()?;
    if first.0 != start {
        return None;
    }
    let (index, user) = match run.human.len() {
        0 => first,
        count => people.nth(count - 1)?,
    };
    if people.next().is_some() {
        return None;
    }
    let rest = &messages[index + 1..];
    let end = rest.iter().position(|m| m.role == Role::User).unwrap_or(rest.len());
    turn_model(user, &rest[..end])
}
