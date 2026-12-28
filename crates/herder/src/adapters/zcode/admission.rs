//! Pure decision for `getMessageAdmission` over one `readSessionEvents` payload.
//! Mirrors the event pass of TS `ZcodeAdapter.getMessageAdmission` (src/adapters/zcode.ts).
//! No I/O, no clock, no environment: the edge passes the payload in and applies the verdict.
use serde_json::{Value, json};
use std::collections::BTreeSet;

const AUTOMATION_PREFIX: &str = "agent-herder:auto:";
const NO_EVIDENCE: &str =
    "В доступной истории ZCode нет подтверждения этого сообщения; повторная отправка запрещена.";
const MAX_FAILURE_CHARS: usize = 384;

/// What the readable native history proves about one input.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Admitted,
    Failed(String),
    Unknown(String),
}

/// Events of a `readSessionEvents` payload: a bare array, or `{events: [...]}`.
/// Non-object entries are dropped, anything else is no events.
pub fn events(payload: &Value) -> Vec<Value> {
    let list = if payload.is_array() {
        payload
    } else {
        &payload["events"]
    };
    list.as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| item.is_object())
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// The event payload itself, then every drained input it carries.
fn inputs(event: &Value) -> Vec<&Value> {
    let payload = &event["payload"];
    std::iter::once(payload)
        .chain(payload["drainedInputs"].as_array().into_iter().flatten())
        .collect()
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

/// The caller id and its automation twin. An id that already carries the prefix is its own twin.
fn identities(input: &str) -> BTreeSet<String> {
    let twin = if input.starts_with(AUTOMATION_PREFIX) {
        input.to_owned()
    } else {
        format!("{AUTOMATION_PREFIX}{input}")
    };
    BTreeSet::from([input.to_owned(), twin])
}

fn belongs(input: &Value, ids: &BTreeSet<String>) -> bool {
    [
        &input["inputId"],
        &input["pendingInputId"],
        &input["sourceCommandId"],
        &input["intent"]["sourceCommandId"],
    ]
    .iter()
    .any(|value| text(value).is_some_and(|s| ids.contains(s)))
}

/// Learn native ids from every event that belongs to the input, in event order.
/// A later event may match an id learned from an earlier one, never the reverse.
fn learn(ids: BTreeSet<String>, events: &[Value]) -> BTreeSet<String> {
    events.iter().flat_map(inputs).fold(ids, |mut ids, input| {
        if belongs(input, &ids) {
            for key in ["inputId", "pendingInputId"] {
                if let Some(id) = text(&input[key]) {
                    ids.insert(id.to_owned());
                }
            }
        }
        ids
    })
}

fn truncate(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_FAILURE_CHARS)
        .collect()
}

/// Native failure detail of a `turn.failed` event, `[code] message` when both exist.
fn failure_detail(event: &Value) -> Option<String> {
    let payload = &event["payload"];
    let error = &payload["error"];
    let raw = if let Some(message) = error.as_str() {
        message.to_owned()
    } else {
        let code = text(&error["code"])
            .or(text(&payload["errorCode"]))
            .map(str::to_owned);
        let message = text(&error["message"])
            .or(text(&payload["errorMessage"]))
            .map(str::to_owned);
        match (code, message) {
            (Some(code), Some(message)) => format!("[{code}] {message}"),
            (Some(code), None) => format!("[{code}]"),
            (None, Some(message)) => message,
            (None, None) => return None,
        }
    };
    Some(truncate(&raw)).filter(|s| !s.is_empty())
}

fn failure_text(session: &str, event: &Value) -> String {
    let detail = failure_detail(event)
        .map(|d| format!(" Native failure: {d}"))
        .unwrap_or_default();
    format!("ZCode принял запрос для {session}, но выполнение завершилось ошибкой.{detail}")
}

const STARTED: [&str; 4] = [
    "turn.completed",
    "turn.started",
    "turn.steerQueued",
    "turn.steerDrained",
];

/// Decide the admission of `input` in `session` from its events alone.
/// A failed turn for the input wins over any admitted-looking event.
pub fn decide(session: &str, input: &str, events: &[Value]) -> Verdict {
    let ids = learn(identities(input), events);
    let mut admitted = false;
    for event in events {
        if !inputs(event).into_iter().any(|item| belongs(item, &ids)) {
            continue;
        }
        match event["type"].as_str() {
            Some("turn.failed") => return Verdict::Failed(failure_text(session, event)),
            Some(kind) if STARTED.contains(&kind) => admitted = true,
            _ => {}
        }
    }
    if admitted {
        Verdict::Admitted
    } else {
        Verdict::Unknown(NO_EVIDENCE.to_owned())
    }
}

/// Verdict of one read. A read error stays visible as the unknown reason.
pub fn verdict(session: &str, input: &str, read: Result<Value, String>) -> Verdict {
    match read {
        Ok(payload) => decide(session, input, &events(&payload)),
        Err(error) => Verdict::Unknown(error),
    }
}

/// Settles a pending journal entry from the native events alone. Only a proven
/// admission clears it; absence stays unknown, so the caller never repeats the send.
pub fn settled_by_events(verdict: &Verdict, input: &str) -> Option<Value> {
    matches!(verdict, Verdict::Admitted).then(|| {
        json!({"state": "admitted", "pending": false, "receipt": {"ok": true, "inputId": input}})
    })
}

/// Final reply. A proven native receipt from the local DB (`db`) is kept as is,
/// because only it carries `receipt`. A DB `failed` never downgrades an events `admitted`.
pub fn settle(verdict: Verdict, db: Option<Value>) -> Value {
    let db_admitted = db.clone().filter(|v| v["state"] == "admitted");
    match verdict {
        Verdict::Failed(error) => json!({"state": "failed", "error": error}),
        Verdict::Admitted => db_admitted.unwrap_or_else(|| json!({"state": "admitted"})),
        Verdict::Unknown(error) => {
            db.unwrap_or_else(|| json!({"state": "unknown", "error": error}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: &str, payload: Value) -> Value {
        json!({"type": kind, "payload": payload})
    }

    #[test]
    fn only_a_proven_admission_settles_a_pending_entry() {
        let cases = [
            (Verdict::Admitted, Some(json!({"state": "admitted", "pending": false,
                "receipt": {"ok": true, "inputId": "i1"}}))),
            (Verdict::Failed("boom".into()), None),
            (Verdict::Unknown("no evidence".into()), None),
        ];
        for (verdict, expected) in cases {
            assert_eq!(settled_by_events(&verdict, "i1"), expected, "{verdict:?}");
        }
    }

    #[test]
    fn events_accept_bare_array_or_wrapped_list_and_drop_non_objects() {
        let bare = json!([{"type": "a"}, 3, null, "x", {"type": "b"}]);
        let wrapped = json!({"events": [{"type": "a"}, []]});
        let cases = [
            (bare, 2),
            (wrapped, 1),
            (json!({"events": "nope"}), 0),
            (json!({"other": []}), 0),
            (json!(null), 0),
        ];
        for (payload, count) in cases {
            assert_eq!(events(&payload).len(), count, "payload {payload}");
        }
    }

    #[test]
    fn decide_table() {
        let auto = "agent-herder:auto:i";
        let cases: Vec<(&str, &str, Vec<Value>, Verdict)> = vec![
            ("no events", "i", vec![], Verdict::Unknown(NO_EVIDENCE.into())),
            ("started own input", "i", vec![ev("turn.started", json!({"inputId": "i"}))], Verdict::Admitted),
            ("completed via sourceCommandId", "i", vec![ev("turn.completed", json!({"sourceCommandId": auto}))], Verdict::Admitted),
            ("intent sourceCommandId", "i", vec![ev("turn.started", json!({"intent": {"sourceCommandId": auto}}))], Verdict::Admitted),
            ("steer queued counts", "i", vec![ev("turn.steerQueued", json!({"inputId": "i"}))], Verdict::Admitted),
            ("steer drained counts", "i", vec![ev("turn.steerDrained", json!({"inputId": "i"}))], Verdict::Admitted),
            ("drained input matches", "i", vec![ev("turn.completed", json!({"drainedInputs": [{"pendingInputId": "i"}]}))], Verdict::Admitted),
            ("other input ignored", "i", vec![ev("turn.completed", json!({"inputId": "other"}))], Verdict::Unknown(NO_EVIDENCE.into())),
            ("progress event is not admission", "i", vec![ev("turn.progress", json!({"inputId": "i"}))], Verdict::Unknown(NO_EVIDENCE.into())),
            ("ids learned from an earlier event", "i", vec![
                ev("turn.queued", json!({"inputId": "i", "pendingInputId": "native-1"})),
                ev("turn.started", json!({"inputId": "native-1"})),
            ], Verdict::Admitted),
            ("failure via id learned from another event", "i", vec![
                ev("turn.queued", json!({"inputId": "i", "pendingInputId": "native-1"})),
                ev("turn.failed", json!({"inputId": "native-1"})),
            ], Verdict::Failed("ZCode принял запрос для s, но выполнение завершилось ошибкой.".into())),
            ("already prefixed id is its own twin", auto, vec![ev("turn.started", json!({"sourceCommandId": auto}))], Verdict::Admitted),
            ("failure for input", "i", vec![ev("turn.failed", json!({"inputId": "i", "error": {"code": "E1", "message": "boom"}}))],
                Verdict::Failed("ZCode принял запрос для s, но выполнение завершилось ошибкой. Native failure: [E1] boom".into())),
            ("failure beats earlier start", "i", vec![
                ev("turn.started", json!({"inputId": "i"})),
                ev("turn.failed", json!({"inputId": "i", "errorMessage": "late"})),
            ], Verdict::Failed("ZCode принял запрос для s, но выполнение завершилось ошибкой. Native failure: late".into())),
            ("failure without detail", "i", vec![ev("turn.failed", json!({"inputId": "i"}))],
                Verdict::Failed("ZCode принял запрос для s, но выполнение завершилось ошибкой.".into())),
            ("failure of other input ignored", "i", vec![ev("turn.failed", json!({"inputId": "other"}))], Verdict::Unknown(NO_EVIDENCE.into())),
        ];
        for (name, input, events, want) in cases {
            assert_eq!(decide("s", input, &events), want, "{name}");
        }
    }

    #[test]
    fn failure_detail_strips_controls_and_caps_length() {
        let long = "x".repeat(1000);
        let event = ev(
            "turn.failed",
            json!({"inputId": "i", "error": format!("a\u{7}b{long}")}),
        );
        let Verdict::Failed(text) = decide("s", "i", &[event]) else {
            panic!("expected failure")
        };
        let detail = text.split("Native failure: ").nth(1).unwrap();
        assert_eq!(detail.chars().count(), MAX_FAILURE_CHARS);
        assert!(detail.starts_with("ab"));
    }

    #[test]
    fn verdict_keeps_read_error_as_unknown_reason() {
        assert_eq!(
            verdict("s", "i", Err("socket closed".into())),
            Verdict::Unknown("socket closed".into())
        );
        assert_eq!(
            verdict("s", "i", Ok(json!({"events": []}))),
            Verdict::Unknown(NO_EVIDENCE.into())
        );
        let started = json!([{"type": "turn.started", "payload": {"inputId": "i"}}]);
        assert_eq!(verdict("s", "i", Ok(started)), Verdict::Admitted);
    }

    #[test]
    fn settle_table() {
        let receipt =
            json!({"state": "admitted", "pending": false, "receipt": {"ok": true, "inputId": "i"}});
        let failed_db = json!({"state": "failed"});
        let cases: Vec<(&str, Verdict, Option<Value>, Value)> = vec![
            (
                "failed verdict",
                Verdict::Failed("e".into()),
                None,
                json!({"state": "failed", "error": "e"}),
            ),
            (
                "failed verdict ignores db",
                Verdict::Failed("e".into()),
                Some(receipt.clone()),
                json!({"state": "failed", "error": "e"}),
            ),
            (
                "admitted without db",
                Verdict::Admitted,
                None,
                json!({"state": "admitted"}),
            ),
            (
                "admitted keeps db receipt",
                Verdict::Admitted,
                Some(receipt.clone()),
                receipt.clone(),
            ),
            (
                "admitted not downgraded by db failure",
                Verdict::Admitted,
                Some(failed_db.clone()),
                json!({"state": "admitted"}),
            ),
            (
                "unknown without db",
                Verdict::Unknown("e".into()),
                None,
                json!({"state": "unknown", "error": "e"}),
            ),
            (
                "unknown plus db failure",
                Verdict::Unknown("e".into()),
                Some(failed_db.clone()),
                failed_db,
            ),
            (
                "unknown plus db admitted",
                Verdict::Unknown("e".into()),
                Some(receipt.clone()),
                receipt,
            ),
        ];
        for (name, verdict, db, want) in cases {
            assert_eq!(settle(verdict, db), want, "{name}");
        }
    }
}
