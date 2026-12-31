use super::route_decide::{
    BindingView, Branch, DeliverPlan, branch, deliver_plan, fanout_field, is_process_or_wait_rule,
    pick_resolved, primary_index, read_targets, session_argument,
};
use serde_json::{Map, Value, json};

fn view(instance: &str, node: &str, harness: &str, available: bool, workflow: bool) -> BindingView {
    BindingView {
        instance_id: instance.into(),
        node: node.into(),
        harness: harness.into(),
        adapter_available: available,
        workflow_engine: workflow,
        native_queue: harness == "codex",
        indexed_search: harness == "codex",
    }
}

fn args(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

fn two_owners() -> Vec<BindingView> {
    vec![
        view("codex-a", "node-a", "codex", true, true),
        view("opencode-a", "node-a", "opencode", true, false),
    ]
}

#[test]
fn a_switch_without_instance_targets_every_reachable_owner() {
    let branch = branch(
        "extension_set",
        &args(json!({"change":"disable","kind":"skill","name":"one"})),
        &[
            view("one", "node", "codex", true, false),
            view("two", "node", "opencode", false, false),
            view("three", "node", "opencode", true, false),
        ],
    );
    assert_eq!(branch, Branch::SwitchAll(vec![0, 1, 2]));
}

#[test]
fn branch_table_names_owner_or_denial_in_precedence_order() {
    let views = two_owners();
    let cases: Vec<(&str, Value, Branch)> = vec![
        (
            "discover",
            json!({"action":"model_quotas"}),
            Branch::ModelQuotas,
        ),
        ("watch", json!({}), Branch::Watch),
        (
            "wait",
            json!({"action":"await","target":{"kind":"session","session_ref":"s1"}}),
            Branch::AwaitSession("s1".into()),
        ),
        (
            "wait",
            json!({"action":"await","target":{"kind":"workflow_run","run_id":"r1"}}),
            Branch::AwaitWorkflow("r1".into()),
        ),
        (
            "wait",
            json!({"action":"await","target":{"kind":"workflow_run","run_id":"r1","instance_ref":"opencode-a"}}),
            Branch::Call(1),
        ),
        (
            "wait",
            json!({"action":"await","target":{"kind":"workflow_run","run_id":"r1","instance_ref":"missing"}}),
            Branch::Denied("instance_or_session_required"),
        ),
        (
            "wait",
            json!({"action":"register","session_ref":"s9"}),
            Branch::Register("s9".into()),
        ),
        ("session", json!({"action":"resolve"}), Branch::Call(0)),
        (
            "unknown_tool",
            json!({}),
            Branch::Denied("instance_or_session_required"),
        ),
        (
            "session",
            json!({"action":"queue_get","sessionId":"ses_1","hostId":"node-a"}),
            Branch::SelectSession {
                queue: true,
                session: "ses_1".into(),
                host: Some("node-a".into()),
            },
        ),
        (
            "session",
            json!({"action":"queue_get"}),
            Branch::Denied("invalid_request"),
        ),
        (
            "export",
            json!({"sessionId":"ses_2","session_ref":"ses_3"}),
            Branch::SelectSession {
                queue: false,
                session: "ses_2".into(),
                host: None,
            },
        ),
        (
            "export",
            json!({"sessionId":5,"session_ref":"ses_3"}),
            Branch::Denied("invalid_request"),
        ),
        (
            "session",
            json!({"action":"status","session_ref":"ses_x"}),
            Branch::NativeReference,
        ),
        (
            "session",
            json!({"action":"messages","session_ref":"ses_x"}),
            Branch::NativeReference,
        ),
        (
            "session",
            json!({"action":"send","session_ref":"ses_x"}),
            Branch::SessionRef("ses_x".into()),
        ),
        (
            "automation",
            json!({"action":"wait_status"}),
            Branch::WaitStatus,
        ),
        (
            "automation",
            json!({"action":"list","rule_ref":"process-rule:1"}),
            Branch::RuleRef("process-rule:1".into()),
        ),
        (
            "resource",
            json!({"action":"bind"}),
            Branch::ResourceBind(None),
        ),
        ("resource", json!({"action":"list"}), Branch::Call(0)),
        (
            "automation",
            json!({"action":"reconcile","child_ref":"c"}),
            Branch::Reconcile(Some("c".into())),
        ),
        (
            "session",
            json!({"action":"context"}),
            Branch::SelfBindingRequired,
        ),
        ("workflow", json!({}), Branch::Call(0)),
        (
            "job_list",
            json!({"instance_ref":"nope"}),
            Branch::Denied("invalid_instance"),
        ),
    ];
    for (name, input, expected) in cases {
        let got = branch(name, &args(input.clone()), &views);
        assert_eq!(got, expected, "{name} {input}");
    }
}

#[test]
fn instance_listing_with_several_workflow_owners_names_candidates() {
    let views = vec![
        view("codex-a", "node-a", "codex", true, true),
        view("codex-b", "node-b", "codex", true, true),
    ];
    assert_eq!(
        branch("workflow", &args(json!({})), &views),
        Branch::AmbiguousListing(vec![0, 1])
    );
    // Two owners that neither run workflows nor serve jobs: nobody answers.
    let none = vec![
        view("z1", "n", "zcode", true, false),
        view("z2", "n", "zcode", true, false),
    ];
    assert_eq!(
        branch("workflow", &args(json!({})), &none),
        Branch::Denied("instance_or_session_required")
    );
}

#[test]
fn single_owner_or_accounts_or_cloud_create_always_use_primary() {
    let one = vec![view("codex-a", "node-a", "codex", true, true)];
    assert_eq!(
        branch("sessions", &args(json!({"action":"list"})), &one),
        Branch::Call(0)
    );
    let two = two_owners();
    assert_eq!(branch("accounts", &args(json!({})), &two), Branch::Call(0));
    assert_eq!(
        branch("create", &args(json!({"action":"cloud"})), &two),
        Branch::Call(0)
    );
}

#[test]
fn a_claude_web_address_is_delivered_by_the_primary_owner() {
    let two = two_owners();
    let to = |session: &str| branch("deliver", &args(json!({"session_ref":session})), &two);
    assert_eq!(to("claude-web:session_01A"), Branch::Call(0));
    assert_eq!(to("session:a"), Branch::SessionRef("session:a".into()));
    // A channel is sent to by its owner, who knows its current session.
    assert_eq!(to("claude-web:chan_01A"), Branch::SessionRef("chan_01A".into()));
    assert_eq!(to("claude-web:cmsg_01A"), Branch::SessionRef("cmsg_01A".into()));
}

#[test]
fn listing_shortcut_needs_exactly_one_owner_on_the_node() {
    let views = two_owners();
    assert_eq!(
        branch(
            "sessions",
            &args(json!({"action":"list","node_ref":"node-a"})),
            &views
        ),
        Branch::Fanout(super::route_decide::FanoutPlan {
            field: "sessions",
            indexed: false,
            paged: true,
            targets: vec![0, 1],
        })
    );
    let one_on_node = vec![
        view("codex-a", "node-a", "codex", true, true),
        view("opencode-b", "node-b", "opencode", true, false),
    ];
    assert_eq!(
        branch(
            "sessions",
            &args(json!({"action":"list","node_ref":"node-b"})),
            &one_on_node
        ),
        Branch::Call(1)
    );
}

#[test]
fn fanout_field_and_paging_follow_the_listing() {
    assert_eq!(fanout_field("search", "search", false), Some("hits"));
    assert_eq!(fanout_field("search", "indexed", true), Some("results"));
    assert_eq!(fanout_field("anything", "x", true), Some("results"));
    assert_eq!(fanout_field("discover", "nodes", false), Some("nodes"));
    assert_eq!(fanout_field("automation", "list", false), Some("rules"));
    assert_eq!(fanout_field("search", "other", false), None);
    let views = two_owners();
    let indexed = branch("search", &args(json!({"mode":"hybrid"})), &views);
    assert_eq!(
        indexed,
        Branch::Fanout(super::route_decide::FanoutPlan {
            field: "results",
            indexed: true,
            paged: false,
            targets: vec![0],
        })
    );
}

#[test]
fn a_transcript_search_asks_only_the_named_harnesses() {
    let mut views = two_owners();
    for view in &mut views {
        view.indexed_search = true;
    }
    let targets = |harnesses: Value| match branch("search_transcripts", &args(json!({"query":"x","harnesses":harnesses})), &views) {
        Branch::Fanout(plan) => plan.targets,
        other => panic!("{other:?}"),
    };
    let named = views[1].harness.clone();
    let expected: Vec<usize> = (0..views.len()).filter(|&n| views[n].harness == named).collect();
    assert_eq!(targets(json!([named])), expected);
    assert_eq!(targets(json!([])), [0, 1]);
    assert_eq!(targets(json!(null)), [0, 1]);
    assert_eq!(
        branch("search_transcripts", &args(json!({"query":"x","harnesses":["nobody"]})), &views),
        Branch::Denied("harness_not_found")
    );
}

#[test]
fn read_targets_filter_by_node_and_indexed_capability() {
    let views = vec![
        view("codex-a", "node-a", "codex", true, true),
        view("opencode-b", "node-b", "opencode", true, false),
    ];
    assert_eq!(read_targets(&views, None, false), vec![0, 1]);
    assert_eq!(read_targets(&views, Some("node-b"), false), vec![1]);
    assert_eq!(read_targets(&views, None, true), vec![0]);
    assert_eq!(
        read_targets(&views, Some("node-b"), true),
        Vec::<usize>::new()
    );
}

#[test]
fn primary_is_first_available_owner_else_first_binding() {
    let views = vec![
        view("a", "n", "codex", false, false),
        view("b", "n", "codex", true, false),
    ];
    assert_eq!(primary_index(&views), 1);
    let none = vec![
        view("a", "n", "codex", false, false),
        view("b", "n", "codex", false, false),
    ];
    assert_eq!(primary_index(&none), 0);
}

#[test]
fn deliver_targets_need_host_harness_and_native_id() {
    let views = two_owners();
    let full = json!({"hostId":"node-a","harness":"opencode","nativeSessionId":"n"});
    assert_eq!(deliver_plan(&full, &views), DeliverPlan::Call(1));
    for missing in ["hostId", "harness", "nativeSessionId"] {
        let mut target = full.clone();
        target.as_object_mut().unwrap().remove(missing);
        assert_eq!(
            deliver_plan(&target, &views),
            DeliverPlan::Denied("invalid_target"),
            "{missing}"
        );
    }
    let other = json!({"hostId":"node-z","harness":"opencode","nativeSessionId":"n"});
    assert_eq!(
        deliver_plan(&other, &views),
        DeliverPlan::Denied("owner_profile_mismatch")
    );
    let shared = vec![
        view("codex-a", "node-a", "codex", true, true),
        view("codex-b", "node-a", "codex", true, true),
    ];
    let plan = deliver_plan(
        &json!({"hostId":"node-a","harness":"codex","nativeSessionId":"n"}),
        &shared,
    );
    assert_eq!(
        plan,
        DeliverPlan::Resolve {
            candidates: vec![0, 1],
            harness: "codex".into(),
            native_session_id: "n".into(),
            host: "node-a".into(),
        }
    );
}

#[test]
fn resolved_candidate_is_the_one_named_by_the_registry() {
    let views = vec![
        view("codex-a", "node-a", "codex", true, true),
        view("codex-b", "node-a", "codex", true, true),
    ];
    assert_eq!(pick_resolved(&views, &[0, 1], Some("codex-b")), Some(1));
    assert_eq!(pick_resolved(&views, &[0, 1], Some("other")), None);
    assert_eq!(pick_resolved(&views, &[0, 1], None), None);
}

#[test]
fn session_argument_prefers_session_id_without_falling_back() {
    assert_eq!(
        session_argument(&args(json!({"session_ref":"s"}))),
        Some("s")
    );
    assert_eq!(
        session_argument(&args(json!({"sessionId":"a","session_ref":"b"}))),
        Some("a")
    );
    assert_eq!(
        session_argument(&args(json!({"sessionId":1,"session_ref":"b"}))),
        None
    );
}

#[test]
fn only_process_and_wait_and_autopilot_rules_route_by_ref() {
    for rule in ["process-rule:1", "wait-rule:1", "autopilot-rule:1"] {
        assert!(is_process_or_wait_rule(rule), "{rule}");
    }
    assert!(!is_process_or_wait_rule("other:1"));
    assert!(!is_process_or_wait_rule("rule:process-rule:1"));
}

#[test]
fn link_export_uses_the_web_instance_even_before_catalog_registration() {
    let owners = [view("local","host","claude",true,false),view("claude-web","roomhacker-server-100","claude",true,false)];
    let input = args(json!({"link":"https://claude.ai/code/session_abc"}));
    assert_eq!(branch("session_export",&input,&owners),Branch::Call(1));
    assert!(matches!(branch("session_export",&input,&owners[..1]),Branch::Denied(_)));
}
