//! Present a written-command exchange to discovery and review as one user message and one answer.
use super::{NormalizedMessage, Role, Start};
use crate::adapters::chatgpt::passive::ConversationSnapshot;
use crate::application::text_commands::{ask, output, turn::{self, Author, Message, Next}};
use std::borrow::Cow;

pub(super) fn opening(start: &Start) -> Option<&str> {
    start.preceding.iter().find(|m| m.id == start.command_id).map(|m| m.text.as_str())
}

pub(super) fn task(text: &str) -> &str {
    let Some(request) = ask::asked(text) else { return text };
    request.task.strip_prefix(&ask::instruction(&request.target))
        .and_then(|rest| rest.strip_prefix("\n\nThe task:\n")).unwrap_or(request.task)
}

pub(super) fn followup(opening: Option<&str>, body: &str) -> String {
    match opening.and_then(ask::asked) {
        Some(request) => format!("@run {}:{}\n{body}", request.target.host, request.target.folder),
        None => body.to_owned(),
    }
}

fn internal(m: &NormalizedMessage) -> bool {
    m.role == Role::User && (output::is_output(&m.text) || output::is_reminder(&m.text))
}

pub(super) fn with_ask(snapshot: &ConversationSnapshot, ask: Option<&NormalizedMessage>) -> Cow<'_, ConversationSnapshot> {
    let Some(ask) = ask else { return Cow::Borrowed(snapshot) };
    let first_user = snapshot.messages.iter().find(|message| message.role == Role::User);
    if snapshot.messages.iter().any(|message| message.id == ask.id) || first_user.is_none_or(|message| !internal(message)) { return Cow::Borrowed(snapshot) }
    let mut messages = Vec::with_capacity(snapshot.messages.len() + 1);
    messages.push(ask.clone());
    messages.extend(snapshot.messages.iter().cloned());
    let contiguous_tail_start = snapshot.contiguous_tail_start.as_ref().and_then(|id| {
        (snapshot.messages.first().is_some_and(|message| &message.id == id)).then(|| ask.id.clone()).or_else(|| Some(id.clone()))
    });
    Cow::Owned(ConversationSnapshot { messages, contiguous_tail_start, omitted: snapshot.omitted })
}

pub(super) fn latest_ask(snapshot: &ConversationSnapshot) -> Option<NormalizedMessage> {
    snapshot.messages.iter().rev().find(|message| message.role == Role::User && ask::asked(&message.text).is_some()).cloned()
}

/// Activity inside the expected exchange resets the timeout without registering a result.
pub(super) fn note_progress(run: Option<&mut super::tick::Run>, raw: &ConversationSnapshot, visible: &ConversationSnapshot, at: u64) {
    let (Some(run), Some(request), Some(last)) = (run, visible.messages.last(), raw.messages.last()) else { return };
    if run.expected_user.as_deref() != Some(request.id.as_str()) || request.id == last.id
        || ask::asked(&request.text).is_none() { return; }
    let progress = (last.id.clone(), last.text.clone());
    if run.progress.as_ref() != Some(&progress) {
        run.progress = Some(progress);
        run.state.last_progress_at = at;
    }
}

/// Leave both cursors on the request until End. A later read must still reach it to count rounds.
pub(super) fn view(snapshot: &ConversationSnapshot) -> Cow<'_, ConversationSnapshot> {
    let rows = &snapshot.messages;
    if !rows.iter().any(|m| internal(m) || (m.role == Role::User && ask::asked(&m.text).is_some())) {
        return Cow::Borrowed(snapshot);
    }
    let mut messages = Vec::new();
    let mut rest = rows.as_slice();
    while let Some(first) = rest.first() {
        let end = rest[1..].iter().position(|m| m.role == Role::User && !internal(m))
            .map_or(rest.len(), |i| i + 1);
        let group = &rest[..end];
        rest = &rest[end..];
        let exchange: Vec<_> = group.iter().map(|m| Message {
            id: &m.id, text: &m.text,
            author: if m.role == Role::User { Author::User } else { Author::Assistant },
            finished: m.end_turn == Some(true) && m.completion_status.as_deref() == Some("finished_successfully"),
        }).collect();
        match turn::next(&exchange, None) {
            Next::Off => messages.extend(group.iter().filter(|m| !internal(m)).cloned()),
            Next::Incomplete => (),
            Next::End => messages.extend([first.clone(), group[end - 1].clone()]),
            Next::Wait | Next::Run { .. } | Next::Remind => messages.push(first.clone()),
        }
    }
    let contiguous_tail_start = snapshot.contiguous_tail_start.as_ref().and_then(|id| {
        let index = rows.iter().position(|m| &m.id == id)?;
        messages.iter().find(|m| rows[index..].iter().any(|row| row.id == m.id)).map(|m| m.id.clone())
    });
    Cow::Owned(ConversationSnapshot { messages, contiguous_tail_start, omitted: snapshot.omitted })
}
