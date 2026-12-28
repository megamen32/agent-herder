use super::*;
use super::tests::*;
use crate::{adapters::codex::connection::CodexInstance, domain::address::NodeRef};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
#[test]
fn retry_429_without_a_meter_requires_a_configured_custom_responses_route() {
    for (case, provider, expected) in [
        ("throttle-responses", "pinned", SameRouteRetry::Ready),
        ("throttle-subscription", "pinned", SameRouteRetry::Hold),
        ("throttle-oauth-openai", "pinned", SameRouteRetry::Hold),
        ("throttle-oauth-chatgpt", "pinned", SameRouteRetry::Hold),
        ("throttle-oauth-proxy", "pinned", SameRouteRetry::Ready),
        ("throttle-unconfigured", "pinned", SameRouteRetry::Hold),
        (
            "throttle-built-in",
            "openai",
            SameRouteRetry::UseQuotaPolicy,
        ),
    ] {
        let dir = std::env::temp_dir()
            .join(format!("herder-codex-retry-{}-{case}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let home = dir.canonicalize().unwrap();
        fs::write(home.join("app-server"), RPC_FIXTURE).unwrap();
        fs::write(home.join("case"), case).unwrap();
        let target = SessionAddress {
            instance: InstanceRef {
                node: NodeRef("local".into()),
                instance_id: "test".into(),
            },
            native_session_id: "saved-thread".into(),
        };
        let control = CodexControl::open(
            CodexInstance {
                instance_id: "test".into(),
                executable: PathBuf::from("/usr/bin/python3"),
                code_home: home.clone(),
                cwd: home.clone(),
                socket_path: None,
            },
            target.instance.clone(),
            Duration::from_secs(3),
        )
        .unwrap();
        let boundary = RecoveryBoundary {
            turn_id: "old-turn".into(),
            input_item_id: "user-item".into(),
            cwd: home.to_str().unwrap().into(),
            provider: provider.into(),
            model: Some("old-model".into()),
            started_at_ms: 100_000,
            last_work_at_ms: Some(101_000),
            failure: RecoveryFailure::Throttled,
            ancestors: vec![],
        };
        let actual = control.same_route_retry(&target, &boundary);
        drop(control);
        fs::remove_dir_all(home).unwrap();
        assert_eq!(actual, expected, "{case}");
    }
}

#[test]
fn recovery_after_429_uses_verified_native_turn_attribution() {
    for (case, trigger, expected) in [
        ("goal-composer-preexisting", "composer", true),
        ("goal-composer-unavailable", "composer", true),
        ("goal-composer-queued", "composer", false),
        ("goal-composer-finished", "composer", false),
        ("goal-composer-running", "composer", false),
        ("goal-composer-superseded", "composer", false),
        ("resumed-progress", "resume_interrupted_task", true),
        ("resumed-unattributed", "composer", false),
        ("resumed-question", "resume_interrupted_task", false),
        ("resumed-final", "resume_interrupted_task", false),
        ("goal-provider-failure", "goal", true),
        ("goal-active", "goal", true),
        ("goal-cleared", "goal", true),
        ("goal-complete", "goal", true),
        ("goal-paused", "goal", true),
        ("goal-blocked-later", "goal", true),
        ("goal-question", "goal", false),
        ("goal-unrelated-turn", "composer", false),
        ("goal-composer-provider-failure", "composer", true),
        ("goal-composer-blocked-later", "composer", true),
    ] {
        let dir =
            std::env::temp_dir().join(format!("herder-goal-{}-{case}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let home = dir.canonicalize().unwrap();
        fs::create_dir(home.join("sessions")).unwrap();
        fs::write(home.join("app-server"), RPC_FIXTURE).unwrap();
        fs::write(home.join("case"), case).unwrap();
        let event = json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"old-turn",
            "root_turn_id":"old-turn","turn_attribution":{"turn_id":"old-turn","root_turn_id":"old-turn",
            "turn_trigger":trigger,"parent_turn_id":null,"initiating_agent_path":null}}});
        fs::write(
            home.join("sessions/rollout-saved-thread.jsonl"),
            format!("{event}\n"),
        )
        .unwrap();
        let db = rusqlite::Connection::open(home.join("thread_history_1.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE thread_turns(thread_id TEXT, turn_id TEXT, status TEXT, rollout_byte_offset INTEGER);
            INSERT INTO thread_turns VALUES ('saved-thread','old-turn','failed',0);").unwrap();
        drop(db);
        let target = SessionAddress {
            instance: InstanceRef {
                node: NodeRef("local".into()),
                instance_id: "test".into(),
            },
            native_session_id: "saved-thread".into(),
        };
        let control = CodexControl::open(
            CodexInstance {
                instance_id: "test".into(),
                executable: PathBuf::from("/usr/bin/python3"),
                code_home: home.clone(),
                cwd: home.clone(),
                socket_path: None,
            },
            target.instance.clone(),
            Duration::from_secs(3),
        )
        .unwrap();
        let observed = control.read_boundary(&target).unwrap();
        drop(control);
        let calls = fs::read_to_string(home.join("calls")).unwrap();
        fs::remove_dir_all(home).unwrap();
        assert_eq!(observed.is_some(), expected, "{case}");
        assert!(
            !calls.lines().any(|method| method == "thread/goal/get"),
            "{case}"
        );
        if let Some(boundary) = observed {
            assert_eq!(boundary.turn_id, "old-turn");
            let anchor = match trigger {
                "resume_interrupted_task" => "progress",
                "composer" => "user-item",
                _ => "old-turn",
            };
            assert_eq!(boundary.input_item_id, anchor);
            assert_eq!(boundary.provider, "pinned");
            assert_eq!(boundary.model.as_deref(), Some("old-model"));
        }
    }
}

#[test]
fn cold_same_route_pins_saved_model_for_non_throttle_failure() {
    let root = std::env::temp_dir().join(format!("herder-codex-pin-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    fs::write(root.join("app-server"), RPC_FIXTURE).unwrap();
    fs::write(root.join("case"), "cold-same").unwrap();
    let target = SessionAddress {
        instance: InstanceRef {
            node: NodeRef("local".into()),
            instance_id: "test".into(),
        },
        native_session_id: "saved-thread".into(),
    };
    let control = CodexControl::open(
        CodexInstance {
            instance_id: "test".into(),
            executable: PathBuf::from("/usr/bin/python3"),
            code_home: root.clone(),
            cwd: root.clone(),
            socket_path: None,
        },
        target.instance.clone(),
        Duration::from_secs(3),
    )
    .unwrap();
    let boundary = control.read_boundary(&target).unwrap().unwrap();
    assert_eq!(boundary.failure, RecoveryFailure::Retryable);
    let route = RecoveryRoute {
        provider: boundary.provider.clone(),
        model: boundary.model.clone(),
    };
    let submit = || {
        control.submit(
            &target,
            &boundary,
            &route,
            RecoveryPermit {
                reserve: 0,
                quota_proof: None,
                still_allowed: &|| true,
            },
            "continue",
            &RequestKey("exact-request".into()),
        )
    };
    let receipt = submit().unwrap().receipt;
    let failed_retry = control.read_boundary(&target).unwrap().unwrap();
    assert_eq!(failed_retry.turn_id, receipt.native_id);
    assert_eq!(failed_retry.input_item_id, "recovery-input");
    assert_eq!(failed_retry.failure, RecoveryFailure::Retryable);
    assert!(matches!(
        submit(),
        Err(SubmitError::DefinitelyNotSent { .. })
    ));
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|method| *method == "turn/start")
            .count(),
        1
    );
    drop(control);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn alternate_capability_is_read_only_and_only_own_exact_primary_may_unsubscribe() {
    for case in ["already-loaded", "own-warm", "own-bad-key", "own-held"] {
        let root = std::env::temp_dir()
            .join(format!("herder-codex-detach-{}-{case}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        fs::write(root.join("app-server"), RPC_FIXTURE).unwrap();
        fs::write(root.join("case"), case).unwrap();
        let target = SessionAddress {
            instance: InstanceRef {
                node: NodeRef("local".into()),
                instance_id: "test".into(),
            },
            native_session_id: "saved-thread".into(),
        };
        let control = CodexControl::open(
            CodexInstance {
                instance_id: "test".into(),
                executable: PathBuf::from("/usr/bin/python3"),
                code_home: root.clone(),
                cwd: root.clone(),
                socket_path: None,
            },
            target.instance.clone(),
            Duration::from_secs(3),
        )
        .unwrap();
        let boundary = control.read_boundary(&target).unwrap().unwrap();
        if case != "already-loaded" {
            control
                .state
                .lock()
                .unwrap()
                .recovery_subscriptions
                .insert(target.native_session_id.clone());
        }
        let route = RecoveryRoute {
            provider: "alternate".into(),
            model: Some("model".into()),
        };
        assert_eq!(
            control.supports_alternate(&target, &boundary, &route),
            case != "already-loaded"
        );
        assert!(
            !fs::read_to_string(root.join("calls"))
                .unwrap()
                .contains("thread/unsubscribe")
        );
        let result = control.submit(
            &target,
            &boundary,
            &route,
            RecoveryPermit {
                reserve: 0,
                quota_proof: None,
                still_allowed: &|| case != "own-held",
            },
            "continue",
            &RequestKey("key".into()),
        );
        assert!(matches!(result, Err(SubmitError::DefinitelyNotSent { .. })));
        let calls = fs::read_to_string(root.join("calls")).unwrap();
        assert_eq!(
            calls.lines().filter(|m| *m == "thread/unsubscribe").count(),
            usize::from(case == "own-warm")
        );
        assert!(!calls.contains("thread/resume") && !calls.contains("turn/start"));
        drop(control);
        fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn recovery_checks_owner_hold_and_alternate_route_before_submit() {
    for (case, resumes, starts, quota_checks) in [
        ("cold", 1, 1, 2),
        ("already-loaded", 0, 0, 0),
        ("root-held", 0, 0, 0),
        ("ignored", 1, 0, 1),
        ("rotated", 1, 0, 1),
        ("lost-quota", 1, 0, 2),
        ("managed", 0, 0, 0),
        ("rejected", 1, 0, 1),
        ("uncertain", 1, 0, 1),
    ] {
        let root = std::env::temp_dir().join(format!(
            "herder-codex-recovery-{}-{case}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        fs::write(root.join("app-server"), RPC_FIXTURE).unwrap();
        fs::write(root.join("case"), case).unwrap();
        let target = SessionAddress {
            instance: InstanceRef {
                node: NodeRef("fixture-node".into()),
                instance_id: "fixture-instance".into(),
            },
            native_session_id: "saved-thread".into(),
        };
        let control = CodexControl::open(
            CodexInstance {
                instance_id: target.instance.instance_id.clone(),
                executable: PathBuf::from("/usr/bin/python3"),
                code_home: root.clone(),
                cwd: root.clone(),
                socket_path: None,
            },
            target.instance.clone(),
            Duration::from_secs(3),
        )
        .unwrap();
        let boundary = control.read_boundary(&target).unwrap().unwrap();
        let route = if case == "root-held" {
            RecoveryRoute {
                provider: boundary.provider.clone(),
                model: boundary.model.clone(),
            }
        } else {
            RecoveryRoute {
                provider: "alternate".into(),
                model: Some("codex/gpt-5.6-luna".into()),
            }
        };
        let credential = static_responses_route(
            &json!({"wire_api":"responses","base_url":BASE_URL,"experimental_bearer_token":BEARER}),
            &route.provider,
        )
        .unwrap()
        .credential;
        let checks = AtomicUsize::new(0);
        let still_available =
            || checks.fetch_add(1, Ordering::Relaxed) == 0 || case != "lost-quota";
        let result = control.submit(
            &target,
            &boundary,
            &route,
            RecoveryPermit {
                reserve: 20,
                quota_proof: Some(RecoveryQuotaProof {
                    credential: &credential,
                    still_available: &still_available,
                }),
                still_allowed: &|| case != "root-held",
            },
            "continue fixture",
            &RequestKey("exact-request".into()),
        );
        if starts == 1 {
            let receipt = result.unwrap().receipt;
            assert_eq!(receipt.target, target);
            assert_eq!(receipt.native_id, "new-turn");
        } else if case == "uncertain" {
            assert!(
                matches!(result, Err(SubmitError::OutcomeUnknown { .. })),
                "{result:?}"
            );
            assert!(!format!("{result:?}").contains(BEARER));
        } else {
            assert!(
                matches!(result, Err(SubmitError::DefinitelyNotSent { .. })),
                "{case}: {result:?}"
            );
            assert!(!format!("{result:?}").contains(BEARER));
        }
        assert_eq!(checks.load(Ordering::Relaxed), quota_checks, "{case}");
        let calls = fs::read_to_string(root.join("calls")).unwrap();
        assert_eq!(
            calls.lines().filter(|m| *m == "thread/resume").count(),
            resumes,
            "{case}"
        );
        assert_eq!(
            calls.lines().filter(|m| *m == "turn/start").count(),
            starts,
            "{case}"
        );
        drop(control);
        fs::remove_dir_all(root).unwrap();
    }
}
