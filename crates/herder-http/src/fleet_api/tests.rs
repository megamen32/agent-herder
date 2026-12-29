use super::*;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn peer_does_not_retry_flat_inventory_stop_and_delivery_names() {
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

    for name in ["session_list", "session_stop", "deliver_message"] {
        assert_eq!(
            peer.call(name, json!({})).await,
            Err(herder::application::fleet::LEGACY_TOOL_REQUIRED)
        );
    }
    assert_eq!(calls.lock().unwrap().len(), 3);
}

#[cfg(unix)]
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

#[tokio::test]
async fn the_newest_chats_come_first_wherever_their_ids_sort() {
    let peer = |harness: &'static str, year: u32, count: u32| {
        Arc::new(Peer {
            host: "h".into(),
            instance: harness.into(),
            harness: harness.into(),
            call: Box::new(move |name, _| {
                Box::pin(async move {
                    Ok(if name == "session_list" {
                        let row = |i| json!({"session_ref":"r","id":format!("s{i:03}"),"lastActivity":format!("{year}-01-01T00:00:00.{i:03}Z")});
                        json!({"sessions":(0..count).map(row).collect::<Vec<_>>(),"complete":true})
                    } else {
                        json!({"instances":[{"node_ref":"h","instance_ref":harness,"harness":harness}]})
                    })
                })
            }),
        })
    };
    let fleet = Fleet {
        local_host: "h".into(),
        profile: "p".into(),
        principal: "o".into(),
        sender: None,
        peers: vec![peer("a-many-old", 2025, 150), peer("z-new", 2026, 1)],
        local_peers: None,
    };
    let page = sessions(State(Arc::new(fleet)), Query(Params::new())).await.map_err(|e| e.1.0).unwrap().0;
    let ids: Vec<_> = page["sessions"].as_array().unwrap().iter()
        .map(|row| (row["address"]["harness"].as_str().unwrap(), row["address"]["nativeSessionId"].as_str().unwrap()))
        .collect();
    assert_eq!((ids.len(), &ids[..2]), (12, &[("z-new", "s000"), ("a-many-old", "s149")][..]));
    assert_eq!((&page["limited"], &page["complete"]), (&json!(true), &json!(true)));
}
