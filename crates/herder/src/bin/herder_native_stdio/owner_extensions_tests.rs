use super::*;
use herder::{
    auth::identity::{PrincipalId, VerifiedPrincipal},
    domain::address::{InstanceRef, NodeRef},
};

fn policy() -> OwnerPolicy {
    OwnerPolicy {
        callback_cache: Default::default(),
        semantic_profile: None,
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
    answered(&identity, &request, &caps).await
}

async fn answered(identity: &ConnectionIdentity, request: &Request, caps: &Value) -> Value {
    call(identity, request, &policy(), caps, Source::None)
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

fn set_request(instance: &str, project: Option<&str>) -> Request {
    let arguments = json!({"action":"set_extension","instance_ref":instance,"change":"add","kind":"mcp",
        "name":"docs","project":project,"server":{"url":"https://h/mcp"},"force":true});
    Request::Discover(serde_json::from_value(arguments).unwrap())
}

#[tokio::test]
async fn a_change_is_refused_with_the_reason_and_what_it_was_about() {
    let caller = |principal: &str| {
        let id = PrincipalId(principal.into());
        ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id }), None)
    };
    let caps = json!({"extensions":{"mcp":{"scopes":["global"],"actions":["add"]}}});
    for (principal, instance, project, caps, code) in [
        ("stranger", "one", None, &caps, "unauthorized"),
        ("local-owner", "two", None, &caps, "owner_profile_mismatch"),
        ("local-owner", "one", None, &json!({}), "not_declared"),
        ("local-owner", "one", Some("/p"), &caps, "only_global_scope_supported"),
        ("local-owner", "one", None, &caps, "source_unavailable"),
    ] {
        let value = answered(&caller(principal), &set_request(instance, project), caps).await;
        assert_eq!((&value["code"], &value["effect"]), (&json!(code), &json!("none")));
    }
    let value = answered(&caller("local-owner"), &set_request("one", None), &caps).await;
    assert_eq!((&value["name"], &value["instance_ref"]), (&json!("docs"), &json!("one")));
}

#[test]
fn a_request_becomes_one_change_of_the_contract() {
    use herder::adapters::ahap_contract::by_name;
    let change = change(&set_request("one", Some("/p"))).unwrap();
    assert!(change.force);
    assert_eq!(change.project.as_deref(), Some("/p"));
    let params = json!({"options":change});
    assert!(jsonschema::is_valid(&by_name("applyExtension").unwrap().params_schema(), &params), "{params}");
    let list = Request::Discover(Discover::Extensions { instance_ref: "one".into(), kind: None, project: None });
    assert_eq!(super::change(&list), None);
}

#[test]
fn only_proof_says_that_nothing_changed() {
    for (error, code, effect) in [
        (AhapError::NotSubmitted("name_taken".into()), "name_taken", "none"),
        (AhapError::Unsupported, "method_not_advertised", "none"),
        (AhapError::BeforeSend, "source_unavailable", "none"),
        (AhapError::OutcomeUnknown, "outcome_unknown", "unknown"),
        (AhapError::Unavailable, "outcome_unknown", "unknown"),
    ] {
        assert_eq!(adapter_refusal(error), Refusal { code: code.into(), effect });
    }
}
