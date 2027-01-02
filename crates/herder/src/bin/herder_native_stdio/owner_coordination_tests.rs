//! What a refused coordination call tells the agent, where the answer is built.
use super::*;
use herder::auth::identity::{PrincipalId, VerifiedPrincipal};

fn coordinator(root: &std::path::Path) -> OwnerCoordination {
    OwnerCoordination {
        jobs: None,
        registry: Arc::new(DependencyRegistry::new()),
        store: None,
        channels: Some(ChannelStore::new(root)),
        local_host: "test".into(),
        project: None,
        home: None,
    }
}

/// What the agent gets for a call that herder refuses.
async fn refusal(coordinator: &OwnerCoordination, name: &str, args: Value) -> Value {
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal { id: PrincipalId("alice".into()) }),
        None,
    );
    let answer = coordinator.mailbox(&identity, name, args).await.expect("a coordination tool");
    assert_eq!(answer.is_error, Some(true), "{answer:?}");
    answer.structured_content.expect("a structured refusal")
}

#[tokio::test]
async fn a_refused_call_names_the_field_or_the_condition() {
    let root = tempfile::tempdir().unwrap();
    let coordinator = coordinator(root.path());

    let missing = refusal(&coordinator, "mailbox_post", json!({"topic": "t", "me": "alice"})).await;
    assert_eq!(missing["code"], "invalid_arguments");
    assert!(missing["message"].as_str().unwrap().contains("`text`"), "{missing}");

    let mistyped = refusal(&coordinator, "goal_set", json!({"topic": 5, "me": "alice", "text": "x"})).await;
    assert_eq!(mistyped["code"], "invalid_arguments");
    assert!(mistyped["message"].as_str().unwrap().starts_with("topic: "), "{mistyped}");

    let unknown = refusal(&coordinator, "mailbox_post", json!({"topic": "t", "me": "alice", "text": "x", "txt": "y"})).await;
    assert!(unknown["message"].as_str().unwrap().contains("`txt`"), "{unknown}");

    let condition = refusal(&coordinator, "goal_set", json!({"topic": "t", "me": "alice", "text": "x", "assignee": "bob"})).await;
    assert_eq!(condition["code"], "id_required");
    assert!(condition["message"].as_str().unwrap().contains("id"), "{condition}");

    let topic = refusal(&coordinator, "mailbox_read", json!({"topic": "Bad Topic"})).await;
    assert_eq!(topic["code"], "invalid_topic");
    assert!(topic["message"].as_str().unwrap().contains("topic"), "{topic}");
}

#[tokio::test]
async fn opted_in_goal_list_reads_only_authorized_resource_status_and_projects_waits() {
    struct ResourceOwner(std::sync::atomic::AtomicUsize);
    impl ApplicationPort for ResourceOwner {
        fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: Request) -> ApplicationFuture<'a> {
            Box::pin(async move {
                assert!(matches!(request, Request::Resource(herder::mcp::catalog::Resource::Status{resource_ref:None})));
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if matches!(identity.caller(), Caller::Principal(p) if p.id.0 == "alice") {
                    Some(CallToolResult::structured(json!({"resources":[
                        {"resource_ref":"release","holder":"opaque:holder","queue":["opaque:waiter","opaque:waiter","opaque:holder"],"purpose":"private body","files":"/private/path"},
                        {"resource_ref":"orphan","queue":["opaque:other"],"unavailable":true},
                        {"resource_ref":"free","holder":"opaque:alone"}
                    ]})))
                } else {
                    Some(CallToolResult::structured_error(json!({"code":"unauthorized","private":"must not leak"})))
                }
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let inner = Arc::new(ResourceOwner(std::sync::atomic::AtomicUsize::new(0)));
    let mounted = Mounted { inner: inner.clone(), coordinator: coordinator(dir.path()), caller: None };
    let alice = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("alice".into()) }), None);
    let bob = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("bob".into()) }), None);
    let read = |opts| Request::Coordination {name:"goal_list",arguments:opts};
    let plain = mounted.call(&alice, read(json!({"brief":false}))).await.unwrap().structured_content.unwrap();
    assert!(plain.get("waitResources").is_none());
    assert_eq!(inner.0.load(std::sync::atomic::Ordering::SeqCst),0);
    let page = mounted.call(&alice,read(json!({"brief":false,"waitResources":true}))).await.unwrap().structured_content.unwrap();
    assert_eq!(page["waitResources"], json!([
        {"resource":"release","holder":"opaque:holder","queue":["opaque:waiter"],"unavailable":false},
        {"resource":"orphan","holder":null,"queue":["opaque:other"],"unavailable":true}
    ]));
    assert_eq!(page["waitResourcesComplete"], false);
    assert!(!page["waitResources"].to_string().contains("private"));
    let refused = mounted.call(&bob,read(json!({"brief":false,"waitResources":true}))).await.unwrap().structured_content.unwrap();
    assert_eq!(refused["waitResources"],json!([]));
    assert_eq!(refused["waitResourcesComplete"],false);
    assert!(!refused.to_string().contains("must not leak"));
}

#[tokio::test]
async fn a_new_shared_item_without_a_readable_russian_title_is_saved_with_advice() {
    let root = tempfile::tempdir().unwrap();
    let coordinator = coordinator(root.path());
    let alice = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal { id: PrincipalId("alice".into()) }),
        None,
    );

    for (id, title, warn) in [
        ("missing", None, true),
        ("english", Some("Fix the gateway"), true),
        ("path", Some("src/coordination/goals.rs"), true),
        ("cyrillic-path", Some("/tmp/задачи.txt"), true),
        ("russian", Some("Исправить DNS шлюза"), false),
    ] {
        let mut args = json!({"topic":"t", "me":"alice", "id":id, "text":"Keep this full description.", "state":"open"});
        if let Some(title) = title {
            args["title"] = json!(title);
        }
        let response = coordinator.mailbox(&alice, "goal_set", args).await.unwrap();
        assert_ne!(response.is_error, Some(true), "advice must not refuse {id}: {response:?}");
        let result = response.structured_content.unwrap();
        assert_eq!(result["changed"], true, "{id}: {result}");
        assert_eq!(result["task"]["id"], id);
        assert_eq!(result["task"]["text"], "Keep this full description.");
        assert_eq!(result["task"]["title"], json!(title));
        assert_eq!(result["hint"].as_str().unwrap_or_default().contains("Russian title"), warn, "{id}: {result}");

        let updated = coordinator.mailbox(&alice, "goal_set", json!({
            "topic":"t", "me":"alice", "id":id, "note":"Progress."
        })).await.unwrap();
        let updated = updated.structured_content.unwrap();
        assert!(!updated["hint"].as_str().unwrap_or_default().contains("Russian title"), "{updated}");
    }
    let new = coordinator.mailbox(&alice, "goal_set", json!({
        "topic":"t", "me":"alice", "text":"Another full description.", "state":"open", "until":"later"
    })).await.unwrap().structured_content.unwrap();
    assert_eq!(new["changed"], true);
    assert!(new["hint"].as_str().unwrap_or_default().contains("Russian title"), "{new}");
    assert!(new["hint"].as_str().unwrap_or_default().contains("review date"), "{new}");
    let list = coordinator.mailbox(&alice, "goal_list", json!({"topic":"t"}))
        .await.unwrap().structured_content.unwrap();
    let rows = list["tasks"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    assert!(rows.iter().any(|row| row["id"] == "missing" && row["text"] == "Keep this full description."));
}
