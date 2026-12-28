use crate::application::scoped_stop::{ScopedAuthority, Writer};
use super::numbering::{numbered, reuse_unique_native_ids};
use crate::{
    auth::identity::{Action, ConnectionIdentity, Grant, PrivateResource},
    domain::address::{InstanceRef, SessionAddress, SessionRef},
    mcp::catalog,
    search::{
        messages::IndexedMessage,
        observation,
    },
};
use rmcp::model::CallToolResult;
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeMap;

mod read_only_tests;
mod identity_tests;
mod numbering_tests;
mod observe_locked_tests;
mod indexed_read_tests;
mod observation_tests;
mod metadata_tests;
mod write_path_tests;

    use crate::{
        application::{
            scoped_stop::{
                mcp_read::{ScopedMessageReader, ScopedReadApplication},
                registration::{BoundedSessionProbe, RegistrationRequest},
            },
            target_gate::acquire_pinned,
        },
        auth::identity::{Caller, PrincipalId, VerifiedPrincipal},
        domain::{
            adapter::{SessionActivity, SessionSnapshot},
            address::NodeRef,
        },
        mcp::transport::ApplicationPort,
    };
    use serde_json::Value;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    fn row(id: &str) -> IndexedMessage {
        IndexedMessage {
            message_id: id.into(),
            message_no: 0,
            role: "user".into(),
            text: id.into(),
            finished_at: None,
            timestamp_ms: None,
            is_final: false,
        }
    }

    struct Probe(InstanceRef);
    impl BoundedSessionProbe for Probe {
        fn instance(&self) -> &InstanceRef {
            &self.0
        }
        fn harness(&self) -> &str {
            "opencode"
        }
        fn probe_session(&self, native: &str) -> Result<SessionSnapshot, ()> {
            Ok(SessionSnapshot {
                address: SessionAddress {
                    instance: self.0.clone(),
                    native_session_id: native.into(),
                },
                human_stop: false,
                activity: SessionActivity::Idle,
                capabilities: vec![],
            })
        }
    }
    struct Fixture {
        root: tempfile::TempDir,
        authority: ScopedAuthority,
        instance: InstanceRef,
        identity: ConnectionIdentity,
        session: SessionRef,
        grants: Vec<Grant>,
    }
    impl Fixture {
        fn new() -> Self {
            Self::with_schema(5)
        }
        fn with_schema(version: u8) -> Self {
            let root = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
            let db = root.path().join("state.db");
            let gate = root.path().join("gate");
            drop(Writer::create_file(&db).unwrap());
            let connection = Connection::open(&db).unwrap();
            connection
                .create_scalar_function(
                    "herder_writer_version",
                    0,
                    rusqlite::functions::FunctionFlags::SQLITE_UTF8,
                    |_| Ok(1),
                )
                .unwrap();
            connection
                .execute_batch(include_str!("../../../store/migration_v1_v2.sql"))
                .unwrap();
            connection
                .execute_batch(include_str!("../../../store/migration_v2_v3.sql"))
                .unwrap();
            drop(connection);
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&gate)
                .unwrap();
            let meta = file.metadata().unwrap();
            let guard = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
            assert!(
                Writer::open_file(&db)
                    .unwrap()
                    .initialize_fresh_stop_authority(&guard, "generation", "now")
                    .unwrap()
            );
            Writer::open_file(&db)
                .unwrap()
                .migrate_search_v4(&guard)
                .unwrap();
            if version == 5 {
                Writer::open_file(&db)
                    .unwrap()
                    .migrate_search_v5(&guard)
                    .unwrap();
            }
            drop(guard);
            let authority = ScopedAuthority::new(db, gate, "generation".into()).unwrap();
            let instance = InstanceRef {
                node: NodeRef("node".into()),
                instance_id: "owner".into(),
            };
            let identity = ConnectionIdentity::new(
                Caller::Principal(VerifiedPrincipal {
                    id: PrincipalId("alice".into()),
                }),
                None,
            );
            let grant = Grant {
                principal: PrincipalId("alice".into()),
                resource: PrivateResource::Resource(format!(
                    "instance:{}",
                    serde_json::to_string(&instance).unwrap()
                )),
                action: Action::Write,
            };
            let registered = authority
                .register_existing(
                    &identity,
                    &[grant],
                    &Probe(instance.clone()),
                    RegistrationRequest {
                        native_session_id: "native",
                        workspace: None,
                        request_key: "register",
                        now: "now",
                        wait: std::time::Duration::ZERO,
                    },
                )
                .unwrap();
            let session = SessionRef(registered.session_ref);
            let grants = vec![Grant {
                principal: PrincipalId("alice".into()),
                resource: PrivateResource::Session(session.clone()),
                action: Action::Read,
            }];
            Self {
                root,
                authority,
                instance,
                identity,
                session,
                grants,
            }
        }
        fn search(&self, reference: &str) -> catalog::Request {
            catalog::Request::Session(catalog::Session::Search {
                session_ref: reference.into(),
                query: "needle".into(),
                limit: 5,
                around: 1,
            })
        }
        fn last(&self) -> catalog::Request {
            catalog::Request::Session(catalog::Session::LastAssistant {
                session_ref: self.session.0.clone(),
            })
        }
    }
    struct Reader {
        page: Arc<Mutex<Value>>,
        calls: Arc<AtomicUsize>,
    }
    impl ScopedMessageReader for Reader {
        fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(self.page.lock().unwrap().clone())
        }
    }
    fn payload(result: CallToolResult) -> Value {
        result.structured_content.unwrap()
    }
