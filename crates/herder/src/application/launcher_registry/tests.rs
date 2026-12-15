use super::*;

#[test]
fn registry_decisions_depend_on_flags_not_harness_names() {
    let mut caps = caps();
    caps.get_mut("claude").unwrap().inventory = true;
    caps.get_mut("fast-agent").unwrap().reconcile_inventory = true;
    caps.get_mut("zcode").unwrap().settle_completed = true;
    caps.get_mut("codex").unwrap().inventory = false;
    caps.get_mut("codex").unwrap().reconcile_inventory = false;
    caps.get_mut("codex").unwrap().settle_completed = false;
    let mut r = load(vec![], vec![]);
    assert!(r.upsert(vec![item("claude", "/a")], &caps).is_ok());
    assert!(r.upsert(vec![item("codex", "/a")], &caps).is_err());
    r.upsert(vec![item("fast-agent", "/a")], &caps).unwrap();
    assert_eq!(r.reconcile(&["fast-agent"], &[], &caps), 1);
    let mut turn = turn();
    turn["harness"] = json!("zcode");
    let mut r = load(vec![turn], vec![]);
    let expected = r.0["sessions"][0].clone();
    let mut done = item("zcode", "/a");
    done["verdict"] = json!({"verdict":"completed","confidence":1,"judgedAt":B,"reason":"ok"});
    assert!(r.settle(&caps, &expected, None, done, true).unwrap());
    let mut r = load(vec![super::tests::turn()], vec![]);
    let expected = r.0["sessions"][0].clone();
    let mut done = item("codex", "/a");
    done["verdict"] = json!({"verdict":"completed","confidence":1,"judgedAt":B,"reason":"ok"});
    assert!(!r.settle(&caps, &expected, None, done, true).unwrap());
    let mut r = load(vec![super::tests::turn()], vec![]);
    assert_eq!(r.prune(millis(A).unwrap(), &caps).0, 0);
    caps.get_mut("codex").unwrap().native_inventory = false;
    assert_eq!(r.prune(millis(A).unwrap(), &caps).0, 1);
}

#[test]
fn capabilities_control_each_registry_operation() {
    let declared = caps();
    let none = HashMap::new();
    for name in ["codex", "zcode", "opencode", "fast-agent"] {
        let mut registry = load(vec![], vec![]);
        assert!(registry.upsert(vec![item(name, "/a")], &none).is_err());
        assert!(registry.upsert(vec![item(name, "/a")], &declared).is_ok());
        let expected = usize::from(name == "codex" || name == "zcode");
        assert_eq!(registry.reconcile(&[name], &[], &declared), expected);
    }
    let mut registry = load(vec![], vec![item("codex", "/a")]);
    assert_eq!(registry.reconcile(&["codex"], &[], &none), 0);
    assert_eq!(registry.prune(millis(B).unwrap(), &none), (0, 0));
    let mut registry = load(vec![turn()], vec![]);
    let expected = registry.0["sessions"][0].clone();
    let mut done = item("codex", "/a");
    done["verdict"] = json!({"verdict":"completed","confidence":1,"judgedAt":B,"reason":"ok"});
    assert!(
        !registry
            .settle(&none, &expected, None, done.clone(), true)
            .unwrap()
    );
    assert!(
        registry
            .settle(&declared, &expected, None, done, true)
            .unwrap()
    );
}

const A: &str = "2026-01-01T00:00:00.000Z";
const B: &str = "2026-01-02T00:00:00.000Z";

fn caps() -> HashMap<String, HarnessCaps> {
    [
        ("codex", true, true, true),
        ("zcode", true, true, false),
        ("opencode", true, false, false),
        ("fast-agent", false, false, false),
        ("claude", false, false, false),
    ]
    .into_iter()
    .map(
        |(name, native_inventory, reconcile_inventory, settle_completed)| {
            (
                name.into(),
                HarnessCaps {
                    inventory: true,
                    native_inventory,
                    reconcile_inventory,
                    settle_completed,
                    ..Default::default()
                },
            )
        },
    )
    .collect()
}
fn turn() -> Value {
    json!({"sessionId":"same","harness":"codex","cwd":"/a","state":"active",
            "startedAt":A,"updatedAt":A,"attempts":0,"activeTurnId":"original","activeInputId":"i1"})
}

fn item(harness: &str, cwd: &str) -> Value {
    json!({"sessionId":"same","harness":harness,"cwd":cwd,"title":"Task","status":"idle",
            "lastActivity":B,"observedAt":A,"transcriptTail":"old"})
}

fn load(turns: Vec<Value>, items: Vec<Value>) -> Registry {
    Registry::import(json!({"version":1,"sessions":turns,"inventory":items})).unwrap()
}

#[test]
fn restart_keeps_adopted_and_failed_native_identity_and_disconnect_admission() {
    let mut row = turn();
    row["harness"] = json!("zcode");
    let first = load(vec![row], vec![]);
    assert!(first.latest("zcode", "same", Some("/b"), false).is_none());
    let active = first.latest("zcode", "same", Some("/a"), false).unwrap();
    let mut row = active.clone();
    assert_eq!(row["generationId"], "legacy");
    assert_eq!(row["activeTurnId"], "original");
    for cause in ["turn.failed", "process.disconnected"] {
        row["recoveryCause"] = json!(cause);
        row["recoveryTurnId"] = row["activeTurnId"].clone();
        row["recoveryInputId"] = row["activeInputId"].clone();
        row["acceptedAt"] = json!(B);
        let file = json!({"version":1,"sessions":[row],"sourceBindings":[row]});
        let restarted = Registry::import(file.clone()).unwrap();
        let failed = restarted.latest("zcode", "same", None, true).unwrap();
        assert_eq!(failed["recoveryInputId"], "i1");
        assert_eq!(restarted.into_file(), file);
    }
}

#[test]
fn batch_and_snapshot_are_workspace_and_provider_scoped() {
    let a = item("zcode", "/a");
    let mut refreshed = a.clone();
    refreshed["title"] = json!("refreshed");
    let mut r = load(vec![], vec![item("codex", "/b")]);
    r.upsert(vec![a, item("zcode", "/b"), refreshed], &caps())
        .unwrap();
    assert_eq!(r.reconcile(&["zcode"], &["zcode:same:/a"], &caps()), 1);
    assert_eq!(r.0["inventory"][1]["title"], "refreshed");
    assert_eq!(r.0["inventory"][0]["harness"], "codex");
}

#[test]
fn prune_includes_cutoff_and_opencode() {
    let mut old = item("codex", "/old");
    old["lastActivity"] = json!(A);
    let mut other = turn();
    other["harness"] = json!("claude");
    let mut r = load(
        vec![turn(), other],
        vec![old, item("fast-agent", "/f"), item("opencode", "/a")],
    );
    assert_eq!(r.prune(millis(B).unwrap(), &caps()), (1, 2));
    assert_eq!(r.0["inventory"][0]["harness"], "opencode");
}

#[test]
fn explicit_migration_combines_safety_and_recency_but_invalidates_ghost_evidence() {
    let mut blocked = turn();
    blocked["nonRetryableAdmission"] = json!(true);
    let mut latest = turn();
    latest["cwd"] = json!("/b");
    latest["updatedAt"] = json!(B);
    latest["generationId"] = json!("g2");
    latest["attempts"] = json!(3);
    latest["state"] = json!("exhausted");
    latest["acceptedAt"] = json!(B);
    let mut ghost = item("codex", "/a");
    ghost["verdict"] = json!({"verdict":"completed","confidence":1,"judgedAt":B,"reason":"old"});
    let mut r = load(vec![blocked, latest], vec![ghost, item("zcode", "/a")]);
    let mut target = item("codex", "/new/../canonical");
    target["workspaceIdentity"] = json!("/w");
    target["progressFingerprint"] = json!("3|hello|tool-idle");
    assert_eq!(r.migrate(target.clone(), B).unwrap(), (2, 1));
    assert_eq!(r.migrate(target, B).unwrap(), (0, 0));
    let row = &r.0["sessions"][0];
    assert_eq!(row["state"], "active");
    assert_eq!(row["generationId"], "g2");
    assert_eq!(row["attempts"], 3);
    assert_eq!(row["acceptedAt"], B);
    assert_eq!(row["cwd"], "/canonical");
    let rewritten = &r.0["inventory"][1];
    assert!(rewritten.get("verdict").is_none());
    assert_eq!(rewritten["transcriptTail"], "");
    assert_eq!(rewritten["observedAt"], B);
}

#[test]
fn invalid_import_or_partial_batch_fails_closed() {
    for file in [
        json!({"version":2,"sessions":[]}),
        json!({"version":1,"sessions":[{}]}),
        json!({"version":1,"sessions":[],"inventory":null}),
    ] {
        assert!(Registry::import(file).is_err());
    }
    let mut r = load(vec![], vec![]);
    assert!(
        r.upsert(vec![item("codex", "/a"), json!({})], &caps())
            .is_err()
    );
    assert_eq!(r.0["inventory"], json!([]));
}

#[test]
fn stale_completion_cannot_replace_a_new_turn_or_inventory() {
    let start = load(vec![turn()], vec![]);
    let expected = &start.0["sessions"][0];
    let mut done = item("codex", "/a");
    done["verdict"] = json!({"verdict":"completed","confidence":1,"judgedAt":B,"reason":"ok"});
    let mut newer = turn();
    newer["activeTurnId"] = json!("new");
    for mut r in [
        load(vec![newer], vec![]),
        load(vec![turn()], vec![item("codex", "/a")]),
    ] {
        let before = r.clone();
        assert!(
            !r.settle(&caps(), expected, None, done.clone(), true)
                .unwrap()
        );
        assert_eq!(r, before);
    }
    let mut r = start.clone();
    assert!(
        !r.settle(&caps(), expected, None, done.clone(), false)
            .unwrap()
    );
    assert!(r.settle(&caps(), expected, None, done, true).unwrap());
    assert_eq!(r.0["sessions"], json!([]));
}
