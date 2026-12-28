use super::Peer;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn peer_does_not_retry_legacy_inventory_stop_or_delivery_names() {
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
        assert_eq!(
            peer.call(name, json!({})).await,
            Err(herder::application::fleet::LEGACY_TOOL_REQUIRED)
        );
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].0, "session_list");
    assert_eq!(seen[1].0, "session_stop");
    assert_eq!(seen[2].0, "deliver_message");
}
