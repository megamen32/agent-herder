use super::*;

#[test]
fn reader_profile_table() {
    use super::super::Reader;
    use std::collections::BTreeMap;
    let empty = BTreeMap::new();
    let yaml = BTreeMap::from([("FAST_AGENT_HOME".into(), "/home/a".into())]);
    let external = BTreeMap::from([("AHAP_HARNESS".into(), "worker".into())]);
    let invalid = BTreeMap::from([("UNKNOWN".into(), "x".into())]);
    for (reader, base, script, env, expected) in [
        (Reader::Yaml, false, false, &yaml, true),
        (Reader::Yaml, false, false, &empty, true),
        (Reader::Yaml, false, false, &invalid, false),
        (Reader::Yaml, true, false, &yaml, false),
        (Reader::Yaml, false, true, &yaml, false),
        (Reader::External, false, true, &external, true),
        (Reader::External, false, false, &empty, true),
        (
            Reader::External,
            false,
            false,
            &BTreeMap::from([("AHAP_HARNESS".into(), "".into())]),
            false,
        ),
        (Reader::Mcp, false, false, &empty, true),
        (Reader::None, false, false, &empty, true),
    ] {
        assert_eq!(reader_profile_valid(reader, base, script, env), expected);
    }
}

#[test]
fn script_path_table() {
    for (present, absolute, expected) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ] {
        assert_eq!(script_path_valid(present, absolute), expected);
    }
}

#[test]
fn scripted_url_binding_table() {
    for (http, has_url, expected) in [
        (false, false, true),
        (false, true, false),
        (true, false, false),
        (true, true, true),
    ] {
        assert_eq!(scripted_url_binding_valid(http, has_url), expected);
    }
}

#[test]
fn http_url_table() {
    for (raw, expected) in [
        ("https://example.test", true),
        ("http://localhost:3000/path", true),
        ("ftp://example.test", false),
        ("not a url", false),
        ("https://user@example.test", false),
        ("https://user:pass@example.test", false),
        ("https://example.test?q=1", false),
        ("https://example.test#frag", false),
        ("https://", false),
    ] {
        let parsed = reqwest::Url::parse(raw);
        assert_eq!(parsed.as_ref().is_ok_and(http_url_valid), expected, "{raw}");
    }
}

#[test]
fn missing_runner_path_table() {
    use std::collections::BTreeMap;
    let paths = ["FAST_AGENT_HOME", "FAST_AGENT_BIN"];
    for (env, expected) in [
        (BTreeMap::new(), Some("FAST_AGENT_HOME")),
        (
            BTreeMap::from([("FAST_AGENT_HOME".into(), "/home/a".into())]),
            Some("FAST_AGENT_BIN"),
        ),
        (
            BTreeMap::from([
                ("FAST_AGENT_HOME".into(), "/home/a".into()),
                ("FAST_AGENT_BIN".into(), "/bin/runner".into()),
            ]),
            None,
        ),
        (
            BTreeMap::from([
                ("FAST_AGENT_HOME".into(), "relative".into()),
                ("FAST_AGENT_BIN".into(), "/bin/runner".into()),
            ]),
            Some("FAST_AGENT_HOME"),
        ),
    ] {
        assert_eq!(missing_runner_path(&paths, &env), expected);
    }
}

#[test]
fn adapter_env_issue_table() {
    let allowed = |_: &str, key: &str| key == "OK";
    for (env, expected) in [
        (std::collections::BTreeMap::new(), None),
        (
            std::collections::BTreeMap::from([("OK".into(), "v".into())]),
            None,
        ),
        (
            std::collections::BTreeMap::from([("BAD".into(), "v".into())]),
            Some(EnvIssue::Unsupported("BAD")),
        ),
        (
            std::collections::BTreeMap::from([("OK".into(), "x\0y".into())]),
            Some(EnvIssue::Unsupported("OK")),
        ),
        (
            std::collections::BTreeMap::from([("OK".into(), "x".repeat(8193))]),
            Some(EnvIssue::Unsupported("OK")),
        ),
    ] {
        assert_eq!(adapter_env_issue("k", &env, allowed), expected);
    }
}

#[test]
fn scripted_env_issue_preserves_iteration_order() {
    let allowed = |_: &str, key: &str| key == "OK" || key == "AGENT_HERDER_WORKLOAD_ISOLATION";
    for (env, expected) in [
        (std::collections::BTreeMap::new(), None),
        (
            std::collections::BTreeMap::from([("OK".into(), "v".into())]),
            None,
        ),
        (
            std::collections::BTreeMap::from([("BAD".into(), "v".into())]),
            Some(EnvIssue::Unsupported("BAD")),
        ),
        (
            std::collections::BTreeMap::from([(
                "AGENT_HERDER_WORKLOAD_ISOLATION".into(),
                "off".into(),
            )]),
            None,
        ),
        (
            std::collections::BTreeMap::from([(
                "AGENT_HERDER_WORKLOAD_ISOLATION".into(),
                "on".into(),
            )]),
            Some(EnvIssue::WorkloadIsolation),
        ),
        (
            std::collections::BTreeMap::from([
                ("0_BAD".into(), "x".into()),
                ("AGENT_HERDER_WORKLOAD_ISOLATION".into(), "on".into()),
            ]),
            Some(EnvIssue::Unsupported("0_BAD")),
        ),
    ] {
        assert_eq!(scripted_env_issue("k", &env, allowed), expected);
    }
}

#[test]
fn recovery_admission_tables() {
    for (thread, valid, socket, expected) in [
        (false, false, false, false),
        (true, true, true, true),
        (true, false, true, false),
        (true, true, false, false),
    ] {
        assert_eq!(codex_autopilot_valid(true, thread, valid, socket), expected);
    }
    assert!(codex_autopilot_valid(false, false, false, false));

    for (thread, valid, script, bin, service, native, socket, expected) in [
        (true, true, false, false, false, false, false, true),
        (false, true, false, false, false, false, false, false),
        (true, false, false, false, false, false, false, false),
        (true, true, true, false, false, false, false, false),
        (true, true, true, true, false, false, false, true),
        (true, true, false, false, true, true, true, true),
        (true, true, false, false, true, false, true, false),
        (true, true, false, false, true, true, false, false),
    ] {
        assert_eq!(
            codex_recovery_valid(true, thread, valid, script, bin, service, native, socket),
            expected
        );
    }
    assert!(codex_recovery_valid(
        false, false, false, false, false, false, false, false
    ));

    for (http, script, base, valid, expected) in [
        (true, false, true, true, true),
        (false, false, true, true, false),
        (true, true, true, true, false),
        (true, false, false, true, false),
        (true, false, true, false, false),
    ] {
        assert_eq!(
            opencode_recovery_valid(true, http, script, base, valid),
            expected
        );
    }
    assert!(opencode_recovery_valid(false, false, true, false, false));

    for (browser, script, valid, expected) in [
        (true, false, true, true),
        (false, false, true, false),
        (true, true, true, false),
        (true, false, false, false),
    ] {
        assert_eq!(
            browser_recovery_valid(true, browser, script, valid),
            expected
        );
    }
    assert!(browser_recovery_valid(false, false, true, false));
}

#[test]
fn codex_environment_read_gate_table() {
    for (stdio, caller, expected) in [
        (true, false, true),
        (true, true, false),
        (false, false, false),
        (false, true, false),
    ] {
        assert_eq!(should_read_codex_thread_id(stdio, caller), expected);
    }
}

#[test]
fn reader_trusted_executable_table() {
    use super::super::Reader;
    for (reader, expected) in [
        (Reader::None, false),
        (Reader::Archive, false),
        (Reader::Yaml, false),
        (Reader::Store, false),
        (Reader::Mcp, true),
        (Reader::Acp, true),
        (Reader::External, true),
    ] {
        assert_eq!(reader_requires_trusted_executable(reader), expected);
    }
}

#[test]
fn existing_sessions_admission_table() {
    use herder::application::scoped_stop::enroll::ExistingSessionApproval as Approval;
    let approval = || Approval {
        request_key: "request-1".into(),
        native_session_id: "native-1".into(),
        account_scope: "a".repeat(64),
    };
    let one = vec![approval()];
    let scope_a = "a".repeat(64);
    let scope_b = "b".repeat(64);
    let mut wrong_scope = vec![approval()];
    wrong_scope[0].account_scope = "b".repeat(64);
    let mut invalid = vec![approval()];
    invalid[0].native_session_id = "draft:native-1".into();
    let duplicate = vec![approval(), approval()];
    let mut duplicate_native = vec![approval(), approval()];
    duplicate_native[1].request_key = "request-2".into();
    let mut too_many = vec![approval(); 257];
    too_many[256].request_key = "request-257".into();
    let cases: Vec<(&str, bool, &[Approval], Option<&str>, Option<&str>, bool)> = vec![
        ("empty even without enroll", false, &[], None, None, true),
        (
            "valid browser scope",
            true,
            &one,
            Some(scope_a.as_str()),
            None,
            true,
        ),
        (
            "fallback userio scope",
            true,
            &one,
            None,
            Some(scope_a.as_str()),
            true,
        ),
        (
            "browser scope takes precedence",
            true,
            &one,
            Some(scope_b.as_str()),
            Some(scope_a.as_str()),
            false,
        ),
        ("missing scope", true, &one, None, None, false),
        (
            "enroll disabled",
            false,
            &one,
            Some(scope_a.as_str()),
            None,
            false,
        ),
        (
            "mismatched scope",
            true,
            &wrong_scope,
            Some(scope_a.as_str()),
            None,
            false,
        ),
        (
            "invalid approval",
            true,
            &invalid,
            Some(scope_a.as_str()),
            None,
            false,
        ),
        (
            "duplicate request key",
            true,
            &duplicate,
            Some(scope_a.as_str()),
            None,
            false,
        ),
        (
            "duplicate native id",
            true,
            &duplicate_native,
            Some(scope_a.as_str()),
            None,
            false,
        ),
        (
            "too many approvals",
            true,
            &too_many,
            Some(scope_a.as_str()),
            None,
            false,
        ),
    ];
    for (name, enroll, approvals, browser, userio, expected) in cases {
        assert_eq!(
            existing_sessions_valid(enroll, approvals, browser, userio),
            expected,
            "{name}"
        );
    }
}

#[test]
fn codex_native_binding_configured_table() {
    for (thread, script, any, expected) in [
        (false, false, false, false),
        (false, true, true, false),
        (true, false, true, false),
        (true, true, false, false),
        (true, true, true, true),
    ] {
        assert_eq!(
            codex_native_binding_configured(thread, script, any),
            expected
        );
    }
}
