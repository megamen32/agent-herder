use super::declarations::*;
use super::*;
use crate::{
    auth::identity::VerifiedPrincipal,
    domain::{
        address::NodeRef,
        resource::{ResourceKind, ResourceScope},
    },
    ownership::manifest::{AuthorityRoute, StorageAuthority, StorageId, StorageMarker},
};
use std::path::PathBuf;

struct Fixture {
    _temp_dir: tempfile::TempDir,
    root: PathBuf,
    config: ProcessRuntimeConfig,
}
impl Fixture {
    fn new() -> Self {
        let temp_dir = tempfile::tempdir().unwrap();
        let root = temp_dir.path().join("resource-dispatch");
        let config = ProcessRuntimeConfig {
            scratch_policy: None,
            remote_executors: Vec::new(),
            version: 1,
            node_ref: "fixture-node".into(),
            worker: "/fixture/worker".into(),
            execution_root: root.join("executions"),
            resources: StorageAuthority {
                storage_id: StorageId("fixture-storage".into()),
                authority_node: NodeRef("fixture-node".into()),
                root: root.join("resources-store"),
                schema: "v1".into(),
                route: AuthorityRoute::Local,
            },
            administrators: vec!["alice".into(), "bob".into()],
        };
        Self {
            _temp_dir: temp_dir,
            root,
            config,
        }
    }
    fn initialize(&self) {
        fs::create_dir_all(self.config.resources.root.join("resources")).unwrap();
        fs::write(
            self.config.resources.root.join("storage.json"),
            serde_json::to_vec(&StorageMarker {
                schema: "v1".into(),
                storage_id: self.config.resources.storage_id.clone(),
            })
            .unwrap(),
        )
        .unwrap();
    }
    fn app(&self) -> ProcessResourceApplication {
        let mut app = ProcessResourceApplication::new(self.config.clone()).unwrap();
        app.build_book = self.root.join("book.json");
        app
    }
    async fn call(&self, who: &str, resource: Resource) -> CallToolResult {
        self.app()
            .call(&identity(who), catalog::Request::Resource(resource))
            .await
            .unwrap()
    }
    async fn register(&self) {
        assert_ne!(
            self.call(
                "alice",
                Resource::Register {
                    resource_ref: ResourceRef("build-slot".into()),
                    scope: ResourceScope::Global,
                    kind: ResourceKind::Other("build".into()),
                    external_ref: "fixture-build-slot".into(),
                    authority_ref: self.config.resources.storage_id.0.clone(),
                    attachment: None
                }
            )
            .await
            .is_error,
            Some(true)
        );
    }
}
fn identity(who: &str) -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(who.into()),
        }),
        None,
    )
}
fn resource() -> ResourceRef {
    ResourceRef("build-slot".into())
}
fn value(result: CallToolResult) -> Value {
    assert_ne!(result.is_error, Some(true), "{result:?}");
    result.structured_content.unwrap()
}

#[tokio::test]
async fn installed_policy_dispatch_preserves_owner_and_exposes_occupancy() {
    let f = Fixture::new();
    f.app();
    assert!(!f.root.exists(), "loading policy created persistent stores");
    assert_eq!(
        f.call(
            "mallory",
            Resource::Get {
                resource_ref: resource()
            }
        )
        .await
        .is_error,
        Some(true)
    );
    assert!(!f.root.exists());
    f.initialize();
    f.register().await;
    let acquired = value(
        f.call(
            "alice",
            Resource::Claim {
                resource_ref: resource(),
                purpose: "build fixture".into(),
                request_key: "request-1".into(),
                expires_at: Some("2099-01-01T00:00:00Z".into()),
            },
        )
        .await,
    );
    let claim_id = acquired["claim_id"].as_str().unwrap();
    let renew = Resource::Renew {
        resource_ref: resource(),
        claim_id: claim_id.into(),
        expires_at: "2099-02-01T00:00:00Z".into(),
    };
    assert_eq!(f.call("bob", renew.clone()).await.is_error, Some(true));
    value(f.call("alice", renew).await);
    claim::bind_execution(
        &f.config.resources,
        &resource(),
        Authorization::Authorized,
        claim_id,
        "alice",
        1,
        "execution-fixture",
    )
    .unwrap();
    let snapshot = value(
        f.call(
            "alice",
            Resource::Get {
                resource_ref: resource(),
            },
        )
        .await,
    );
    assert_eq!(snapshot["claim"]["principal_ref"], "alice");
    assert_eq!(snapshot["claim_live"], true);
    assert_eq!(
        snapshot["execution_binding"]["execution_ref"],
        "execution-fixture"
    );
    let listed = value(
        f.call(
            "alice",
            Resource::List {
                scope: Some(ResourceScope::Global),
                kind: Some(ResourceKind::Other("build".into())),
                cursor: None,
            },
        )
        .await,
    );
    assert_eq!(listed["resources"][0], snapshot);
    assert_eq!(
        f.call(
            "alice",
            Resource::Release {
                resource_ref: resource(),
                claim_id: claim_id.into()
            }
        )
        .await
        .is_error,
        Some(true)
    );
    claim::clear_execution_binding(
        &f.config.resources,
        &resource(),
        Authorization::Authorized,
        claim_id,
        "alice",
        "execution-fixture",
        "verified-fixture-receipt",
    )
    .unwrap();
    assert_eq!(
        f.call(
            "bob",
            Resource::Release {
                resource_ref: resource(),
                claim_id: claim_id.into()
            }
        )
        .await
        .is_error,
        Some(true)
    );
    value(
        f.call(
            "alice",
            Resource::Release {
                resource_ref: resource(),
                claim_id: claim_id.into(),
            },
        )
        .await,
    );
    assert_eq!(
        value(
            f.call(
                "alice",
                Resource::Get {
                    resource_ref: resource()
                }
            )
            .await
        )["claim"],
        Value::Null
    );
}

#[tokio::test]
async fn declarations_are_advisory_and_removal_checks_exact_principal() {
    let f = Fixture::new();
    f.initialize();
    f.register().await;
    let declaration = Resource::Declare {
        resource_ref: resource(),
        declaration: Declaration::Set {
            worktree: "/fixture/worktree".into(),
            scope: "src".into(),
            purpose: "review only".into(),
            expires_at: "2099-01-01T00:00:00Z".into(),
        },
    };
    let first = value(f.call("alice", declaration.clone()).await);
    assert_eq!(value(f.call("alice", declaration).await), first);
    let declaration_ref = first["declaration"]["declaration_ref"].as_str().unwrap();
    let remove = Resource::Declare {
        resource_ref: resource(),
        declaration: Declaration::Remove {
            declaration_ref: declaration_ref.into(),
        },
    };
    assert!(
        claim::read_current(&f.config.resources, &resource(), Authorization::Authorized)
            .unwrap()
            .is_none()
    );
    value(
        f.call(
            "bob",
            Resource::Claim {
                resource_ref: resource(),
                purpose: "actual owner".into(),
                request_key: "bob-request".into(),
                expires_at: None,
            },
        )
        .await,
    );
    let owner_before = f
        .config
        .resources
        .read_owner_bytes(&resource(), Authorization::Authorized)
        .unwrap();
    let (dir, _) = f
        .config
        .resources
        .read_local_resource_marker(&resource(), Authorization::Authorized)
        .unwrap();
    let declarations_before = fs::read(dir.join("declarations.json")).unwrap();
    let refused = f.call("bob", remove.clone()).await;
    assert_eq!(refused.is_error, Some(true));
    assert!(format!("{refused:?}").contains("declaration belongs to another principal"));
    assert_eq!(
        f.config
            .resources
            .read_owner_bytes(&resource(), Authorization::Authorized)
            .unwrap(),
        owner_before,
    );
    assert_eq!(
        fs::read(dir.join("declarations.json")).unwrap(),
        declarations_before
    );
    let snapshot = value(
        f.call(
            "alice",
            Resource::Get {
                resource_ref: resource(),
            },
        )
        .await,
    );
    assert_eq!(snapshot["declarations"][0]["advisory"], true);
    assert_eq!(snapshot["declarations"][0]["expired"], false);
    let descriptor =
        registry::get(&f.config.resources, &resource(), Authorization::Authorized).unwrap();
    let expired = f
        .app()
        .snapshot(descriptor, || Ok(4_070_908_800_000))
        .unwrap();
    assert_eq!(expired["declarations"][0]["expired"], true);
    assert_eq!(expired["declarations"][0]["advisory"], true);
    assert_eq!(expired["claim"], snapshot["claim"]);
    let descriptor =
        registry::get(&f.config.resources, &resource(), Authorization::Authorized).unwrap();
    let clock_unavailable = f.app().snapshot(descriptor, || Err(())).unwrap();
    assert_eq!(clock_unavailable["declarations_unavailable"], true);
    assert_eq!(
        clock_unavailable["declarations_error"],
        "system clock unavailable"
    );
    assert_eq!(clock_unavailable["claim"], snapshot["claim"]);
    let removed = value(f.call("alice", remove).await);
    assert_eq!(removed["status"], "removed");
    let persisted: Vec<AdvisoryDeclaration> =
        serde_json::from_slice(&fs::read(dir.join("declarations.json")).unwrap()).unwrap();
    assert!(persisted.is_empty());
    assert_eq!(
        f.config
            .resources
            .read_owner_bytes(&resource(), Authorization::Authorized)
            .unwrap(),
        owner_before
    );
}

#[tokio::test]
async fn unavailable_declarations_preserve_resource_snapshots_and_ownership() {
    let f = Fixture::new();
    f.initialize();
    f.register().await;
    value(
        f.call(
            "bob",
            Resource::Claim {
                resource_ref: resource(),
                purpose: "actual owner".into(),
                request_key: "bob-request".into(),
                expires_at: Some("2099-01-01T00:00:00Z".into()),
            },
        )
        .await,
    );
    let owner_before = f
        .config
        .resources
        .read_owner_bytes(&resource(), Authorization::Authorized)
        .unwrap();
    let (dir, _) = f
        .config
        .resources
        .read_local_resource_marker(&resource(), Authorization::Authorized)
        .unwrap();
    let healthy = value(
        f.call(
            "alice",
            Resource::Get {
                resource_ref: resource(),
            },
        )
        .await,
    );
    assert_eq!(healthy["declarations"], json!([]));
    fs::write(dir.join("declarations.json"), b"corrupt advisory metadata").unwrap();
    let snapshot = value(
        f.call(
            "alice",
            Resource::Get {
                resource_ref: resource(),
            },
        )
        .await,
    );
    assert_eq!(snapshot["claim"], healthy["claim"]);
    assert_eq!(snapshot["claim_live"], true);
    assert_eq!(snapshot["declarations"], json!([]));
    assert_eq!(snapshot["declarations_unavailable"], true);
    assert!(snapshot["declarations_error"].is_string());
    let listed = value(
        f.call(
            "alice",
            Resource::List {
                scope: None,
                kind: None,
                cursor: None,
            },
        )
        .await,
    );
    assert_eq!(listed["resources"][0], snapshot);
    assert_eq!(
        f.call(
            "mallory",
            Resource::Get {
                resource_ref: resource()
            }
        )
        .await
        .is_error,
        Some(true)
    );
    assert_eq!(
        f.config
            .resources
            .read_owner_bytes(&resource(), Authorization::Authorized)
            .unwrap(),
        owner_before
    );
    assert_eq!(
        fs::read(dir.join("declarations.json")).unwrap(),
        b"corrupt advisory metadata"
    );
}

#[tokio::test]
async fn busy_advisory_lock_returns_without_blocking_or_claiming_success() {
    let f = Fixture::new();
    f.initialize();
    f.register().await;
    let (dir, _) = f
        .config
        .resources
        .read_local_resource_marker(&resource(), Authorization::Authorized)
        .unwrap();
    let guard = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(dir.join("declarations.lock"))
        .unwrap();
    guard.lock().unwrap();
    let config = f.config.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let operation = Declaration::Set {
        worktree: "/fixture/worktree".into(),
        scope: "src".into(),
        purpose: "review only".into(),
        expires_at: "2099-01-01T00:00:00Z".into(),
    };
    let retry = operation.clone();
    let worker = std::thread::spawn(move || {
        let result = ProcessResourceApplication::new(config).unwrap().declare(
            &PrincipalId("alice".into()),
            &resource(),
            operation,
            || Ok(0),
        );
        tx.send(result).unwrap();
    });
    // Release the fixture lock even on the buggy implementation so RED
    // cannot leave a blocked thread or hang the test runner.
    let response = rx.recv_timeout(std::time::Duration::from_secs(1));
    guard.unlock().unwrap();
    worker.join().unwrap();
    let response = response
        .expect("advisory declaration waited for another writer")
        .unwrap();
    assert_eq!(response["status"], "unavailable");
    assert_eq!(response["advisory"], true);
    assert!(response["reason"].is_string());
    assert!(!dir.join("declarations.json").exists());
    assert!(
        claim::read_current(&f.config.resources, &resource(), Authorization::Authorized)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        value(
            f.call(
                "alice",
                Resource::Declare {
                    resource_ref: resource(),
                    declaration: retry
                }
            )
            .await
        )["status"],
        "declared"
    );
}

#[tokio::test]
async fn failed_advisory_storage_is_reported_without_overwriting_metadata() {
    for failure in ["corrupt_metadata", "unopenable_lock", "nonregular_metadata"] {
        let f = Fixture::new();
        f.initialize();
        f.register().await;
        let (dir, _) = f
            .config
            .resources
            .read_local_resource_marker(&resource(), Authorization::Authorized)
            .unwrap();
        match failure {
            "corrupt_metadata" => {
                fs::write(dir.join("declarations.json"), b"corrupt advisory metadata").unwrap()
            }
            "unopenable_lock" => fs::create_dir(dir.join("declarations.lock")).unwrap(),
            "nonregular_metadata" => fs::create_dir(dir.join("declarations.json")).unwrap(),
            _ => unreachable!(),
        }
        let declaration = Resource::Declare {
            resource_ref: resource(),
            declaration: Declaration::Set {
                worktree: "/fixture/worktree".into(),
                scope: "src".into(),
                purpose: "review only".into(),
                expires_at: "2099-01-01T00:00:00Z".into(),
            },
        };
        let response = value(f.call("alice", declaration).await);
        assert_eq!(response["status"], "unavailable", "{failure}");
        assert_eq!(response["advisory"], true);
        assert!(response["reason"].is_string());
        assert!(
            claim::read_current(&f.config.resources, &resource(), Authorization::Authorized)
                .unwrap()
                .is_none()
        );
        if failure == "corrupt_metadata" {
            assert_eq!(
                fs::read(dir.join("declarations.json")).unwrap(),
                b"corrupt advisory metadata"
            );
        }
        let invalid_request = Resource::Declare {
            resource_ref: resource(),
            declaration: Declaration::Set {
                worktree: "relative-path".into(),
                scope: "src".into(),
                purpose: "review only".into(),
                expires_at: "2099-01-01T00:00:00Z".into(),
            },
        };
        let invalid = f.call("alice", invalid_request).await;
        assert_eq!(invalid.is_error, Some(true));
        assert!(format!("{invalid:?}").contains("absolute worktree"));
    }
}

#[tokio::test]
async fn status_without_a_name_lists_what_agents_share_and_who_has_it() {
    let f = Fixture::new();
    f.initialize();
    f.register().await;
    let release = Resource::Register {
        resource_ref: ResourceRef("release-0".into()),
        scope: ResourceScope::Global,
        kind: ResourceKind::Deployment,
        external_ref: "fixture/.git".into(),
        authority_ref: f.config.resources.storage_id.0.clone(),
        attachment: None,
    };
    value(f.call("alice", release).await);
    let taken = format!("overview-{}", f._temp_dir.path().file_name().unwrap().to_string_lossy());
    let acquire = Resource::Acquire {
        resource_ref: ResourceRef(taken.clone()),
        holder: "worker".into(),
        ttl: Some(600),
        info: None,
        until: None,
    };
    value(f.call("alice", acquire).await);
    let listed = value(f.call("alice", Resource::Status { resource_ref: None }).await);
    let row = |name: &str| listed["resources"].as_array().unwrap().iter().find(|row| row["resource_ref"] == name).cloned();
    assert_eq!(row("build-slot"), Some(json!({"resource_ref":"build-slot","what":"fixture-build-slot"})));
    assert_eq!(row(&taken).unwrap()["holder"], "worker", "{listed}");
    assert_eq!(row("release-0"), None, "release records are not for agents");
    let one = value(f.call("alice", Resource::Status { resource_ref: Some(ResourceRef(taken)) }).await);
    assert_eq!(one["holder"]["session_id"], "worker");
}

#[tokio::test]
async fn an_unreadable_lease_directory_is_not_shown_as_free_resources() {
    let f = Fixture::new();
    f.initialize();
    f.register().await;
    let missing = f.app().overview(&f.root.join("none"), 1);
    assert!(missing.get("warnings").is_none(), "nothing was ever taken: {missing}");
    let file = f.root.join("leases");
    fs::write(&file, "not a directory").unwrap();
    let answer = f.app().overview(&file, 1);
    assert_eq!(answer["resources"][0]["resource_ref"], "build-slot");
    assert!(answer["warnings"][0].as_str().unwrap().starts_with("who holds what: unreadable"), "{answer}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn resource_status_includes_running_and_waiting_builds_from_the_book() {
    let f = Fixture::new();
    f.initialize();
    f.register().await;
    let pid = std::process::id();
    let stat = fs::read_to_string("/proc/self/stat").unwrap();
    // Same on-disk value as build_lease.py's born(pid).
    let born = stat.rsplit_once(')').unwrap().1.split_whitespace().nth(19).unwrap();
    let book = json!({
        "running": [
            {"pid": pid, "born": born, "host": "server-100", "place": 1, "what": "cargo test", "since": 100, "started": 105, "gb": 8, "used": 3.5, "cores": 4, "used_cores": 2},
            {"pid": pid, "born": "wrong-start", "host": "server-100", "place": 2, "what": "dead"}
        ],
        "waiting": [{"pid": pid, "born": born, "host": "server-100", "place": 1, "what": "cargo check", "since": 110, "gb": 4, "cores": 2}],
        "learned": {"cargo check": [{"gb": 3, "cores": 2}]}
    }).to_string();
    let path = f.root.join("book.json");
    fs::write(&path, &book).unwrap();
    let answer = value(f.call("alice", Resource::Status { resource_ref: None }).await);
    let rows = answer["resources"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{answer}");
    assert_eq!(rows[0]["resource_ref"], "build-slot");
    assert_eq!(rows[1]["status"], "running");
    assert_eq!(rows[1]["since"], 105);
    assert_eq!(rows[1]["memory"], json!({"expected_gb": 8, "taken_gb": 3.5}));
    assert_eq!(rows[1]["cores"], json!({"expected": 4, "taken": 2.0}));
    assert_eq!(rows[2]["status"], "waiting");
    assert_eq!(rows[2]["resource_ref"], format!("build:server-100/waiting-{pid}"));
    assert_eq!(rows[2]["since"], 110);
    assert_eq!(rows[2]["waiting"], format!("build-server-100-{pid}"));
    assert_eq!(fs::read_to_string(path).unwrap(), book);
}
