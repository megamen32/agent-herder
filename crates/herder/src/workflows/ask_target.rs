//! Pure choice of the session an `agent.ask` is delivered to. An ask that names a `session` (an
//! autopilot ask to its role chat) is delivered to that session; every other ask creates a named
//! child session, as before. The dispatch edge that acts on this is `app_dispatch.rs`.
use crate::{domain::harness_caps::HarnessCaps, mcp::catalog};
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

/// Which application port an ask is delivered through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port {
    /// The workflow host's own owner instance.
    Local,
    /// Every owner instance of the process; each call runs as that owner, like the operator panel.
    Fleet,
}

/// Pure: the port of an ask. A child on another instance, and a role session (an existing chat that
/// usually lives on another owner's instance and was created by that owner), go through the fleet,
/// where the owner of the session authorises the delivery. Without a fleet (a single-owner process)
/// a role session keeps the local port, as before; a remote child has no way there.
pub fn port(remote_instance: bool, role_session: bool, fleet: bool) -> Option<Port> {
    match (remote_instance, role_session, fleet) {
        (true, _, false) => None,
        (true, _, true) | (false, true, true) => Some(Port::Fleet),
        (false, _, _) => Some(Port::Local),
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

/// Pure: whether a workflow created the session of this ask. A retry that goes on in an earlier
/// session keeps what was recorded about that session, whatever its own arguments say.
pub fn created_child(continued: &Value, given: &Target) -> bool {
    if continued["session_ref"].is_string() {
        continued["created_child"] == true
    } else {
        *given == Target::Create
    }
}

/// Pure: how to put away the child of an answered ask. Only a session the ask created itself, and
/// only where a finished session goes on spending. It can still be read, messaged and restored.
pub fn archive_answered(dispatch: &Value, caps: &HarnessCaps, ask: &str) -> Option<catalog::Request> {
    let session_ref = dispatch["session_ref"].as_str()?;
    (caps.idle_session_costs && dispatch["created_child"] == true).then(|| {
        catalog::Request::Session(catalog::Session::Archive {
            session_ref: session_ref.to_owned(),
            request_key: format!("{ask}:archive"),
        })
    })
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
    fn ask_port_table() {
        for (remote, role, fleet, expected) in [
            (false, false, false, Some(Port::Local)),
            (false, false, true, Some(Port::Local)),
            (false, true, false, Some(Port::Local)),
            (false, true, true, Some(Port::Fleet)),
            (true, false, true, Some(Port::Fleet)),
            (true, true, true, Some(Port::Fleet)),
            (true, false, false, None),
            (true, true, false, None),
        ] {
            assert_eq!(port(remote, role, fleet), expected, "remote={remote} role={role} fleet={fleet}");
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

    #[test]
    fn a_continued_session_keeps_its_origin() {
        let role = Target::Existing("session:a".into());
        let foreign = json!({"session_ref": "session:a", "created_child": false});
        let own = json!({"session_ref": "session:a", "created_child": true});
        for (continued, given, expected) in [
            (&Value::Null, &Target::Create, true),
            (&Value::Null, &role, false),
            (&foreign, &Target::Create, false),
            (&own, &Target::Create, true),
            (&json!({"session_ref": "session:a"}), &Target::Create, false),
        ] {
            assert_eq!(created_child(continued, given), expected, "{continued} {given:?}");
        }
    }

    #[test]
    fn only_an_own_child_that_goes_on_spending_is_archived() {
        let spends = HarnessCaps { idle_session_costs: true, ..Default::default() };
        let own = json!({"session_ref": "session:a", "created_child": true});
        for (dispatch, caps, archived) in [
            (own.clone(), &spends, true),
            (own, &HarnessCaps::default(), false),
            (json!({"session_ref": "session:a", "created_child": false}), &spends, false),
            (json!({"session_ref": "session:a"}), &spends, false),
            (json!({"created_child": true}), &spends, false),
        ] {
            assert_eq!(archive_answered(&dispatch, caps, "run:0").is_some(), archived, "{dispatch}");
        }
    }
}
