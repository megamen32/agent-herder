//! Tests of the pure policy functions (no I/O).

#[cfg(test)]
const FIXTURE_HARNESS: &str = "codex";

use super::*;

fn binding() -> ScopeBinding {
    ScopeBinding::from_settings(None, None)
}

fn normalize(value: &Value) -> Result<Value, String> {
    super::normalize(value, &binding())
}
fn parse_document(value: &Value) -> Result<Persisted, String> {
    super::parse_document(value, &binding())
}
fn resolve(loaded: Loaded, legacy: Option<Legacy>) -> Effective {
    super::resolve(loaded, legacy, binding())
}
fn decide_put(body: &Value, loaded: &Loaded, updated_at: &str, revision: &str) -> Put {
    super::decide_put(body, loaded, updated_at, revision, &binding())
}


fn codex_selector(session: &str, cwd: &str) -> Value {
    json!({"harness": FIXTURE_HARNESS, "sessionId": session, "conversationId": session, "cwd": cwd, "ingressId": INGRESS_ID})
}

fn policy_with(enabled: bool, harnesses: Value, scope: Value) -> Value {
    json!({
        "schemaVersion": 1, "enabled": enabled, "harnesses": harnesses, "scope": scope,
        "maxContinuationsPerSession": 3,
        "timeout": {"mode": "hold", "delayMs": 0},
        "card": {"includeUserMessage": true, "includeAssistantMessage": false, "includeReason": true},
    })
}

fn persisted_effective(policy: Value) -> Effective {
    resolve(
        Loaded::Valid(Persisted { revision: "r1-x".into(), policy: normalize(&policy).unwrap() }),
        None,
    )
}

#[test]
fn normalize_accepts_and_canonicalizes() {
    let cases = [
        (policy_with(true, json!(["claude", "codex", "claude"]), json!({"mode": "all_ingress"})), Ok(vec!["codex", "claude"])),
        (policy_with(false, json!([]), json!({"mode": "all_ingress"})), Ok(vec![])),
        (policy_with(true, json!(["fixture-adapter"]), json!({"mode": "all_ingress"})), Ok(vec!["fixture-adapter"])),
        (policy_with(true, json!([" "]), json!({"mode": "all_ingress"})), Err(())),
        (policy_with(true, json!("codex"), json!({"mode": "all_ingress"})), Err(())),
    ];
    for (input, expected) in cases {
        let result = normalize(&input);
        match expected {
            Ok(harnesses) => assert_eq!(result.unwrap()["harnesses"], json!(harnesses), "{input}"),
            Err(()) => assert!(result.is_err(), "{input}"),
        }
    }
}

#[test]
fn normalize_rejects_bad_fields() {
    let base = policy_with(true, json!(["codex"]), json!({"mode": "all_ingress"}));
    let mutations: Vec<(&str, Value)> = vec![
        ("schemaVersion", json!(2)),
        ("enabled", json!("yes")),
        ("maxContinuationsPerSession", json!(101)),
        ("maxContinuationsPerSession", json!(-1)),
        ("unknown", json!(true)),
    ];
    for (key, value) in mutations {
        let mut input = base.clone();
        input[key] = value;
        assert!(normalize(&input).is_err(), "{key} should be rejected");
    }
    let mut delay = base.clone();
    delay["timeout"] = json!({"mode": "hold", "delayMs": 604_800_001u64});
    assert!(normalize(&delay).is_err());
    let mut card = base.clone();
    card["card"]["includeReason"] = json!("no");
    assert!(normalize(&card).is_err());
}

#[test]
fn allowlist_selectors_are_validated_and_sorted() {
    let scope = json!({"mode": "allowlist", "selectors": [
        codex_selector("b", "/w/"),
        codex_selector("a", "/w"),
        codex_selector("a", "/w"),
    ]});
    let normalized = normalize(&policy_with(true, json!(["codex"]), scope)).unwrap();
    assert_eq!(normalized["scope"]["selectors"].as_array().unwrap().len(), 2);
    assert_eq!(normalized["scope"]["selectors"][0]["sessionId"], "a");
    assert_eq!(normalized["scope"]["selectors"][1]["cwd"], "/w");

    let bad = [
        json!({"mode": "allowlist", "selectors": [codex_selector("a", "relative")]}),
        json!({"mode": "allowlist", "selectors": [{"harness": "codex", "sessionId": "a", "conversationId": "a", "cwd": "/w", "ingressId": "wrong-hook"}]}),
        json!({"mode": "allowlist", "selectors": [{"harness": "codex", "sessionId": "a", "conversationId": "b", "cwd": "/w", "ingressId": INGRESS_ID}]}),
        json!({"mode": "allowlist"}),
    ];
    for scope in bad {
        assert!(normalize(&policy_with(true, json!(["codex"]), scope.clone())).is_err(), "{scope}");
    }
}

#[test]
fn missing_harnesses_mean_codex_only() {
    let mut input = policy_with(true, json!(["codex"]), json!({"mode": "all_ingress"}));
    input.as_object_mut().unwrap().remove("harnesses");
    assert_eq!(normalize(&input).unwrap()["harnesses"], json!(["codex"]));
}

#[test]
fn document_parse_requires_envelope_fields() {
    let policy = policy_with(false, json!(["codex"]), json!({"mode": "all_ingress"}));
    let good = document(&normalize(&policy).unwrap(), "r1-abc", "2026-12-19T10:00:00Z");
    assert_eq!(parse_document(&good).unwrap().revision, "r1-abc");
    let cases = [
        json!({"schemaVersion": 1, "revision": "", "updatedAt": "2026-12-19T10:00:00Z", "policy": policy}),
        json!({"schemaVersion": 1, "revision": "r", "updatedAt": "yesterday", "policy": policy}),
        json!({"schemaVersion": 1, "revision": "r", "updatedAt": "2026-12-19T10:00:00Z", "policy": policy, "extra": 1}),
        json!({"schemaVersion": 2, "revision": "r", "updatedAt": "2026-12-19T10:00:00Z", "policy": policy}),
    ];
    for case in cases {
        assert!(parse_document(&case).is_err(), "{case}");
    }
}

#[test]
fn legacy_environment_is_read_only_without_a_file() {
    let cases = [
        (None, None, None),
        (Some("1"), None, Some((true, vec![]))),
        (None, Some(" a, ,b,a "), Some((false, vec!["a".to_owned(), "b".to_owned()]))),
        (Some("0"), Some(""), None),
    ];
    for (all, ids, expected) in cases {
        let legacy = legacy_from_env(all, ids);
        assert_eq!(legacy.map(|l| (l.all_ingress, l.session_ids)), expected, "{all:?} {ids:?}");
    }
    let legacy = legacy_from_env(Some("1"), None).unwrap();
    let effective = resolve(Loaded::Absent, Some(legacy));
    assert_eq!(effective.source, "legacy");
    assert_eq!(effective.coverage, "codex-ingress");
    let persisted = resolve(
        Loaded::Valid(Persisted { revision: "r1-x".into(), policy: default_policy() }),
        legacy_from_env(Some("1"), None),
    );
    assert_eq!(persisted.source, "persisted", "a saved policy wins over the environment");
}

#[test]
fn resolve_states_match_the_ui_contract() {
    let absent = resolve(Loaded::Absent, None);
    assert_eq!((absent.source, absent.revision.as_str(), absent.coverage), ("default", "default", "none"));
    let invalid = resolve(Loaded::Invalid("bad json".into()), None);
    assert_eq!((invalid.source, invalid.revision.as_str()), ("error", "invalid"));
    assert!(!enabled(&invalid.policy));
    assert_eq!(state_view(&invalid)["error"], "bad json");
    let saved = persisted_effective(policy_with(true, json!(["codex", "claude"]), json!({"mode": "all_ingress"})));
    assert_eq!(saved.coverage, "enabled-harnesses");
    assert_eq!(state_view(&saved)["revision"], "r1-x");
}

#[test]
fn coverage_labels_follow_harnesses_and_scope() {
    let all = json!({"mode": "all_ingress"});
    let selected = json!({"mode": "allowlist", "selectors": []});
    let cases = [
        (policy_with(false, json!(["codex"]), all.clone()), "none"),
        (policy_with(true, json!([]), all.clone()), "none"),
        (policy_with(true, json!(["codex"]), all.clone()), "codex-ingress"),
        (policy_with(true, json!(["codex"]), selected.clone()), "codex-selected-sessions"),
        (policy_with(true, json!(["codex", "opencode"]), selected), "enabled-harnesses"),
    ];
    for (policy, expected) in cases {
        let normalized = normalize(&policy).unwrap();
        assert_eq!(coverage_for(&normalized, &binding()), expected, "{policy}");
    }
}

#[test]
fn allows_checks_the_harness_switch_and_selectors() {
    let codex_all = persisted_effective(policy_with(true, json!(["codex", "opencode"]), json!({"mode": "all_ingress"})));
    let codex_some = persisted_effective(policy_with(
        true,
        json!(["codex"]),
        json!({"mode": "allowlist", "selectors": [codex_selector("s1", "/w")]}),
    ));
    let off = persisted_effective(policy_with(false, json!(["codex"]), json!({"mode": "all_ingress"})));
    let legacy = resolve(Loaded::Absent, legacy_from_env(None, Some("s1")));
    let cases = [
        (&codex_all, "codex", "any", "/x", true),
        (&codex_all, "claude", "any", "/x", false),
        (&codex_all, "opencode", "any", "/x", true),
        (&codex_some, "codex", "s1", "/w/", true),
        (&codex_some, "codex", "s1", "/other", false),
        (&codex_some, "codex", "s2", "/w", false),
        (&off, "codex", "s1", "/w", false),
        (&legacy, "codex", "s1", "/anything", true),
        (&legacy, "codex", "s2", "/anything", false),
        (&legacy, "opencode", "s1", "/anything", false),
    ];
    for (effective, harness, session, cwd, expected) in cases {
        assert_eq!(allows(effective, harness, session, cwd), expected, "{harness}/{session} in {cwd}");
    }
}

#[test]
fn put_is_a_compare_and_swap_over_the_stored_revision() {
    let policy = policy_with(true, json!(["codex"]), json!({"mode": "all_ingress"}));
    let saved = Loaded::Valid(Persisted { revision: "r1-old".into(), policy: default_policy() });
    let body = |expected: Value| json!({"expectedRevision": expected, "policy": policy});
    let cases = [
        (body(json!("r1-old")), Loaded::Absent, false),
        (body(json!("r1-old")), saved.clone(), true),
        (body(Value::Null), saved.clone(), false),
        (body(Value::Null), Loaded::Absent, true),
        (body(json!("r1-old")), Loaded::Invalid("corrupt".into()), false),
    ];
    for (input, loaded, writes) in cases {
        let decision = decide_put(&input, &loaded, "2026-12-19T10:00:00Z", "r1-new");
        assert_eq!(matches!(decision, Put::Write(_)), writes, "{input} against {loaded:?}");
        if !writes && !matches!(decision, Put::Conflict) {
            panic!("expected a conflict for {input} against {loaded:?}, got {decision:?}");
        }
    }
    let missing = json!({"policy": policy});
    assert!(matches!(decide_put(&missing, &Loaded::Absent, "t", "r"), Put::Invalid(_)));
    let invalid = json!({"expectedRevision": null, "policy": {"schemaVersion": 1}});
    assert!(matches!(decide_put(&invalid, &Loaded::Absent, "t", "r"), Put::Invalid(_)));
}

#[test]
fn canonical_cwd_drops_one_trailing_separator() {
    let cases = [("/w/", "/w"), ("/w", "/w"), ("/", "/")];
    for (input, expected) in cases {
        assert_eq!(canonical_cwd(input), expected);
    }
}


#[test]
fn configured_stop_ingress_can_belong_to_an_unknown_adapter() {
    let binding = ScopeBinding::from_settings(Some("external-fixture"), Some("fixture-stop"));
    let scope = json!({"mode": "allowlist", "selectors": [{
        "harness": "external-fixture", "ingressId": "fixture-stop",
        "sessionId": "s1", "conversationId": "s1", "cwd": "/fixture"
    }]});
    let raw = policy_with(true, json!(["external-fixture"]), scope);
    let policy = super::normalize(&raw, &binding).unwrap();
    let effective = super::resolve(Loaded::Valid(Persisted {
        revision: "fixture".into(), policy,
    }), None, binding);
    assert!(allows(&effective, "external-fixture", "s1", "/fixture"));
    assert!(!allows(&effective, "external-fixture", "s2", "/fixture"));
}
