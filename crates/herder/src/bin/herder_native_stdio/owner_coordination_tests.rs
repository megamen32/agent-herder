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
