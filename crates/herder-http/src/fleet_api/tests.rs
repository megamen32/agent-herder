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


#[tokio::test]
async fn callback_waits_reads_two_authorized_instances_and_never_uses_an_unscoped_or_refused_page() {
    fn peer(host: &'static str, instance: &'static str, reply: Result<Value, &'static str>) -> Arc<Peer> {
        Arc::new(Peer {
            host: host.into(), instance: instance.into(), harness: "codex".into(),
            call: Box::new(move |tool, args| {
                assert_eq!(tool, "session_list");
                assert_eq!(args, json!({"scope":"callback_waits","instance_ref":instance,"node_ref":host}));
                let reply = reply.clone();
                Box::pin(async move { reply })
            }),
        })
    }
    let row = |child: &str, parent: &str| json!({"session_ref":child,
        "callback_wait_graph":{"scope":"authorized_child_instance","complete":true,
        "edges":[{"target":child,"waiter":parent,"queued":1,"in_flight":0}]}});

    let a = row("child-a", "parent-a");
    let mut b = row("child-b", "parent-b");
    b["receipt_payload"] = json!("private receipt");
    b["callback_wait_graph"]["edges"][0]["private"] = json!("private receipt");
    let direct = json!({"scope":"authorized_callback_waits","sessions":[a],"complete":true,"next_cursor":null});
    // The existing meshd bounded fanout wraps the exact owner's scope in source.result.
    let mesh = json!({"scope":"configured_owner_instances","sessions":[b],"complete":true,"next_cursor":null,
        "sources":[{"instance_ref":"two","ok":true,"complete":true,
            "result":{"scope":"authorized_callback_waits","complete":true}}]});
    let wrong = json!({"scope":"configured_owner_instances","sessions":[row("foreign-target","foreign-parent")],
        "complete":true,"next_cursor":null,"sources":[{"instance_ref":"wrong-owner","ok":true,
        "complete":true,"result":{"scope":"authorized_callback_waits"}}]});
    let old = json!({"scope":"configured_owner_instances","sessions":[row("unscoped-target","unscoped-parent")],
        "complete":true,"next_cursor":null});
    let page = super::fleet::callback_waits_from(vec![
        peer("a","one",Ok(direct)),peer("b","two",Ok(mesh)),peer("c","three",Err("unauthorized")),
        peer("d","four",Ok(wrong)),peer("e","five",Ok(old)),
    ]).await;
    assert_eq!(page["complete"], false);
    assert_eq!(page["sessions"], json!([row("child-a","parent-a"),row("child-b","parent-b")]));
    for secret in ["foreign-target","foreign-parent","wrong-owner","private receipt","unscoped-target","unscoped-parent"] {
        assert!(!page.to_string().contains(secret));
    }
}

#[tokio::test]
async fn callback_waits_preserve_distinct_authorized_sources_and_reject_malformed_counts() {
    let edge = |waiter: &str, registered: Value, armed: Value| json!({
        "waiter":waiter,"target":"child","queued":0,"in_flight":0,"registered":registered,"armed":armed
    });
    let good = edge("registered", json!(1), json!(0));
    let armed = edge("armed", json!(0), json!(1));
    let both = edge("both", json!(1), json!(1));
    let mut invalid = edge("invalid", Value::Null, json!(0));
    invalid["queued"] = json!(1);
    let page = json!({"scope":"authorized_callback_waits","complete":true,"next_cursor":null,
        "sessions":[{"session_ref":"child","callback_wait_graph":{"scope":"authorized_child_instance","complete":true,
            "edges":[good.clone(), armed.clone(), both.clone(), good, invalid, edge("overflow",json!(257),json!(0)), edge("invalid-armed",json!(0),json!(2))]}}]});
    let peer = Arc::new(Peer {host:"h".into(),instance:"i".into(),harness:"codex".into(),
        call:Box::new(move |_, _| { let page = page.clone(); Box::pin(async move {Ok(page)}) })});
    let result = super::fleet::callback_waits_from(vec![peer]).await;
    assert_eq!(result["complete"], false);
    let rows = result["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["callback_wait_graph"]["complete"], false);
    assert_eq!(rows[0]["callback_wait_graph"]["edges"], json!([
        {"waiter":"armed","target":"child","queued":0,"in_flight":0,"armed":1},
        {"waiter":"both","target":"child","queued":0,"in_flight":0,"registered":1,"armed":1},
        {"waiter":"registered","target":"child","queued":0,"in_flight":0,"registered":1}
    ]));
}

#[tokio::test]
async fn callback_labels_preserve_only_bounded_human_fields_for_valid_wait_endpoints() {
    let page = json!({"scope":"authorized_callback_waits","complete":true,"next_cursor":null,
        "sessions":[{"session_ref":"child","label":{"project":"herder","purpose":"Release","private":"raw"},
            "callback_wait_graph":{"scope":"authorized_child_instance","complete":true,
                "edges":[{"waiter":"parent","target":"child","queued":1,"in_flight":0,
                    "waiter_label":{"project":"UserIO","purpose":"Adapter","private":"raw"}},
                    {"waiter":"untrusted","target":"wrong","queued":1,"in_flight":0,
                    "waiter_label":{"purpose":"not a visible endpoint"}}]}}]});
    let peer = Arc::new(Peer {host:"h".into(),instance:"i".into(),harness:"codex".into(),
        call:Box::new(move |_, _| { let page = page.clone(); Box::pin(async move {Ok(page)}) })});
    let result = super::fleet::callback_waits_from(vec![peer]).await;
    assert_eq!(result["sessions"][0]["label"], json!({"project":"herder","purpose":"Release"}));
    assert_eq!(result["sessions"][0]["callback_wait_graph"]["edges"][0]["waiter_label"], json!({"project":"UserIO","purpose":"Adapter"}));
    assert!(!result.to_string().contains("raw"));
    assert!(!result.to_string().contains("not a visible endpoint"));
}

#[tokio::test]
async fn scoped_wait_label_keeps_observed_title_only_for_the_authorized_endpoint() {
    let page = json!({"scope":"authorized_callback_waits","complete":true,"next_cursor":null,
        "sessions":[{"session_ref":"child","label":{"project":"herder","purpose":"Release","title":"Actual release chat","preview":"private first turn"},
            "callback_wait_graph":{"scope":"authorized_child_instance","complete":true,
                "edges":[{"waiter":"parent","target":"child","queued":1,"in_flight":0,
                    "waiter_label":{"project":"UserIO","title":"parent","purpose":"Adapter","assistant":"private content"}}]}}]});
    let peer = Arc::new(Peer {host:"h".into(),instance:"i".into(),harness:"codex".into(),
        call:Box::new(move |_, _| { let page = page.clone(); Box::pin(async move {Ok(page)}) })});
    let result = super::fleet::callback_waits_from(vec![peer]).await;
    assert_eq!(result["sessions"][0]["label"], json!({"project":"herder","purpose":"Release","title":"Actual release chat"}));
    assert_eq!(result["sessions"][0]["callback_wait_graph"]["edges"][0]["waiter_label"], json!({"project":"UserIO","purpose":"Adapter"}));
    assert!(!result.to_string().contains("private"));
}

#[tokio::test]
async fn fleet_map_merges_only_typed_external_waits_from_exact_owner_scope() {
    fn peer(host:&str, instance:&str, page:Value) -> Arc<Peer> {
        Arc::new(Peer {host:host.into(),instance:instance.into(),harness:"codex".into(),
            call:Box::new(move |_, _| {let page=page.clone();Box::pin(async move {Ok(page)})})})
    }
    let timer=json!({"waiter":"owner","kind":"timer","target_ref":"same","due_unix_ms":123,"raw":"private timer"});
    let run=json!({"waiter":"owner","kind":"workflow_run","target_ref":"same","waiter_label":{"title":"Actual chat","preview":"private preview"}});
    let process=json!({"waiter":"owner","kind":"process","target_ref":"exec","status":"ended"});
    let direct=json!({"scope":"authorized_callback_waits","complete":true,"process_waits_complete":true,"next_cursor":null,"sessions":[],
        "external_waits":[timer.clone(),run.clone(),process.clone(),{"waiter":"owner","kind":"process","target_ref":"forbidden"}]});
    let mesh=herder::application::fleet::meshd::fanout::merge([("two",Ok(json!({
        "scope":"authorized_callback_waits","complete":true,"process_waits_complete":true,"next_cursor":null,"sessions":[],"external_waits":[timer,run,process]
    })))]);
    let wrong=herder::application::fleet::meshd::fanout::merge([("not-three",Ok(json!({
        "scope":"authorized_callback_waits","complete":true,"next_cursor":null,"sessions":[],
        "external_waits":[{"waiter":"wrong","kind":"workflow_run","target_ref":"foreign run"}]
    })))]);
    assert!(mesh["external_waits"].is_array() && mesh["sources"][0]["result"]["external_waits"].is_null());
    let old=json!({"scope":"authorized_callback_waits","complete":true,"next_cursor":null,"sessions":[],
        "external_waits":[{"waiter":"owner","kind":"process","target_ref":"unproven process","status":"ended"}]});
    let result=super::fleet::callback_waits_from(vec![peer("a","one",direct),peer("b","two",mesh),peer("c","three",wrong),peer("d","four",old)]).await;
    assert_eq!(result["sessions"],json!([]));
    assert_eq!(result["complete"],false);
    assert_eq!(result["external_waits"],json!([
        {"waiter":"owner","kind":"process","target_ref":"exec","status":"ended","waiter_label":{"title":"Actual chat"}},
        {"waiter":"owner","kind":"timer","target_ref":"same","due_unix_ms":123,"waiter_label":{"title":"Actual chat"}},
        {"waiter":"owner","kind":"workflow_run","target_ref":"same","waiter_label":{"title":"Actual chat"}}]));
    for forbidden in ["private","forbidden","foreign run","unproven process"] {
        assert!(!result.to_string().contains(forbidden));
    }
}
