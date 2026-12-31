//! Present a written-command exchange to discovery and review as one user message and one answer.
use super::{NormalizedMessage, Role, Start};
use crate::adapters::chatgpt::passive::ConversationSnapshot;
use crate::application::text_commands::{ask, checks, output, turn::{self, Author, Message, Next}};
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

/// The `@run` message a chat works on, kept because a reloaded page may hold only its last messages.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct KeptAsk {
    pub message: NormalizedMessage,
    /// The message before it. A page that shows that one, but not the ask, is an old copy from before the ask.
    pub before: Option<String>,
    /// The finished wait answer and when autopilot first saw it, even if a later read is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_wait: Option<(String, u64)>,
}

/// Pure: the ask to keep after a read: the latest one of the page, else the one kept so far. A page that ends before the
/// kept ask is an old copy: its asks are older.
pub(super) fn kept(snapshot: &ConversationSnapshot, old: Option<KeptAsk>) -> Option<KeptAsk> {
    let rows = &snapshot.messages;
    let Some(at) = rows.iter().rposition(|m| m.role == Role::User && ask::asked(&m.text).is_some()) else { return old };
    let older = old.as_ref().and_then(|old| old.before.as_ref()).and_then(|id| rows.iter().position(|m| &m.id == id));
    if older.is_some_and(|before| at <= before) { return old; }
    let before = at.checked_sub(1).map(|i| rows[i].id.clone());
    let same_ask = old.filter(|old| old.message.id == rows[at].id);
    let before = before.or_else(|| same_ask.as_ref().and_then(|old| old.before.clone()));
    let check_wait = same_ask.and_then(|old| old.check_wait);
    Some(KeptAsk { message: rows[at].clone(), before, check_wait })
}

/// Pure: a delivered correction is the new ask, also when the page already lost it.
pub(super) fn corrected(old: Option<KeptAsk>, text: &str, id: &str, cursor: &str) -> Option<KeptAsk> {
    let old = old?;
    if old.message.id == id || id.trim().is_empty() || ask::asked(text).is_none() { return Some(old); }
    let message = NormalizedMessage { id: id.into(), text: text.into(), ..old.message };
    Some(KeptAsk { message, before: Some(cursor.into()), check_wait: None })
}

/// Pure: the page with the kept ask put back in front, when the page starts later than the ask.
pub(super) fn with_ask<'a>(snapshot: &'a ConversationSnapshot, kept: Option<&KeptAsk>) -> Cow<'a, ConversationSnapshot> {
    let rows = &snapshot.messages;
    let Some(KeptAsk { message, before, .. }) = kept else { return Cow::Borrowed(snapshot) };
    let started_later = rows.iter().find(|m| m.role == Role::User).is_some_and(internal)
        && !rows.iter().any(|m| m.id == message.id || Some(&m.id) == before.as_ref());
    if !started_later { return Cow::Borrowed(snapshot); }
    let whole = snapshot.contiguous_tail_start.is_some() && snapshot.contiguous_tail_start.as_ref() == rows.first().map(|m| &m.id);
    Cow::Owned(ConversationSnapshot {
        messages: std::iter::once(message).chain(rows).cloned().collect(),
        contiguous_tail_start: if whole { Some(message.id.clone()) } else { snapshot.contiguous_tail_start.clone() },
        omitted: snapshot.omitted,
    })
}

/// Keeps the ask of this read and shows the page with it. Where the page lost the ask, a place right before the ask is
/// lost too: the chat goes on from the ask.
pub(super) fn restore<'a>(chat: &mut super::ChatRecord, snapshot: &'a ConversationSnapshot) -> Cow<'a, ConversationSnapshot> {
    chat.ask = kept(snapshot, chat.ask.take());
    let shown = with_ask(snapshot, chat.ask.as_ref());
    if let (Cow::Owned(_), Some(KeptAsk { message, before: Some(before), .. })) = (&shown, &chat.ask) {
        let run = chat.runtime.run.as_mut().map(|run| &mut run.cursor);
        for cursor in chat.cursor.as_mut().into_iter().chain(run).filter(|cursor| *cursor == before) {
            cursor.clone_from(&message.id);
        }
    }
    shown
}

/// Activity inside the expected exchange resets the timeout without registering a result.
pub(super) fn note_progress(chat: &mut super::ChatRecord, raw: &ConversationSnapshot, visible: &ConversationSnapshot, at: u64) {
    let (Some(run), Some(ask), Some(last)) = (chat.runtime.run.as_mut(), chat.ask.as_mut(), raw.messages.last()) else { return };
    let expected = run.expected_user.as_deref();
    if expected != Some(ask.message.id.as_str()) { return; }
    if visible.messages.last().map(|m| m.id.as_str()) != expected {
        // The output and final answer have moved this exchange on.
        if visible.messages.iter().any(|m| m.id == ask.message.id) && ask.check_wait.take().is_some() {
            run.state.last_progress_at = at;
        }
        return;
    }
    if ask.message.id == last.id { return; }
    let waiting_checks = last.role == Role::Assistant && finished(last) && checks::request(&last.text).is_some();
    let within_wait = if waiting_checks {
        if ask.check_wait.as_ref().is_none_or(|(id, _)| id != &last.id) {
            ask.check_wait = Some((last.id.clone(), at));
        }
        ask.check_wait.as_ref().is_some_and(|(_, since)| at.saturating_sub(*since) < checks::LIMIT_S)
    } else {
        ask.check_wait = None;
        false
    };
    let progress = (last.id.clone(), last.text.clone());
    if within_wait || run.progress.as_ref() != Some(&progress) {
        run.progress = Some(progress);
        run.state.last_progress_at = at;
    }
}

/// A missing chat read does not count as a stall during a previously observed wait.
pub(super) fn waiting_on_checks(chat: &super::ChatRecord, at: u64) -> bool {
    let (Some(run), Some(ask)) = (&chat.runtime.run, &chat.ask) else { return false };
    run.expected_user.as_deref() == Some(ask.message.id.as_str()) &&
        ask.check_wait.as_ref().is_some_and(|(_, since)| at.saturating_sub(*since) < checks::LIMIT_S)
}

fn finished(message: &NormalizedMessage) -> bool {
    message.end_turn == Some(true) && message.completion_status.as_deref() == Some("finished_successfully")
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
            finished: finished(m),
        }).collect();
        match turn::next(&exchange, None) {
            Next::Off => messages.extend(group.iter().filter(|m| !internal(m)).cloned()),
            Next::Incomplete => (),
            Next::End => messages.extend([first.clone(), group[end - 1].clone()]),
            Next::Wait | Next::Run { .. } | Next::Checks { .. } | Next::Remind => messages.push(first.clone()),
        }
    }
    let contiguous_tail_start = snapshot.contiguous_tail_start.as_ref().and_then(|id| {
        let index = rows.iter().position(|m| &m.id == id)?;
        messages.iter().find(|m| rows[index..].iter().any(|row| row.id == m.id)).map(|m| m.id.clone())
    });
    Cow::Owned(ConversationSnapshot { messages, contiguous_tail_start, omitted: snapshot.omitted })
}
