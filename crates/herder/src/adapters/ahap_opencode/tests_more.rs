use super::*;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::tests::{setup, setup_with_policy};
use std::fs;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn attachments_marker_on_a_non_browser_harness_cannot_enable_uploads() {
    use crate::domain::attachment::InlineAttachment;
    let (fixture, adapter) = setup("upload-marker");
    assert!(!adapter.supports_attachments());
    let files = [InlineAttachment {
        name: "x".into(),
        mime_type: "text/plain".into(),
        data_base64: "eA==".into(),
    }];
    let payload = SendPayload::new("caption", &files).unwrap();
    let plan = DispatchPlan {
        target: SessionAddress {
            instance: adapter.instance.clone(),
            native_session_id: "sesABC".into(),
        },
        mode: SendMode::Start,
        expected_turn: None,
    };
    assert!(matches!(
        adapter.submit_bounded_payload(plan, payload, &RequestKey("key".into())),
        Err(SubmitError::DefinitelyNotSent { .. })
    ));
    assert!(
        !fs::read_to_string(fixture.0.join("trace"))
            .unwrap()
            .lines()
            .any(|m| m == "sendMessage")
    );
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn automatic_clone_refuses_without_the_explicit_native_capability() {
    let (fixture, adapter) = setup("success");
    let plan = DispatchPlan {
        target: SessionAddress {
            instance: adapter.instance.clone(),
            native_session_id: "sesABC".into(),
        },
        mode: SendMode::Queue,
        expected_turn: None,
    };
    assert!(matches!(
        adapter.for_automatic_continuation().submit_bounded(
            plan,
            "hi",
            &RequestKey("key".into())
        ),
        Err(SubmitError::DefinitelyNotSent { .. })
    ));
    assert!(
        !fs::read_to_string(fixture.0.join("trace"))
            .unwrap()
            .lines()
            .any(|line| line == "sendMessage")
    );
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn remote_codex_create_options_reach_only_a_capable_executor() {
    let options = crate::application::scoped_stop::CodexCreateOptions {
        parent: None,
        name: None,
        model: Some("gpt-6.2-sol".into()),
        cwd: Some("/target/project".into()),
        reasoning_effort: Some("low".into()),
        service_tier: Some("normal".into()),
    };
    let (old, legacy) =
        setup_with_policy("success", "codex", SendMode::Queue, "thread").unwrap();
    assert!(matches!(
        legacy.create_root_with_options("key", "", &options),
        Err(SubmitError::DefinitelyNotSent { .. })
    ));
    assert!(
        !fs::read_to_string(old.0.join("trace"))
            .unwrap()
            .contains("createSession")
    );
    let (current, adapter) =
        setup_with_policy("owner-options", "codex", SendMode::Queue, "thread").unwrap();
    let address = adapter
        .create_root_with_options("key", "", &options)
        .unwrap();
    assert_eq!(address.native_session_id, "thread");
    let wire: Value =
        serde_json::from_slice(&fs::read(current.0.join("trace.create")).unwrap()).unwrap();
    assert_eq!(
        wire,
        json!({"name":"Чат key","cwd":"/target/project","model":"gpt-6.2-sol","reasoningEffort":"low","serviceTier":"normal"})
    );
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn opencode_model_and_cwd_use_create_session() {
    let options = crate::application::scoped_stop::CodexCreateOptions {
        model: Some("opencodex/gpt-5.6-sol".into()),
        cwd: Some("/target/project".into()),
        ..Default::default()
    };
    let (v22_fixture, v22) = setup("success");
    assert!(matches!(
        v22.create_root_with_options("key", "", &options),
        Err(SubmitError::DefinitelyNotSent { .. })
    ));
    assert!(
        !fs::read_to_string(v22_fixture.0.join("trace"))
            .unwrap()
            .lines()
            .any(|line| line == "createSession")
    );
    let (fixture, adapter) = setup("owner-v2");
    adapter
        .create_root_with_options("key", "", &options)
        .unwrap();
    let wire: Value =
        serde_json::from_slice(&fs::read(fixture.0.join("trace.create")).unwrap()).unwrap();
    assert_eq!(
        wire,
        json!({"name":"Чат key","cwd":"/target/project","model":"opencodex/gpt-5.6-sol"})
    );
    assert!(
        fs::read_to_string(fixture.0.join("trace"))
            .unwrap()
            .lines()
            .any(|line| line == "createSession")
    );
    let creates_before_invalid = fs::read_to_string(fixture.0.join("trace"))
        .unwrap()
        .lines()
        .filter(|line| *line == "createSession")
        .count();
    for model in ["gpt-5", "/gpt-5", "opencodex/"] {
        let mut invalid = options.clone();
        invalid.model = Some(model.into());
        assert!(matches!(
            adapter.create_root_with_options("invalid", "", &invalid),
            Err(SubmitError::DefinitelyNotSent { .. })
        ));
    }
    assert_eq!(
        fs::read_to_string(fixture.0.join("trace"))
            .unwrap()
            .lines()
            .filter(|line| *line == "createSession")
            .count(),
        creates_before_invalid
    );
    let mut nested = options;
    nested.model = Some("opencodex/gpt-5/preview".into());
    adapter
        .create_root_with_options("nested", "", &nested)
        .unwrap();
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn existing_session_send_does_not_require_create_capability() {
    let (f, b) = setup("no_create");
    let a = SessionAddress {
        instance: b.instance.clone(),
        native_session_id: "sesABC".into(),
    };
    assert!(b.create_root_bounded("create", "prompt").is_err());
    let snapshot = b.snapshot(&a).await.unwrap();
    let plan = crate::domain::adapter::decide_send(
        &snapshot,
        &crate::domain::adapter::SendCommand {
            mode: SendMode::Start,
        },
    )
    .unwrap();
    let receipt = b
        .submit_bounded(plan, "hi", &RequestKey("key".into()))
        .unwrap();
    assert!(matches!(
        b.reconcile(&receipt.receipt).await.unwrap(),
        Observation::Confirmed { .. }
    ));
    drop(b);
    let trace = fs::read_to_string(f.0.join("trace")).unwrap();
    assert!(!trace.lines().any(|m| m == "createSession"));
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn exact_start_receipt_and_native_readback() {
    let (f, b) = setup("success");
    let a = b.create_root_bounded("create", "prompt").unwrap();
    assert_eq!(b.initial_delivery_mode(), SendMode::Start);
    let snapshot = b.snapshot(&a).await.unwrap();
    assert_eq!(snapshot.activity, SessionActivity::Idle);
    let plan = crate::domain::adapter::decide_send(
        &snapshot,
        &crate::domain::adapter::SendCommand {
            mode: SendMode::Start,
        },
    )
    .unwrap();
    let admission = b
        .submit_bounded(plan, "hi", &RequestKey("key".into()))
        .unwrap();
    assert!(matches!(
        b.reconcile(&admission.receipt).await.unwrap(),
        Observation::Confirmed { .. }
    ));
    let mut other = admission.receipt.clone();
    other.native_id = "msg_other".into();
    assert!(matches!(
        b.reconcile(&other).await.unwrap(),
        Observation::Unknown { .. }
    ));
    drop(b);
    assert_eq!(
        fs::read_to_string(f.0.join("trace"))
            .unwrap()
            .lines()
            .filter(|x| *x == "sendMessage")
            .count(),
        1
    );
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn missing_native_receipt_stays_unknown_and_wrong_instance_does_not_send() {
    let (f, b) = setup("missing");
    let mut a = b.create_root_bounded("create", "prompt").unwrap();
    a.instance.node.0 = "other".into();
    let wrong = DispatchPlan {
        target: a.clone(),
        mode: SendMode::Start,
        expected_turn: None,
    };
    assert!(matches!(
        b.submit_bounded(wrong, "hi", &RequestKey("key".into())),
        Err(SubmitError::DefinitelyNotSent { .. })
    ));
    a.instance = b.instance.clone();
    let p = DispatchPlan {
        target: a,
        mode: SendMode::Start,
        expected_turn: None,
    };
    assert!(matches!(
        b.submit_bounded(p, "hi", &RequestKey("key".into())),
        Err(SubmitError::OutcomeUnknown { .. })
    ));
    drop(b);
    assert_eq!(
        fs::read_to_string(f.0.join("trace"))
            .unwrap()
            .lines()
            .filter(|x| *x == "sendMessage")
            .count(),
        1
    );
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn duplicate_native_id_across_roles_is_unknown() {
    let (_f, b) = setup("duplicate");
    let a = b.create_root_bounded("create", "prompt").unwrap();
    let receipt = NativeReceipt {
        target: a,
        native_id: "msg_ABC".into(),
    };
    assert!(matches!(
        b.reconcile(&receipt).await.unwrap(),
        Observation::Unknown { .. }
    ));
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn zcode_queue_uses_opaque_ids_and_runner_receipt_stays_unknown_once() {
    let (f, b) = setup_with_policy(
        "runner_receipt",
        "zcode",
        SendMode::Queue,
        "session:opaque/β",
    )
    .unwrap();
    assert_eq!(b.client.harness(), "zcode");
    assert_eq!(b.initial_delivery_mode(), SendMode::Queue);

    let address = b.create_root_bounded("create", "prompt").unwrap();
    assert_eq!(address.native_session_id, "session:opaque/β");
    let snapshot = b.snapshot(&address).await.unwrap();
    assert_eq!(snapshot.capabilities[1].name, "deliver.queue");
    assert_eq!(snapshot.capabilities[1].supported, Support::Supported);
    let mut wrong_mode = crate::domain::adapter::decide_send(
        &snapshot,
        &crate::domain::adapter::SendCommand {
            mode: SendMode::Queue,
        },
    )
    .unwrap();
    wrong_mode.mode = SendMode::Start;
    assert!(matches!(
        b.submit_bounded(wrong_mode, "hi", &RequestKey("key".into())),
        Err(SubmitError::DefinitelyNotSent { .. })
    ));

    let plan = crate::domain::adapter::decide_send(
        &snapshot,
        &crate::domain::adapter::SendCommand {
            mode: SendMode::Queue,
        },
    )
    .unwrap();
    assert!(matches!(
        b.submit_bounded(plan, "hi", &RequestKey("key".into())),
        Err(SubmitError::OutcomeUnknown { .. })
    ));

    let readback = NativeReceipt {
        target: address,
        native_id: "native/message:β".into(),
    };
    assert!(matches!(
        b.reconcile(&readback).await.unwrap(),
        Observation::Confirmed { .. }
    ));
    drop(b);
    let trace = fs::read_to_string(f.0.join("trace")).unwrap();
    assert_eq!(trace.lines().filter(|m| *m == "sendMessage").count(), 1);
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn configured_harness_and_instance_must_match_verified_client() {
    let (f, b) =
        setup_with_policy("success", "zcode", SendMode::Queue, "session:opaque").unwrap();
    let opencode_policy = AhapPortPolicy {
        harness: "opencode".into(),
        initial_delivery_mode: SendMode::Start,
    };
    assert!(
        AhapOpenCode::new_with_policy(
            b.client.clone(),
            b.instance.clone(),
            b.cwd.clone(),
            b.name.clone(),
            opencode_policy,
        )
        .is_err()
    );
    let mut other_instance = b.instance.clone();
    other_instance.instance_id = "other-profile".into();
    assert!(
        AhapOpenCode::new_with_policy(
            b.client.clone(),
            other_instance,
            b.cwd.clone(),
            b.name.clone(),
            b.policy.clone(),
        )
        .is_err()
    );
    drop(b);
    assert_eq!(
        fs::read_to_string(f.0.join("trace"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}
#[test]
fn native_ids_are_opaque_bounded_and_control_free() {
    assert!(valid_native_id("session:opaque/β"));
    assert!(valid_native_id("native/message:β"));
    assert!(!valid_native_id(""));
    assert!(!valid_native_id(&"x".repeat(4097)));
    assert!(!valid_native_id("session\nforged"));
}
#[test]
fn recovery_requires_one_native_user_message_with_exact_session_and_key_evidence() {
    let row = json!({"id":"msg-native","nativeMessageId":"msg-native","role":"user",
        "sessionId":"session-a","sourceCommandId":"queue_agent-herder:auto:request-k"});
    let messages = json!([row.clone()]);
    assert_eq!(
        recovered_message_id(&messages, "session-a", "request-k", "zcode"),
        Some("msg-native".into())
    );
    assert_eq!(
        recovered_message_id(&messages, "session-b", "request-k", "zcode"),
        None
    );
    assert_eq!(
        recovered_message_id(&messages, "session-a", "other-key", "zcode"),
        None
    );
    assert_eq!(
        recovered_message_id(&messages, "session-a", "request-k", "opencode"),
        None
    );
    let opencode = json!([{"id":"msg-opencode","nativeMessageId":"msg-opencode","role":"user",
        "sessionId":"session-a","inputId":"request-k"}]);
    assert_eq!(
        recovered_message_id(&opencode, "session-a", "request-k", "opencode"),
        Some("msg-opencode".into())
    );
    assert_eq!(
        recovered_message_id(&opencode, "session-a", "other-key", "opencode"),
        None
    );
    assert_eq!(
        recovered_message_id(
            &json!([row.clone(), row.clone()]),
            "session-a",
            "request-k",
            "zcode"
        ),
        None
    );
    for field in ["nativeMessageId", "sourceCommandId"] {
        let mut incomplete = row.clone();
        incomplete.as_object_mut().unwrap().remove(field);
        assert_eq!(
            recovered_message_id(&json!([incomplete]), "session-a", "request-k", "zcode"),
            None
        );
    }
    let mut conflicting = row.clone();
    conflicting["inputId"] = json!("different-key");
    assert_eq!(
        recovered_message_id(&json!([conflicting]), "session-a", "request-k", "zcode"),
        None
    );
    let mut synthetic = row.clone();
    synthetic["id"] = json!("zcode-message-0");
    assert_eq!(
        recovered_message_id(&json!([synthetic]), "session-a", "request-k", "zcode"),
        None
    );
    let mut assistant = row;
    assistant["role"] = json!("assistant");
    assert_eq!(
        recovered_message_id(&json!([assistant]), "session-a", "request-k", "zcode"),
        None
    );
}
#[test]
fn zcode_recovery_requires_automation_anchor_and_rejects_reserved_key_aliases() {
    let base = json!({"id":"msg-native","nativeMessageId":"msg-native","role":"user"});
    for fields in [
        json!({"sourceCommandId":"request-k"}),
        json!({"inputId":"request-k"}),
        json!({"inputId":"agent-herder:auto:request-k"}),
        json!({"sourceCommandId":"request-k","inputId":"request-k"}),
    ] {
        let mut row = base.clone();
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        assert_eq!(
            recovered_message_id(&json!([row]), "session-a", "request-k", "zcode"),
            None
        );
    }
    for anchor in [
        "agent-herder:auto:request-k",
        "queue_agent-herder:auto:request-k",
    ] {
        let mut row = base.clone();
        row["sourceCommandId"] = json!(anchor);
        row["inputId"] = json!("request-k");
        assert_eq!(
            recovered_message_id(&json!([row.clone()]), "session-a", "request-k", "zcode"),
            Some("msg-native".into())
        );
        row["sessionId"] = json!("other-session");
        assert_eq!(
            recovered_message_id(&json!([row]), "session-a", "request-k", "zcode"),
            None
        );
    }
    for key in [
        "agent-herder:auto:request-k",
        "queue_agent-herder:auto:request-k",
    ] {
        let mut row = base.clone();
        row["sourceCommandId"] = json!(key);
        assert_eq!(
            recovered_message_id(&json!([row]), "session-a", key, "zcode"),
            None
        );
    }
    let key = "create-prompt:782a4a3d9263b0e2690f1847a710fd7597a48c57a9e0f04e8cf5a24dc85b672d";
    let row = json!({"id":"msg_mwfieii0_d643363f-cb40-4f1d-a28f-570d5ee3a54c",
        "nativeMessageId":"msg_mwfieii0_d643363f-cb40-4f1d-a28f-570d5ee3a54c","role":"user",
        "sessionId":"sess_bae78beb-46f1-4199-8eaa-d1a145b1833e",
        "sourceCommandId":format!("agent-herder:auto:{key}")});
    assert_eq!(
        recovered_message_id(
            &json!([row]),
            "sess_bae78beb-46f1-4199-8eaa-d1a145b1833e",
            key,
            "zcode"
        ),
        Some("msg_mwfieii0_d643363f-cb40-4f1d-a28f-570d5ee3a54c".into())
    );
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn zcode_unloaded_idle_requires_cold_proof() {
    let (_fixture, port) =
        setup_with_policy("cold_unloaded_idle", "zcode", SendMode::Queue, "cold").unwrap();
    let address = SessionAddress {
        instance: port.instance.clone(),
        native_session_id: "cold".into(),
    };
    assert_eq!(
        port.snapshot(&address).await.unwrap().activity,
        SessionActivity::Unknown
    );
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn zcode_recovers_original_queue_after_runner_eof() {
    let (fixture, port) =
        setup_with_policy("zcode_eof", "zcode", SendMode::Queue, "existing").unwrap();
    let address = SessionAddress {
        instance: port.instance.clone(),
        native_session_id: "existing".into(),
    };
    let key = RequestKey("key".into());
    let plan = DispatchPlan {
        target: address.clone(),
        mode: SendMode::Queue,
        expected_turn: None,
    };
    assert!(matches!(
        port.submit_bounded(plan, "hi", &key),
        Err(SubmitError::OutcomeUnknown { .. })
    ));
    let receipt = port
        .recover_admission(&address, &key)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        port.reconcile(&receipt).await.unwrap(),
        Observation::Confirmed { .. }
    ));
    let trace = fs::read_to_string(fixture.0.join("trace")).unwrap();
    assert_eq!(
        trace
            .lines()
            .filter(|method| *method == "sendMessage")
            .count(),
        1
    );
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn zcode_lost_ack_recovery_uses_only_bounded_native_reads() {
    let (fixture, adapter) =
        setup_with_policy("recovery", "zcode", SendMode::Queue, "session:opaque").unwrap();
    let target = SessionAddress {
        instance: adapter.instance.clone(),
        native_session_id: "session:opaque".into(),
    };
    let receipt = adapter
        .recover_admission(&target, &RequestKey("key".into()))
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(ReceiptReference::decode(&receipt.native_id).unwrap(), ReceiptReference::Message(id) if id == "native/message:β")
    );
    assert!(matches!(
        adapter.reconcile(&receipt).await.unwrap(),
        Observation::Confirmed { .. }
    ));
    drop(adapter);
    let trace = fs::read_to_string(fixture.0.join("trace")).unwrap();
    assert!(trace.lines().all(|method| matches!(
        method,
        "initialize" | "init" | "getSession" | "getSessionMessages"
    )));
    assert_eq!(
        trace
            .lines()
            .filter(|method| *method == "getSessionMessages")
            .count(),
        2
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn chats_created_with_different_first_prompts_get_their_own_titles() {
    let mut titles = Vec::new();
    for (session, prompt) in [
        ("chat-a", "Проверь очередь релизов на сервере"),
        ("chat-b", "Сравни тарифы облака для отдела"),
    ] {
        let (fixture, adapter) =
            setup_with_policy("success", "chatgpt", SendMode::Queue, session).unwrap();
        adapter.create_root_bounded("create", prompt).unwrap();
        let options: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(fixture.0.join("trace.create")).unwrap())
                .unwrap();
        titles.push(options["name"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        titles,
        ["Проверь очередь релизов на сервере", "Сравни тарифы облака для отдела"]
    );
}
