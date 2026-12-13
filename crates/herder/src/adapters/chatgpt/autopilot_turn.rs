use super::{NormalizedMessage, Role};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status<'a> {
    Running,
    Ended,
    Failed(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    Waiting,
    Completed {
        assistant_id: String,
        text_fingerprint: String,
    },
    Failed(String),
    TimedOut,
}

pub fn fingerprint(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// For the first review, `messages` must end before the autopilot command.
pub fn classify_turn(
    messages: &[NormalizedMessage],
    status: Status<'_>,
    expected_user: Option<&str>,
    now: Duration,
    last_progress_at: Duration,
    timeout: Duration,
) -> Turn {
    if let Status::Failed(reason) = status {
        return Turn::Failed(reason.into());
    }
    if now.saturating_sub(last_progress_at) >= timeout {
        return Turn::TimedOut;
    }
    let candidates = if let Some(expected) = expected_user {
        let Some(index) = messages
            .iter()
            .position(|m| m.role == Role::User && m.id == expected)
        else {
            return Turn::Waiting;
        };
        let tail = &messages[index + 1..];
        if tail.iter().any(|m| m.role == Role::User) {
            return Turn::Failed("another user message followed the expected input".into());
        }
        tail
    } else {
        messages
    };
    if status == Status::Running {
        return Turn::Waiting;
    }
    let answer = if expected_user.is_none() {
        super::autopilot_commands::latest_result(candidates)
    } else {
        candidates.iter().rev().find(|m| m.role == Role::Assistant).cloned()
    };
    match answer.as_ref() {
        Some(m)
            if matches!(
                m.completion_status.as_deref(),
                Some("finished_error" | "error" | "failed")
            ) =>
        {
            Turn::Failed("assistant response failed".into())
        }
        Some(m)
            if m.completion_status.as_deref() == Some("finished_successfully")
                && m.end_turn == Some(true)
                && !m.id.is_empty()
                && (expected_user.is_none()
                    || !messages[..messages.len() - candidates.len()]
                        .iter()
                        .any(|old| old.role == Role::Assistant && old.id == m.id)) =>
        {
            Turn::Completed {
                assistant_id: m.id.clone(),
                text_fingerprint: fingerprint(&m.text),
            }
        }
        _ => Turn::Waiting,
    }
}

#[cfg(test)]
mod tests;
