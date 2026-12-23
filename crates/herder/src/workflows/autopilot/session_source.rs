//! Pure decisions of the session transport: which herder sessions one tick reads, how a session
//! page becomes the conversation the chat tick reads, and what a delivery receipt names. No I/O
//! here; the port calls are in `session_edge.rs` and the tick is in `session_tick.rs`.
use super::ChatRecord;
use crate::adapters::chatgpt::{NormalizedMessage, Role, passive::ConversationSnapshot};
use serde_json::Value;
use std::collections::BTreeMap;

/// Sessions read from the list in one tick, besides the active ones.
pub const READ_LIMIT: usize = 5;
/// Rows requested from the session list.
pub const LIST_LIMIT: u32 = 50;
/// Attempts of one unconfirmed callback before its intent is dropped with a warning.
pub const CALLBACK_ATTEMPTS: u32 = 10;

/// One row of the session list: the session and the time of its last activity, in ms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub session_ref: String,
    pub last_activity_ms: u64,
    /// The folder the session was opened in.
    pub cwd: Option<String>,
    /// A human stopped the session, and herder delivers nothing to it.
    pub stopped: bool,
}

/// Pure: an RFC 3339 timestamp as milliseconds since the epoch. None for anything else.
pub fn last_activity_ms(text: &str) -> Option<u64> {
    chrono::DateTime::parse_from_rfc3339(text).ok().map(|time| time.timestamp_millis()).and_then(|ms| u64::try_from(ms).ok())
}

/// Pure: the rows of a session list response. Rows without a ref or a readable time are dropped.
pub fn listed_of(list: &Value) -> Vec<Listed> {
    list["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let session_ref = row["session_ref"].as_str().filter(|value| !value.is_empty())?;
            let last_activity_ms = last_activity_ms(row["lastActivity"].as_str()?)?;
            Some(Listed { session_ref: session_ref.to_owned(), last_activity_ms, cwd: row["cwd"].as_str().map(str::to_owned), stopped: row["human_stop"]["held"] == true })
        })
        .collect()
}

/// Pure: the sessions one tick reads. The active chats come first and always count. From the list,
/// only sessions active at or after `baseline_ms` are read, and only when they moved since their last
/// read in `seen`; `excluded` (the role sessions) is never read. Up to `READ_LIMIT` list rows are
/// taken, the least recently read first (never read counts as the oldest).
pub fn read_plan(
    active: &[String],
    listed: &[Listed],
    baseline_ms: u64,
    seen: &BTreeMap<String, u64>,
    excluded: &[String],
) -> Vec<String> {
    let mut listed_due: Vec<&Listed> = listed
        .iter()
        .filter(|row| row.last_activity_ms >= baseline_ms)
        .filter(|row| !excluded.contains(&row.session_ref) && !active.contains(&row.session_ref))
        .filter(|row| seen.get(&row.session_ref).is_none_or(|read| row.last_activity_ms > *read))
        .collect();
    listed_due.sort_by(|a, b| {
        seen.get(&a.session_ref).copied().unwrap_or(0).cmp(&seen.get(&b.session_ref).copied().unwrap_or(0)).then(a.session_ref.cmp(&b.session_ref))
    });
    let mut plan: Vec<String> = Vec::new();
    for session in active.iter().filter(|session| !excluded.contains(session)) {
        if !plan.contains(session) {
            plan.push(session.clone());
        }
    }
    plan.extend(listed_due.into_iter().take(READ_LIMIT).map(|row| row.session_ref.clone()));
    plan
}

/// Pure: the chats of one profile that still owe a step without being read this tick: a callback
/// not yet confirmed, or a delivery whose receipt is missing. Such a chat is settled from its record
/// alone, so its owed step is handed out again on each tick until it is confirmed.
pub fn owed_chats(profile: &str, records: &[ChatRecord]) -> Vec<String> {
    records
        .iter()
        .filter(|record| record.profile == profile)
        .filter(|record| {
            !record.runtime.callbacks.is_empty()
                || record.runtime.pending.iter().any(|intent| intent.receipt.is_none())
        })
        .map(|record| record.chat.clone())
        .collect()
}

/// Pure: the chats of one profile that owe a callback (not a delivery), except the ones already settled
/// in this tick, in record order. A closed tab does not hold such a callback: it is handed out from the
/// record alone, and a callback that is confirmed leaves the record.
pub fn owed_callback_chats(profile: &str, records: &[ChatRecord], settled: &[String]) -> Vec<String> {
    records
        .iter()
        .filter(|record| record.profile == profile && !record.runtime.callbacks.is_empty())
        .map(|record| record.chat.clone())
        .filter(|chat| !settled.contains(chat))
        .collect()
}

/// Pure: whether a session status is still running.
pub fn is_running(status: &Value) -> bool {
    matches!(status["status"].as_str(), Some("running" | "active"))
}

/// Pure: a session page and its status as the conversation the chat tick reads.
pub struct Translation {
    pub snapshot: ConversationSnapshot,
    pub warnings: Vec<String>,
}

/// Pure: a message time in ms. OpenCode sends it as a float (`1797978325500.0`); an integer is read
/// too. None for a missing, non-finite or non-positive time.
pub fn message_time_ms(value: &Value) -> Option<f64> {
    value.as_f64().filter(|ms| ms.is_finite() && *ms > 0.0)
}

/// Pure: a row's time in ms: `created` (OpenCode, a float of ms), else the RFC 3339 `timestamp` a ChatGPT
/// runner row carries. None when neither reads as a time.
pub fn row_time_ms(message: &Value) -> Option<f64> {
    message_time_ms(&message["created"])
        .or_else(|| message["timestamp"].as_str().and_then(last_activity_ms).map(|ms| ms as f64))
}

/// Pure: messages sorted by `created`. A message without `created` is dropped with a warning. An
/// assistant message is finished only when it completed, is not partial, has phase `stop`, and the
/// session is not running; only then it carries the end-of-turn marks the chat tick needs.
/// `omitted` is set when the page has a cursor or is not complete.
pub fn translate(session_ref: &str, page: &Value, status: &Value) -> Translation {
    let running = is_running(status);
    let mut warnings = Vec::new();
    let mut timed: Vec<(f64, NormalizedMessage)> = Vec::new();
    for message in page["messages"].as_array().into_iter().flatten() {
        let role = match message["role"].as_str() {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            _ => continue,
        };
        let id = message["id"].as_str().unwrap_or_default().to_owned();
        let Some(created) = row_time_ms(message) else {
            warnings.push(format!("session {session_ref}: message {id} has no time; ignored"));
            continue;
        };
        let finished = role == Role::Assistant
            && !running
            && !message["completed"].is_null()
            && message["partial"] != true
            && message["phase"] == "stop";
        timed.push((
            created,
            NormalizedMessage {
                id,
                role,
                text: message["text"].as_str().unwrap_or_default().to_owned(),
                attachments: vec![],
                create_time: Some(created / 1000.0),
                model: None,
                phase: None,
                completion_status: finished.then(|| "finished_successfully".to_owned()),
                end_turn: finished.then_some(true),
            },
        ));
    }
    timed.sort_by(|a, b| a.0.total_cmp(&b.0));
    let omitted = !page["next_cursor"].is_null() || !page["backwards_cursor"].is_null() || page["complete"] == false;
    Translation {
        snapshot: ConversationSnapshot {
            messages: timed.into_iter().map(|(_, message)| message).collect(),
            omitted: Some(omitted),
            contiguous_tail_start: None,
        },
        warnings,
    }
}

/// Pure: the owner-read failure a response names, as a warning. None when the response has no code.
pub fn read_error(response: &Value) -> Option<String> {
    response["code"].as_str().map(|code| format!("owner read failed ({code}); retried on the next tick"))
}

/// Pure: whether a callback that failed `attempts` times has used up its attempts.
pub fn callback_exhausted(attempts: u32) -> bool {
    attempts >= CALLBACK_ATTEMPTS
}

/// Pure: the id of the accepted message a delivery response names: `native_receipt_id`, or the id
/// inside `receipt_message_id`. A queued receipt is not an id.
pub fn receipt_of(response: &Value) -> Option<String> {
    let native = response["native_receipt_id"].as_str().filter(|id| !id.is_empty() && !id.starts_with("queued:"));
    native
        // The ChatGPT owner wraps the message id in its receipt marker; a plain id is taken as it is.
        .and_then(|id| if id.starts_with("ahap-receipt:") { crate::workflows::remote_poll::receipt_message_id(id) } else { Some(id.to_owned()) })
        .or_else(|| response["receipt_message_id"].as_str().and_then(crate::workflows::remote_poll::receipt_message_id))
}

/// The list pages read to find the session of one browser chat.
pub const CHAT_LIST_PAGES: usize = 10;

/// Pure: the session of a list page whose page address is the chat `/c/<chat>`, None when no row holds it.
pub fn session_of_route(list: &Value, chat: &str) -> Option<String> {
    let rows = list["sessions"].as_array()?;
    let holds = |row: &&Value| {
        let route = row["native"]["meta"]["sourceRoute"].as_str().unwrap_or_default();
        route.split(['?', '#']).next().and_then(|path| path.trim_end_matches('/').rsplit_once("/c/")).is_some_and(|(_, id)| id == chat)
    };
    rows.iter().find(holds)?["session_ref"].as_str().filter(|session| !session.is_empty()).map(str::to_owned)
}

/// Pure: whether a callback target is a native Claude session id (`session_…`), which is woken
/// through the callback sender instead of the deliver port.
pub fn native_callback(callback: &str) -> bool {
    callback.starts_with("session_")
}

/// Pure: the chat record with its last read activity set, one version step on.
pub fn with_read_activity(record: &ChatRecord, activity_ms: u64) -> ChatRecord {
    ChatRecord { read_activity_ms: Some(activity_ms), version: record.version.saturating_add(1), ..record.clone() }
}

/// Pure: the active chats whose sessions a human stopped, in the order of the list.
pub fn stopped_chats(active: &[String], listed: &[Listed]) -> Vec<String> {
    listed.iter().filter(|row| row.stopped && active.contains(&row.session_ref)).map(|row| row.session_ref.clone()).collect()
}

/// Pure: the record of a chat whose session a human stopped: its run is asked to end, as `/autopilot off` asks.
/// None when there is no run to end or it is already ending.
pub fn halted(record: &ChatRecord) -> Option<ChatRecord> {
    let active = record.active.as_ref().filter(|active| !active.off_requested)?;
    Some(ChatRecord {
        active: Some(super::Active { off_requested: true, ..active.clone() }),
        queue: Vec::new(),
        version: record.version.saturating_add(1),
        ..record.clone()
    })
}

/// Pure: the baseline time of a session transport: the stored first-enable time, or `now_ms` the
/// first time it runs. Sessions with activity before it are never read.
pub fn baseline_at(stored: Option<u64>, now_ms: u64) -> u64 {
    stored.unwrap_or(now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::Role;
    use crate::workflows::autopilot::tick::{Effect, Intent};
    use serde_json::json;

    fn listed(name: &str, at: u64) -> Listed {
        Listed { session_ref: name.into(), last_activity_ms: at, cwd: None, stopped: false }
    }

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn session_source_last_activity_table() {
        let cases = [
            ("2026-12-22T19:54:03.058Z", Some(1_797_969_243_058)),
            ("2026-12-22T19:54:03Z", Some(1_797_969_243_000)),
            ("not a time", None),
            ("", None),
        ];
        for (text, expected) in cases {
            assert_eq!(last_activity_ms(text), expected, "{text}");
        }
    }

    #[test]
    fn session_source_listed_rows_table() {
        let list = json!({"sessions": [
            {"id": "x", "session_ref": "session:a", "lastActivity": "2026-12-22T19:54:03.058Z"},
            {"session_ref": "session:b", "lastActivity": "broken"},
            {"lastActivity": "2026-12-22T19:54:03.058Z"},
        ], "complete": false});
        assert_eq!(listed_of(&list), vec![listed("session:a", 1_797_969_243_058)]);
        for (held, stopped) in [(json!(true), true), (json!(false), false), (Value::Null, false)] {
            let list = json!({"sessions": [{"session_ref": "session:a", "lastActivity": "2026-12-22T19:54:03Z", "human_stop": {"held": held}}]});
            assert_eq!(listed_of(&list)[0].stopped, stopped, "{held}");
        }
        assert!(listed_of(&json!({"code": "owner_read_timeout"})).is_empty());
    }

    #[test]
    fn session_source_stopped_chats_table() {
        let row = |stopped: bool| Listed { stopped, ..listed("session:a", 1) };
        let cases = [
            (vec!["session:a"], vec![row(true)], vec!["session:a"]),
            (vec!["session:a"], vec![row(false)], vec![]),
            (vec!["session:b"], vec![row(true)], vec![]),
            (vec!["session:a"], vec![], vec![]),
        ];
        for (active, rows, expected) in cases {
            assert_eq!(stopped_chats(&ids(&active), &rows), ids(&expected), "{active:?} {rows:?}");
        }
    }

    #[test]
    fn session_source_halted_ends_only_a_working_run() {
        use crate::workflows::autopilot::{Active, Start};
        let start = Start { command_id: "c".into(), manual_key: "k".into(), hint: None, goal: None, preceding: vec![], previous_answer: None, blocked_reason: None };
        let chat = |off: Option<bool>| ChatRecord {
            active: off.map(|off_requested| Active { start: start.clone(), off_requested, run_id: Some("run".into()) }),
            queue: vec![start.clone()],
            version: 4,
            ..ChatRecord::new("oc", "session:a")
        };
        // No run: a command given after the stop stays in the queue, so its end is reported.
        assert_eq!(halted(&chat(None)), None);
        assert_eq!(halted(&chat(Some(true))), None, "already ending");
        let ended = halted(&chat(Some(false))).unwrap();
        assert_eq!((ended.active, ended.queue.len(), ended.version), (chat(Some(true)).active, 0, 5));
    }

    #[test]
    fn session_source_read_plan_table() {
        let active = ids(&["session:run"]);
        let old = listed("session:old", 100);
        let new = listed("session:new", 300);
        let role = listed("session:role", 300);
        let seen: BTreeMap<String, u64> = [("session:new".to_owned(), 250u64)].into_iter().collect();
        let cases: Vec<(Vec<Listed>, Vec<&str>)> = vec![
            // old sessions (before the baseline) are never read, even when never read before
            (vec![old.clone()], vec!["session:run"]),
            // a new session never read is read
            (vec![new.clone()], vec!["session:run", "session:new"]),
            // a session already read at its last activity is not read again
            (vec![listed("session:new", 250)], vec!["session:run"]),
        ];
        for (rows, expected) in cases {
            assert_eq!(read_plan(&active, &rows, 200, &seen, &[]), ids(&expected));
        }
        // role sessions are never read
        assert_eq!(read_plan(&[], &[role], 200, &seen, &ids(&["session:role"])), Vec::<String>::new());
    }

    #[test]
    fn session_source_read_plan_limits_and_orders_by_last_read() {
        let rows: Vec<Listed> = (0..7).map(|index| listed(&format!("session:{index}"), 1_000 + index)).collect();
        let seen: BTreeMap<String, u64> = [("session:0".to_owned(), 5u64), ("session:1".to_owned(), 1u64)].into_iter().collect();
        let plan = read_plan(&[], &rows, 0, &seen, &[]);
        assert_eq!(plan.len(), READ_LIMIT);
        // never read ones come first, then the least recently read ones
        assert_eq!(plan, ids(&["session:2", "session:3", "session:4", "session:5", "session:6"]));
        let with_active = read_plan(&ids(&["session:run"]), &rows, 0, &seen, &[]);
        assert_eq!(with_active[0], "session:run");
        assert_eq!(with_active.len(), READ_LIMIT + 1);
    }

    #[test]
    fn session_source_message_time_table() {
        let cases = [
            (json!(1797978325500.0), Some(1_797_978_325_500.0)),
            (json!(1797978325500u64), Some(1_797_978_325_500.0)),
            (json!(0.0), None),
            (json!(-5.0), None),
            (json!("1797978325500"), None),
            (Value::Null, None),
        ];
        for (value, expected) in cases {
            assert_eq!(message_time_ms(&value), expected, "{value}");
        }
    }

    #[test]
    fn session_source_is_running_table() {
        let cases = [
            (json!({"status": "running"}), true),
            (json!({"status": "active"}), true),
            (json!({"status": "idle"}), false),
            (json!({"status": "failed"}), false),
            (json!({}), false),
        ];
        for (status, expected) in cases {
            assert_eq!(is_running(&status), expected, "{status}");
        }
    }

    fn oc_page() -> Value {
        json!({"backwards_cursor": null, "complete": true, "next_cursor": null, "messages": [
            {"completed": null, "created": 1797978325500.0, "id": "msg_user", "parent_id": null, "partial": null, "role": "user",
             "text": "/autopilot\nзадача"},
            {"completed": 1797978328191.0, "created": 1797978325576.0, "id": "msg_answer", "parent_id": null, "partial": false,
             "phase": "stop", "role": "assistant", "text": "Owner: стоп\n\nШАГ 1 ГОТОВ"}
        ]})
    }

    #[test]
    fn session_source_translate_real_page_is_finished_when_idle() {
        let translation = translate("session:s", &oc_page(), &json!({"status": "idle"}));
        assert!(translation.warnings.is_empty());
        let messages = &translation.snapshot.messages;
        assert_eq!(messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), vec!["msg_user", "msg_answer"]);
        assert_eq!(messages[0].role, Role::User);
        assert!((messages[1].create_time.unwrap() - 1_797_978_325.576).abs() < 1e-6);
        assert_eq!(messages[1].end_turn, Some(true));
        assert_eq!(messages[1].completion_status.as_deref(), Some("finished_successfully"));
        assert_eq!(translation.snapshot.omitted, Some(false));
    }

    #[test]
    fn session_source_translate_unfinished_answers_table() {
        let mut running_page = oc_page();
        running_page["messages"][1]["completed"] = Value::Null;
        let mut partial_page = oc_page();
        partial_page["messages"][1]["partial"] = json!(true);
        let mut phase_page = oc_page();
        phase_page["messages"][1]["phase"] = json!("commentary");
        let cases = [
            ("running status", oc_page(), json!({"status": "running"})),
            ("not completed", running_page, json!({"status": "idle"})),
            ("partial", partial_page, json!({"status": "idle"})),
            ("phase is not stop", phase_page, json!({"status": "idle"})),
        ];
        for (name, page, status) in cases {
            let translation = translate("session:s", &page, &status);
            let answer = translation.snapshot.messages.last().unwrap();
            assert_eq!(answer.end_turn, None, "{name}");
            assert_eq!(answer.completion_status, None, "{name}");
        }
    }

    #[test]
    fn session_source_translate_orders_reversed_pages_and_drops_untimed_messages() {
        let mut page = oc_page();
        let messages = page["messages"].as_array_mut().unwrap();
        messages.reverse();
        messages.push(json!({"id": "msg_untimed", "role": "user", "text": "без времени", "completed": null, "partial": null, "phase": null}));
        let translation = translate("session:s", &page, &json!({"status": "idle"}));
        let ids: Vec<&str> = translation.snapshot.messages.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["msg_user", "msg_answer"]);
        assert_eq!(translation.warnings.len(), 1);
        assert!(translation.warnings[0].contains("msg_untimed"));
    }

    #[test]
    fn session_source_translate_marks_omitted_history() {
        let cases = [
            (json!({"complete": false, "next_cursor": null, "backwards_cursor": null}), true),
            (json!({"complete": true, "next_cursor": "c", "backwards_cursor": null}), true),
            (json!({"complete": true, "next_cursor": null, "backwards_cursor": "c"}), true),
            (json!({"complete": true, "next_cursor": null, "backwards_cursor": null}), false),
        ];
        for (flags, omitted) in cases {
            let mut page = oc_page();
            page["complete"] = flags["complete"].clone();
            page["next_cursor"] = flags["next_cursor"].clone();
            page["backwards_cursor"] = flags["backwards_cursor"].clone();
            assert_eq!(translate("session:s", &page, &json!({"status": "idle"})).snapshot.omitted, Some(omitted), "{flags}");
        }
    }

    #[test]
    fn session_source_row_time_table() {
        // OpenCode rows carry `created` in ms; a ChatGPT runner row carries an RFC 3339 `timestamp`.
        let cases = [
            (json!({"created": 1797978325500.0}), Some(1_797_978_325_500.0)),
            (json!({"created": 1797978325500.0, "timestamp": "2026-12-22T19:54:03Z"}), Some(1_797_978_325_500.0)),
            (json!({"timestamp": "2026-12-22T22:36:32.421+00:00"}), Some(1_797_978_992_421.0)),
            (json!({"timestamp": "not a time"}), None),
            (json!({"text": "no time"}), None),
        ];
        for (row, expected) in cases {
            assert_eq!(row_time_ms(&row), expected, "{row}");
        }
    }

    #[test]
    fn session_source_read_error_table() {
        let cases = [
            (json!({"code": null, "messages": []}), None),
            (json!({"messages": []}), None),
            (json!({"code": "owner_read_timeout", "retry_after_ms": 20000}), Some("owner_read_timeout")),
            (json!({"code": "owner_read_cooling_down"}), Some("owner_read_cooling_down")),
        ];
        for (response, expected) in cases {
            assert_eq!(read_error(&response).is_some(), expected.is_some(), "{response}");
            if let Some(code) = expected {
                assert!(read_error(&response).unwrap().contains(code));
            }
        }
    }

    #[test]
    fn session_source_callback_attempts_table() {
        let cases = [(0, false), (9, false), (10, true), (11, true)];
        for (attempts, expected) in cases {
            assert_eq!(callback_exhausted(attempts), expected, "attempts={attempts}");
        }
        assert_eq!(CALLBACK_ATTEMPTS, 10);
    }

    #[test]
    fn session_source_session_of_route_table() {
        let row = |session: &str, route: &str| json!({"session_ref": session, "native": {"meta": {"sourceRoute": route}}});
        let list = json!({"sessions": [
            {"session_ref": "session:draft"},
            row("session:a", "https://chatgpt.com/c/abc-1"),
            row("session:b", "https://chatgpt.com/g/project/c/abc-2?model=x"),
            row("", "https://chatgpt.com/c/abc-3"),
        ]});
        for (chat, expected) in [("abc-1", Some("session:a")), ("abc-2", Some("session:b")), ("abc-3", None), ("abc", None)] {
            assert_eq!(session_of_route(&list, chat).as_deref(), expected, "{chat}");
        }
        assert_eq!(session_of_route(&json!({"code": "no_port"}), "abc-1"), None);
    }

    #[test]
    fn session_source_receipt_table() {
        let marker = r#"ahap-receipt:v1:{"kind":"message","native_id":"msg_29fd"}"#;
        let cases = [
            (json!({"native_receipt_id": "msg_native"}), Some("msg_native")),
            (json!({"native_receipt_id": "queued:abc"}), None),
            (json!({"native_receipt_id": ""}), None),
            (json!({"native_receipt_id": marker}), Some("msg_29fd")),
            (json!({"native_receipt_id": "ahap-receipt:v1:{bad"}), None),
            (json!({"receipt_message_id": marker}), Some("msg_29fd")),
            (json!({"receipt_message_id": "ahap-receipt:v1:{bad"}), None),
            (json!({}), None),
        ];
        for (response, expected) in cases {
            assert_eq!(receipt_of(&response).as_deref(), expected, "{response}");
        }
    }

    #[test]
    fn session_source_native_callback_table() {
        let cases = [("session_d6023ff5", true), ("session_", true), ("thread-1", false), ("", false)];
        for (callback, expected) in cases {
            assert_eq!(native_callback(callback), expected, "{callback}");
        }
    }

    #[test]
    fn session_source_baseline_table() {
        assert_eq!(baseline_at(Some(5), 9), 5);
        assert_eq!(baseline_at(None, 9), 9);
    }

    #[test]
    fn session_source_owed_chats_table() {
        let record = |chat: &str, profile: &str, callbacks: usize, pending: Option<Option<&str>>| {
            let mut value = ChatRecord::new(profile, chat);
            value.runtime.callbacks = (0..callbacks)
                .map(|index| Intent { key: format!("k{index}"), effect: Effect::NotifyPaused("x".into()), receipt: None, attempts: 0 })
                .collect();
            if let Some(receipt) = pending {
                value.runtime.pending = vec![Intent {
                    key: "d".into(),
                    effect: Effect::SendCorrection { text: "t".into(), delivery_key: "d".into() },
                    receipt: receipt.map(str::to_owned),
                    attempts: 0,
                }];
            }
            value
        };
        let records = vec![
            record("callback-owed", "oc", 1, None),
            record("delivery-unconfirmed", "oc", 0, Some(None)),
            record("delivery-confirmed", "oc", 0, Some(Some("msg"))),
            record("nothing", "oc", 0, None),
            record("other-profile", "other", 1, None),
        ];
        assert_eq!(owed_chats("oc", &records), vec!["callback-owed".to_owned(), "delivery-unconfirmed".to_owned()]);
        assert!(owed_chats("oc", &[]).is_empty());
    }

    #[test]
    fn session_source_owed_callback_chats_table() {
        let with_callback = |chat: &str, profile: &str| {
            let mut value = ChatRecord::new(profile, chat);
            value.runtime.callbacks = vec![Intent { key: "k".into(), effect: Effect::NotifyPaused("x".into()), receipt: None, attempts: 0 }];
            value
        };
        let with_delivery = |chat: &str, profile: &str| {
            let mut value = ChatRecord::new(profile, chat);
            value.runtime.pending = vec![Intent {
                key: "d".into(),
                effect: Effect::SendCorrection { text: "t".into(), delivery_key: "d".into() },
                receipt: None,
                attempts: 0,
            }];
            value
        };
        let records = vec![
            with_callback("callback-owed", "oc"),
            with_delivery("delivery-unconfirmed", "oc"),
            with_callback("settled-already", "oc"),
            ChatRecord::new("oc", "nothing"),
            with_callback("other-profile", "other"),
        ];
        let cases: Vec<(Vec<String>, Vec<&str>)> = vec![
            (vec![], vec!["callback-owed", "settled-already"]),
            (vec!["settled-already".to_owned()], vec!["callback-owed"]),
            (vec!["callback-owed".to_owned(), "settled-already".to_owned()], vec![]),
        ];
        for (settled, expected) in cases {
            assert_eq!(owed_callback_chats("oc", &records, &settled), expected, "settled={settled:?}");
        }
        assert!(owed_callback_chats("oc", &[], &[]).is_empty());
        assert_eq!(owed_callback_chats("other", &records, &[]), vec!["other-profile".to_owned()]);
    }
}
