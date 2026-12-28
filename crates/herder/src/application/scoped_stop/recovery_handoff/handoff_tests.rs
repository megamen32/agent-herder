use super::*;
use serde_json::json;

#[test]
fn only_owner_stop_evidence_fences_recovery() {
    let row = json!({"harness":"codex","id":"chat","active":true,
        "stop":{"id":"one","turnId":"one","reason":"interrupted"}});
    let parse = |row| serde_json::from_value::<Hold>(row).unwrap();
    let abort = parse(row.clone());
    assert!(abort.reason(StopCheck::Recovery).is_none());
    assert!(abort.reason(StopCheck::Autopilot).is_some());

    let mut overwritten = row.clone();
    overwritten["ignoredStopIds"] = json!(["explicit-stop:owner"]);
    assert_eq!(
        parse(overwritten.clone()).reason(StopCheck::Recovery),
        Some("human_stop_active"),
    );
    overwritten["releasedOwnerStopIds"] = json!(["explicit-stop:another"]);
    assert_eq!(
        parse(overwritten.clone()).reason(StopCheck::Recovery),
        Some("human_stop_active")
    );
    overwritten["releasedOwnerStopIds"] = json!(["explicit-stop:owner"]);
    assert!(parse(overwritten).reason(StopCheck::Recovery).is_none());
    let mut observed = row.clone();
    observed["stop"] = json!({"id":"unattributed", "reason":"unrecognized"});
    assert!(parse(observed).reason(StopCheck::Recovery).is_none());
    let mut explicit = row.clone();
    explicit["stop"] = json!({"id": "explicit-stop:owner", "reason": "explicit-stop"});
    assert_eq!(
        parse(explicit).reason(StopCheck::Recovery),
        Some("human_stop_active"),
    );
    let mut scope = row;
    scope["stop"]["id"] = json!("owner-scope-stop:codex:chat");
    assert_eq!(
        parse(scope).reason(StopCheck::Recovery),
        Some("human_stop_active")
    );
}

#[test]
fn handed_over_workspaces_can_extend_an_existing_exact_cohort() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let unfinished =
        std::env::temp_dir().join(format!("herder-scope-{}-{stamp}", std::process::id()));
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&unfinished)
        .unwrap();
    serde_json::to_writer(
        file,
        &json!({"version":1,"sessions":[
            {"harness":"codex","sessionId":"legacy","quotaRecovery":{"state":"waiting"}}
        ]}),
    )
    .unwrap();
    let profile = json!({
        "native_sessions": ["explicit-id"],
        "workspaces": [{"cwd": "/work/handed-over", "provider": "opencodex"}],
        "activation_file": "/activate", "choices": "/choices", "human_stops": "/holds",
        "human_requests": "/requests", "unfinished_sessions": unfinished
    });
    let handoff: LegacyRecoveryHandoff = serde_json::from_value(profile).unwrap();
    assert!(handoff.valid());
    assert!(handoff.owns("codex", "explicit-id", || None).unwrap());
    let owns = |id, cwd, provider| handoff.owns_boundary("codex", id, cwd, provider);
    assert!(owns("future", "/work/handed-over", "opencodex"));
    assert!(!owns("foreign", "/work/handed-over-old", "opencodex"));
    assert!(!owns("nested", "/work/handed-over/nested", "opencodex"));
    assert!(!owns("other-channel", "/work/handed-over", "openai"));
    assert!(!owns("legacy", "/work/handed-over", "opencodex"));
    assert!(!handoff.owns("codex", "legacy", || None).unwrap());
    std::fs::remove_file(unfinished).unwrap();
    assert!(!owns("future", "/work/handed-over", "opencodex"));
}

#[test]
fn discovery_requires_an_explicit_unambiguous_instance_scope() {
    let parse = |scope: Value| {
        let mut profile = json!({"activation_file":"/activate", "choices":"/choices",
            "human_stops":"/holds", "human_requests":"/requests", "unfinished_sessions":"/unfinished"});
        profile
            .as_object_mut()
            .unwrap()
            .extend(scope.as_object().unwrap().clone());
        serde_json::from_value::<LegacyRecoveryHandoff>(profile)
            .ok()
            .filter(LegacyRecoveryHandoff::valid)
    };
    let cohort = parse(json!({"native_sessions":["one"]})).unwrap();
    assert!(cohort.owns_id("one") && !cohort.owns_id("two"));
    assert!(parse(json!({"instance_wide":true})).unwrap().owns_id("two"));
    let channel = json!({"cwd":"/work/one","provider":"opencodex"});
    let scoped = parse(json!({"workspaces":[channel]})).unwrap();
    assert!(scoped.cohort().is_none() && scoped.scans_workspaces());
    for invalid in [
        json!({}),
        json!({"native_sessions":[]}),
        json!({"instance_wide":false}),
        json!({"instance_wide":"true"}),
        json!({"native_sessions":null, "instance_wide":true}),
        json!({"native_sessions":[], "instance_wide":true}),
        json!({"native_sessions":["one"], "instance_wide":true}),
        json!({"workspaces":[],"native_sessions":["one"]}),
        json!({"workspaces":null,"instance_wide":true}),
        json!({"workspaces":[channel],"instance_wide":true}),
        json!({"workspaces":[channel,channel]}),
        json!({"workspaces":[{"cwd":"work/one","provider":"opencodex"}]}),
        json!({"workspaces":[{"cwd":"/work/../other","provider":"opencodex"}]}),
        json!({"workspaces":[{"cwd":"/work//one","provider":"opencodex"}]}),
        json!({"workspaces":[{"cwd":"/work/one/","provider":"opencodex"}]}),
        json!({"workspaces":[{"cwd":"/work/./one","provider":"opencodex"}]}),
        json!({"workspaces":[{"cwd":"/work/one","provider":"*"}]}),
        json!({"workspaces":[{"cwd":"/work/one"}]}),
    ] {
        assert!(parse(invalid.clone()).is_none(), "{invalid}");
    }
}
