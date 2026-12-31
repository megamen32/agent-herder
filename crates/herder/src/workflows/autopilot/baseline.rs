//! Per-profile sweep baseline. The first completed sweep of an account records the chats it saw.
//! A baseline chat that already has a cursor keeps the first-observation exemption of its old history.
//! A baseline chat still waiting for its first read, and a chat first seen later, are new: their
//! history is read from the start, except messages known to predate the baseline. Every decision
//! here is pure; `WorkflowBaseline` is the only I/O.
use super::{ChatRecord, NormalizedMessage};
use crate::adapters::chatgpt::autopilot_commands::detect_commands;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::workflows::WorkflowRepository;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;

const WRITER_A: &str = "autopilot-baseline-a";
const WRITER_B: &str = "autopilot-baseline-b";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    pub at_ms: u64,
    pub chats: Vec<String>,
}

/// Pure: the chats of one account's sweep, or None when the account listing failed.
pub fn listed_chats(chats: &[Option<String>]) -> Option<Vec<String>> {
    chats.iter().all(Option::is_some).then(|| chats.iter().flatten().cloned().collect())
}

/// Pure: the baseline a completed sweep creates. Only the first listed sweep creates one.
pub fn first_sweep(stored: Option<&Baseline>, now_ms: u64, listed: Option<&[String]>) -> Option<Baseline> {
    match (stored, listed) {
        (None, Some(chats)) => Some(Baseline { at_ms: now_ms, chats: chats.to_vec() }),
        _ => None,
    }
}

/// Pure: the cursor just before the first message that is not known to predate `at_ms`, or "" when
/// the first message is not old. A message without a time is not known to be old.
pub fn boundary_before(messages: &[NormalizedMessage], at_ms: u64) -> String {
    let at_seconds = at_ms as f64 / 1000.0;
    let first_new = messages
        .iter()
        .position(|message| message.create_time.is_none_or(|time| time >= at_seconds))
        .unwrap_or(messages.len());
    first_new.checked_sub(1).map(|index| messages[index].id.clone()).unwrap_or_default()
}

/// Pure: whether a stored cursor is an established boundary. The empty cursor is the saved entry of a
/// chat still waiting for its first complete read, so it is not established.
pub(super) fn established(cursor: Option<&str>) -> bool {
    cursor.is_some_and(|cursor| !cursor.is_empty())
}

/// Pure: the entry cursor of a chat. None for a chat in the baseline that already has an established
/// cursor (its history stays exempt) and for a reading without messages. Otherwise the boundary of its
/// history that predates the baseline: a baseline chat with no established cursor yet (none, or the
/// empty one of a truncated first read) is still waiting for its first read, so its messages after
/// the baseline are new.
pub fn entry_for(
    baseline: Option<&Baseline>,
    chat: &str,
    cursor: Option<&str>,
    reading: &Result<Option<ConversationSnapshot>, PassiveError>,
) -> Option<String> {
    let (baseline, Ok(Some(snapshot))) = (baseline?, reading) else { return None };
    if established(cursor) && baseline.chats.iter().any(|known| known == chat) {
        return None;
    }
    Some(boundary_before(&snapshot.messages, baseline.at_ms))
}

/// Pure: whether a reading holds every message the boundary needs. `fresh` marks a chat first seen
/// after the baseline (its entry cursor is ""), and so does a stored empty cursor: both fail open, so
/// a reading without `omitted` is complete, and a reading that omits history is complete when an
/// `/autopilot` command is in its window. Other chats keep the strict rule of `snapshot_complete`.
pub fn complete_read(
    snapshot: &ConversationSnapshot,
    cursor: Option<&str>,
    fresh: bool,
    own_ids: &HashSet<String>,
) -> bool {
    match cursor {
        None => false,
        Some(_) if fresh || cursor == Some("") => snapshot.omitted != Some(true) || command_visible(&snapshot.messages, own_ids),
        Some(_) => crate::adapters::chatgpt::passive::snapshot_complete(
            snapshot.omitted,
            snapshot.contiguous_tail_start.as_deref(),
            cursor,
            &snapshot.messages,
        ),
    }
}

/// Pure: whether the window holds an autopilot start or off command that the tick would detect.
fn command_visible(messages: &[NormalizedMessage], own_ids: &HashSet<String>) -> bool {
    detect_commands(messages, Some(""), own_ids, None).is_ok_and(|(_, commands, _)| !commands.is_empty())
}

/// Pure: the chat record with the entry cursor applied, when the record has no established cursor.
/// An empty stored cursor gives way to the entry; without an entry it is kept.
pub fn with_entry(chat: &ChatRecord, entry: Option<String>) -> ChatRecord {
    let cursor = if established(chat.cursor.as_deref()) { chat.cursor.clone() } else { entry.or(chat.cursor.clone()) };
    ChatRecord { cursor, ..chat.clone() }
}

/// Pure: whether a chat's read still follows the fresh rule. It does while its entry is the fresh
/// marker, and while the stored cursor is that marker: a first read that was not accepted keeps the
/// marker, so the next read is judged fresh too, until one is accepted.
pub fn fresh_read(cursor: Option<&str>, entry: Option<&str>) -> bool {
    entry == Some("") || cursor == Some("")
}

/// Pure: the chat record kept when a read of the chat is not accepted. A boundary computed from an
/// unaccepted read is not an established cursor: it is held as the fresh marker "", so the next read
/// computes it again under the fresh rule. An established cursor and an empty entry are kept as usual.
pub fn unaccepted(chat: &ChatRecord, entry: Option<String>) -> ChatRecord {
    with_entry(chat, entry.map(|boundary| if boundary.is_empty() { boundary } else { String::new() }))
}

/// Pure: a missing entry means no baseline yet; a stored value must decode exactly.
pub fn decode(stored: Option<&serde_json::Value>) -> Result<Option<Baseline>, String> {
    match stored {
        None => Ok(None),
        Some(value) => serde_json::from_value(value.clone()).map(Some).map_err(|error| error.to_string()),
    }
}

/// State key of one profile's baseline.
pub fn key(profile: &str) -> String {
    format!("autopilot/baseline/{profile}")
}

/// Production store: one workflow state entry per profile.
pub struct WorkflowBaseline<'a> {
    pub repository: &'a WorkflowRepository,
    pub workflow: &'a str,
}

impl WorkflowBaseline<'_> {
    pub fn load(&self, profile: &str) -> io::Result<Option<Baseline>> {
        let file = self.repository.read()?;
        let stored = file
            .state
            .iter()
            .find(|state| state.workflow == self.workflow && state.key == key(profile));
        if stored.is_some_and(|state| state.secret) {
            return Err(io::Error::other("autopilot baseline state is secret"));
        }
        decode(stored.map(|state| &state.value)).map_err(io::Error::other)
    }

    /// Writes only when the stored value changes; the writer alternates like the backoff store.
    pub fn save(&self, profile: &str, baseline: &Baseline) -> io::Result<()> {
        let value = serde_json::to_value(baseline).map_err(io::Error::other)?;
        let state_key = key(profile);
        let _guard = self.repository.lock.lock().map_err(crate::workflows::lock_error)?;
        let _file_guard = self.repository.lock_file()?;
        let mut file = self.repository.read_to_change()?;
        let previous = file
            .state
            .iter()
            .find(|entry| entry.workflow == self.workflow && entry.key == state_key);
        let current = previous.map_or(0, |entry| entry.revision);
        let writer = if previous.is_some_and(|entry| entry.last_writer_key == WRITER_A) { WRITER_B } else { WRITER_A };
        let (_, changed) = WorkflowRepository::apply_state_write(
            &mut file,
            self.workflow,
            &state_key,
            value,
            false,
            None,
            Some(current),
            None,
            writer,
            None,
            false,
        )?;
        if changed {
            self.repository.write(&file)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::Role;
    use serde_json::json;

    fn msg(id: &str, create_time: Option<f64>) -> NormalizedMessage {
        NormalizedMessage { question: None,
            id: id.into(),
            role: Role::User,
            text: id.into(),
            attachments: Vec::new(),
            create_time,
            model: None,
            phase: None,
            completion_status: None,
            end_turn: None, tools: None, effort: None,
        }
    }

    fn baseline(at_ms: u64, chats: &[&str]) -> Baseline {
        Baseline { at_ms, chats: chats.iter().map(|chat| (*chat).to_owned()).collect() }
    }

    #[test]
    fn autopilot_baseline_listed_chats_need_every_chat_listed() {
        let cases: Vec<(Vec<Option<String>>, Option<Vec<&str>>)> = vec![
            (vec![], Some(vec![])),
            (vec![Some("a".into()), Some("b".into())], Some(vec!["a", "b"])),
            (vec![Some("a".into()), None], None),
        ];
        for (chats, expected) in cases {
            let got = listed_chats(&chats);
            let want = expected.map(|list| list.into_iter().map(str::to_owned).collect::<Vec<_>>());
            assert_eq!(got, want, "{chats:?}");
        }
    }

    #[test]
    fn autopilot_baseline_only_the_first_listed_sweep_creates_one() {
        let stored = baseline(5, &["a"]);
        let listed: Vec<String> = vec!["a".to_owned()];
        let cases: Vec<(Option<&Baseline>, Option<&[String]>, Option<Baseline>)> = vec![
            (None, Some(listed.as_slice()), Some(baseline(9, &["a"]))),
            (None, Some(&[][..]), Some(baseline(9, &[]))),
            (None, None, None),
            (Some(&stored), Some(listed.as_slice()), None),
        ];
        for (stored, listed, expected) in cases {
            assert_eq!(first_sweep(stored, 9, listed), expected, "stored={stored:?} listed={listed:?}");
        }
    }

    #[test]
    fn autopilot_baseline_boundary_is_the_last_message_known_to_predate_the_baseline() {
        // Times are seconds; the baseline is at 300 s.
        let cases: Vec<(Vec<NormalizedMessage>, &str)> = vec![
            (vec![], ""),
            (vec![msg("new", Some(400.0))], ""),
            (vec![msg("old1", Some(100.0)), msg("old2", Some(200.0))], "old2"),
            (vec![msg("old1", Some(100.0)), msg("new", Some(400.0)), msg("late", Some(500.0))], "old1"),
            (vec![msg("undated", None), msg("old", Some(100.0))], ""),
        ];
        for (messages, expected) in cases {
            assert_eq!(boundary_before(&messages, 300_000), expected, "{messages:?}");
        }
    }

    #[test]
    fn autopilot_baseline_entry_exempts_baseline_chats_and_bounds_new_ones() {
        let known = baseline(300_000, &["old-chat"]);
        let read = |messages: Vec<NormalizedMessage>| Ok(Some(ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None }));
        let history = vec![msg("old", Some(100.0)), msg("cmd", Some(400.0))];
        // (chat, stored cursor, reading, expected entry)
        let cases: Vec<(&str, Option<&str>, Result<Option<ConversationSnapshot>, PassiveError>, Option<&str>)> = vec![
            ("old-chat", Some("kept"), read(history.clone()), None),
            ("old-chat", None, read(history.clone()), Some("old")),
            // The empty cursor of a truncated first read is not established: the entry is computed again.
            ("old-chat", Some(""), read(history.clone()), Some("old")),
            ("new-chat", None, read(history.clone()), Some("old")),
            ("new-chat", Some("kept"), read(history.clone()), Some("old")),
            ("new-chat", None, read(vec![msg("cmd", Some(400.0))]), Some("")),
            ("new-chat", None, Ok(None), None),
            ("new-chat", None, Err(PassiveError::Transport), None),
        ];
        for (chat, cursor, reading, expected) in cases {
            assert_eq!(entry_for(Some(&known), chat, cursor, &reading).as_deref(), expected, "chat={chat} cursor={cursor:?} reading={reading:?}");
        }
        assert_eq!(entry_for(None, "new-chat", None, &read(history.clone())), None, "no baseline, no classification");
    }

    fn dated(id: &str, text: &str, create_time: f64) -> NormalizedMessage {
        NormalizedMessage { text: text.into(), ..msg(id, Some(create_time)) }
    }

    fn reading_of(messages: Vec<NormalizedMessage>) -> Result<Option<ConversationSnapshot>, PassiveError> {
        Ok(Some(ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None }))
    }

    /// Runs the first observation of an unread chat through the tick, as the edge does.
    fn first_read_queues(messages: Vec<NormalizedMessage>, entry: Option<String>) -> bool {
        use crate::adapters::chatgpt::autopilot_turn::Status;
        use crate::workflows::autopilot::{roles::Reservation, tick::{self, Observation}};
        let reservation = Reservation { worker: "p/c".into(), summarizer: "s".into(), leader: "l".into() };
        let snapshot = ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None };
        let view = Observation::View {
            snapshot: &snapshot,
            status: Status::Ended,
            roles: &reservation,
            others: &[],
            callback: None,
            receipt: None,
            entry_cursor: entry,
            declared: None,
        };
        let (chat, _) = tick::tick(ChatRecord::new("p", "c"), view, 0);
        chat.queue.iter().any(|start| start.command_id == "cmd")
            || chat.active.as_ref().is_some_and(|active| active.start.command_id == "cmd")
    }

    #[test]
    fn autopilot_baseline_unread_chat_command_sent_after_the_baseline_starts_the_run() {
        // The baseline was taken at 300 s while the chat still waited for its first read. The
        // /autopilot sent at 400 s arrives before that read: it is new, not exempt history.
        let known = baseline(300_000, &["waiting"]);
        let messages = vec![dated("old", "plain history", 100.0), dated("cmd", "/autopilot task", 400.0)];
        let reading = reading_of(messages.clone());
        let entry = entry_for(Some(&known), "waiting", None, &reading);
        assert_eq!(entry.as_deref(), Some("old"), "the boundary is the last message that predates the baseline");
        assert!(first_read_queues(messages, entry), "the first read of the unread chat must start the run");
    }

    #[test]
    fn autopilot_baseline_unread_chat_old_command_before_the_baseline_stays_exempt() {
        let known = baseline(300_000, &["waiting"]);
        let messages = vec![dated("cmd", "/autopilot task", 100.0)];
        let reading = reading_of(messages.clone());
        let entry = entry_for(Some(&known), "waiting", None, &reading);
        assert!(!first_read_queues(messages, entry), "a command that predates the baseline is history");
    }

    /// One sweep of a baseline chat through the tick: the entry comes from the record's own cursor.
    fn tick_sweep(known: &Baseline, record: ChatRecord, snapshot: &ConversationSnapshot) -> ChatRecord {
        use crate::adapters::chatgpt::autopilot_turn::Status;
        use crate::workflows::autopilot::{roles::Reservation, tick::{self, Observation}};
        let reservation = Reservation { worker: "p/c".into(), summarizer: "s".into(), leader: "l".into() };
        let reading = Ok(Some(snapshot.clone()));
        let entry_cursor = entry_for(Some(known), &record.chat, record.cursor.as_deref(), &reading);
        let view = Observation::View {
            snapshot,
            status: Status::Ended,
            roles: &reservation,
            others: &[],
            callback: None,
            receipt: None,
            entry_cursor,
            declared: None,
        };
        tick::tick(record, view, 0).0
    }

    #[test]
    fn autopilot_baseline_truncated_first_read_keeps_the_fresh_entry_until_a_command_is_visible() {
        // The baseline chat's first read is truncated and holds no command: its entry "" stays saved.
        let known = baseline(300_000, &["waiting"]);
        let truncated = |messages| ConversationSnapshot { messages, omitted: Some(true), contiguous_tail_start: None };
        let first = tick_sweep(&known, ChatRecord::new("p", "waiting"), &truncated(vec![dated("plain", "plain", 400.0)]));
        assert_eq!(first.cursor.as_deref(), Some(""), "the failed validation keeps the empty entry");
        // A later sweep sees a /autopilot while history stays truncated: the run must start.
        let later = vec![dated("plain", "plain", 400.0), dated("cmd", "/autopilot task", 500.0)];
        let second = tick_sweep(&known, first, &truncated(later));
        assert!(
            second.queue.iter().any(|start| start.command_id == "cmd")
                || second.active.as_ref().is_some_and(|active| active.start.command_id == "cmd"),
            "the /autopilot of a truncated unread chat must start the run: {second:?}"
        );
    }

    #[test]
    fn autopilot_baseline_rejected_first_read_keeps_the_boundary_out_of_the_cursor() {
        // The first read of the unread chat is truncated and holds a message before the baseline, then
        // the tail. The read is not accepted, so its boundary "old" must not become the chat's cursor.
        let known = baseline(300_000, &["waiting"]);
        let truncated = |messages| ConversationSnapshot { messages, omitted: Some(true), contiguous_tail_start: None };
        let history = vec![dated("old", "plain history", 100.0), dated("plain", "plain", 400.0)];
        let first = tick_sweep(&known, ChatRecord::new("p", "waiting"), &truncated(history.clone()));
        assert_eq!(first.cursor.as_deref(), Some(""), "the rejected read holds the fresh marker, not the boundary");
        // The /autopilot arrives in the next read while history is still truncated: the run must start.
        let mut later = history;
        later.push(dated("cmd", "/autopilot task", 500.0));
        let second = tick_sweep(&known, first, &truncated(later));
        assert!(
            second.queue.iter().any(|start| start.command_id == "cmd")
                || second.active.as_ref().is_some_and(|active| active.start.command_id == "cmd"),
            "a command after a rejected first read must still be honoured: {second:?}"
        );
    }

    #[test]
    fn autopilot_baseline_fresh_read_table() {
        // (stored cursor, entry, expected fresh)
        let cases: Vec<(Option<&str>, Option<&str>, bool)> = vec![
            (None, None, false),
            (None, Some("old"), false),
            (None, Some(""), true),
            (Some("kept"), Some("other"), false),
            (Some(""), None, true),
            (Some(""), Some("old"), true),
            (Some(""), Some(""), true),
        ];
        for (cursor, entry, expected) in cases {
            assert_eq!(fresh_read(cursor, entry), expected, "cursor={cursor:?} entry={entry:?}");
        }
    }

    #[test]
    fn autopilot_baseline_unaccepted_table() {
        let stored = |cursor: Option<&str>| ChatRecord { cursor: cursor.map(str::to_owned), ..ChatRecord::new("p", "c") };
        // (stored cursor, entry, expected cursor after an unaccepted read)
        let cases: Vec<(Option<&str>, Option<&str>, Option<&str>)> = vec![
            (None, None, None),
            (None, Some(""), Some("")),
            (None, Some("old"), Some("")),
            (Some(""), Some("old"), Some("")),
            (Some("kept"), Some("old"), Some("kept")),
        ];
        for (cursor, entry, expected) in cases {
            let got = unaccepted(&stored(cursor), entry.map(str::to_owned));
            assert_eq!(got.cursor.as_deref(), expected, "cursor={cursor:?} entry={entry:?}");
        }
    }

    #[test]
    fn autopilot_baseline_with_entry_only_fills_a_missing_cursor() {
        let fresh = ChatRecord::new("p", "c");
        let mut read = ChatRecord::new("p", "c");
        read.cursor = Some("kept".into());
        assert_eq!(with_entry(&fresh, Some(String::new())).cursor.as_deref(), Some(""));
        assert_eq!(with_entry(&fresh, None).cursor, None);
        assert_eq!(with_entry(&read, Some("other".into())).cursor.as_deref(), Some("kept"));
        // The empty cursor of a truncated first read gives way to the boundary computed now.
        let mut empty = ChatRecord::new("p", "c");
        empty.cursor = Some(String::new());
        assert_eq!(with_entry(&empty, Some("old".into())).cursor.as_deref(), Some("old"));
        assert_eq!(with_entry(&empty, None).cursor.as_deref(), Some(""));
    }

    fn user_text(id: &str, text: &str) -> NormalizedMessage {
        NormalizedMessage { text: text.into(), ..msg(id, Some(400.0)) }
    }

    #[test]
    fn autopilot_baseline_complete_read_for_an_empty_cursor() {
        let snap = |omitted, messages: Vec<NormalizedMessage>| ConversationSnapshot {
            messages,
            omitted,
            contiguous_tail_start: None,
        };
        let plain = || vec![msg("old", Some(100.0))];
        let command = || vec![user_text("cmd", "/autopilot task")];
        let own = HashSet::new();
        // (snapshot, cursor, fresh, expected)
        let cases: Vec<(ConversationSnapshot, Option<&str>, bool, bool)> = vec![
            (snap(None, plain()), Some(""), true, true),
            (snap(Some(false), plain()), Some(""), true, true),
            (snap(Some(true), command()), Some(""), true, true),
            (snap(Some(true), plain()), Some(""), true, false),
            (snap(Some(true), vec![]), Some(""), true, false),
            (snap(None, command()), Some("cmd"), true, true),
            (snap(Some(true), command()), Some("cmd"), true, true),
            (snap(None, plain()), None, true, false),
            (snap(None, plain()), Some(""), false, true),
            (snap(Some(true), command()), Some(""), false, true),
            (snap(Some(true), plain()), Some(""), false, false),
            (snap(Some(false), plain()), Some(""), false, true),
            (snap(None, plain()), Some("old"), false, false),
            (snap(Some(false), plain()), Some("old"), false, true),
        ];
        for (snapshot, cursor, fresh, expected) in cases {
            assert_eq!(complete_read(&snapshot, cursor, fresh, &own), expected, "{snapshot:?} cursor={cursor:?} fresh={fresh}");
        }
    }

    #[test]
    fn autopilot_baseline_decode_table() {
        let stored = json!({"at_ms": 7, "chats": ["a"]});
        let cases: Vec<(Option<serde_json::Value>, Result<Option<Baseline>, ()>)> = vec![
            (None, Ok(None)),
            (Some(stored.clone()), Ok(Some(baseline(7, &["a"])))),
            (Some(json!("not a baseline")), Err(())),
        ];
        for (value, expected) in cases {
            assert_eq!(decode(value.as_ref()).map_err(|_| ()), expected, "{value:?}");
        }
    }

    #[test]
    fn autopilot_baseline_round_trips_through_workflow_state() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let store = WorkflowBaseline { repository: &repository, workflow: "autopilot.discovery" };
        assert_eq!(store.load("maha").unwrap(), None);
        let saved = baseline(42, &["chat-1"]);
        store.save("maha", &saved).unwrap();
        assert_eq!(store.load("maha").unwrap(), Some(saved));
        assert_eq!(store.load("other").unwrap(), None);
    }
}
