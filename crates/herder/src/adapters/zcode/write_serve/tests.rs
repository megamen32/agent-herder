use super::*;
use crate::adapters::zcode::send_plan::Admitted;

#[test]
fn only_the_writer_methods_are_routed_to_the_writer() {
    assert_eq!(
        METHODS,
        &[
            "createSession",
            "sendMessage",
            "cancelTurn",
            "getMessageAdmission"
        ]
    );
    assert!(!METHODS.contains(&"listSessions"));
}

#[test]
fn sync_outcomes_map_to_the_exact_reply_or_fault() {
    let admitted = sync_reply(
        Outcome::Admitted(Admitted {
            turn_id: None,
            state_revision: Some(2),
        }),
        "i",
    )
    .unwrap();
    assert_eq!(admitted["acceptedStateRevision"], 2);
    assert_eq!(admitted["admitted"], true);
    let unknown = sync_reply(Outcome::Failed(send_sync::OUTCOME_UNKNOWN.into()), "i").unwrap_err();
    assert_eq!(unknown.code, UNKNOWN.code);
    let refusal = sync_reply(Outcome::Refused(send_sync::HELD_REFUSAL.into()), "i").unwrap_err();
    assert_eq!(refusal.code, DENIED.code);
    assert_eq!(
        refusal.data,
        Some(json!({"reason": send_sync::HELD_REFUSAL}))
    );
    let failed = sync_reply(Outcome::Failed("boom".into()), "i").unwrap_err();
    assert_eq!(failed.code, DENIED.code);
}
