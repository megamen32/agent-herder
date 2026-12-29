use super::profile;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
use super::super::requires_local_writer;
use crate::adapters::ahap_dispatch::connection::{Delivery, Input, Observation};
use crate::adapters::ahap_dispatch::stdio::serve_stream;
use crate::adapters::zcode::events;
use serde_json::{Value, json};
use std::io;

fn frame(v: Value) -> io::Result<Input> {
    Ok(Input::Request(format!("{v}\n").into_bytes()))
}

fn event(e: crate::adapters::ahap_contract::HarnessEvent) -> io::Result<Input> {
    Ok(Input::Event(e))
}

/// Events are pushed into the connection queue only after subscribeEvents,
/// and pollEvents drains them in order with the drop counter.
#[test]
fn poll_returns_only_events_received_after_subscribe() {
    let turn = json!({"type":"turn.started","eventId":"e1","seq":1,"turnId":"t1"});
    let inputs = vec![
        frame(
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"zcode","ahapVersion":"0.1"}}),
        ),
        frame(json!({"jsonrpc":"2.0","id":2,"method":"init","params":{}})),
        event(events::connected("T0")),
        frame(json!({"jsonrpc":"2.0","id":3,"method":"subscribeEvents","params":{}})),
        event(events::connected("T1")),
        event(events::normalize("ses_a", &turn, "T2").unwrap()),
        frame(json!({"jsonrpc":"2.0","id":4,"method":"pollEvents","params":{}})),
        frame(json!({"jsonrpc":"2.0","id":5,"method":"pollEvents","params":{}})),
    ];
    let mut out = Vec::new();
    serve_stream(
        &profile(false, &[]),
        Delivery::Poll,
        inputs,
        &mut out,
        |_| Observation::Reply(Ok(Value::Null)),
    )
    .unwrap();
    let replies: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let result = |id: u64| {
        replies
            .iter()
            .find(|r| r["id"] == json!(id))
            .map(|r| r["result"].clone())
            .unwrap()
    };
    let first = result(4);
    assert_eq!(first["dropped"], json!(0));
    assert_eq!(first["events"][0]["kind"], json!("process.connected"));
    assert_eq!(first["events"][1]["kind"], json!("turn.started"));
    assert_eq!(first["events"][1]["sessionId"], json!("ses_a"));
    assert_eq!(first["events"].as_array().unwrap().len(), 2);
    assert_eq!(result(5), json!({"events":[],"dropped":0}));
}

/// Writer methods join the observer profile only with queue and steer delivery; the
/// read-only profile advertises neither.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn writer_methods_join_the_profile_with_queue_and_steer_delivery() {
    use crate::adapters::zcode::write_serve;
    let reads = profile(false, &[]).initialize_result();
    assert!(reads["capabilities"].get("deliveryModes").is_none());
    assert!(
        !reads["capabilities"]["methods"]
            .as_array()
            .unwrap()
            .contains(&json!("sendMessage"))
    );
    let writes = profile(false, write_serve::METHODS).initialize_result();
    assert_eq!(
        writes["capabilities"]["deliveryModes"],
        json!(["queue", "sync", "steer"])
    );
    // Without the cold read the continuation is declared unsupported, as the TS runner does;
    // only the process that wires the cold handoff declares the cold contract.
    assert_eq!(
        writes["capabilities"]["nativeAutomaticContinuation"],
        json!("unsupported-no-idle-admission-v1")
    );
    let cold = profile(true, write_serve::METHODS).initialize_result();
    assert_eq!(
        cold["capabilities"]["nativeAutomaticContinuation"],
        json!("cold-queue-subscription-v1")
    );
    let methods = writes["capabilities"]["methods"].as_array().unwrap();
    for method in write_serve::METHODS {
        assert!(methods.contains(&json!(method)), "{method}");
    }
    assert!(methods.contains(&json!("listSessions")));
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
#[test]
fn unsupported_writer_profile_keeps_reads_but_rejects_effect_capabilities() {
    let profile = profile(true, &["createSession", "sendMessage", "cancelTurn", "getMessageAdmission"]).initialize_result();
    let caps = &profile["capabilities"];
    let methods = caps["methods"].as_array().unwrap();
    for read in ["listSessions", "getSessionMessages", "getPermissionState", "subscribeEvents"] {
        assert!(methods.contains(&json!(read)));
        assert!(!requires_local_writer(read));
    }
    for effect in ["createSession", "sendMessage", "cancelTurn", "getMessageAdmission",
        "archiveSession", "respondPermission", "setPermissions", "getQueuedContinuationState"] {
        assert!(!methods.contains(&json!(effect)), "{effect}");
        assert!(requires_local_writer(effect));
    }
    assert!(caps.get("deliveryModes").is_none());
    assert_eq!(caps["nativeAutomaticContinuation"], "unsupported-no-idle-admission-v1");
}
