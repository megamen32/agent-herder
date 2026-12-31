//! Pure warnings for every chat the sweep skips or cannot decide. The sweep answer counts only
//! chats that were settled, so each silent skip must come back here as a `warnings` line.

use super::{ChatRecord, NormalizedMessage, live_run::Settled, tick::{Effect, PROGRESS_TIMEOUT_S}};
use crate::adapters::chatgpt::{
    autopilot_commands::{Command, detect_commands},
    autopilot_loop::Phase,
    passive::{ConversationSnapshot, PassiveError},
};
use super::{baseline, failure_text};
use std::collections::HashSet;

/// Pure: one warning per step of a chat that failed, with the reason the edge gave. Without it a message that
/// did not leave is seen nowhere.
pub fn step_warnings(chat: &str, settled: &Settled) -> Vec<String> {
    let Settled::Ran(results) = settled else { return Vec::new() };
    results.iter().filter_map(|result| result.as_ref().err()).map(|error| format!("chat {chat}: {error}")).collect()
}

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
        (None, Err(PassiveError::RateLimited(Some(retry_after_ms)))) => Some(format!(
            "autopilot account {profile}: chat listing not read, retry after {} s (cooldown); no chat was read",
            failure_text::retry_seconds(*retry_after_ms)
        )),
        (Some(chat), Err(PassiveError::RateLimited(Some(retry_after_ms)))) => Some(format!(
            "chat {chat}: not read, retry after {} s (cooldown); not marked failed",
            failure_text::retry_seconds(*retry_after_ms)
        )),
        (None, Err(error)) => Some(format!(
            "autopilot account {profile}: chat listing failed ({}); no chat was read",
            failure_text::describe(error, detail)
        )),
        (None, _) => None,
        (Some(chat), Ok(None)) => Some(format!("chat {chat}: no open tab; waiting")),
        (Some(chat), Err(PassiveError::Duplicate)) => {
            Some(format!("chat {chat}: more than one open tab; skipped"))
        }
        (Some(chat), Err(error)) => Some(format!(
            "chat {chat}: read failed ({}); not settled, retried on the next sweep",
            failure_text::describe(error, detail)
        )),
        (Some(_), _) => None,
    }
}

/// Pure: the warning for a chat whose reading cannot prove the boundary of its settled history, so
/// the tick keeps the chat unsettled and its entry. None when the reading settles the chat.
pub fn incomplete_warning(
    chat: &str,
    reading: &Result<Option<ConversationSnapshot>, PassiveError>,
    cursor: Option<&str>,
    fresh: bool,
    own_ids: &HashSet<String>,
) -> Option<String> {
    let Ok(Some(snapshot)) = reading else { return None };
    (cursor.is_some() && !baseline::complete_read(snapshot, cursor, fresh, own_ids)).then(|| {
        format!("chat {chat}: earlier history is omitted and the chat boundary is not visible; not settled, retried on the next sweep")
    })
}

/// Pure: the warning for a sweep of one account that found no chat tab at all.
pub fn sweep_warning(profile: &str, found: usize) -> Option<String> {
    (found == 0).then(|| {
        format!("autopilot account {profile}: no open chatgpt.com/c/ tab in the browser; no chat was read")
    })
}

/// Pure: the one summarized line for the chats a sweep left for a later tick. None when none waited.
pub fn waiting_warning(profile: &str, waiting: usize) -> Option<String> {
    (waiting > 0).then(|| {
        format!("autopilot account {profile}: {waiting} chats waiting for their turn; one chat is read per minute")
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
    let command = commands.iter().find(|command| !matches!(command.command, Command::Off))?;
    Some(format!(
        "chat {chat}: {} is already in the history at the first sweep; not started, send {} again",
        display_command(&command.command),
        display_command(&command.command)
    ))
}

fn display_command(command: &Command) -> &'static str {
    match command {
        Command::Start(_) => "/autopilot",
        Command::Goal(_) => "/goal",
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

/// Seconds without progress after which a waiting run is named; a shorter wait is normal.
const WAITING_NOTICE_S: u64 = 600;
/// Seconds after a run stop during which the sweep still names the stop.
const LAST_STOP_WINDOW_S: u64 = 24 * 3600;

/// Pure: whether the run waits for an autopilot ask: an ask intent with no receipt yet.
pub fn ask_open(record: &ChatRecord) -> bool {
    record.runtime.pending.iter().any(|intent| {
        intent.receipt.is_none()
            && matches!(intent.effect, Effect::AskSummarizer { .. } | Effect::AskLeader { .. })
    })
}

/// Pure: the warning for a run that makes no progress for a while, so the owner sees the wait and
/// the timeout that stops it. None for a normal short wait, for a pause (`blocked_warning` names
/// it), and when no run is active.
pub fn phase_warning(chat: &str, record: &ChatRecord, now_s: u64, ask_open: bool) -> Option<String> {
    let run = record.runtime.run.as_ref()?;
    let idle_s = now_s.saturating_sub(run.state.last_progress_at);
    let idle = idle_s / 60;
    let tail = format!("the run stops after {} min without progress", PROGRESS_TIMEOUT_S / 60);
    match &run.state.phase {
        Phase::Reviewing { .. } if ask_open => Some(format!(
            "chat {chat}: waiting for the summarizer or leader answer (autopilot-ask open), {idle} min since last progress; {tail}"
        )),
        Phase::Reviewing { .. } => Some(format!(
            "chat {chat}: reviewing the result, no ask open, {idle} min since last progress; {tail}"
        )),
        Phase::Waiting if super::text_runs::waiting_on_checks(record, now_s) => None,
        Phase::Waiting if idle_s >= WAITING_NOTICE_S => Some(format!(
            "chat {chat}: waiting for the assistant's reply, {idle} min since last progress; {tail}"
        )),
        Phase::Waiting | Phase::Paused { .. } | Phase::Stopped { .. } => None,
    }
}

/// Pure: the warning for the stop of the last run, shown for a day after the stop. None when the
/// record has no stop or the window has passed.
pub fn last_stop_warning(chat: &str, record: &ChatRecord, now_s: u64) -> Option<String> {
    let stop = record.last_stop.as_ref()?;
    let since_s = now_s.saturating_sub(stop.at);
    (since_s < LAST_STOP_WINDOW_S)
        .then(|| format!("chat {chat}: last run stopped {} min ago: {}", since_s / 60, stop.reason))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::Role;

    #[test]
    fn step_warnings_table() {
        let cases = [
            (Settled::Ran(vec![Ok(()), Err("not sent: busy".into())]), vec!["chat c: not sent: busy"]),
            (Settled::Ran(vec![Ok(())]), vec![]),
            (Settled::Conflict, vec![]),
            (Settled::Disabled, vec![]),
        ];
        for (settled, expected) in cases {
            assert_eq!(step_warnings("c", &settled), expected, "{settled:?}");
        }
    }

    #[test]
    fn autopilot_visibility_waiting_chats_are_one_summarized_line() {
        assert_eq!(waiting_warning("maha", 0), None);
        assert_eq!(
            waiting_warning("maha", 5).as_deref(),
            Some("autopilot account maha: 5 chats waiting for their turn; one chat is read per minute")
        );
    }
    use crate::workflows::autopilot::{
        LastStop, Start,
        tick::{Effect, Intent, Run, Runtime},
    };

    fn msg(id: &str, role: Role, text: &str) -> NormalizedMessage {
        NormalizedMessage { question: None,
            id: id.into(),
            role,
            text: text.into(),
            attachments: Vec::new(),
            create_time: None,
            model: None,
            phase: None,
            completion_status: None,
            end_turn: None, tools: None, effort: None,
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
            // An owner cooldown is named with its retry, never as a failed read.
            (None, Err(PassiveError::RateLimited(Some(240_000))), Some("autopilot account maha: chat listing not read, retry after 240 s (cooldown); no chat was read"), None),
            (Some("a"), Err(PassiveError::RateLimited(Some(240_000))), Some("chat a: not read, retry after 240 s (cooldown); not marked failed"), None),
            (Some("a"), Err(PassiveError::RateLimited(None)), Some("chat a: read failed (RateLimited); not settled, retried on the next sweep"), None),
        ];
        for (chat, result, expected, detail) in cases {
            let got = found_warning("maha", chat, &result, detail);
            assert_eq!(got.as_deref(), expected, "chat={chat:?} result={result:?} detail={detail:?}");
        }
    }

    #[test]
    fn autopilot_visibility_failed_read_of_a_found_chat_is_reported() {
        let cases: Vec<(Result<Option<ConversationSnapshot>, PassiveError>, Option<&str>, Option<&str>)> = vec![
            (Err(PassiveError::Transport), None, Some("chat a: read failed (Transport); not settled, retried on the next sweep")),
            (
                Err(PassiveError::RateLimited(None)),
                Some("browser_chat_unreachable: token=abc"),
                Some("chat a: read failed (RateLimited: browser_chat_unreachable: token=<redacted>); not settled, retried on the next sweep"),
            ),
        ];
        for (result, detail, expected) in cases {
            assert_eq!(found_warning("maha", Some("a"), &result, detail).as_deref(), expected, "{result:?}");
        }
    }

    #[test]
    fn autopilot_visibility_incomplete_boundary_is_reported() {
        let own = HashSet::new();
        let read = |omitted: Option<bool>, messages: Vec<NormalizedMessage>| {
            Ok(Some(ConversationSnapshot { messages, omitted, contiguous_tail_start: None }))
        };
        let plain = || vec![msg("old", Role::User, "plain text")];
        let command = || vec![msg("cmd", Role::User, "/autopilot task")];
        let cases: Vec<(Result<Option<ConversationSnapshot>, PassiveError>, Option<&str>, bool)> = vec![
            (read(Some(true), plain()), Some(""), true),
            (read(Some(true), command()), Some(""), false),
            (read(None, plain()), Some(""), false),
            (read(Some(true), plain()), None, false),
            (read(Some(true), plain()), Some("old"), true),
            (Err(PassiveError::Transport), Some(""), false),
            (Ok(None), Some(""), false),
        ];
        for (reading, cursor, warns) in cases {
            let got = incomplete_warning("a", &reading, cursor, true, &own);
            assert_eq!(got.is_some(), warns, "reading={reading:?} cursor={cursor:?} got={got:?}");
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
            goal: None,
            preceding: vec![],
            previous_answer: None,
            blocked_reason: Some("Missing result".into()),
            moves: 0,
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
                progress: None, declared: None, command_ms: None, facts: None,
            }),
            ..Runtime::default()
        };
        assert_eq!(blocked_warning("work", &paused).as_deref(), Some("chat work: paused: needs input"));
    }

    fn run_in(phase: Phase, last_progress_at: u64, pending: Vec<Intent>) -> ChatRecord {
        let mut record = ChatRecord::new("maha", "work");
        let mut state = crate::adapters::chatgpt::autopilot_loop::State::new("k".into(), last_progress_at);
        state.phase = phase;
        record.runtime = Runtime {
            run: Some(Run {
                state,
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
                progress: None, declared: None, command_ms: None, facts: None,
            }),
            pending,
            ..Runtime::default()
        };
        record
    }

    fn intent(effect: Effect, receipt: Option<&str>) -> Intent {
        Intent { key: "key".into(), effect, receipt: receipt.map(str::to_owned), attempts: 0, handed: None }
    }

    #[test]
    fn autopilot_visibility_ask_open_table() {
        let summarizer = || Effect::AskSummarizer { session: "s".into(), result_id: "r".into(), prompt: "p".into() };
        let leader = || Effect::AskLeader { session: "l".into(), result_id: "r".into(), prompt: "p".into() };
        let cases: Vec<(Vec<Intent>, bool)> = vec![
            (vec![], false),
            (vec![intent(summarizer(), None)], true),
            (vec![intent(leader(), None)], true),
            // An answered ask is no longer open: its receipt is being processed.
            (vec![intent(summarizer(), Some("answer"))], false),
            (vec![intent(Effect::NotifyPaused("x".into()), None)], false),
            (vec![intent(Effect::Backoff { until: 1 }, None), intent(leader(), Some("ok"))], false),
        ];
        for (pending, expected) in cases {
            let record = run_in(Phase::Waiting, 0, pending.clone());
            assert_eq!(ask_open(&record), expected, "{pending:?}");
        }
        assert!(!ask_open(&ChatRecord::new("maha", "work")));
    }

    #[test]
    fn autopilot_visibility_phase_warning_table() {
        let minute = 60;
        let reviewing = || Phase::Reviewing { result_id: "r".into() };
        let tail = "stops after 30 min without progress";
        let cases: Vec<(Phase, bool, u64, Option<String>)> = vec![
            // A normal short wait is not a warning; a long silent wait is named.
            (Phase::Waiting, false, 5 * minute, None),
            (
                Phase::Waiting,
                false,
                15 * minute,
                Some(format!("chat work: waiting for the assistant's reply, 15 min since last progress; the run {tail}")),
            ),
            (
                reviewing(),
                true,
                20 * minute,
                Some(format!("chat work: waiting for the summarizer or leader answer (autopilot-ask open), 20 min since last progress; the run {tail}")),
            ),
            (
                reviewing(),
                false,
                20 * minute,
                Some(format!("chat work: reviewing the result, no ask open, 20 min since last progress; the run {tail}")),
            ),
            // A pause already has its own line in `blocked_warning`; a stopped run has none.
            (Phase::Paused { reason: "needs input".into() }, false, 20 * minute, None),
            (Phase::Stopped { reason: "done".into() }, false, 20 * minute, None),
        ];
        for (phase, ask, now_s, expected) in cases {
            let record = run_in(phase.clone(), 0, vec![]);
            assert_eq!(phase_warning("work", &record, now_s, ask).as_deref(), expected.as_deref(), "{phase:?} ask={ask} now={now_s}");
        }
        assert_eq!(phase_warning("work", &ChatRecord::new("maha", "work"), 20 * minute, true), None);
    }

    #[test]
    fn autopilot_visibility_last_stop_warning_table() {
        let stop = |at: u64| LastStop { reason: "progress timed out".into(), at, task: None };
        let day = 24 * 3600;
        let cases: Vec<(Option<LastStop>, u64, Option<&str>)> = vec![
            (None, 100, None),
            (Some(stop(0)), 0, Some("chat work: last run stopped 0 min ago: progress timed out")),
            (Some(stop(1_000)), 1_000 + 90 * 60, Some("chat work: last run stopped 90 min ago: progress timed out")),
            (Some(stop(0)), day - 1, Some("chat work: last run stopped 1439 min ago: progress timed out")),
            // The warning lasts 24 h after the stop and then goes away.
            (Some(stop(0)), day, None),
        ];
        for (last_stop, now_s, expected) in cases {
            let mut record = ChatRecord::new("maha", "work");
            record.last_stop = last_stop.clone();
            assert_eq!(last_stop_warning("work", &record, now_s).as_deref(), expected, "{last_stop:?} now={now_s}");
        }
    }
}
