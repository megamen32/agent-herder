//! Unit tests of the create decisions: options, trace, reply verdict and refusal reason.
use super::*;
use crate::adapters::zcode::connection::ZcodeConnectionError;

fn draft_payload(session: &str, cwd: &str) -> Value {
    json!({"session": {"sessionId": session, "traceId": "t", "workspace": {"workspacePath": cwd},
            "status": "idle"},
        "messages": [],
        "runtime": {"eventSeq": 0, "stateRevision": 1, "pendingRequestIds": []},
        "settings": {"model": {"current": {"providerId": "p", "modelId": "m"}},
            "permission": {"mode": "build"}}})
}

#[test]
fn options_follow_the_ts_create_options_and_tolerate_other_keys() {
    let cases = [
        (json!({"name": "t", "cwd": "/work"}), true),
        (
            json!({"name": "t", "cwd": "/work", "fullAccess": false, "mode": "build"}),
            true,
        ),
        (json!({"name": "t", "cwd": "/work", "unknownKey": 1}), true),
        (
            json!({"name": "t", "cwd": "/work", "fullAccess": true}),
            false,
        ),
        (json!({"name": "t", "cwd": "/work", "mode": "plan"}), false),
        (json!({"name": "t", "cwd": "relative"}), false),
        (json!({"name": "  ", "cwd": "/work"}), false),
        (json!({"cwd": "/work"}), false),
        (json!({"name": 3, "cwd": "/work"}), false),
        (
            json!({"name": "t", "cwd": "/work", "fullAccess": null}),
            true,
        ),
        (Value::Null, false),
    ];
    for (o, ok) in cases {
        assert_eq!(options(&o).is_some(), ok, "{o}");
    }
    let long = "n".repeat(257);
    assert!(options(&json!({"name": long, "cwd": "/work"})).is_none());
    let max = "n".repeat(256);
    assert!(options(&json!({"name": max, "cwd": "/work"})).is_some());
    assert_eq!(
        options(&json!({"name": "t", "cwd": "/work"})),
        Some(Options {
            cwd: "/work".into(),
            name: "t".into(),
            model: None,
        })
    );
    let asked = |model: Value| options(&json!({"name": "t", "cwd": "/work", "model": model})).unwrap().model;
    assert_eq!(asked(json!("p/m$low")).as_deref(), Some("p/m$low"));
    assert_eq!(asked(json!(" ")), None, "a blank model means the default");
}

#[test]
fn trace_is_uuid_shaped_and_differs_for_every_call() {
    let a = trace((1, 100, 0));
    let b = trace((1, 100, 1));
    assert_ne!(a, b);
    assert_eq!(a, trace((1, 100, 0)), "one entropy, one trace");
    let parts: Vec<&str> = a.split('-').collect();
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        vec![8, 4, 4, 4, 12]
    );
    assert!(a.chars().all(|c| c == '-' || c.is_ascii_hexdigit()), "{a}");
}

#[test]
fn verdict_proves_a_created_session_only_with_its_draft() {
    let ok = verdict("/work", &Ok(draft_payload("s1", "/work")));
    assert!(
        matches!(&ok, Outcome::Created { session, .. } if session == "s1"),
        "{ok:?}"
    );
    let wrong_dir = verdict("/other", &Ok(draft_payload("s1", "/work")));
    assert_eq!(wrong_dir, Outcome::Unknown);
    let no_id = verdict("/work", &Ok(json!({"session": {"sessionId": " "}})));
    assert_eq!(no_id, Outcome::Unknown);
}

#[test]
fn verdict_refused_only_by_a_server_rejection_and_unknown_otherwise() {
    let refused = verdict(
        "/w",
        &Err(ZcodeConnectionError::RemoteRpcError("bad".into())),
    );
    assert_eq!(refused, Outcome::Refused("bad".into()));
    for lost in [
        ZcodeConnectionError::TimedOut,
        ZcodeConnectionError::OutcomeUnknown,
        ZcodeConnectionError::ProtocolError,
        ZcodeConnectionError::ServerUnavailable,
    ] {
        assert_eq!(
            verdict("/w", &Err(lost.clone())),
            Outcome::Unknown,
            "{lost:?}"
        );
    }
}

#[test]
fn refusal_reason_names_the_directory_and_hides_secrets() {
    let project = refusal_reason("/home/u/app", NO_PROJECT);
    assert!(
        project.contains("/home/u/app") && project.contains("как проект в ZCode"),
        "{project}"
    );
    let plain = refusal_reason("/w", "fixture create refused");
    assert!(
        plain.contains("fixture create refused") && plain.contains("/w"),
        "{plain}"
    );
    for secret in [
        "Authorization: Bearer abc",
        "bad token xyz",
        "X-Header: 1",
        "cookie=1",
    ] {
        let reason = refusal_reason("/w", secret);
        assert!(!reason.contains(secret), "{reason}");
        assert!(reason.contains("/w"), "{reason}");
    }
    let controlled = refusal_reason("/w", "line\u{0007}break");
    assert!(controlled.contains("linebreak"), "{controlled}");
    let long = refusal_reason("/w", &"x".repeat(500));
    assert!(long.chars().filter(|c| *c == 'x').count() == 200, "{long}");
    assert!(refusal_reason("/w", "   ").contains("/w"));
}

#[test]
fn not_submitted_carries_the_proof_fields_on_the_precondition_fault() {
    let fault = not_submitted("r");
    assert_eq!(fault.code, -32000);
    let data = fault.data.expect("data");
    assert_eq!(data["outcome"], "not_submitted");
    assert_eq!(data["admitted"], false);
    assert_eq!(data["notSubmitted"], true);
    assert_eq!(data["retryable"], false);
    assert_eq!(data["reason"], "r");
}

#[test]
fn before_send_allows_draft_eviction_but_refuses_pending_journal() {
    for count in [0, 31, 32, 33] {
        assert_eq!(before_send(count, false), None, "count={count}");
        assert_eq!(before_send(count, true), Some("ZCode журнал ждёт исхода прошлой отправки."));
    }
}

#[test]
fn settlement_binds_only_a_recorded_created_send() {
    let proof = json!(["t"]);
    let created = Outcome::Created {
        session: "s1".into(),
        proof: proof.clone(),
    };
    assert_eq!(
        settle_create(true, Some(created.clone()), "/w"),
        Settlement::Bound {
            session: "s1".into(),
            proof
        }
    );
    assert_eq!(
        settle_create(false, Some(created), "/w"),
        Settlement::Unknown
    );
    assert_eq!(
        settle_create(true, Some(Outcome::Unknown), "/w"),
        Settlement::Unknown
    );
    assert_eq!(
        settle_create(false, None, "/w"),
        Settlement::Absent("ZCode журнал изменился во время проверки.".into())
    );
    let refused = settle_create(false, Some(Outcome::Refused("nope".into())), "/w");
    assert!(
        matches!(&refused, Settlement::Absent(r) if r.contains("/w") && r.contains("nope")),
        "{refused:?}"
    );
}

#[test]
fn oldest_available_drafts_table() {
    for (count, protected, returned, expected) in [
        (31, None, false, vec![]),
        (32, None, false, vec![0]),
        (33, None, false, vec![0, 1]),
        (32, Some(0), false, vec![1]),
        (33, Some(0), true, vec![1, 2]),
        (32, None, true, vec![0]),
    ] {
        let mut entries: Vec<_> = (0..count).rev().map(|n| (format!("s{n:02}"), n as u64)).collect();
        if returned {
            let oldest = entries.pop().unwrap();
            entries.insert(0, oldest);
        }
        let protected = protected.map(|n| format!("s{n:02}"));
        let actual = oldest_available(entries.iter().map(|(id, age)| (id.as_str(), *age)), protected.as_deref());
        assert_eq!(actual, expected.into_iter().map(|n| format!("s{n:02}")).collect::<Vec<_>>());
    }
}
