//! Parity of the Rust `herder_zcode_ahap` binary with what the retired TypeScript ZCode runner
//! (`src/ahap-zcode-runner.ts`, removed with the TS adapter) declared and served. The declared
//! set is the `initialize` contract of that runner: init, createSession, sendMessage, getSession,
//! getSessionMessages, listSessions, getRawTranscript, listProjects, archiveSession and
//! getQueuedContinuationState. The retired runner had no enabled control flags; the Rust
//! writer now declares its existing UI controls explicitly. The fake native server and the
//! driver come from `support/zcode_fake.rs`; each test gets its own temporary home.
#[path = "support/zcode_fake.rs"]
mod zcode_fake;

use serde_json::{Value, json};
use zcode_fake::*;

/// Methods the TS runner advertised, in its own `initialize` order.
const TS_DECLARED_METHODS: [&str; 10] = [
    "init",
    "createSession",
    "sendMessage",
    "getSession",
    "getSessionMessages",
    "listSessions",
    "getRawTranscript",
    "listProjects",
    "archiveSession",
    "getQueuedContinuationState",
];

/// `JSON-RPC` error code of a reply, or `None` for a success reply.
fn error_code(reply: &Value) -> Option<i64> {
    reply
        .get("error")
        .map(|error| error["code"].as_i64().unwrap_or_default())
}

fn capabilities(init: &Value) -> &Value {
    &init["result"]["capabilities"]
}

fn advertised_methods(init: &Value) -> Vec<String> {
    capabilities(init)["methods"]
        .as_array()
        .expect("methods array")
        .iter()
        .map(|method| method.as_str().unwrap_or_default().to_owned())
        .collect()
}

fn rpc(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

/// `(id, error code)` of every reply, so one failing request shows all the others too.
fn codes(replies: &[Value]) -> Vec<(u64, Option<i64>)> {
    replies
        .iter()
        .map(|reply| (reply["id"].as_u64().unwrap_or_default(), error_code(reply)))
        .collect()
}

/// The TS runner answered every malformed request below with JSON-RPC -32602.
fn invalid_params(requests: &[Value]) -> Vec<(u64, Option<i64>)> {
    requests
        .iter()
        .map(|request| (request["id"].as_u64().unwrap_or_default(), Some(-32602)))
        .collect()
}

#[test]
fn every_method_the_ts_runner_declared_is_served() {
    let fixture = Fixture::new();
    let (init, _) = run_writer(&fixture, &[]);
    let methods = advertised_methods(&init);
    for method in TS_DECLARED_METHODS {
        assert!(
            methods.iter().any(|m| m == method),
            "{method} missing from {methods:?}"
        );
    }
}

#[test]
fn cold_continuation_is_declared_with_the_ts_contract_name() {
    let fixture = Fixture::new();
    let (init, _) = run_writer(&fixture, &[]);
    assert_eq!(
        capabilities(&init)["nativeAutomaticContinuation"],
        "cold-queue-subscription-v1",
        "{init}"
    );
}

#[test]
fn sync_delivery_mode_is_declared_as_the_ts_runner_declared_it() {
    // The TS runner declared ["queue", "sync", "steer"]. The Rust writer serves the sync
    // send (`queue: false`) but its initialize reply omits "sync".
    let fixture = Fixture::new();
    let (init, _) = run_writer(&fixture, &[]);
    let modes = &capabilities(&init)["deliveryModes"];
    assert!(
        modes
            .as_array()
            .is_some_and(|m| m.iter().any(|v| v == "sync")),
        "deliveryModes {modes} lacks sync; TS declared [queue, sync, steer]"
    );
}

#[test]
fn quota_wait_is_declared_as_the_ts_runner_declared_it() {
    // The TS runner declared quotaWait: true and quotaFallback: true. The Rust writer
    // advertises quotaFallback only, so the core cannot choose waiting for a ZCode quota.
    let fixture = Fixture::new();
    let (init, _) = run_writer(&fixture, &[]);
    assert_eq!(capabilities(&init)["quotaWait"], true, "{init}");
    assert_eq!(capabilities(&init)["quotaFallback"], true, "{init}");
}

#[test]
fn writer_declares_only_supported_ui_controls() {
    let fixture = Fixture::new();
    let (init, _) = run_writer(&fixture, &[]);
    assert_eq!(
        capabilities(&init)["controlCapabilities"],
        json!({
            "autopilot": true,
            "continueByMessage": true,
            "indexedSearch": true,
            "steer": true,
        }),
        "{init}"
    );
}

#[test]
fn invalid_delivery_options_are_refused_before_any_native_call() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let both = json!({"inputId": "p1", "message": "hi", "queue": true, "steer": true});
    let no_input = json!({"message": "hi", "queue": false});
    let start = json!({"inputId": "p3", "message": "hi", "queue": false, "start": true});
    let no_queue = json!({"inputId": "p4", "message": "hi"});
    let requests = [both, no_input, start, no_queue]
        .into_iter()
        .enumerate()
        .map(|(i, options)| {
            rpc(
                10 + i as u64,
                "sendMessage",
                json!({"id": FREE, "options": options}),
            )
        })
        .collect::<Vec<_>>();
    let (_, replies) = run_writer(&fixture, &requests);
    assert!(
        fake.sends() == 0 && fake.prompts() == 0,
        "refused sends reached the native server: queue sends={} sync prompts={} connections={}",
        fake.sends(),
        fake.prompts(),
        fake.connections()
    );
    assert_eq!(codes(&replies), invalid_params(&requests), "{replies:?}");
}

#[test]
fn invalid_identifiers_limits_and_create_options_are_refused_with_invalid_params() {
    let fixture = Fixture::new();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let requests = vec![
        rpc(10, "getSession", json!({"id": ""})),
        rpc(11, "getSessionMessages", json!({"id": FREE, "limit": 0})),
        rpc(12, "getSessionMessages", json!({"id": FREE, "limit": 201})),
        rpc(13, "getSessionMessages", json!({"id": ""})),
        rpc(14, "listSessions", json!({"options": {"limit": 0}})),
        rpc(
            15,
            "listSessions",
            json!({"options": {"cwd": "relative/repo"}}),
        ),
        rpc(16, "getRawTranscript", json!({"id": ""})),
        rpc(17, "archiveSession", json!({"id": ""})),
        rpc(18, "getQueuedContinuationState", json!({"id": ""})),
        rpc(
            19,
            "createSession",
            json!({"options": {"name": "t", "cwd": "/work", "fullAccess": true}}),
        ),
        rpc(
            20,
            "createSession",
            json!({"options": {"name": "t", "cwd": "relative"}}),
        ),
        rpc(
            21,
            "createSession",
            json!({"options": {"name": "", "cwd": "/work"}}),
        ),
    ];
    let (_, replies) = run_writer(&fixture, &requests);
    assert!(
        fake.creates() == 0 && fake.sends() == 0,
        "refused creates or sends reached the native server: creates={} sends={}",
        fake.creates(),
        fake.sends()
    );
    assert_eq!(codes(&replies), invalid_params(&requests), "{replies:?}");
}

#[test]
fn an_unknown_method_is_refused_as_method_not_found() {
    let fixture = Fixture::new();
    let (_, replies) = run_writer(&fixture, &[rpc(30, "pollMessages", json!({}))]);
    assert_eq!(error_code(&replies[0]), Some(-32601), "{}", replies[0]);
}
