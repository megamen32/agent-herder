use super::Peer;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn peer_retries_inventory_stop_and_delivery_once() {
    let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let captured = seen.clone();
    let peer = Peer {
        host: "old".into(),
        instance: "instance".into(),
        harness: "codex".into(),
        call: Box::new(move |name, args| {
            captured.lock().unwrap().push((name.into(), args.clone()));
            Box::pin(async move {
                if matches!(name, "session_list" | "session_stop" | "deliver_message") {
                    Err(herder::application::fleet::LEGACY_TOOL_REQUIRED)
                } else {
                    Ok(json!({"name":name}))
                }
            })
        }),
    };
    for name in ["session_list", "session_stop", "deliver_message"] {
        peer.call(name, json!({})).await.unwrap();
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen[1].0, "sessions");
    assert_eq!(seen[3].0, "stop");
    assert_eq!(seen[5].0, "deliver");
    assert_eq!(seen[1].1["action"], "list");
    assert_eq!(seen[3].1["action"], "stop");
    assert_eq!(seen[5].1["action"], "session");
}
