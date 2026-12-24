use super::*;
use herder::{
    auth::identity::{PrincipalId, VerifiedPrincipal},
    domain::address::{InstanceRef, NodeRef},
};

fn policy() -> OwnerPolicy {
    OwnerPolicy {
        existing_sessions: Vec::new(),
        principal: PrincipalId("local-owner".into()),
        harness: "custom".into(),
        instance: InstanceRef {
            node: NodeRef("node".into()),
            instance_id: "one".into(),
        },
        generation: "generation".into(),
        db: "/nonexistent/state.db".into(),
        gate: "/nonexistent/gate".into(),
    }
}

async fn ask(principal: &str, instance: &str, project: Option<&str>, caps: Value) -> Value {
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(principal.into()),
        }),
        None,
    );
    let request = Request::Discover(Discover::Extensions {
        instance_ref: instance.into(),
        kind: Some(ExtensionKind::Mcp),
        project: project.map(str::to_owned),
    });
    call(&identity, &request, &policy(), &caps, Source::None)
        .await
        .unwrap()
        .structured_content
        .unwrap()
}

#[tokio::test]
async fn an_undeclared_capability_is_an_answer_not_an_error() {
    let value = ask("local-owner", "one", None, json!({"methods":["init"]})).await;
    assert_eq!(value["support"]["mcp"]["supported"], false);
    assert_eq!(value["support"]["mcp"]["reason"], "not_declared");
    assert_eq!(value["extensions"], json!([]));
    let global = json!({"extensions":{"mcp":{"scopes":["global"],"actions":["list"]}}});
    let value = ask("local-owner", "one", Some("/p"), global).await;
    assert_eq!(value["support"]["mcp"]["reason"], "scope_unsupported");
    assert_eq!(value["support"]["mcp"]["scopes"], json!(["global"]));
}

#[tokio::test]
async fn only_the_owner_reads_and_only_this_instance() {
    let caps = json!({"extensions":{"mcp":{"scopes":["global"],"actions":["list"]}}});
    for (principal, instance, project, code) in [
        ("stranger", "one", None, "unauthorized"),
        ("local-owner", "two", None, "owner_profile_mismatch"),
        ("local-owner", "one", Some("relative"), "project_must_be_an_absolute_directory"),
        ("local-owner", "one", None, "source_unavailable"),
    ] {
        let value = ask(principal, instance, project, caps.clone()).await;
        assert_eq!(value["code"], code);
        assert_eq!(value["effect"], "none");
    }
}

#[test]
fn an_adapter_is_asked_with_the_contract_shape() {
    use herder::adapters::ahap_contract::by_name;
    let schema = by_name("listExtensions").unwrap().params_schema();
    for project in [None, Some("/p")] {
        let params = ahap_params(ExtensionKind::Skill, project);
        assert!(jsonschema::is_valid(&schema, &params), "{params}");
    }
}

#[test]
fn a_fleet_listing_keeps_equal_rows_of_different_instances_and_is_complete() {
    let plan = plan_list(&ExtensionCaps::default(), None, false);
    let replies: Vec<_> = ["one", "two"]
        .into_iter()
        .map(|id| {
            let mut policy = policy();
            policy.instance.instance_id = id.into();
            (id, Ok(answer(&policy, &plan, None, json!([{"name":"same"}]))))
        })
        .collect();
    let merged = herder::application::fleet::meshd::fanout::merge(replies);
    assert_eq!(
        merged["extensions"],
        json!([{"name":"same","instance_ref":"one"},{"name":"same","instance_ref":"two"}])
    );
    assert_eq!(merged["complete"], true);
}
