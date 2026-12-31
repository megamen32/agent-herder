use super::*;
    use herder::{
        application::{
            scoped_stop::{BoundedFreshRootCreate, ScopeGenerationIssuer},
            target::{CreateRequest, CreateResult, RegistryUnavailable, SessionRefIssuer},
            target_gate::acquire_pinned,
        },
        auth::identity::{
            Action, Grant, PrincipalId, PrivateResource, VerifiedPrincipal, VerifiedSelfBinding,
        },
        domain::{adapter::SubmitError, address::NodeRef},
    };
    use rusqlite::functions::FunctionFlags;
    use std::{
        cell::Cell,
        fs,
        os::unix::fs::{OpenOptionsExt, PermissionsExt},
        path::PathBuf,
    };

    pub(super) struct Fixture {
        _temporary: tempfile::TempDir,
        root: PathBuf,
        pub(super) policy: OwnerPolicy,
    }
    fn identity(name: &str) -> ConnectionIdentity {
        ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId(name.into()),
            }),
            None,
        )
    }
    struct Creator(SessionAddress);
    impl BoundedFreshRootCreate for Creator {
        fn instance(&self) -> &InstanceRef {
            &self.0.instance
        }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            Ok(self.0.clone())
        }
    }
    struct Issuer(String);
    impl SessionRefIssuer for Issuer {
        fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
            Ok(SessionRef(self.0.clone()))
        }
    }
    impl ScopeGenerationIssuer for Issuer {
        fn issue(&self) -> Result<String, ()> {
            Ok(format!("scope-{}", self.0))
        }
    }
    impl Fixture {
        pub(super) fn new() -> Self {
            let temporary = tempfile::tempdir().unwrap();
            let root = temporary.path().to_path_buf();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            let db = root.join("state.db");
            let gate = root.join("gate");
            drop(Writer::create_file(&db).unwrap());
            let c = Connection::open(&db).unwrap();
            c.create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8,
                |_| Ok(1),
            )
            .unwrap();
            c.execute_batch(include_str!("../../../store/migration_v1_v2.sql"))
                .unwrap();
            c.execute_batch(include_str!("../../../store/migration_v2_v3.sql"))
                .unwrap();
            drop(c);
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&gate)
                .unwrap();
            let m = file.metadata().unwrap();
            let guard = acquire_pinned(&gate, m.dev(), m.ino()).unwrap();
            assert!(
                Writer::open_file(&db)
                    .unwrap()
                    .initialize_fresh_stop_authority(&guard, "generation", "now")
                    .unwrap()
            );
            drop(guard);
            Self {
                _temporary: temporary,
                root,
                policy: OwnerPolicy {
                    callback_cache: Default::default(),
                    semantic_profile: None,
                    existing_sessions: Vec::new(),
                    principal: PrincipalId("alice".into()),
                    harness: "opencode".into(),
                    instance: InstanceRef {
                        node: NodeRef("node".into()),
                        instance_id: "instance".into(),
                    },
                    generation: "generation".into(),
                    db,
                    gate,
                },
            }
        }
        pub(super) fn create(
            &self,
            principal: &str,
            reference: &str,
            instance: &InstanceRef,
            native: &str,
        ) -> SessionAddress {
            let address = SessionAddress {
                instance: instance.clone(),
                native_session_id: native.into(),
            };
            let authority = ScopedAuthority::new(
                self.policy.db.clone(),
                self.policy.gate.clone(),
                self.policy.generation.clone(),
            )
            .unwrap();
            let grants = [Grant {
                principal: PrincipalId(principal.into()),
                action: Action::Write,
                resource: PrivateResource::Resource(format!(
                    "instance:{}",
                    serde_json::to_string(instance).unwrap()
                )),
            }];
            let issuer = Issuer(reference.into());
            assert_eq!(
                authority
                    .create_fresh_root(
                        &identity(principal),
                        &grants,
                        &Creator(address.clone()),
                        &issuer,
                        &issuer,
                        CreateRequest {
                            intent_id: reference,
                            task_id: reference,
                            request_key: reference,
                            specification: "isolated fixture",
                            now: "now",
                            retain_until: "later"
                        }
                    )
                    .unwrap(),
                CreateResult::Created(SessionRef(reference.into()))
            );
            address
        }
        pub(super) fn own(&self) -> SessionAddress {
            self.create("alice", "owned", &self.policy.instance, "native-owned")
        }
        pub(super) fn invoke(
            &self,
            request: catalog::Request,
            native: impl Fn(&str, Value) -> Result<Value, ReadError>,
        ) -> CallToolResult {
            handle(&identity("alice"), None, &request, &self.policy,
                &self.policy.instance, &self.root, &native).unwrap()
        }
        fn index_v5(&self) -> ScopedAuthority {
            self.index(&[]);
            let authority = ScopedAuthority::new(
                self.policy.db.clone(), self.policy.gate.clone(), self.policy.generation.clone(),
            ).unwrap();
            {
                let (gate, writer) = authority.lock_bounded(std::time::Duration::ZERO).unwrap();
                writer.migrate_search_v5(&gate).unwrap();
            }
            authority
        }
        fn index(&self, documents: &[(SessionAddress, &str)]) {
            let m = fs::metadata(&self.policy.gate).unwrap();
            let guard = acquire_pinned(&self.policy.gate, m.dev(), m.ino()).unwrap();
            Writer::open_file(&self.policy.db)
                .unwrap()
                .migrate_search_v4(&guard)
                .unwrap();
            drop(guard);
            let mut db = Connection::open(&self.policy.db).unwrap();
            db.create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8,
                |_| Ok(4),
            )
            .unwrap();
            for (address, content) in documents {
                index::update_session(&mut db, address, "snapshot", content, false).unwrap();
            }
        }
    }
    pub(super) fn payload(result: CallToolResult) -> Value {
        result.structured_content.unwrap()
    }
    fn export(session: &str, format: catalog::ExportFormat) -> catalog::Request {
        catalog::Request::Export(catalog::Export::Export {
            session_ref: session.into(),
            options: catalog::ExportOptions {
                inline: true,
                ..Default::default()
            },
            format,
        })
    }
    fn sessions() -> catalog::Request {
        catalog::Request::Sessions(catalog::Sessions::List {
            project_ref: None,
            node_ref: None,
            instance_ref: None,
            cursor: None,
            scope: None,
            archived: None,
            parent: None,
            limit: None,
            status: None, panel_snapshot: false, cost_days: None,
        })
    }
    fn raw() -> Value {
        json!({"bytes_base64":"/wAB","complete":false,
        "source":{"kind":"native-file","location":"opaque/native-source","format":"jsonl"},
        "timestampCoverage":"partial","limitations":["Native source only covers observed events."]})
    }
    fn raw_text(text: &str, complete: bool) -> Value {
        let mut value = raw();
        value["bytes_base64"] = json!(STANDARD.encode(text.as_bytes()));
        value["complete"] = json!(complete);
        value
    }

#[path = "tests/index_budget_tests.rs"]
mod index_budget_tests;
#[path = "tests/observation_tests.rs"]
mod observation_tests;
#[path = "tests/permission_state_tests.rs"]
mod permission_state_tests;
#[path = "tests/authorization_tests.rs"]
mod authorization_tests;
#[path = "tests/search_tests.rs"]
mod search_tests;
#[path = "tests/dated_tests.rs"]
mod dated_tests;
#[path = "tests/projects_tests.rs"]
mod projects_tests;
#[path = "tests/sessions_tests.rs"]
mod sessions_tests;
#[path = "tests/started_by_tests.rs"]
mod started_by_tests;
#[path = "tests/links_tests.rs"]
mod links_tests;
#[path = "tests/zcode_status_tests.rs"]
mod zcode_status_tests;
#[path = "tests/history_failure.rs"]
mod history_failure;
#[path = "tests/registry_archive_tests.rs"]
mod registry_archive_tests;

    pub(super) fn search(query: &str) -> catalog::Request {
        catalog::Request::Search(catalog::Search::Search {
            query: query.into(),
            project_ref: None,
            cursor: None,
        })
    }

    pub(super) fn never(_: &str, _: Value) -> Result<Value, ReadError> {
        panic!("native read before authorization")
    }

#[test]
fn link_export_reads_only_the_connected_web_instance() {
    let mut f = Fixture::new();
    let request = || catalog::dispatch("session_export", json!({"link":"https://claude.ai/code/cse_01Example"})).unwrap().request;
    assert_eq!(f.invoke(request(), |_,_| panic!()).is_error,Some(true));
    f.policy.harness = "claude".into();
    f.policy.instance.instance_id = "claude-web".into();
    let receipt = payload(f.invoke(request(), |method,p| {
        assert_eq!(method,"getSession");
        assert_eq!(p,json!({"id":"session_01Example","options":{"exportLink":true}}));
        Ok(json!({"id":p["id"],"export":{"messages":2}}))
    }));
    assert_eq!(receipt["messages"],2);
}
