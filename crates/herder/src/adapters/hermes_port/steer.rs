//! Pure decisions for Hermes `sendActiveMessage` on a Gateway session (TS `sendActiveMessage`).
//! The shell checks the persistent claim, reads the session row, calls `step`, and applies the result.
use serde_json::{Value, json};

const INACTIVE: &str = "skipped_inactive: exact Hermes native turn is unavailable";
const HELD: &str = "Чат явно остановлен";
const NO_BINDING: &str = "Resolve the current Hermes task binding before sending";

const OPTION_KEYS: [&str; 7] = [
    "message",
    "inputId",
    "origin",
    "steer",
    "expectedTaskBinding",
    "activeTurnOnly",
    "queue",
];

/// What the shell does with one steer input.
#[derive(Debug, PartialEq)]
pub(super) enum Step {
    /// Already claimed earlier: answer by receipt only, whatever the session says now.
    Receipt,
    /// Not claimed and not eligible: the refusal is definite, nothing was sent.
    Refuse(Value),
    /// Not claimed and eligible: claim the input, then post this Gateway body.
    Submit(Value),
}

/// Claim check first. Only an unclaimed input reaches the live-turn check in `plan`.
pub(super) fn step(
    id: &str,
    claimed: bool,
    row: &Value,
    expected: Option<&Value>,
    input: &str,
    message: &str,
) -> Step {
    if claimed {
        return Step::Receipt;
    }
    match plan(id, row, expected, input, message) {
        Ok(body) => Step::Submit(body),
        Err(refusal) => Step::Refuse(refusal),
    }
}

/// Steer options: `(inputId, trimmed message, explicit expectedTaskBinding)`. Unknown keys refuse.
/// `activeTurnOnly` is a boolean (always active-only here); `queue` may only be `false`.
pub(super) fn options(o: &Value) -> Option<(&str, &str, Option<&Value>)> {
    let map = o.as_object()?;
    if map.keys().any(|k| !OPTION_KEYS.contains(&k.as_str())) {
        return None;
    }
    if !o.get("activeTurnOnly").is_none_or(Value::is_boolean) {
        return None;
    }
    if !o.get("queue").is_none_or(|q| *q == json!(false)) {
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

    #[test]
    fn complete_active_only_shape_is_accepted() {
        // Exactly what `coordination-active-delivery.ts::sendCurrentTurnOnly` posts:
        // `{...options, activeTurnOnly: true, steer: true}`, with optional `queue: false`.
        let full = json!({
            "message":" go ","inputId":"i","origin":"automation","steer":true,
            "activeTurnOnly":true,"queue":false,"expectedTaskBinding":binding("2")
        });
        assert_eq!(
            options(&full).map(|(i, m, b)| (i, m, b.cloned())),
            Some(("i", "go", Some(binding("2"))))
        );
        let minimal = json!({"message":"go","inputId":"i","activeTurnOnly":true,"steer":true});
        assert_eq!(options(&minimal).map(|(i, m, _)| (i, m)), Some(("i", "go")));
        let queued_off = json!({"message":"go","inputId":"i","queue":false});
        assert_eq!(
            options(&queued_off).map(|(i, m, _)| (i, m)),
            Some(("i", "go"))
        );
    }

    #[test]
    fn queueing_and_non_boolean_active_flags_still_refuse() {
        for bad in [
            json!({"message":"go","inputId":"i","queue":true}),
            json!({"message":"go","inputId":"i","queue":"no"}),
            json!({"message":"go","inputId":"i","activeTurnOnly":"yes"}),
            json!({"message":"go","inputId":"i","activeTurnOnly":1}),
        ] {
            assert!(options(&bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn existing_claim_is_receipt_only_whatever_the_session_says() {
        let held = {
            let mut row = live("running");
            row["human_stop"] = json!({"held":true});
            row
        };
        let ended = live("idle");
        for row in [live("running"), held, ended, Value::Null] {
            assert_eq!(
                step("agent:a", true, &row, None, "i", "go"),
                Step::Receipt,
                "{row}"
            );
        }
    }

    #[test]
    fn unclaimed_input_follows_the_live_turn_check() {
        let row = live("running");
        assert_eq!(
            step("agent:a", false, &row, None, "i", "go"),
            Step::Submit(plan("agent:a", &row, None, "i", "go").unwrap())
        );
        assert_eq!(
            step("agent:a", false, &live("idle"), None, "i", "go"),
            Step::Refuse(plan("agent:a", &live("idle"), None, "i", "go").unwrap_err())
        );
        assert_eq!(
            step("agent:a", false, &Value::Null, None, "i", "go"),
            Step::Refuse(plan("agent:a", &Value::Null, None, "i", "go").unwrap_err())
        );
    }
}
