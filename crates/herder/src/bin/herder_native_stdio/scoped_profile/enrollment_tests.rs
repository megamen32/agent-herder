use std::collections::BTreeMap;
    use super::*;
    use herder::application::scoped_stop::enroll::ExistingSessionApproval;
    fn owner() -> OwnerProfile {
        OwnerProfile {
            adapter_backend: None,
            native_exec: None,
            request_limit: default_owner_request_limit(),
            session_list_node_slots: None,
            fleet_peers: Vec::new(),
            codex_metadata_inventory: false,
            fresh_remote_codex_authority: false,
            restrict_cwd: false,
            caller_session: None,
            callback_message_prefix: None,
            principal: "owner".into(),
            node: "node".into(),
            instance: "profile".into(),
            executable: "/usr/bin/node".into(),
            code_home: "/home/owner".into(),
            cwd: "/home/owner/project".into(),
            kind: "chatgpt".into(),
            ahap_script: Some("/opt/herder/browser.js".into()),
            ahap_base_url: None,
            ahap_env: BTreeMap::from([("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "b".repeat(64))]),
            existing_sessions: vec![ExistingSessionApproval {
                request_key: "k".into(),
                native_session_id: "native~conversation".into(),
                account_scope: "b".repeat(64),
            }],
            codex_recovery: None,
            codex_autopilot: None,
            opencode_recovery: None,
            browser_recovery: None,
        }
    }
    #[test]
    fn exact_profile_account_scope_is_required() {
        let mut profile = owner();
        assert!(validate_existing_sessions(&profile).is_ok());
        profile.existing_sessions[0].account_scope = "a".repeat(64);
        assert!(validate_existing_sessions(&profile).is_err());
        let mut profile = owner();
        profile.kind = "zai".into();
        assert!(validate_existing_sessions(&profile).is_err());
        let mut profile = owner();
        profile.ahap_script = None;
        assert!(validate_existing_sessions(&profile).is_ok());
    }
    #[test]
    fn duplicate_keys_natives_and_wildcards_are_not_grants() {
        let mut profile = owner();
        profile
            .existing_sessions
            .push(profile.existing_sessions[0].clone());
        assert!(validate_existing_sessions(&profile).is_err());
        profile.existing_sessions[1].request_key = "other".into();
        assert!(validate_existing_sessions(&profile).is_err());
        profile.existing_sessions[1].native_session_id = "other".into();
        assert!(validate_existing_sessions(&profile).is_ok());
        profile.existing_sessions[1].request_key = "k".into();
        assert!(validate_existing_sessions(&profile).is_err());
        let mut profile = owner();
        profile.existing_sessions[0].native_session_id = "*".into();
        assert!(validate_existing_sessions(&profile).is_err());
    }
    #[test]
    fn vibe_route_references_are_browser_only() {
        for key in ["AHAP_BROWSER_MCP_URL", "AHAP_BROWSER_MCP_PROFILE_FILE"] {
            assert!(allowed_adapter_env("chatgpt", key));
            assert!(allowed_adapter_env("zai", key));
            assert!(!allowed_adapter_env("codex", key));
            assert!(!allowed_adapter_env("opencode", key));
            assert!(!allowed_adapter_env("zcode", key));
        }
        assert!(!allowed_adapter_env("chatgpt", "VIBE_REMOTE_URL"));
        assert!(!allowed_adapter_env("chatgpt", "VIBE_EXTENSION_UUID"));
        assert!(!allowed_adapter_env("chatgpt", "NODE_OPTIONS"));
    }

    #[test]
    fn userio_binding_accepts_exact_protected_profile() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("token");
        fs::write(&path, "userio-secret-token").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut env = BTreeMap::from([
            ("AHAP_BROWSER_TRANSPORT".into(), "userio".into()),
            (
                "AHAP_USERIO_ENDPOINT".into(),
                "https://userio.example/".into(),
            ),
            ("AHAP_USERIO_AGENT_ID".into(), "browser-owner".into()),
            (
                "AHAP_USERIO_INSTANCE_ID".into(),
                "browser-01234567-89ab-cdef-0123-456789abcdef".into(),
            ),
            ("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "b".repeat(64)),
            (
                "AHAP_USERIO_ACCESS_TOKEN_FILE".into(),
                path.to_string_lossy().into_owned(),
            ),
        ]);
        assert!(validate_userio_binding(&env).is_ok());
        env.insert("AHAP_USERIO_ACCOUNT_SCOPE".into(), "b".repeat(64));
        assert!(validate_userio_binding(&env).is_ok());
        env.insert("AHAP_USERIO_CONNECTION_ID".into(), "work".into());
        env.insert("AHAP_USERIO_PRINCIPAL_ID".into(), "principal-work".into());
        assert!(validate_userio_binding(&env).is_ok());
        for key in ["AHAP_USERIO_CONNECTION_ID", "AHAP_USERIO_PRINCIPAL_ID"] {
            assert!(allowed_adapter_env("chatgpt", key));
            assert!(allowed_adapter_env("zai", key));
            assert!(!allowed_adapter_env("codex", key));
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn bezbrowser_binding_accepts_only_a_private_absolute_config() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.json");
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let env = BTreeMap::from([
            ("AHAP_BROWSER_TRANSPORT".into(), "bezbrowser".into()),
            ("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "b".repeat(64)),
            (
                "AHAP_BEZBROWSER_CONFIG".into(),
                path.to_string_lossy().into_owned(),
            ),
        ]);
        assert!(validate_browser_binding(&env).is_ok());
        assert!(allowed_adapter_env("chatgpt", "AHAP_BEZBROWSER_CONFIG"));
        let mut unsafe_env = env.clone();
        unsafe_env.insert("AHAP_BEZBROWSER_CONFIG".into(), "relative.json".into());
        assert!(validate_browser_binding(&unsafe_env).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn userio_binding_rejects_unsafe_transport_and_credentials() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("token");
        fs::write(&path, "userio-secret-token").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let base = BTreeMap::from([
            ("AHAP_BROWSER_TRANSPORT".into(), "userio".into()),
            (
                "AHAP_USERIO_ENDPOINT".into(),
                "https://userio.example/".into(),
            ),
            ("AHAP_USERIO_AGENT_ID".into(), "browser-owner".into()),
            (
                "AHAP_USERIO_INSTANCE_ID".into(),
                "browser-01234567-89ab-cdef-0123-456789abcdef".into(),
            ),
            ("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "b".repeat(64)),
            (
                "AHAP_USERIO_ACCESS_TOKEN_FILE".into(),
                path.to_string_lossy().into_owned(),
            ),
        ]);
        for (name, value) in [
            ("AHAP_USERIO_ENDPOINT", "http://userio.example/"),
            ("AHAP_USERIO_ENDPOINT", "https://userio.example/path"),
            ("AHAP_USERIO_ENDPOINT", "https://user:pass@userio.example/"),
            ("AHAP_USERIO_INSTANCE_ID", "browser-invalid"),
            ("AHAP_BROWSER_TRANSPORT", "vibe"),
            ("AHAP_USERIO_CONNECTION_ID", "bad/connection"),
            ("AHAP_USERIO_PRINCIPAL_ID", ""),
        ] {
            let mut env = base.clone();
            env.insert(name.into(), value.into());
            assert!(
                validate_userio_binding(&env).is_err(),
                "invalid {name}={value}"
            );
        }
        let mut env = base.clone();
        env.insert("AHAP_BROWSER_CDP_WS_URL".into(), "wss://foreign".into());
        assert!(
            validate_userio_binding(&env).is_err(),
            "mixed CDP/UserIO binding"
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(
            validate_userio_binding(&base).is_err(),
            "group-readable token"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_profile_without_enrollment_remains_valid() {
        let mut profile = owner();
        profile.existing_sessions.clear();
        profile.kind = "codex".into();
        assert!(validate_existing_sessions(&profile).is_ok());
    }
    #[test]
    fn fast_agent_uses_the_native_runner_with_an_explicit_home() {
        let mut profile = owner();
        profile.kind = "fast-agent".into();
        profile.ahap_script = None;
        profile.ahap_env = BTreeMap::from([
            ("FAST_AGENT_HOME".into(), "/h/fast".into()),
            ("FAST_AGENT_BIN".into(), "/h/bin/fast-agent".into()),
        ]);
        assert!(profile.has_ahap_runner() && !profile.is_extra_harness());
        assert!(super::launch::validate_adapter_env(&profile).is_ok());
        profile.ahap_env.insert("FAST_AGENT_HOME".into(), "relative".into());
        assert!(super::launch::validate_adapter_env(&profile).is_err());
    }

    #[test]
    fn claude_runs_on_the_shipped_runner_with_its_documented_env() {
        let mut profile = owner();
        profile.kind = "claude".into();
        profile.ahap_script = None;
        profile.existing_sessions.clear();
        profile.ahap_env = BTreeMap::from([
            ("ENABLE_CLAUDE_SDK".into(), "false".into()),
            ("HERDER_CLAUDE_WEB_CONFIG_DIRS".into(), "/h/.claude-rc2:/h/.claude-web".into()),
        ]);
        assert!(profile.has_ahap_runner());
        assert!(super::launch::validate_adapter_env(&profile).is_ok());
        profile.ahap_env.insert("LD_PRELOAD".into(), "/x.so".into());
        assert!(super::launch::validate_adapter_env(&profile).is_err());
        profile.kind = "codex".into();
        profile.ahap_env.clear();
        assert!(!profile.has_ahap_runner());
        // The Rust ZCode runner needs no script: it declares the writer lease instead.
        profile.kind = "zcode".into();
        assert!(profile.has_ahap_runner());
    }


#[test]
fn core_profile_has_no_native_binding() {
    let shape = serde_json::json!({
        "kind": "herder-core", "principal": "owner", "node": "host",
        "instance": "local", "cwd": "/workspace"
    });
    let owner: OwnerProfile = serde_json::from_value(shape.clone()).unwrap();
    assert!(owner.is_core_only());
    assert!(super::launch_decide::core_profile_valid(&owner, false));
    assert!(!super::launch_decide::core_profile_valid(&owner, true));
    let mut codex = shape.clone();
    codex["kind"] = "codex".into();
    assert!(!serde_json::from_value::<OwnerProfile>(codex).unwrap().is_core_only());
    for (field, value) in [
        ("executable", serde_json::json!("/bin/runner")),
        ("code_home", serde_json::json!("/home/owner")),
        ("ahap_script", serde_json::json!("/bin/adapter")),
        ("ahap_base_url", serde_json::json!("http://127.0.0.1:4096")),
        ("ahap_env", serde_json::json!({"AHAP_CODEX_BIN": "/bin/codex"})),
        ("codex_metadata_inventory", serde_json::json!(true)),
    ] {
        let mut bound = shape.clone();
        bound[field] = value;
        let owner = serde_json::from_value(bound).unwrap();
        assert!(!super::launch_decide::core_profile_valid(&owner, false), "{field}");
    }
}
