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

fn config() -> Config {
    Config {
        host: "h".into(),
        server_root: "/r".into(),
        cwd: "/w".into(),
        create_model: None,
        tasks_index_db: "/t".into(),
        native_db: "/n".into(),
        window_ms: 1,
        state_dir: Some("/s".into()),
        generation: Some(4),
        human_stop_store: "/h".into(),
    }
}

#[test]
fn writer_contract_table() {
    let ready = Facts { state_dir_is_dir: true, hold_wired: true };
    let cases: Vec<(Config, Facts, Result<(), &str>)> = vec![
        (config(), ready, Ok(())),
        (config(), Facts { hold_wired: false, ..ready }, Err(HOLD_UNWIRED)),
        (config(), Facts { state_dir_is_dir: false, ..ready }, Err(STORE_UNREADABLE)),
        (Config { state_dir: None, ..config() }, ready, Err(NO_WRITER_CONTRACT)),
        (Config { generation: None, ..config() }, ready, Err(NO_WRITER_CONTRACT)),
        (
            Config { create_model: Some("m".into()), ..config() },
            ready,
            Ok(()),
        ),
    ];
    for (config, facts, expected) in cases {
        assert_eq!(contract(&config, facts), expected, "{config:?}");
    }
}

#[test]
fn sync_refusals_map_to_the_reason_and_invalid_input_to_a_plain_denial() {
    use crate::adapters::zcode::write_route::Reject;
    let route = reject(Reject::Route("wait".into()));
    assert_eq!(route.data, Some(json!({"reason": "wait"})));
    assert_eq!(reject(Reject::Attachments).data, Some(json!({"reason": ATTACHMENTS_PENDING})));
    let invalid = reject(Reject::Invalid);
    assert_eq!(invalid.code, DENIED.code);
    assert_eq!(invalid.data, None);
}

#[test]
fn a_cold_verdict_maps_to_a_refusal_or_an_unknown_fault_with_its_reason() {
    let refusal = verdict_fault(Verdict::Refused("not submitted".into()));
    assert_eq!(refusal.code, -32000);
    assert_eq!(refusal.data, Some(json!({"reason": "not submitted"})));
    let unknown = verdict_fault(Verdict::Unknown("do not retry".into()));
    assert_eq!(unknown.code, -32001);
    assert_eq!(unknown.data, Some(json!({"reason": "do not retry"})));
}
