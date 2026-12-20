//! Pure decisions for Hermes `sendActiveMessage` on a Gateway session (TS `sendActiveMessage`).
//! The shell reads the session row, calls `plan`, and posts the body it returns.
use serde_json::{Value, json};

const INACTIVE: &str = "skipped_inactive: exact Hermes native turn is unavailable";
const HELD: &str = "Чат явно остановлен";
const NO_BINDING: &str = "Resolve the current Hermes task binding before sending";

const OPTION_KEYS: [&str; 5] = [
    "message",
    "inputId",
    "origin",
    "steer",
    "expectedTaskBinding",
];

/// Steer options: `(inputId, trimmed message, explicit expectedTaskBinding)`. Unknown keys refuse.
pub(super) fn options(o: &Value) -> Option<(&str, &str, Option<&Value>)> {
    let map = o.as_object()?;
    if map.keys().any(|k| !OPTION_KEYS.contains(&k.as_str())) {
        return None;
    }
    let message = o["message"].as_str()?.trim();
    let input = o["inputId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if message.is_empty() {
        return None;
    }
    let binding = o.get("expectedTaskBinding").filter(|b| !b.is_null());
    Some((input, message, binding))
}

fn live_text(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty())
}

/// The Gateway `steer` body, or the refusal reply that TS returns without calling the Gateway.
/// The exact turn (token, native turn and session ids) must still be running on this row.
pub(super) fn plan(
    id: &str,
    row: &Value,
    expected: Option<&Value>,
    input: &str,
    message: &str,
) -> Result<Value, Value> {
    let refuse = |error: &str| json!({"ok":false,"inputId":input,"notSubmitted":true,"nonRetryable":true,"error":error});
    let meta = &row["meta"];
    let live = row["status"] == "running"
        && live_text(&meta["activeTurnToken"])
        && live_text(&meta["nativeActiveTurnId"])
        && live_text(&meta["nativeSessionId"]);
    if !live {
        return Err(refuse(INACTIVE));
    }
    if row["human_stop"]["held"] == true {
        return Err(refuse(HELD));
    }
    let binding = expected
        .filter(|b| !b.is_null())
        .or(Some(&meta["taskBinding"]).filter(|b| !b.is_null()));
    let Some(binding) = binding else {
        return Err(refuse(NO_BINDING));
    };
    Ok(json!({
        "op": "steer",
        "session_key": id,
        "input_id": input,
        "message": message,
        "expected_binding": binding,
        "expected_turn_token": meta["activeTurnToken"],
        "expected_native_turn_id": meta["nativeActiveTurnId"],
        "expected_native_session_id": meta["nativeSessionId"],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(generation: &str) -> Value {
        json!({"name":"x","cwd":"/w","generation":generation})
    }

    fn live(status: &str) -> Value {
        json!({
            "id":"agent:a","status":status,
            "meta":{
                "activeTurnToken":"tok","nativeActiveTurnId":"turn-1","nativeSessionId":"ns-1",
                "taskBinding":binding("1")
            }
        })
    }

    #[test]
    fn options_table() {
        let cases: [(Value, Option<(&str, &str)>); 7] = [
            (
                json!({"message":" go ","inputId":"i","steer":true}),
                Some(("i", "go")),
            ),
            (
                json!({"message":"go","inputId":"i","origin":{"kind":"x"}}),
                Some(("i", "go")),
            ),
            (
                json!({"message":"go","inputId":"i","expectedTaskBinding":binding("2")}),
                Some(("i", "go")),
            ),
            (json!({"message":"go"}), None),
            (json!({"inputId":"i","message":"  "}), None),
            (json!({"inputId":"i","message":"go","queue":true}), None),
            (json!({"inputId":"i","message":"go","other":1}), None),
        ];
        for (o, expected) in cases {
            assert_eq!(options(&o).map(|(i, m, _)| (i, m)), expected, "{o}");
        }
        let explicit = json!({"message":"go","inputId":"i","expectedTaskBinding":binding("2")});
        assert_eq!(
            options(&explicit).and_then(|(_, _, b)| b).cloned(),
            Some(binding("2"))
        );
        assert_eq!(
            options(&json!({"message":"go","inputId":"i"})).and_then(|(_, _, b)| b),
            None
        );
    }

    #[test]
    fn plan_builds_the_gateway_body_from_the_live_turn() {
        let row = live("running");
        let body = plan("agent:a", &row, None, "i", "go").unwrap();
        assert_eq!(
            body,
            json!({
                "op":"steer","session_key":"agent:a","input_id":"i","message":"go",
                "expected_binding":binding("1"),"expected_turn_token":"tok",
                "expected_native_turn_id":"turn-1","expected_native_session_id":"ns-1"
            })
        );
        let explicit = binding("9");
        let body = plan("agent:a", &row, Some(&explicit), "i", "go").unwrap();
        assert_eq!(body["expected_binding"], explicit);
    }

    #[test]
    fn plan_refuses_without_a_live_exact_turn() {
        let refusal = |error: &str| json!({"ok":false,"inputId":"i","notSubmitted":true,"nonRetryable":true,"error":error});
        let mut missing_session = live("running");
        missing_session["meta"]
            .as_object_mut()
            .unwrap()
            .remove("nativeSessionId");
        let mut held = live("running");
        held["human_stop"] = json!({"held":true});
        let mut no_binding = live("running");
        no_binding["meta"]
            .as_object_mut()
            .unwrap()
            .remove("taskBinding");
        let cases = [
            (live("idle"), INACTIVE),
            (missing_session, INACTIVE),
            (held, HELD),
            (no_binding, NO_BINDING),
        ];
        for (row, error) in cases {
            assert_eq!(plan("agent:a", &row, None, "i", "go"), Err(refusal(error)));
        }
        assert!(plan("agent:a", &Value::Null, None, "i", "go").is_err());
    }
}
