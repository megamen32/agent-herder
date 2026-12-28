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
        Some("msg-1".into()),
    )
    .unwrap();
    assert_eq!(admitted["acceptedStateRevision"], 2);
    assert_eq!(admitted["admitted"], true);
    assert_eq!(admitted["nativeInputMessageId"], "msg-1");
    let unknown = sync_reply(Outcome::Failed(send_sync::OUTCOME_UNKNOWN.into()), "i", None).unwrap_err();
    assert_eq!(unknown.code, UNKNOWN.code);
    let refusal = sync_reply(Outcome::Refused(send_sync::HELD_REFUSAL.into()), "i", None).unwrap_err();
    assert_eq!(refusal.code, DENIED.code);
    assert_eq!(refusal.data, Some(json!({"reason": send_sync::HELD_REFUSAL})));
    let failed = sync_reply(Outcome::Failed("boom".into()), "i", None).unwrap_err();
    assert_eq!(failed.code, DENIED.code);
}

#[test]
fn a_pending_turn_is_admitted_and_a_failed_turn_says_it_was_admitted() {
    let admitted = Admitted { turn_id: None, state_revision: None };
    let pending = sync_reply(Outcome::Pending(admitted.clone()), "i", Some("msg".into())).unwrap();
    assert_eq!(pending["pending"], true);
    assert!(pending.get("nativeInputMessageId").is_none(), "{pending}");
    let failed = sync_reply(Outcome::TurnFailed("turn".into()), "i", None).unwrap_err();
    assert_eq!(failed.code, DENIED.code);
    assert_eq!(failed.data, Some(json!({"reason": "turn", "admitted": true, "nonRetryable": true})));
    let with_receipt = sync_reply(Outcome::TurnFailed("turn".into()), "i", Some("msg".into())).unwrap_err();
    assert_eq!(with_receipt.data, Some(json!({"reason":"turn","admitted":true,"nonRetryable":true,"nativeInputMessageId":"msg","inputId":"i"})));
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

#[test]
fn failed_turn_retains_existing_native_message_from_exact_session_and_command() {
    let dir=tempfile::tempdir().unwrap();
    let db=dir.path().join("native.sqlite");
    let conn=rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("CREATE TABLE message(id TEXT,session_id TEXT,data TEXT,sequence INTEGER);
       CREATE TABLE turn_usage(session_id TEXT,user_message_id TEXT,status TEXT,started_at INTEGER);").unwrap();
    for (id,session,command,role,order) in [
        ("expected","fixture-session","fixture-command","user",1),
        ("other-session","other","fixture-command","user",2),
        ("other-command","fixture-session","other","user",3),
        ("assistant","fixture-session","fixture-command","assistant",4),
    ] {
        let payload=json!({"role":role,"anchor":{"sourceCommandId":command}}).to_string();
        conn.execute("INSERT INTO message VALUES(?1,?2,?3,?4)",rusqlite::params![id,session,payload,order]).unwrap();
        conn.execute("INSERT INTO turn_usage VALUES(?1,?2,'failed',?3)",rusqlite::params![session,id,order]).unwrap();
    }
    drop(conn);
    let outcome=Outcome::TurnFailed("fixture turn failed".into());
    assert_eq!(send_sync::native::user_message(&db,"fixture-session","fixture-command"),None);
    let admitted=Outcome::Admitted(Admitted{turn_id:None,state_revision:None});
    assert_eq!(send_sync::native::user_message_for_outcome(&db,"fixture-session","fixture-command",&admitted),None);
    let receipt=send_sync::native::user_message_for_outcome(&db,"fixture-session","fixture-command",&outcome);
    assert_eq!(send_sync::native::user_message_for_outcome(&db,"fixture-session","unknown-command",&outcome),None);
    let fault=sync_reply(outcome,"i",receipt).unwrap_err();
    assert_eq!(fault.data.unwrap()["nativeInputMessageId"],"expected");
}

#[test]
fn cold_repeat_returns_saved_receipt() {
    use crate::domain::address::{InstanceRef, NodeRef};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let store = Store::new(dir.path(), "test-host", "test-instance").unwrap();
    let mut journal = store.load().unwrap();
    let options = json!({"inputId": "repeat-input", "message": "hello", "queue": true});
    let mark = cold_key(&options, "session", "/workspace").expect("valid cold envelope");
    let receipt = json!({"ok": true, "admitted": true, "inputId": "repeat-input", "pending": true, "nonRetryable": true});
    journal.sessions.insert(mark.clone(), "session".into());
    journal.receipts.insert(mark.clone(), receipt.to_string());
    let instance = ZcodeInstance::new(
        InstanceRef { node: NodeRef("test-node".into()), instance_id: "test-instance".into() },
        dir.path().to_path_buf(),
    ).unwrap();
    let effects = std::sync::Arc::new(AtomicUsize::new(0));
    let observed = effects.clone();
    let writes = Writes {
        instance,
        default_cwd: "/workspace".into(),
        created: Mutex::new(HashMap::new()),
        native: dir.path().join("absent-native.sqlite"),
        store,
        generation: journal.generation,
        pin: None,
        hold: Box::new(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
            panic!("repeat must not enter the send effect")
        }),
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let before = serde_json::to_value(writes.store.load().unwrap()).unwrap();
    let mut changed = options.clone();
    changed["message"] = json!("different content");
    let mut unknown = journal.clone();
    unknown.receipts.remove(&mark);
    let mut pending = unknown.clone();
    pending.pending = Some(mark.clone());
    for (state, request) in [(&journal, &changed), (&unknown, &options), (&pending, &options)] {
        let fault = writes.cold(&rt, state, "session", request, "/workspace").unwrap_err();
        assert_eq!(fault.data, Some(json!({"reason": write_route::REPEATED_INPUT})));
    }
    let actual = writes.cold(&rt, &journal, "session", &options, "/workspace");
    assert_eq!(effects.load(Ordering::SeqCst), 0);
    assert_eq!(serde_json::to_value(writes.store.load().unwrap()).unwrap(), before);
    assert_eq!(actual.ok(), Some(receipt));
}
