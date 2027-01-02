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
        hook_inventory: None,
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

#[tokio::test]
async fn only_a_declared_enable_takes_the_name_the_account_shows() {
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal { id: PrincipalId("local-owner".into()) }),
        None,
    );
    use herder::adapters::ahap_dispatch::local_extensions;

    let mut ids = local_extensions("chatgpt");
    ids["extensions"]["mcp"].as_object_mut().unwrap().remove("enableByDisplayName");
    let display = local_extensions("chatgpt");
    // `source_unavailable`: past the name rule, stopped only because the test owner has no adapter.
    for (caps, change, name, code) in [
        (&display, "enable", "Документы команды", "source_unavailable"),
        (&display, "enable", "Docs v2", "source_unavailable"),
        (&display, "add", "Docs v2", "invalid_name"),
        (&ids, "enable", "Docs v2", "invalid_name"),
    ] {
        let arguments =
            json!({"action":"set_extension","instance_ref":"one","change":change,"kind":"mcp","name":name});
        let request = Request::Discover(serde_json::from_value(arguments).unwrap());
        let value = call(&identity, &request, &policy(), caps, Source::None)
            .await
            .unwrap()
            .structured_content
            .unwrap();
        let row = if value["results"].is_array() { &value["results"][0] } else { &value };
        assert_eq!(row["code"], code, "{change} {name}");
    }
}

#[test]
fn a_request_becomes_one_change_of_the_contract() {
    use herder::adapters::ahap_contract::by_name;
    let change = change(&set_request("one", Some("/p"))).unwrap();
    assert!(change.force);
    assert_eq!(change.project.as_deref(), Some("/p"));
    let params = json!({"options":change});
    assert!(jsonschema::is_valid(&by_name("applyExtension").unwrap().params_schema(), &params), "{params}");
    let list = Request::Discover(Discover::Extensions { instance_ref: "one".into(), hook_inventory: None, kind: None, project: None });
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


#[test]
fn batches_require_names_and_keep_each_name_once() {
    let extra = ["other".to_owned(), "plug:one".to_owned(), "other".to_owned()];
    assert_eq!(
        switch_names(Some("plug:one"), Some(&extra), ExtensionAction::Disable),
        Ok(vec!["plug:one", "other"]),
    );
    assert_eq!(switch_names(None, Some(&extra), ExtensionAction::Add), Err("invalid_names"));
    assert_eq!(switch_names(None, None, ExtensionAction::Enable), Err("names_required"));
    let max: Vec<_> = (0..256).map(|name| format!("name-{name}")).collect();
    assert_eq!(switch_names(None, Some(&max), ExtensionAction::Enable).unwrap().len(), 256);
    assert_eq!(switch_names(Some("extra"), Some(&max), ExtensionAction::Enable), Err("too_many_names"));
}

#[test]
fn targets_match_kind_and_name_and_are_independent_of_copies() {
    let changes = changes(&Request::Discover(serde_json::from_value(json!({
        "action":"set_extension","kind":"skill","change":"disable","names":["one","two"]
    })).unwrap())).unwrap().unwrap();
    let rows = json!([
        {"kind":"skill","name":"one","scope":"global"},
        {"kind":"skill","name":"one","scope":"project"},
        {"kind":"mcp","name":"two"},
    ]);
    assert_eq!(present_names(&changes, &rows), vec![&changes[0]]);
    let reply = json!([{"name":"one","receipt":{"changed":false}},{"name":"two","code":"not_present"}]);
    let results = skill_switch_results(&changes, &reply);
    assert_eq!(results[0], Ok(json!({"changed":false})));
    assert_eq!(results[1], Err(Refusal::nothing_changed("not_present")));
}

#[tokio::test]
async fn skill_review_applies_last_weeks_serialized_approval_through_extension_set() {
    use herder::adapters::skill_review::workflow_step;
    use herder::application::coordination::channel::{Channel, Choice, Clock, TaskLine, decide_task};
    use herder::mcp::catalog;
    use harness_files::Harness;

    let dir = tempfile::tempdir().unwrap();
    let files = FileHarness::codex(dir.path().join(".codex"), dir.path().to_owned());
    let name = "review-fixture";
    let skill = dir.path().join(".agents/skills").join(name);
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::create_dir_all(&files.config_home).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: review-fixture\ndescription: Fixture\n---\n").unwrap();

    let step = |input: Value| workflow_step(input).unwrap();
    let week = 1_798_761_600_000_i64;
    let prepared = step(json!({
        "step":"prepare", "now":week, "stored":{}, "destination":{"target":"fixture","instance_ref":"one"},
        "proposals":[{"id":"off","skills":[name],"do":"off","project":null,"chats":0,
                      "lastUsedMs":0,"reason":"unused"}]
    }));
    // A restart reads the persisted snapshot, not the current week's proposals.
    let stored: Value = serde_json::from_str(&prepared["stored"].to_string()).unwrap();
    let id = stored["pending"]["id"].as_str().unwrap();
    let mut channel = Channel::default();
    let clock = Clock { now_ms: week, at: "2027-01-03T07:00:00Z", new_id: id };
    let ask = |input| serde_json::from_value::<TaskLine>(input).unwrap();
    let mut open = prepared["question"].clone();
    open["from"] = json!("skill-review");
    let task = decide_task(&channel, "agent-herder", ask(open), &clock).unwrap().task;
    channel.tasks.insert(id.into(), task);
    let next_week = week + 7 * 86_400_000;
    let clock = Clock { now_ms: next_week, at: "2027-01-10T07:00:00Z", new_id: id };
    let mut reply = ask(json!({"id":id, "from":"owner"}));
    reply.choice = Some(Choice {
        answer: "Сделать всё предложенное".into(),
        question: prepared["question"]["question"]["text"].as_str().map(str::to_owned),
    });
    let task = decide_task(&channel, "agent-herder", reply, &clock).unwrap().task;
    let task: Value = serde_json::from_str(&serde_json::to_string(&task).unwrap()).unwrap();
    assert_eq!(task["answered"]["answer"], "Сделать всё предложенное");
    let resumed = step(json!({"step":"resume","stored":stored,"task":task}));
    assert_eq!(resumed["action"], "apply");
    let mutation = &resumed["mutations"][0];
    assert_eq!(mutation["target"], "fixture");
    let dispatched = catalog::dispatch(mutation["tool"].as_str().unwrap(), mutation["args"].clone())
        .expect("registered mutation and valid arguments");
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal { id: PrincipalId("local-owner".into()) }),
        None,
    );
    let receipt = call(
        &identity,
        &dispatched.request,
        &policy(),
        &harness_files::capabilities(Harness::Codex),
        Source::Files(&files),
    )
    .await
    .unwrap()
    .structured_content
    .unwrap();
    assert_eq!(receipt["results"][0]["outcome"], "disabled", "{receipt}");
    assert!(std::fs::read_to_string(files.config_home.join("config.toml")).unwrap().contains("enabled = false"));
    let finished = step(json!({
        "step":"finish","now":next_week,"stored":stored,"task":task,"receipts":[receipt]
    }));
    assert!(finished["stored"]["seen"]["off"].is_string());
    assert_eq!(finished["stored"]["pending"]["id"], id);
    assert_eq!(finished["failed"], json!([]));
}
