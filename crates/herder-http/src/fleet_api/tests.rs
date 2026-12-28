use super::*;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn peer_retries_flat_inventory_stop_and_delivery_names_once_for_legacy_owner() {
    let calls = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let observed = calls.clone();
    let peer = Peer {
        host: "old".into(),
        instance: "instance".into(),
        harness: "codex".into(),
        call: Box::new(move |name, args| {
            observed.lock().unwrap().push((name.into(), args.clone()));
            Box::pin(async move {
                if matches!(name, "session_list" | "session_stop" | "deliver_message") {
                    Err(herder::application::fleet::LEGACY_TOOL_REQUIRED)
                } else {
                    Ok(json!({"name":name,"args":args}))
                }
            })
        }),
    };

    for (name, args, legacy) in [
        ("session_list", json!({}), "sessions"),
        ("session_stop", json!({"session_ref":"s","request_key":"k"}), "stop"),
        ("deliver_message", json!({"session_ref":"s","message":"m"}), "deliver"),
    ] {
        let result = peer.call(name, args).await.unwrap();
        assert_eq!(result["name"], legacy);
    }
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 6);
    assert_eq!(calls[1].1["action"], "list");
    assert_eq!(calls[3].1["action"], "stop");
    assert_eq!(calls[5].1["action"], "session");
}

#[tokio::test]
async fn meshd_peer_without_a_daemon_uses_its_explicit_fallback_or_reports_meshd() {
    let key = "ab56f645792b4e4a0c93745ba5b252f468087b8087447ec06d975e62e1b94504".to_string();
    let fallback = Peer {
        host: "server-44".into(),
        instance: "i".into(),
        harness: "codex".into(),
        call: Box::new(|name, _| Box::pin(async move { Ok(json!({"via":"https","name":name})) })),
    };
    let peer = Peer::meshd("server-44".into(), "i".into(), "codex".into(), key.clone(), None, Some(("HTTPS", fallback)));
    assert_eq!(peer.call("session_list", json!({})).await.unwrap()["via"], "https");
    let lone = Peer::meshd("server-44".into(), "i".into(), "codex".into(), key, None, None);
    assert_eq!(lone.call("session_list", json!({})).await, Err("meshd_unavailable"));
}
