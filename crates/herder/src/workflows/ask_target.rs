//! Pure choice of the session an `agent.ask` is delivered to. An ask that names a `session` (an
//! autopilot ask to its role chat) is delivered to that session; every other ask creates a named
//! child session, as before. The dispatch edge that acts on this is `app_dispatch.rs`.
use serde_json::{Value, json};

/// Refusal code of a role session that the delivery could not reach. Nothing was sent.
pub const UNRESOLVED: &str = "role_session_unresolved";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Deliver to this existing session ref; no child is created.
    Existing(String),
    /// Create a named child session and deliver to it.
    Create,
}

/// Pure: where an ask goes. A given session is used as it is; an absent or blank one creates a child.
pub fn target(session: Option<&str>) -> Target {
    match session.map(str::trim).filter(|session| !session.is_empty()) {
        Some(session) => Target::Existing(session.to_owned()),
        None => Target::Create,
    }
}

/// Pure: the refusal recorded when a delivery to a given session did not land. The chat's own
/// structured refusal is kept; one without an `effect` is recorded as `effect: none`. No refusal
/// at all means the session could not be reached, so the refusal is `UNRESOLVED`.
pub fn not_sent(refusal: Option<Value>) -> Value {
    match refusal {
        Some(Value::Object(mut fields)) => {
            fields.entry("effect").or_insert_with(|| json!("none"));
            Value::Object(fields)
        }
        _ => json!({"code": UNRESOLVED, "effect": "none"}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ask_target_table() {
        let role = "session:658205bab6d4f8df9448eb1a0a302521";
        let cases: [(Option<&str>, Target); 5] = [
            (Some(role), Target::Existing(role.into())),
            (Some("  session:r  "), Target::Existing("session:r".into())),
            (Some(""), Target::Create),
            (Some("   "), Target::Create),
            (None, Target::Create),
        ];
        for (session, expected) in cases {
            assert_eq!(target(session), expected, "{session:?}");
        }
    }

    #[test]
    fn ask_not_sent_refusal_table() {
        let cases = [
            (None, json!({"code": UNRESOLVED, "effect": "none"})),
            (
                Some(json!({"code": "session_unbound", "effect": "none"})),
                json!({"code": "session_unbound", "effect": "none"}),
            ),
            (
                Some(json!({"code": "invalid_request"})),
                json!({"code": "invalid_request", "effect": "none"}),
            ),
            (
                Some(json!({"code": "x", "effect": "partial"})),
                json!({"code": "x", "effect": "partial"}),
            ),
            (
                Some(json!("text")),
                json!({"code": UNRESOLVED, "effect": "none"}),
            ),
        ];
        for (refusal, expected) in cases {
            assert_eq!(not_sent(refusal.clone()), expected, "{refusal:?}");
        }
    }
}
