use super::*;

#[test]
fn v4_migration_rejects_gate_from_another_authority() {
    let first = Fixture::new();
    let second = Fixture::new();
    let meta = fs::metadata(&second.gate).unwrap();
    let wrong_gate = acquire_pinned(&second.gate, meta.dev(), meta.ino()).unwrap();
    assert!(
        Writer::open_file(&first.db)
            .unwrap()
            .migrate_search_v4(&wrong_gate)
            .is_err()
    );
    let db = Connection::open(&first.db).unwrap();
    let version: i32 = db
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, 3);
}

#[test]
fn launcher_opens_migrated_v4_without_losing_authority() {
    let f = Fixture::new();
    f.migrate_v4();
    assert!(scoped_profile::open(&f.profile).is_ok());
    let db = Connection::open(&f.db).unwrap();
    let generation: String = db
        .query_row(
            "SELECT generation FROM humanstop_authority WHERE singleton=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(generation, "generation");
}

#[test]
fn launcher_opens_only_pinned_authority_and_refuses_changed_generation() {
    let f = Fixture::new();
    assert!(scoped_profile::open(&f.profile).is_ok());
    let output = f.launch();
    assert!(
        String::from_utf8_lossy(&output.stderr)
            .contains("ConnectionClosed(\"initialize request\")"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    f.write_profile("different-generation");
    assert!(scoped_profile::open(&f.profile).is_err());
    assert!(!f.launch().status.success());
    f.write_profile("generation");
    fs::set_permissions(&f.profile, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(scoped_profile::open(&f.profile).is_err());
    assert!(!f.launch().status.success());
    fs::set_permissions(&f.profile, fs::Permissions::from_mode(0o600)).unwrap();
    fs::rename(&f.gate, f.root.join("original-gate")).unwrap();
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&f.gate)
        .unwrap();
    assert!(scoped_profile::open(&f.profile).is_err());
    assert!(!f.launch().status.success());
}

#[test]
fn launched_authority_rejects_imported_mapping_without_scope() {
    use herder::{
        auth::identity::{
            Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource,
            VerifiedPrincipal,
        },
        domain::address::{InstanceRef, NodeRef, SessionRef},
    };
    let f = Fixture::new();
    let c = Connection::open(&f.db).unwrap();
    c.create_scalar_function(
        "herder_writer_version",
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |_| Ok(3),
    )
    .unwrap();
    c.execute(
        "INSERT INTO session_bindings VALUES ('imported','node','profile','native')",
        [],
    )
    .unwrap();
    let principal = PrincipalId("alice".into());
    let id = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let session = SessionRef("imported".into());
    let grants = [Grant {
        principal,
        resource: PrivateResource::Session(session.clone()),
        action: Action::Write,
    }];
    let instance = InstanceRef {
        node: NodeRef("node".into()),
        instance_id: "profile".into(),
    };
    let authority = scoped_profile::open(&f.profile).unwrap();
    assert!(
        authority
            .resolve_session(&id, &grants, &session, &instance)
            .is_err()
    );
    assert_eq!(
        c.query_row("SELECT COUNT(*) FROM humanstop_sessions", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn launched_authority_retains_fresh_create_receipt_in_the_same_store() {
    use herder::{
        application::{
            scoped_stop::{BoundedFreshRootCreate, ScopeGenerationIssuer},
            target::{CreateRequest, CreateResult, RegistryUnavailable, SessionRefIssuer},
        },
        auth::identity::{
            Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource,
            VerifiedPrincipal,
        },
        domain::address::{InstanceRef, NodeRef, SessionAddress, SessionRef},
    };
    struct Creator(InstanceRef);
    impl BoundedFreshRootCreate for Creator {
        fn instance(&self) -> &InstanceRef {
            &self.0
        }
        fn create_root_bounded(
            &self,
            _: &str,
            _: &str,
        ) -> Result<SessionAddress, herder::domain::adapter::SubmitError> {
            Ok(SessionAddress {
                instance: self.0.clone(),
                native_session_id: "native-fresh".into(),
            })
        }
    }
    struct Issuer;
    impl SessionRefIssuer for Issuer {
        fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
            Ok(SessionRef("fresh".into()))
        }
    }
    impl ScopeGenerationIssuer for Issuer {
        fn issue(&self) -> Result<String, ()> {
            Ok("fresh-generation".into())
        }
    }
    let f = Fixture::new();
    let authority = scoped_profile::open(&f.profile).unwrap();
    let instance = InstanceRef {
        node: NodeRef("node".into()),
        instance_id: "profile".into(),
    };
    let principal = PrincipalId("alice".into());
    let id = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let grants = [Grant {
        principal,
        resource: PrivateResource::Resource(format!(
            "instance:{}",
            serde_json::to_string(&instance).unwrap()
        )),
        action: Action::Write,
    }];
    assert_eq!(
        authority
            .create_fresh_root(
                &id,
                &grants,
                &Creator(instance.clone()),
                &Issuer,
                &Issuer,
                CreateRequest {
                    intent_id: "create",
                    task_id: "task",
                    request_key: "unique",
                    specification: "isolated",
                    now: "now",
                    retain_until: "later"
                }
            )
            .unwrap(),
        CreateResult::Created(SessionRef("fresh".into()))
    );
    drop(authority);
    let reopened = scoped_profile::open(&f.profile);
    assert!(reopened.is_ok());
    let db = Connection::open(&f.db).unwrap();
    let receipt: String = db
        .query_row(
            "SELECT native_receipt FROM intents WHERE intent_id='create'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&receipt).unwrap();
    assert_eq!(receipt["native_session_id"], "native-fresh");
    assert_eq!(receipt["request_key"], "unique");
    assert_eq!(receipt["session_ref"], "fresh");
    assert_eq!(
        db.query_row(
            "SELECT COUNT(*) FROM humanstop_sessions WHERE session_ref='fresh'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    drop(db);
    let session = SessionRef("fresh".into());
    let session_grants = [Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(session.clone()),
        action: Action::Write,
    }];
    scoped_profile::open(&f.profile)
        .unwrap()
        .stop(&id, &session_grants, "session:fresh", "manual", "now")
        .unwrap();
    f.migrate_v4();
    let reopened = scoped_profile::open(&f.profile).unwrap();
    let (address, scope) = reopened
        .resolve_session(&id, &session_grants, &session, &instance)
        .unwrap();
    assert_eq!(address.native_session_id, "native-fresh");
    assert_eq!(scope, "fresh-generation");
    let db = Connection::open(&f.db).unwrap();
    let hold: String = db.query_row("SELECT reason FROM humanstop_holds WHERE scope_ref='session:fresh' AND released_at IS NULL", [], |r| r.get(0)).unwrap();
    assert_eq!(hold, "manual");
}

#[test]
fn launch_rejects_downgraded_version_and_missing_v3_fence() {
    let f = Fixture::new();
    let c = Connection::open(&f.db).unwrap();
    c.execute_batch("DROP TRIGGER v3_authority_update_immutable; PRAGMA user_version=1;")
        .unwrap();
    assert!(
        scoped_profile::open(&f.profile).is_err(),
        "v3 authority in a downgraded and damaged store must be rejected"
    );
}

#[test]
fn launch_rejects_v3_store_missing_schema_fence() {
    let f = Fixture::new();
    let c = Connection::open(&f.db).unwrap();
    c.execute_batch("DROP TRIGGER v3_authority_update_immutable;")
        .unwrap();
    assert!(scoped_profile::open(&f.profile).is_err());
}

#[test]
fn launch_rejects_writable_ancestor() {
    let base = Fixture::new();
    let unsafe_parent = base.root.join("unsafe-parent");
    fs::create_dir(&unsafe_parent).unwrap();
    fs::set_permissions(&unsafe_parent, fs::Permissions::from_mode(0o777)).unwrap();
    let f = Fixture::new_in(&unsafe_parent);
    assert!(
        scoped_profile::open(&f.profile).is_err(),
        "a valid authority under a writable ancestor must be refused"
    );
}

#[test]
fn fifo_profile_is_rejected_without_waiting_for_a_writer() {
    let f = Fixture::new();
    fs::remove_file(&f.profile).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&f.profile)
            .status()
            .unwrap()
            .success()
    );
    let result = Command::new("timeout")
        .args(["3", env!("CARGO_BIN_EXE_herder_native_stdio"), "--config"])
        .arg(&f.config)
        .arg("--scoped-profile")
        .arg(&f.profile)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_ne!(
        result.status.code(),
        Some(124),
        "launcher hung opening a FIFO"
    );
    assert!(!result.status.success());
}

#[test]
fn scoped_stdio_rejects_spoofed_identity_and_mutation() {
    use std::io::Write;
    let f = Fixture::new();
    let mut process = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--config")
        .arg(&f.config)
        .arg("--scoped-profile")
        .arg(&f.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let request = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"spoof","version":"1"},"principal":"alice"},"name":"deliver_message","arguments":{"session_ref":"imported","message":"test","mode":"current","request_key":"never-send"}}});
    writeln!(process.stdin.take().unwrap(), "{request}").unwrap();
    let output = process.wait_with_output().unwrap();
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response["result"]["isError"], true);
    assert_eq!(response["result"]["structuredContent"]["effect"], "none");
    assert!(matches!(
        response["result"]["structuredContent"]["code"].as_str(),
        Some("unauthorized" | "unsupported")
    ));
    let db = Connection::open(&f.db).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM intents", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn owner_profile_requires_explicit_complete_protected_configuration() {
    let f = Fixture::new();
    assert!(scoped_profile::open_owner(&f.profile).is_err());
    let profile = serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{"kind":"codex","principal":"local-owner","node":"local","instance":"codex-test","executable":"/usr/bin/codex","code_home":f.root,"cwd":f.root}});
    fs::write(&f.profile, profile.to_string()).unwrap();
    let opened = scoped_profile::open_owner(&f.profile).unwrap();
    assert_eq!(opened.owner.principal, "local-owner");
    assert_eq!(opened.owner.instance, "codex-test");
    let mut invalid = profile;
    invalid["owner"]["code_home"] = serde_json::json!("relative");
    fs::write(&f.profile, invalid.to_string()).unwrap();
    assert!(scoped_profile::open_owner(&f.profile).is_err());
    fs::set_permissions(&f.profile, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(scoped_profile::open_owner(&f.profile).is_err());
}

#[test]
fn native_opencode_owner_profile_accepts_endpoint_without_ahap_runner() {
    let f = Fixture::new();
    let profile = serde_json::json!({
        "database": f.db,
        "gate": f.gate,
        "generation": "generation",
        "owner": {
            "kind": "opencode",
            "principal": "local-owner",
            "node": "local",
            "instance": "opencode-test",
            "executable": fs::canonicalize("/usr/bin/python3").unwrap(),
            "ahap_base_url": "http://127.0.0.1:4095",
            "ahap_env": {"AHAP_OPENCODE_PASSWORD": "fixture-only"},
            "code_home": f.root,
            "cwd": f.root
        }
    });
    fs::write(&f.profile, profile.to_string()).unwrap();
    let opened = scoped_profile::open_owner(&f.profile).unwrap();
    assert_eq!(opened.owner.kind, "opencode");
    assert!(opened.owner.ahap_script.is_none());
}
