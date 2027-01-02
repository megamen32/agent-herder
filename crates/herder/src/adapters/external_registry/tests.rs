use super::*;
use serde_json::json;

#[test]
fn browser_extensions_are_scoped_to_bezbrowser() {
    let mut caps = json!({"nativeProtocol":"bezbrowser","methods":["init","getRecoveryBoundary","getMessageAttachment"]});
    for harness in ["chatgpt", "zai"] {
        assert!(
            admit(
                harness,
                &caps,
                &["getRecoveryBoundary", "getMessageAttachment"]
            )
            .is_ok()
        );
    }
    assert!(admit("codex", &caps, &[]).is_err());
    caps["nativeProtocol"] = json!("direct-cdp");
    assert!(admit("zai", &caps, &[]).is_err());
}

#[test]
fn browser_backend_defaults_to_ts_and_requires_explicit_rust() {
    let registry = Registry::parse(None).unwrap();
    for harness in ["chatgpt", "zai"] {
        let route = |backend| registry.resolve(harness, "profile", backend, Path::new("/"));
        assert!(matches!(route(None), Ok(Route::Ts)));
        assert!(matches!(route(Some(Backend::Ts)), Ok(Route::Ts)));
        assert!(matches!(
            route(Some(Backend::Rust)),
            Err(AhapError::InvalidConfig)
        ));
    }
}

#[test]
fn claude_sdk_lifecycle_never_substitutes_cli_for_sdk() {
    for (flag, cli) in [
        (None, false),
        (Some("true"), false),
        (Some(""), false),
        (Some("typo"), false),
        (Some("0"), true),
        (Some("false"), true),
        (Some("no"), true),
    ] {
        let env = flag.map_or(json!({}), |v| json!({"ENABLE_CLAUDE_SDK":v}));
        let raw = json!([{"harness":"claude","command":"/bin/herder_claude_ahap","env":env}]);
        let registry = Registry::parse(Some(&raw.to_string())).unwrap();
        let resolve = |backend| registry.resolve("claude", "local", backend, Path::new("/"));
        // Rust by default; without a usable Rust candidate fail open to the existing route.
        assert_eq!(matches!(resolve(None), Ok(Route::Rust(_))), cli, "{flag:?}");
        assert!(matches!(resolve(None), Ok(Route::Rust(_) | Route::Existing)));
        assert!(matches!(resolve(Some(Backend::Ts)), Ok(Route::Ts)));
        assert_eq!(
            matches!(resolve(Some(Backend::Rust)), Ok(Route::Rust(_))),
            cli,
            "{flag:?}"
        );
    }
}

const CONFIG: &str = r#"[{"harness":"opencode","command":" /bin/stub ","args":["serve"],"env":{"A":"b"},"requestTimeoutMs":250}]"#;

#[test]
fn invalid_entries_fail_loudly() {
    let valid = json!({"harness":"codex","command":"/bin/x"});
    assert!(Registry::parse(Some("not json")).is_err());
    for bad in [
        json!([]),
        json!([null]),
        json!([valid, valid]),
        json!(vec![valid.clone(); 13]),
        json!([{"harness":"../nope","command":"/bin/x"}]),
        json!([{"harness":"codex","command":"relative/path"}]),
        json!([{"harness":"codex","command":"/bin/x","env":{"A":1}}]),
        json!([{"harness":"codex","command":"/bin/x","env":{"A=B":"x"}}]),
        json!([{"harness":"codex","command":"/bin/x","requestTimeoutMs":0}]),
    ] {
        assert!(Registry::parse(Some(&bad.to_string())).is_err(), "{bad}");
    }
    assert!(serde_json::from_str::<Backend>("\"split\"").is_err());
}

#[test]
fn registry_resolves_explicitly_configured_adapter_without_a_builtin_name() {
    let harness = "fixture-adapter.v2";
    let config = json!([{"harness":harness,"command":"/bin/fixture"}]).to_string();
    let registry = Registry::parse(Some(&config)).unwrap();
    let candidate = registry.resolve(harness, "fixture", Some(Backend::Rust), Path::new("/work"));
    assert!(matches!(candidate, Ok(Route::Rust(Candidate(config))) if config.harness == harness));
    assert!(registry.resolve("unconfigured", "fixture", Some(Backend::Rust), Path::new("/work")).is_err());
    let declared = json!({"methods":["init","getSession"]});
    assert!(admit(harness, &declared, &["getSession"]).is_ok());
    assert!(matches!(admit(harness, &declared, &["sendMessage"]), Err(AhapError::Unsupported)));
}

#[test]
fn factory_and_live_map_share_one_per_instance_choice() {
    assert_eq!(EXTERNAL_ADAPTERS_ENV, "AGENT_HERDER_EXTERNAL_ADAPTERS");
    let registry = Registry::parse(Some(CONFIG)).unwrap();
    let cwd = Path::new("/work");
    for harness in ["opencode", "codex"] {
        let route = registry.resolve(harness, "old", None, cwd);
        // opencode has an entry and defaults to Rust; codex has none and fails open.
        assert_eq!(matches!(route, Ok(Route::Rust(_))), harness == "opencode");
        assert!(matches!(route, Ok(Route::Rust(_) | Route::Existing)));
        assert!(matches!(
            registry.resolve(harness, "other", Some(Backend::Ts), cwd),
            Ok(Route::Ts)
        ));
    }
    for (h, id, path) in [
        ("codex", "a", cwd),
        ("opencode", " ", cwd),
        ("opencode", "a", Path::new("relative")),
    ] {
        assert!(matches!(
            registry.resolve(h, id, Some(Backend::Rust), path),
            Err(AhapError::InvalidConfig)
        ));
    }
    let Route::Rust(Candidate(c)) = registry
        .resolve("opencode", "new", Some(Backend::Rust), cwd)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(c.harness, "opencode");
    assert_eq!(c.instance_id, "new");
    assert_eq!(c.executable, Path::new("/bin/stub"));
    assert_eq!(c.args, ["serve"]);
    assert_eq!(c.cwd, cwd);
    assert_eq!(c.env, [("A".into(), "b".into())]);
    assert_eq!(c.timeout, Duration::from_millis(250));
}

#[test]
fn partial_reader_cannot_take_over_a_control_profile() {
    let caps = json!({"methods":["init","listSessions"]});
    assert!(admit("opencode", &caps, &["listSessions"]).is_ok());
    for method in [
        "sendMessage",
        "getSession",
        "findNamedSessions",
        "invalidateHistory",
        "getNativeWorkspaceDirectory",
        "subscribeEvents",
    ] {
        assert!(matches!(
            admit("opencode", &caps, &["listSessions", method]),
            Err(AhapError::Unsupported)
        ));
    }
    for methods in [
        json!(["init", "unknown"]),
        json!(["init", "init"]),
        json!([1]),
    ] {
        assert!(matches!(
            admit("opencode", &json!({"methods":methods}), &[]),
            Err(AhapError::Protocol)
        ));
    }
    assert!(matches!(
        admit("opencode", &json!({"methods":["listSessions"]}), &[]),
        Err(AhapError::Unsupported)
    ));
}

#[test]
fn startup_failure_and_process_death_do_not_restore_a_builtin() {
    let dir = tempfile::tempdir().unwrap();
    let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("node"))
        .find(|p| p.is_file())
        .unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/cabinet-browser-ahap.mjs");
    let connect = |command: &Path| {
        let raw =
            json!([{"harness":"chatgpt","command":command,"args":[fixture],"cwd":dir.path()}]);
        let registry = Registry::parse(Some(&raw.to_string())).unwrap();
        let Route::Rust(candidate) = registry
            .resolve("chatgpt", "a", Some(Backend::Rust), Path::new("/"))
            .unwrap()
        else {
            panic!()
        };
        candidate.connect(&["listSessions", "sendMessage", "getSessionMessages"])
    };
    assert!(connect(&dir.path().join("missing")).is_err());
    let adapter = connect(&node).unwrap();
    let caps = adapter.harness_caps().unwrap();
    assert!(!caps.stop_fence);
    assert!(caps.quota_fallback);
    let call = crate::application::launcher_mutation::Call {
        provider: "chatgpt",
        caps: &caps,
        id: "s1",
        human: false,
        message: "",
        input_id: None,
        expected_cwd: None,
        requested_at: None,
        autopilot: false,
    };
    assert_eq!(
        crate::application::launcher_mutation::plan(
            call,
            crate::application::launcher_mutation::Op::Stop
        ),
        [
            crate::application::launcher_mutation::Step::RequireAdapter,
            crate::application::launcher_mutation::Step::Native(
                crate::application::launcher_mutation::Op::Stop
            )
        ]
    );
    for method in ["init", "findNamedSessions"] {
        assert!(matches!(
            adapter.call(method, json!({})),
            Err(AhapError::Unsupported)
        ));
    }
    assert_eq!(adapter.call("listSessions", json!({})).unwrap(), json!([]));
    let send = |text: &str| {
        adapter.call(
            "sendMessage",
            json!({"id":"s1","options":{"message":text,"inputId":"one"}}),
        )
    };
    assert_eq!(send("hello").unwrap()["nativeInputMessageId"], "native-1");
    let rows = adapter
        .call("getSessionMessages", json!({"id":"s1"}))
        .unwrap();
    assert_eq!(rows[0]["text"], "hello");
    assert!(send("lose native response").is_err());
    assert_eq!(
        std::fs::read_to_string(dir.path().join("native.jsonl"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn empty_configuration_preserves_the_existing_route() {
    for raw in [None, Some(""), Some("  ")] {
        let registry = Registry::parse(raw).unwrap();
        assert!(matches!(
            registry.resolve("opencode", "a", None, Path::new("/work")),
            Ok(Route::Existing)
        ));
    }
}

#[test]
fn default_backend_is_rust_except_browser_harnesses() {
    let rust = [
        "codex",
        "claude",
        "opencode",
        "minimax-code",
        "fast-agent",
        "acp",
        "zcode",
        "hermes",
        "qoder",
    ];
    for h in rust {
        assert_eq!(Backend::default_for(h), Backend::Rust, "{h}");
    }
    for h in ["chatgpt", "zai"] {
        assert_eq!(Backend::default_for(h), Backend::Ts, "{h}");
    }
}

#[test]
fn zcode_hermes_qoder_default_to_rust_and_fail_open_without_candidate() {
    for h in ["zcode", "hermes", "qoder"] {
        let raw = json!([{"harness":h,"command":"/bin/x"}]).to_string();
        let registry = Registry::parse(Some(&raw)).unwrap();
        assert!(
            matches!(
                registry.resolve(h, "a", None, Path::new("/work")),
                Ok(Route::Rust(_))
            ),
            "{h}"
        );
        let empty = Registry::parse(None).unwrap();
        assert!(
            matches!(
                empty.resolve(h, "a", None, Path::new("/work")),
                Ok(Route::Existing)
            ),
            "{h}"
        );
    }
}

#[test]
fn explicit_ts_overrides_the_rust_default_for_zcode_hermes_qoder() {
    for h in ["zcode", "hermes", "qoder"] {
        let raw = json!([{"harness":h,"command":"/bin/x"}]).to_string();
        let registry = Registry::parse(Some(&raw)).unwrap();
        assert!(
            matches!(
                registry.resolve(h, "a", Some(Backend::Ts), Path::new("/work")),
                Ok(Route::Ts)
            ),
            "{h}"
        );
    }
}
