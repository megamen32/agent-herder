//! Pure recovery decisions for an autopilot ask whose delivery receipt is unknown.
//! The role chat is read by the edge; this module only decides what that observation permits.

use serde_json::{json, Value};

pub const RECORDED_UNKNOWN: &str = "delivery outcome unknown: receipt deadline elapsed";
/// Three role-chat checks before the next keyed ask. The first two are looks; the third is the
/// backoff before the new request. Each newly keyed attempt starts this schedule again.
pub const PAUSES_MIN: [u64; 3] = [1, 3, 8];
pub const MAX_ABSENT_LOOKS: u8 = 2;
pub const MAX_ATTEMPT: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatState {
    Present,
    Absent,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Wait,
    Look,
    AskAgain,
    GiveUp,
}

/// The role-chat observation after an unknown delivery.
pub fn chat_state(page: &Value, prompt: &str) -> ChatState {
    if page["code"].is_string() || page["isError"] == true || page["omitted"] == true {
        return ChatState::Unavailable;
    }
    let Some(messages) = page["messages"].as_array() else {
        return ChatState::Unavailable;
    };
    let mut found = false;
    for message in messages {
        if message["role"].as_str() == Some("user") && message["text"].as_str() == Some(prompt) {
            found = true;
        } else if found && message["role"].as_str() == Some("assistant") {
            return ChatState::Present;
        }
    }
    if found {
        ChatState::Present
    } else {
        ChatState::Absent
    }
}

/// An answer after the exact prompt, when the role has finished one.
pub fn answer(page: &Value, prompt: &str) -> Option<String> {
    if page["omitted"] == true {
        return None;
    }
    let messages = page["messages"].as_array()?;
    let mut found = false;
    for message in messages {
        if message["role"].as_str() == Some("user") && message["text"].as_str() == Some(prompt) {
            found = true;
        } else if found && message["role"].as_str() == Some("assistant") {
            let text = message["text"].as_str()?.trim();
            if !text.is_empty() {
                return Some(text.to_owned());
            }
        }
    }
    None
}

/// Stored recovery fields in the ended ask's result.
pub fn look_state(result: &Value) -> (u8, u64, ChatState) {
    let recovery = &result["autopilot_unknown_recovery"];
    let state = match recovery["state"].as_str() {
        Some("present") => ChatState::Present,
        Some("unavailable") => ChatState::Unavailable,
        _ => ChatState::Absent,
    };
    (
        recovery["absent_looks"]
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .unwrap_or(0),
        recovery["last_checked_ms"].as_u64().unwrap_or(0),
        state,
    )
}

/// The next pure action. An unreadable look is recorded but never counts as an absent look.
pub fn decide(
    attempt: u32,
    absent_looks: u8,
    last_checked_ms: u64,
    state: ChatState,
    now_ms: u64,
) -> Decision {
    let index = usize::from(absent_looks.min(MAX_ABSENT_LOOKS));
    let due = last_checked_ms.saturating_add(PAUSES_MIN[index] * 60_000);
    if now_ms < due {
        return Decision::Wait;
    }
    match state {
        ChatState::Present | ChatState::Unavailable => Decision::Look,
        ChatState::Absent if absent_looks < MAX_ABSENT_LOOKS => Decision::Look,
        ChatState::Absent if attempt < MAX_ATTEMPT => Decision::AskAgain,
        ChatState::Absent => Decision::GiveUp,
    }
}

/// Persist an observation without changing an unreadable look count.
pub fn observed(result: &Value, state: ChatState, now_ms: u64) -> Value {
    let (absent, _, _) = look_state(result);
    let absent = if state == ChatState::Absent {
        absent.saturating_add(1)
    } else {
        absent
    };
    let mut next = result.clone();
    next["autopilot_unknown_recovery"] = json!({
        "absent_looks": absent,
        "last_checked_ms": now_ms,
        "state": match state {
            ChatState::Present => "present",
            ChatState::Absent => "absent",
            ChatState::Unavailable => "unavailable",
        },
    });
    next
}

/// Mark an ask ready for the normal admission path under its next request key.
pub fn retry_ready(result: &Value) -> bool {
    result["autopilot_unknown_recovery"]["state"] == "retry_ready"
}

/// A give-up marker lets the executor make progress without pretending the role answered.
pub fn gave_up(result: &Value) -> bool {
    result["autopilot_unknown_recovery"]["state"] == "gave_up"
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_role_ask_decision_table() {
        let cases = [
            (
                "first look is delayed",
                1,
                0,
                1_000,
                ChatState::Absent,
                1_000,
                Decision::Wait,
            ),
            (
                "first absent look",
                1,
                0,
                0,
                ChatState::Absent,
                60_000,
                Decision::Look,
            ),
            (
                "second absent look",
                1,
                1,
                60_000,
                ChatState::Absent,
                240_000,
                Decision::Look,
            ),
            (
                "reask follows the two absent looks",
                1,
                2,
                240_000,
                ChatState::Absent,
                720_000,
                Decision::AskAgain,
            ),
            (
                "a question waits for its answer",
                1,
                0,
                0,
                ChatState::Present,
                60_000,
                Decision::Look,
            ),
            (
                "an unreadable role chat is looked at again",
                1,
                0,
                0,
                ChatState::Unavailable,
                60_000,
                Decision::Look,
            ),
            (
                "later keyed attempts use the same bounded schedule",
                2,
                2,
                240_000,
                ChatState::Absent,
                720_000,
                Decision::AskAgain,
            ),
            (
                "the bounded schedule ends",
                MAX_ATTEMPT,
                2,
                240_000,
                ChatState::Absent,
                720_000,
                Decision::GiveUp,
            ),
        ];
        for (name, attempt, absent, checked, state, now, expected) in cases {
            assert_eq!(
                decide(attempt, absent, checked, state, now),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn recorded_receipt_deadline_is_the_unknown_case() {
        assert_eq!(
            RECORDED_UNKNOWN,
            "delivery outcome unknown: receipt deadline elapsed"
        );
        assert_eq!(
            look_state(
                &json!({"autopilot_unknown_recovery": {"absent_looks": 2, "last_checked_ms": 7}})
            ),
            (2, 7, ChatState::Absent)
        );
    }

    #[test]
    fn role_chat_answer_table() {
        let page = json!({"messages": [
            {"role": "user", "text": "DONE"},
            {"role": "assistant", "text": "   "},
            {"role": "assistant", "text": "answer"}
        ]});
        assert_eq!(chat_state(&page, "DONE"), ChatState::Present);
        assert_eq!(answer(&page, "DONE").as_deref(), Some("answer"));
        assert_eq!(
            chat_state(
                &json!({"messages": [{"role": "user", "text": "other"}]}),
                "DONE"
            ),
            ChatState::Absent
        );
        assert_eq!(
            chat_state(&json!({"code": "owner_read_timeout"}), "DONE"),
            ChatState::Unavailable
        );
    }
}
