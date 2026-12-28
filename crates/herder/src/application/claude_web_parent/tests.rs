use super::*;
use crate::domain::address::SessionRef;
use serde_json::json;

#[test]
fn cli_receipt_classification_table() {
    for (output, expected) in [
        (r#"{"ok":true,"session_id":"session_test"}"#, CliReceipt::Ok),
        (
            r#"{"ok":false,"session_id":"session_test","error":"Request not allowed"}"#,
            CliReceipt::SessionNotFound,
        ),
        (
            r#"{"ok":false,"session_id":"session_test","error":"Session not found: session_test"}"#,
            CliReceipt::SessionNotFound,
        ),
        (
            r#"{"ok":false,"session_id":"session_test","error":"Cloud sessions need a claude.ai sign-in to continue"}"#,
            CliReceipt::ProfileUnauthenticated,
        ),
        (
            "Cloud sessions need a claude.ai sign-in to continue",
            CliReceipt::ProfileUnauthenticated,
        ),
        ("garbage", CliReceipt::Other),
        (
            r#"{"ok":false,"session_id":"session_other","error":"Request not allowed"}"#,
            CliReceipt::Other,
        ),
        (
            r#"{"ok":false,"session_id":"session_other","error":"Session not found: session_other"}"#,
            CliReceipt::Other,
        ),
    ] {
        assert_eq!(
            classify_cli_receipt("session_test", output.as_bytes()),
            expected,
            "{output}"
        );
    }
}

#[test]
fn only_the_two_known_refusals_are_read_from_the_cli_text() {
    let said = |why: &str| format!("Error: failed to send message to cloud session session_1: {why}\n");
    for (stderr, expected) in [
        (said("elevated session requires a trusted device (HTTP 403)"), Some(CLOUD_SESSION_LOCKED)),
        (
            said("cloud session session_1 is archived and cannot accept new messages"),
            Some(CLOUD_SESSION_ARCHIVED),
        ),
        (
            said("Claude can't run in this project on the current plan. (HTTP 400)"),
            Some(CLOUD_MESSAGE_NOT_ACCEPTED),
        ),
        (
            said("OAuth access token has been revoked. (HTTP 401)"),
            Some(CLOUD_PROFILE_UNAUTHENTICATED),
        ),
        (said("forbidden (HTTP 403)"), None),
        (said("socket hang up"), None),
        (String::new(), None),
    ] {
        assert_eq!(cli_refusal(&stderr), expected, "{stderr}");
    }
}

#[test]
fn a_refused_session_is_told_from_an_unknown_outcome() {
    for (code, refused) in [
        (CLOUD_SESSION_NOT_FOUND, true),
        (CLOUD_SESSION_ARCHIVED, true),
        (CLOUD_SESSION_LOCKED, true),
        (CLOUD_PROFILE_UNAUTHENTICATED, false),
        ("cloud_send_failed", false),
        ("outcome_unknown", false),
    ] {
        assert_eq!(session_refused(code), refused, "{code}");
    }
}

#[test]
fn usage_limit_reset_is_scheduled_once_and_unknown_limit_is_not() {
    let reset = parse_usage_reset("429 usage limit; Retry-After: 120").unwrap();
    assert!(reset > now_ms() + 119_000);
    assert!(parse_usage_reset("session unavailable").is_none());
}

struct FakeSender;
impl CloudSessionSender for FakeSender {
    fn send_message(&self, id: &str, message: &str, key: &str) -> Result<Value, ParentSinkError> {
        assert_eq!(
            (id, message, key),
            ("session_01fake", "[herder callback] done", "stable")
        );
        Ok(json!({"ok":true,"session_id":id}))
    }
}

#[test]
fn cloud_adapter_verifies_session_and_uses_stable_delivery_key() {
    let item = OutboxItem {
        parent: SessionRef("parent".into()),
        child: SessionRef("child".into()),
        event_id: "turn".into(),
        request_key: "stable".into(),
        payload: json!({"message":"done"}),
    };
    let send = |id| {
        ClaudeWebParent {
            session_id: id,
            sender: &FakeSender,
        }
        .send(&item)
    };
    assert_eq!(send("session_01fake").unwrap().unwrap()["ok"], true);
    assert_eq!(
        send("cmsg_01fake").unwrap_err().code,
        "invalid_cloud_session"
    );
}

#[test]
fn explicit_target_validation_accepts_only_supported_cloud_ids() {
    assert!(valid_session("session_0163HBuECxj9a9oqnEhpxMyH"));
    assert!(valid_session("cse_01AbC"));
    assert!(!valid_session("session_bad-target"));
    assert!(!valid_session("other_01AbC"));
}

#[test]
fn enrolled_completion_reopens_from_disk_and_retries_the_same_callback() {
    use crate::{
        application::completion::{Admission, CompletionCore},
        domain::completion::ChildCompletion,
    };
    use std::cell::{Cell, RefCell};
    struct Sender(RefCell<Vec<String>>);
    impl CloudSessionSender for Sender {
        fn send_message(
            &self,
            id: &str,
            message: &str,
            key: &str,
        ) -> Result<Value, ParentSinkError> {
            assert_eq!((id, message), ("session_test", "[herder callback] done"));
            let mut keys = self.0.borrow_mut();
            keys.push(key.into());
            if keys.len() == 1 {
                return Err(ParentSinkError::unknown("cloud_send_timeout"));
            }
            Ok(json!({"ok":true,"session_id":id}))
        }
    }
    let path =
        std::env::temp_dir().join(format!("herder-cloud-outbox-{}.sqlite", std::process::id()));
    let mut writer = Writer::create_file(&path).unwrap();
    let child = SessionRef("child".into());
    let registration = CloudCompletion {
        sender: DeliveryPeer {
            host_id: "claude-web".into(),
            harness: "claude".into(),
            native_session_id: "session_test".into(),
        },
        turn_id: "turn".into(),
        name: Some("hx_cb_test".into()),
    };
    registration.enroll(&mut writer, &child, "0").unwrap();
    drop(writer);
    let writer = Writer::open_file(&path).unwrap();
    let raw = writer
        .get_setting(&json!(["cloud-completion", child.0]).to_string(), "turn")
        .unwrap()
        .unwrap();
    let enrolled: CloudCompletion = serde_json::from_str(&raw).unwrap();
    let event = ChildCompletion {
        event_id: enrolled.turn_id,
        child,
        parent: Some(SessionRef("claude-web:session_test".into())),
        confirmed: true,
        parent_stopped: false,
    };
    let clock = Cell::new(0);
    let sender = Sender(RefCell::new(Vec::new()));
    let sink = ClaudeWebParent {
        session_id: &enrolled.sender.native_session_id,
        sender: &sender,
    };
    let mut core = CompletionCore::new(writer, || clock.get());
    assert_eq!(
        core.accept_payload(&event, json!({"message":"done"}))
            .unwrap(),
        Admission::Accepted
    );
    let attempt = core.acquire_lease(&event, 120_000).unwrap();
    assert_eq!(
        sink.send(&attempt.item).unwrap_err().code,
        "cloud_send_timeout"
    );
    assert!(
        core.release(
            &event,
            attempt,
            &ParentSinkError::unknown("cloud_sender_unreachable")
        )
        .unwrap()
    );
    drop(core);
    let mut core = CompletionCore::new(Writer::open_file(&path).unwrap(), || clock.get());
    assert!(core.acquire_lease(&event, 120_000).is_err());
    clock.set(1000);
    let attempt = core.acquire_lease(&event, 120_000).unwrap();
    let receipt = sink.send(&attempt.item).unwrap();
    assert!(core.complete(&event, attempt, receipt).unwrap());
    assert!(core.acquire_lease(&event, 120_000).is_err());
    assert_eq!(sender.0.borrow()[0], sender.0.borrow()[1]);
    std::fs::remove_file(path).unwrap();
}

#[cfg(unix)]
#[test]
fn cli_sender_kills_a_stalled_noninteractive_command() {
    use std::os::unix::fs::PermissionsExt;
    let script = std::env::temp_dir().join(format!("herder-claude-timeout-{}", std::process::id()));
    std::fs::write(
        &script,
        "#!/bin/sh\nread ignored && exit 42\nexec sleep 10\n",
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let start = Instant::now();
    let result = ClaudeCliCloudSessionSender {
        executable: script.to_string_lossy().into_owned(),
        config_dir: "/tmp".into(),
    }
    .send_with_timeout("session_test", "done", Duration::from_millis(100));
    assert_eq!(result.unwrap_err().code, "cloud_send_timeout");
    assert!(start.elapsed() < Duration::from_secs(2));
    std::fs::remove_file(script).unwrap();
}

#[test]
fn cli_sender_keeps_the_cloud_command_receipt_as_json() {
    let script = std::env::temp_dir().join(format!("herder-claude-sender-{}", std::process::id()));
    std::fs::write(
        &script,
        "#!/bin/sh\nprintf '%s' '{\"ok\":true,\"session_id\":\"session_test\"}'\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let receipt = ClaudeCliCloudSessionSender {
        executable: script.to_string_lossy().into_owned(),
        config_dir: std::env::temp_dir(),
    }
    .send_message("session_test", "done", "stable")
    .unwrap();
    assert_eq!(receipt["session_id"], "session_test");
    std::fs::remove_file(script).unwrap();
}

#[cfg(unix)]
#[test]
fn cli_sender_falls_back_only_for_a_missing_session_and_caches_the_profile() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("sender");
    let log = home.path().join("sender.log");
    let first = home.path().join("one");
    let second = home.path().join("two");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$CLAUDE_CONFIG_DIR\" >> '{}'\nif [ \"$CLAUDE_CONFIG_DIR\" = '{}' ]; then\n  printf '%s' '{{\"ok\":false,\"session_id\":\"session_fallback\",\"error\":\"Request not allowed\"}}'\n  exit 1\nfi\nprintf '%s' '{{\"ok\":true,\"session_id\":\"session_fallback\"}}'\n",
            log.display(),
            first.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sender = ClaudeCliCloudSessionSender {
        executable: script.to_string_lossy().into_owned(),
        config_dir: first.clone(),
    };

    let receipt = sender
        .send_message_with_profiles(
            "session_fallback",
            "done",
            &[first.clone(), second.clone()],
            Duration::from_secs(30),
        )
        .unwrap();
    assert_eq!(receipt["ok"], true);
    sender
        .send_message_with_profiles(
            "session_fallback",
            "done again",
            &[first.clone(), second.clone()],
            Duration::from_secs(30),
        )
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        format!(
            "{}\n{}\n{}\n",
            first.display(),
            second.display(),
            second.display()
        )
    );
    std::fs::remove_file(script).unwrap();
    std::fs::remove_file(log).unwrap();
}

#[cfg(unix)]
#[test]
fn cli_sender_retries_exact_plan_refusal_on_the_next_call() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("sender");
    let state = home.path().join("state");
    let log = home.path().join("sender.log");
    let profile = home.path().join("profile");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$CLAUDE_CONFIG_DIR\" >> '{}'\nif [ ! -f '{}' ]; then touch '{}'; printf '%s\\n' \"Claude can't run in this project on the current plan. (HTTP 400)\" >&2; exit 1; fi\nprintf '%s' '{{\"ok\":true,\"session_id\":\"session_plan\"}}'\n",
            log.display(),
            state.display(),
            state.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sender = ClaudeCliCloudSessionSender {
        executable: script.to_string_lossy().into_owned(),
        config_dir: profile.clone(),
    };
    let first = sender
        .send_message_with_profiles(
            "session_plan",
            "first",
            std::slice::from_ref(&profile),
            Duration::from_secs(2),
        )
        .unwrap_err();
    assert_eq!(first.code, CLOUD_MESSAGE_NOT_ACCEPTED);
    let second = sender
        .send_message_with_profiles(
            "session_plan",
            "second",
            std::slice::from_ref(&profile),
            Duration::from_secs(2),
        )
        .unwrap();
    assert_eq!(second["session_id"], "session_plan");
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 2);
}

#[cfg(unix)]
#[test]
fn fake_cli_plan_refusal_is_retried_and_parent_receives_once() {
    use crate::{
        application::completion::CompletionCore,
        domain::completion::ChildCompletion,
    };
    use std::{cell::Cell, os::unix::fs::PermissionsExt};
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("sender");
    let state = home.path().join("state");
    let log = home.path().join("sender.log");
    let profile = home.path().join("profile");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$CLAUDE_CONFIG_DIR\" >> '{}'\nif [ ! -f '{}' ]; then touch '{}'; printf '%s\\n' \"Claude can't run in this project on the current plan. (HTTP 400)\" >&2; exit 1; fi\nprintf '%s' '{{\"ok\":true,\"session_id\":\"session_plan\"}}'\n",
            log.display(), state.display(), state.display(),
        ),
    ).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let sender = ClaudeCliCloudSessionSender {
        executable: script.to_string_lossy().into_owned(),
        config_dir: profile.clone(),
    };
    let event = ChildCompletion {
        event_id: "plan-turn".into(),
        child: SessionRef("child-plan".into()),
        parent: Some(SessionRef("claude-web:session_plan".into())),
        confirmed: true,
        parent_stopped: false,
    };
    let now = Cell::new(100);
    let mut core = CompletionCore::new(Writer::temporary().unwrap(), || now.get());
    core.accept_payload(&event, json!({"message":"done"})).unwrap();
    let mut delivered = 0;
    for at in [100, 1_100] {
        now.set(at);
        let lease = core.acquire_lease(&event, 600_000).unwrap();
        let parent = ClaudeWebParent { session_id: "session_plan", sender: &sender };
        match parent.send(&lease.item) {
            Ok(receipt) => {
                assert!(core.complete(&event, lease, receipt).unwrap());
                delivered += 1;
            }
            Err(error) => {
                assert_eq!(error.code, CLOUD_MESSAGE_NOT_ACCEPTED);
                assert!(core.release(&event, lease, &error).unwrap());
            }
        }
    }
    assert_eq!(delivered, 1);
    assert!(core.acquire_lease(&event, 600_000).is_err());
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 2);
}

#[cfg(unix)]
#[test]
fn cli_sender_does_not_fall_back_after_timeout() {
    use std::os::unix::fs::PermissionsExt;
    let suffix = format!("{}-timeout", std::process::id());
    let script = std::env::temp_dir().join(format!("herder-claude-sender-{suffix}"));
    let log = std::env::temp_dir().join(format!("herder-claude-sender-{suffix}.log"));
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$CLAUDE_CONFIG_DIR\" >> '{}'\nsleep 10\n",
            log.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let first = std::env::temp_dir().join(format!("herder-claude-profile-{suffix}-one"));
    let second = std::env::temp_dir().join(format!("herder-claude-profile-{suffix}-two"));
    let sender = ClaudeCliCloudSessionSender {
        executable: script.to_string_lossy().into_owned(),
        config_dir: first.clone(),
    };

    let result = sender.send_message_with_profiles(
        "session_timeout",
        "done",
        &[first, second],
        Duration::from_millis(100),
    );
    assert_eq!(result.unwrap_err().code, "cloud_send_timeout");
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
    std::fs::remove_file(script).unwrap();
    std::fs::remove_file(log).unwrap();
}

#[test]
fn config_dirs_keep_the_legacy_profile_when_the_new_env_is_unset() {
    let legacy = PathBuf::from("/tmp/legacy-claude-web");
    assert_eq!(config_dirs_from_env(None, &legacy), vec![legacy]);
    assert_eq!(
        config_dirs_from_env(
            Some(std::ffi::OsStr::new("/tmp/one:/tmp/two")),
            PathBuf::new().as_path()
        ),
        vec![PathBuf::from("/tmp/one"), PathBuf::from("/tmp/two")]
    );
}

#[cfg(unix)]
#[test]
fn child_harness_does_not_inherit_herder_credentials() {
    use std::os::unix::fs::PermissionsExt;
    const MARKER: &str = "HERDER_SYNTHETIC_CHILD_ENV_CASE";
    if std::env::var_os(MARKER).is_none() {
        // Keep the test runner's process environment untouched and never obtain
        // a real credential: only the isolated test subprocess gets dummy values.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "application::claude_web_parent::tests::child_harness_does_not_inherit_herder_credentials"])
            .env_clear()
            .env(MARKER, "1")
            .env("PATH", "/usr/bin:/bin")
            .env("AGENT_HERDER_DISARM_TOKEN", "synthetic-only")
            .env("AGENT_HERDER_EMBEDDING_TOKEN", "synthetic-only")
            .env("HTTPS_PROXY", "http://fixture.invalid")
            .env("OPENAI_API_KEY", "synthetic-provider")
            .env("AGENT_HERDER_MCP_TOKEN", "synthetic-harness")
            .env("HERDER_MCP_TOKEN", "synthetic-harness")
            .output().unwrap();
        assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "fake harness must execute its credential boundary test successfully");
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("harness");
    std::fs::write(&script, r#"#!/bin/sh
test -z "${AGENT_HERDER_DISARM_TOKEN+x}" || exit 21
test -z "${AGENT_HERDER_EMBEDDING_TOKEN+x}" || exit 22
test "$HTTPS_PROXY" = "http://fixture.invalid" || exit 23
test "$OPENAI_API_KEY" = "synthetic-provider" || exit 24
test -n "$PATH" || exit 25
test "$AGENT_HERDER_MCP_TOKEN" = "synthetic-harness" || exit 26
test "$HERDER_MCP_TOKEN" = "synthetic-harness" || exit 27
printf '%s' '{"ok":true,"session_id":"session_test"}'
"#).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let result = ClaudeCliCloudSessionSender {
        executable: script.to_string_lossy().into_owned(),
        config_dir: home.path().into(),
    }.send_with_timeout("session_test", "synthetic", Duration::from_secs(2));
    assert!(result.is_ok(), "fake harness credential boundary failed");
}
