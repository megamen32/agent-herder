//! Pure: the first turn of a start that ended without an answer. The start waits for its first finished
//! answer (`Start::is_awaiting`), so without a report nobody would learn that none is coming. The report goes
//! out once per start, and the start keeps waiting: a later answer in the session begins its run.
use super::{ChatRecord, finish::RESULT_LIMIT, session_source, tick::{Effect, Intent}};
use serde_json::Value;

/// How the provider ended a turn, as the session owner names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub cause: String,
    pub http_status: Option<u64>,
}

/// The failure the session stands at: its last message, when that is a failed turn after `command`. None while a
/// turn runs, once somebody wrote again, and for a turn that was broken off (a human's hand or a restart).
pub fn failure_after(page: &Value, status: &Value, command: &str) -> Option<Failure> {
    if session_source::is_running(status) {
        return None;
    }
    let messages = page["messages"].as_array()?;
    let time = |message: &Value| session_source::message_time_ms(&message["created"]);
    let command = messages.iter().find(|message| message["id"] == command)?;
    let last = messages.iter().max_by(|a, b| time(a).unwrap_or(0.0).total_cmp(&time(b).unwrap_or(0.0)))?;
    let failure = last["terminal_failure"].as_object()?;
    (time(last)? >= time(command)? && failure.get("interrupted") != Some(&Value::Bool(true))).then(|| Failure {
        cause: failure.get("cause").and_then(Value::as_str).unwrap_or("other").to_owned(),
        http_status: failure.get("httpStatus").and_then(Value::as_u64),
    })
}

/// The record that owes the report, or None when there is nothing new to say.
pub fn reported(record: &ChatRecord, page: &Value, status: &Value, callback: Option<&str>) -> Option<ChatRecord> {
    let start = record.queue.iter().find(|start| start.is_awaiting())?;
    if record.failed_start.as_ref() == Some(&start.manual_key) {
        return None;
    }
    let failure = failure_after(page, status, &start.command_id)?;
    let mut next = record.clone();
    next.failed_start = Some(start.manual_key.clone());
    next.version = record.version.saturating_add(1);
    if let Some(thread) = callback {
        let run_key = format!("{}:first-turn", start.manual_key);
        let effect = Effect::CallbackFinish {
            run_key: run_key.clone(),
            thread: thread.to_owned(),
            text: text(&failure, start.task().as_deref().unwrap_or_default(), &record.chat),
        };
        next.runtime.callbacks.push(Intent { key: run_key, effect, receipt: None, attempts: 0, handed: None });
    }
    Some(next)
}

/// The sweep warning while the reported start still waits.
pub fn warning(record: &ChatRecord) -> Option<String> {
    let waits = record.queue.iter().any(|start| start.is_awaiting() && record.failed_start.as_ref() == Some(&start.manual_key));
    waits.then(|| format!("chat {}: the first turn failed; the goal waits for an answer in the session", record.chat))
}

fn text(failure: &Failure, task: &str, chat: &str) -> String {
    let status = failure.http_status.map(|status| format!(" (HTTP {status})")).unwrap_or_default();
    let reason = match failure.cause.as_str() {
        "auth" => "провайдер не принимает вход аккаунта",
        "quota_exhausted" => "лимит аккаунта исчерпан",
        "model_capacity" => "модель перегружена",
        "model_unavailable" => "модель недоступна",
        "provider_unreachable" => "провайдер недоступен",
        "no_answer" => "программа агента приняла сообщение, но не начала ход",
        _ => "провайдер ответил ошибкой",
    };
    let task: String = task.chars().take(RESULT_LIMIT).collect();
    format!("Цель не начата: первый ход агента упал.\n\nПричина: {reason}{status}.\nЗадача: {task}\n\nЦель не снята: herder начнёт её вести, когда агент ответит в этой сессии. Если повтор не поможет, нужен вход в аккаунт или другая модель.\n\nЧат: {chat}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::Start;
    use serde_json::json;

    fn user(id: &str, created: u64) -> Value {
        json!({"id": id, "role": "user", "created": created, "text": id})
    }

    fn failed(created: u64, failure: Value) -> Value {
        json!({"id": format!("a{created}"), "role": "assistant", "created": created, "completed": created, "partial": false, "text": "", "terminal_failure": failure})
    }

    #[test]
    fn first_turn_failure_after_table() {
        let refused = json!({"cause": "auth", "httpStatus": 401});
        let auth = Some(Failure { cause: "auth".into(), http_status: Some(401) });
        let other = Some(Failure { cause: "other".into(), http_status: None });
        let answer = json!({"id": "a3", "role": "assistant", "created": 3, "text": "ok"});
        let cases = [
            ("refused", vec![user("c", 1), failed(2, refused.clone())], "failed", auth.clone()),
            ("newest first", vec![failed(2, refused.clone()), user("c", 1)], "failed", auth),
            ("no details", vec![user("c", 1), failed(2, json!({}))], "idle", other),
            ("a retry runs", vec![user("c", 1), failed(2, refused.clone())], "running", None),
            ("a later answer", vec![user("c", 1), failed(2, refused.clone()), answer], "idle", None),
            ("somebody wrote again", vec![user("c", 1), failed(2, refused.clone()), user("u", 3)], "idle", None),
            ("before the command", vec![failed(1, refused.clone()), user("c", 2)], "idle", None),
            ("the command is not on the page", vec![failed(2, refused)], "failed", None),
            ("broken off", vec![user("c", 1), failed(2, json!({"cause": "other", "interrupted": true}))], "idle", None),
        ];
        for (name, messages, status, expected) in cases {
            assert_eq!(failure_after(&json!({"messages": messages}), &json!({"status": status}), "c"), expected, "{name}");
        }
    }

    #[test]
    fn first_turn_is_reported_once_per_waiting_start() {
        let start = |blocked: Option<&str>| Start {
            command_id: "c".into(), manual_key: "k".into(), hint: None, goal: Some("цель".into()), preceding: vec![],
            previous_answer: None, blocked_reason: blocked.map(str::to_owned),
            moves: 0,
        };
        let page = json!({"messages": [user("c", 1), failed(2, json!({"cause": "auth", "httpStatus": 401}))]});
        let status = json!({"status": "failed"});
        let record = ChatRecord { queue: vec![start(None)], ..ChatRecord::new("oc", "session:a") };
        assert_eq!(warning(&record), None);

        let next = reported(&record, &page, &status, Some("session_t")).unwrap();
        assert_eq!((next.version, next.queue.len(), next.runtime.callbacks.len()), (1, 1, 1));
        assert_eq!(next.runtime.callbacks[0].key, "k:first-turn");
        assert!(warning(&next).is_some());
        assert_eq!(reported(&next, &page, &status, Some("session_t")), None, "once");

        let silent = reported(&record, &page, &status, None).unwrap();
        assert!(silent.runtime.callbacks.is_empty() && warning(&silent).is_some(), "no thread to tell, the sweep still says it");
        let blocked = ChatRecord { queue: vec![start(Some("why"))], ..record };
        assert_eq!(reported(&blocked, &page, &status, Some("session_t")), None, "a blocked start has its own warning");
    }
}
