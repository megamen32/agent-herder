use super::super::super::create_recovery::RecoveredCreate;
use super::{GateError, named_create_recovery_response};
use crate::domain::address::{InstanceRef, NodeRef, SessionAddress, SessionRef};

#[test]
fn named_recovery_table_classifies_outcomes_without_io() {
    let cases: Vec<(Result<Result<RecoveredCreate, GateError>, ()>, &str, &str)> = vec![
        (Ok(Ok(RecoveredCreate::Missing)), "create_outcome_unknown", ""),
        (
            Ok(Ok(RecoveredCreate::Created {
                native_input: None,
                task_id: "task".to_string(),
                session: SessionRef("session-ref".to_string()),
                address: SessionAddress {
                    instance: InstanceRef {
                        node: NodeRef("node".to_string()),
                        instance_id: "instance".to_string(),
                    },
                    native_session_id: "native".to_string(),
                },
            })),
            "",
            "created",
        ),
        (
            Ok(Ok(RecoveredCreate::DefinitelyNotSent {
                task_id: "task".to_string(),
                diagnostic: None,
            })),
            "create_not_sent",
            "",
        ),
        (
            Ok(Err(GateError::IdempotencyConflict)),
            "idempotency_conflict",
            "",
        ),
        (Ok(Err(GateError::Busy)), "scope_busy", ""),
        (Ok(Err(GateError::Store)), "create_outcome_unknown", ""),
        (Err(()), "create_outcome_unknown", ""),
    ];
    for (input, code, state) in cases {
        let observed = named_create_recovery_response(input, "named-intent:abc", "/tmp/cwd", &[])
            .structured_content
            .expect("structured body");
        assert_eq!(
            observed.get("code").and_then(|v| v.as_str()).unwrap_or(""),
            code
        );
        assert_eq!(
            observed.get("state").and_then(|v| v.as_str()).unwrap_or(""),
            state
        );
    }
}
