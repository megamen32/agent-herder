//! Pure warnings for every chat the sweep skips or cannot decide. The sweep answer counts only
//! chats that were settled, so each silent skip must come back here as a `warnings` line.

use super::{ChatRecord, NormalizedMessage};
use crate::adapters::chatgpt::{
    autopilot_commands::{Command, detect_commands},
    autopilot_loop::Phase,
    passive::{ConversationSnapshot, PassiveError},
};
use super::failure_text;
use std::collections::HashSet;

/// Pure: a warning for a discovered chat that was not read, or None when it was read.
/// `chat` None means the account-level listing failed and no chat id is known; `detail` is then the
/// bridge text that explains the failure.
pub fn found_warning(
    profile: &str,
    chat: Option<&str>,
    result: &Result<Option<ConversationSnapshot>, PassiveError>,
    detail: Option<&str>,
) -> Option<String> {
    match (chat, result) {
        (None, Err(error)) => Some(format!(
            "autopilot account {profile}: chat listing failed ({}); no chat was read",
            failure_text::describe(error, detail)
        )),
        (None, _) => None,
        (Some(chat), Ok(None)) => Some(format!("chat {chat}: no open tab; waiting")),
        (Some(chat), Err(PassiveError::Duplicate)) => {
            Some(format!("chat {chat}: more than one open tab; skipped"))
        }
        (Some(_), _) => None,
    }
}

/// Pure: the warning for a sweep of one account that found no chat tab at all.
pub fn sweep_warning(profile: &str, found: usize) -> Option<String> {
    (found == 0).then(|| {
        format!("autopilot account {profile}: no open chatgpt.com/c/ tab in the browser; no chat was read")
    })
}

/// Pure: a first observation (no cursor yet) sets the boundary without starting anything, so a
/// `/autopilot` already in the history is reported here instead of vanishing.
pub fn first_sweep_warning(
    chat: &str,
    cursor: Option<&str>,
    messages: &[NormalizedMessage],
    own_ids: &HashSet<String>,
) -> Option<String> {
    if cursor.is_some() {
        return None;
    }
    let commands = detect_commands(messages, Some(""), own_ids, None).ok()?.1;
    let command = commands.iter().find(|command| matches!(command.command, Command::Start(_)))?;
    Some(format!(
        "chat {chat}: {} is already in the history at the first sweep; not started, send /autopilot again",
        display_command(&command.command)
    ))
}

fn display_command(command: &Command) -> &'static str {
    match command {
        Command::Start(_) => "/autopilot",
        Command::Off => "/autopilot off",
    }
}

/// Pure: the warning for a start that is blocked or a run that is paused, read from the record.
pub fn blocked_warning(chat: &str, record: &ChatRecord) -> Option<String> {
    let queued = record
        .queue
        .iter()
        .find_map(|start| start.blocked_reason.as_deref());
    let paused = record.runtime.run.as_ref().and_then(|run| match &run.state.phase {
        Phase::Paused { reason } => Some(reason.as_str()),
        _ => None,
    });
    match (queued, paused) {
        (Some(reason), _) => Some(format!("chat {chat}: start blocked: {reason}")),
        (None, Some(reason)) => Some(format!("chat {chat}: paused: {reason}")),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::Role;
    use crate::workflows::autopilot::{
        Start,
        tick::{Run, Runtime},
    };

    fn msg(id: &str, role: Role, text: &str) -> NormalizedMessage {
        NormalizedMessage {
            id: id.into(),
            role,
            text: text.into(),
            attachments: Vec::new(),
            create_time: None,
            model: None,
            phase: None,
            completion_status: None,
            end_turn: None,
        }
    }

    fn snapshot() -> ConversationSnapshot {
        ConversationSnapshot { messages: Vec::new(), omitted: Some(false), contiguous_tail_start: None }
    }

    /// The observed tail of a chat that the owner started with `/autopilot`.
    fn observed_tail() -> Vec<NormalizedMessage> {
        vec![
            msg("role", Role::User, "Ты ведёшь рабочий чат"),
            msg("ready", Role::Assistant, "ГОТОВ"),
            msg("cmd", Role::User, "/autopilot"),
            msg("reply", Role::Assistant, "Понял, жду задачу"),
        ]
    }

    #[test]
    fn autopilot_visibility_found_warning_table() {
        let cases: Vec<(Option<&str>, Result<Option<ConversationSnapshot>, PassiveError>, Option<&str>, Option<&str>)> = vec![
            (Some("a"), Ok(Some(snapshot())), None, None),
            (Some("a"), Ok(None), Some("chat a: no open tab; waiting"), None),
            (Some("a"), Err(PassiveError::Duplicate), Some("chat a: more than one open tab; skipped"), None),
            (None, Err(PassiveError::Transport), Some("autopilot account maha: chat listing failed (Transport); no chat was read"), None),
            (
                None,
                Err(PassiveError::Transport),
                Some("autopilot account maha: chat listing failed (Transport: browser_chat_tool_error); no chat was read"),
                Some("browser_chat_tool_error"),
            ),
            (
                None,
                Err(PassiveError::Transport),
                Some("autopilot account maha: chat listing failed (Transport: browser_chat_unreachable: token=<redacted>); no chat was read"),
                Some("browser_chat_unreachable: token=abc"),
            ),
        ];
        for (chat, result, expected, detail) in cases {
            let got = found_warning("maha", chat, &result, detail);
            assert_eq!(got.as_deref(), expected, "chat={chat:?} result={result:?} detail={detail:?}");
        }
    }

    #[test]
    fn autopilot_visibility_empty_sweep_is_reported() {
        assert_eq!(sweep_warning("maha", 0).as_deref(), Some("autopilot account maha: no open chatgpt.com/c/ tab in the browser; no chat was read"));
        assert_eq!(sweep_warning("maha", 3), None);
    }

    #[test]
    fn autopilot_visibility_first_sweep_reports_a_command_left_in_history() {
        let tail = observed_tail();
        let own = HashSet::new();
        // Realistic observation: role prompt, ГОТОВ, /autopilot, reply, and no cursor yet.
        let warning = first_sweep_warning("work", None, &tail, &own).expect("command in history must be visible");
        assert!(warning.contains("/autopilot"), "{warning}");
        assert!(warning.contains("work"), "{warning}");
        // Already observed chats and chats without a command stay silent.
        assert_eq!(first_sweep_warning("work", Some("reply"), &tail, &own), None);
        assert_eq!(first_sweep_warning("work", None, &tail[..2], &own), None);
        // A command the tick itself wrote (own id) is not a user command.
        let own_cmd: HashSet<String> = ["cmd".to_owned()].into();
        assert_eq!(first_sweep_warning("work", None, &tail, &own_cmd), None);
    }

    #[test]
    fn autopilot_visibility_blocked_and_paused_runs_are_reported() {
        let plain = ChatRecord::new("maha", "work");
        assert_eq!(blocked_warning("work", &plain), None);

        let mut queued = ChatRecord::new("maha", "work");
        queued.queue.push(Start {
            command_id: "cmd".into(),
            manual_key: "k".into(),
            hint: None,
            preceding: vec![],
            previous_answer: None,
            blocked_reason: Some("Missing result".into()),
        });
        assert_eq!(blocked_warning("work", &queued).as_deref(), Some("chat work: start blocked: Missing result"));

        let mut paused = ChatRecord::new("maha", "work");
        paused.runtime = Runtime {
            run: Some(Run {
                state: crate::adapters::chatgpt::autopilot_loop::State {
                    phase: crate::adapters::chatgpt::autopilot_loop::Phase::Paused { reason: "needs input".into() },
                    ..crate::adapters::chatgpt::autopilot_loop::State::new("k".into(), 0)
                },
                cursor: "cmd".into(),
                expected_user: None,
                human: vec![],
                goal: None,
                result: String::new(),
                callback: None,
                reservation: crate::workflows::autopilot::roles::Reservation {
                    worker: "w".into(),
                    summarizer: "s".into(),
                    leader: "l".into(),
                },
                progress: None,
            }),
            ..Runtime::default()
        };
        assert_eq!(blocked_warning("work", &paused).as_deref(), Some("chat work: paused: needs input"));
    }
}
