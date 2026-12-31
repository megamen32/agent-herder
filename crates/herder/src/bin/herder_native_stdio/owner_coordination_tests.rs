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
