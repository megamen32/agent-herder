//! Resource operations over the installed process runtime's canonical authority.
//! Installation administrators are trusted policy. Resource scope, attachment,
//! purpose and declarations are metadata and never establish an access grant.
use crate::{
    application::{process_bindings::ProcessRuntimeConfig, workspace::WorkspaceApplication},
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource},
    domain::{
        address::Authorization,
        resource::{ResourceDescriptor, ResourceRef},
    },
    mcp::{
        catalog::{self, Declaration, Resource},
        transport::{ApplicationFuture, ApplicationPort},
    },
    ownership::{claim, resource as registry},
};
use rmcp::model::{CallToolResult, ContentBlock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

pub struct ProcessResourceApplication {
    config: ProcessRuntimeConfig,
}

impl ProcessResourceApplication {
    /// Loading policy does not initialize or rewrite storage markers or owners.
    pub fn new(config: ProcessRuntimeConfig) -> io::Result<Self> {
        config.validate()?;
        Ok(Self { config })
    }

    fn administrator(&self, identity: &ConnectionIdentity) -> io::Result<PrincipalId> {
        match identity.caller() {
            Caller::Principal(p) if self.config.authorizes_principal(&p.id) => Ok(p.id.clone()),
            _ => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "resource policy does not authorize this principal",
            )),
        }
    }

    fn snapshot(
        &self,
        descriptor: ResourceDescriptor,
        now: impl FnOnce() -> Result<u128, ()>,
    ) -> io::Result<Value> {
        let authority = &self.config.resources;
        let resource_ref = descriptor.resource_ref();
        let owner = claim::read_current(authority, resource_ref, Authorization::Authorized)?;
        let live = match &owner {
            Some(owner) => match claim::read_live_by_claim_id(
                authority,
                resource_ref,
                Authorization::Authorized,
                &owner.claim_id,
            ) {
                Ok(current) => current.is_some(),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    false
                }
                Err(error) => return Err(error),
            },
            None => false,
        };
        let migration = crate::ownership::migration_hold::read(
            authority,
            resource_ref,
            Authorization::Authorized,
        )?;
        let occupancy =
            claim::read_execution_binding(authority, resource_ref, Authorization::Authorized)?;
        let (dir, _) =
            authority.read_local_resource_marker(resource_ref, Authorization::Authorized)?;
        let declarations = (|| {
            let now_ms = now().map_err(|_| io::Error::other("system clock unavailable"))?;
            self.read_declarations(&dir, resource_ref)?
                .into_iter()
                .map(|record| {
                    let expired =
                        declaration_expiry(&record.expires_at, now_ms)? == ExpiryDecision::Expired;
                    Ok(json!({"declaration":record,"expired":expired,"advisory":true}))
                })
                .collect::<io::Result<Vec<_>>>()
        })();
        let mut snapshot = json!({"resource":descriptor,"claim":owner,"claim_live":live,
            "execution_binding":occupancy,"migration_occupancy":migration,"declarations":[]});
        // Optional coordination metadata must not hide canonical ownership or
        // make one unavailable declaration store fail the entire resource list.
        match declarations {
            Ok(records) => snapshot["declarations"] = json!(records),
            Err(error) => {
                snapshot["declarations_unavailable"] = json!(true);
                snapshot["declarations_error"] = json!(error.to_string());
            }
        }
        Ok(snapshot)
    }

    fn declare(
        &self,
        principal: &PrincipalId,
        resource_ref: &ResourceRef,
        operation: Declaration,
        now: impl FnOnce() -> Result<u128, ()>,
    ) -> io::Result<Value> {
        let authority = &self.config.resources;
        registry::get(authority, resource_ref, Authorization::Authorized)?;
        let (dir, marker) =
            authority.read_local_resource_marker(resource_ref, Authorization::Authorized)?;
        if let Declaration::Set {
            worktree,
            scope,
            purpose,
            expires_at,
        } = &operation
            && (!Path::new(worktree).is_absolute()
                || [worktree.as_str(), scope.as_str(), purpose.as_str()]
                    .iter()
                    .any(|v| v.is_empty() || v.len() > 4096)
                || {
                    claim::parse_expiry_seconds(expires_at)?;
                    let now_ms = now().map_err(|_| io::Error::other("system clock unavailable"))?;
                    let expiry = declaration_expiry(expires_at, now_ms)?;
                    expiry == ExpiryDecision::Expired
                })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "declaration needs an absolute worktree, scope, purpose and future expiry",
            ));
        }
        let guard = match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(dir.join("declarations.lock"))
        {
            Ok(guard) => guard,
            Err(error) => return Ok(declaration_unavailable(error)),
        };
        // This advisory writer runs on the request path. Never wait for a
        // competing writer, and never report a skipped declaration as recorded.
        if let Err(error) = guard.try_lock() {
            return Ok(declaration_unavailable(error));
        }
        let (current_dir, current_marker) =
            authority.read_local_resource_marker(resource_ref, Authorization::Authorized)?;
        if current_dir != dir || current_marker != marker {
            return Err(invalid("resource changed before declaration"));
        }
        let mut declarations = match self.read_declarations(&dir, resource_ref) {
            Ok(records) => records,
            Err(error) => return Ok(declaration_unavailable(error)),
        };
        let operation = match operation {
            Declaration::Set {
                worktree,
                scope,
                purpose,
                expires_at,
            } => {
                let declaration_ref =
                    self.declaration_ref(resource_ref, &principal.0, &worktree, &scope);
                PreparedDeclaration::Set(AdvisoryDeclaration {
                    declaration_ref,
                    resource_ref: resource_ref.clone(),
                    principal_ref: principal.0.clone(),
                    worktree,
                    scope,
                    purpose,
                    expires_at,
                })
            }
            Declaration::Remove { declaration_ref } => {
                PreparedDeclaration::Remove { declaration_ref }
            }
        };
        let result = match decide_declaration(principal, operation, &declarations) {
            DeclarationDecision::Insert(record) => {
                declarations.push(record.clone());
                json!({"status":"declared","advisory":true,"declaration":record})
            }
            DeclarationDecision::Replace { index, record } => {
                declarations[index] = record.clone();
                json!({"status":"declared","advisory":true,"declaration":record})
            }
            DeclarationDecision::Remove {
                index,
                declaration_ref,
            } => {
                declarations.remove(index);
                json!({"status":"removed","advisory":true,"declaration_ref":declaration_ref})
            }
            DeclarationDecision::RejectOtherPrincipal => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "declaration belongs to another principal",
                ));
            }
            DeclarationDecision::NotFound => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "declaration not found",
                ));
            }
        };
        declarations.sort_by(|a, b| a.declaration_ref.cmp(&b.declaration_ref));
        if let Err(error) = write_declarations(&dir, &declarations) {
            return Ok(declaration_unavailable(error));
        }
        Ok(result)
    }

    fn declaration_ref(
        &self,
        resource_ref: &ResourceRef,
        principal: &str,
        worktree: &str,
        scope: &str,
    ) -> String {
        let mut hash = Sha256::new();
        for part in [
            self.config.resources.storage_id.0.as_str(),
            resource_ref.0.as_str(),
            principal,
            worktree,
            scope,
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        format!(
            "declaration-{}",
            hash.finalize()
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect::<String>()
        )
    }

    fn read_declarations(
        &self,
        dir: &Path,
        resource_ref: &ResourceRef,
    ) -> io::Result<Vec<AdvisoryDeclaration>> {
        let path = dir.join("declarations.json");
        let records: Vec<AdvisoryDeclaration> = match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
            Ok(metadata) if !metadata.file_type().is_file() => {
                return Err(invalid("declarations are not a regular file"));
            }
            Ok(_) => serde_json::from_slice(&fs::read(path)?).map_err(invalid)?,
        };
        let mut seen = std::collections::HashSet::new();
        for r in &records {
            if r.resource_ref != *resource_ref
                || r.principal_ref.is_empty()
                || !Path::new(&r.worktree).is_absolute()
                || [r.worktree.as_str(), r.scope.as_str(), r.purpose.as_str()]
                    .iter()
                    .any(|v| v.is_empty() || v.len() > 4096)
                || r.declaration_ref
                    != self.declaration_ref(resource_ref, &r.principal_ref, &r.worktree, &r.scope)
                || !seen.insert(&r.declaration_ref)
                || claim::parse_expiry_seconds(&r.expires_at).is_err()
            {
                return Err(invalid("declaration identity is invalid"));
            }
        }
        Ok(records)
    }
}

impl ApplicationPort for ProcessResourceApplication {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let catalog::Request::Resource(request) = request else {
                return None;
            };
            // The process application verifies execution ownership and handles Bind.
            if matches!(request, Resource::Bind { .. }) {
                return None;
            }
            use super::lease_queue::{self, Operation};
            let observed_now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            let now = observed_now.as_ref().copied().unwrap_or_default();
            // Declarations preserve clock errors; queue operations keep their
            // existing epoch fallback.
            let declaration_now = || {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|instant| instant.as_millis())
                    .map_err(|_| ())
            };
            let queue_op = match &request {
                Resource::Acquire {
                    resource_ref,
                    holder,
                    ttl,
                    purpose,
                    harness,
                    host,
                    pid,
                } => Some((
                    resource_ref,
                    Operation::Acquire(
                        lease_queue::Entry::new(
                            holder.clone(),
                            format!("q-{}-{}", std::process::id(), now.as_nanos()),
                            ttl.unwrap_or(300),
                            now.as_secs(),
                        )
                        .with_info(lease_queue::HolderInfo {
                            purpose: purpose.clone(),
                            harness: harness.clone(),
                            host: host.clone(),
                            pid: *pid,
                        }),
                    ),
                )),
                Resource::Status { resource_ref } => Some((resource_ref, Operation::Status)),
                Resource::Cancel {
                    resource_ref,
                    queue_id,
                } => Some((resource_ref, Operation::Cancel(queue_id.clone()))),
                Resource::LeaseRelease {
                    resource_ref,
                    holder,
                } => Some((resource_ref, Operation::Release(holder.clone()))),
                Resource::Heartbeat {
                    resource_ref,
                    holder,
                } => Some((resource_ref, Operation::Heartbeat(holder.clone()))),
                _ => None,
            };
            if let Some((resource, op)) = queue_op {
                let dir = lease_queue::directory();
                return Some(if self.administrator(identity).is_err() {
                    CallToolResult::structured_error(
                        json!({"code":"unauthorized","files":lease_queue::files(&dir,&resource.0)}),
                    )
                } else {
                    CallToolResult::structured(lease_queue::apply(
                        &dir,
                        &resource.0,
                        op,
                        now.as_secs(),
                    ))
                });
            }
            let principal = match self.administrator(identity) {
                Ok(p) => p,
                Err(e) => return Some(error_result(e)),
            };
            let result = match request {
                Resource::List {
                    scope,
                    kind,
                    cursor,
                } => (|| {
                    let mut resources =
                        registry::list(&self.config.resources, Authorization::Authorized)?;
                    resources.retain(|d| {
                        scope.as_ref().is_none_or(|s| d.scope() == s)
                            && kind.as_ref().is_none_or(|k| &d.kind == k)
                            && cursor
                                .as_ref()
                                .is_none_or(|c| d.resource_ref().0.as_str() > c.as_str())
                    });
                    const PAGE_SIZE: usize = 100;
                    let next_cursor = (resources.len() > PAGE_SIZE)
                        .then(|| resources[PAGE_SIZE - 1].resource_ref().0.clone());
                    resources.truncate(PAGE_SIZE);
                    let resources = resources
                        .into_iter()
                        .map(|d| self.snapshot(d, declaration_now))
                        .collect::<io::Result<Vec<_>>>()?;
                    Ok(json!({"resources":resources,"next_cursor":next_cursor}))
                })(),
                Resource::Get { resource_ref } => registry::get(
                    &self.config.resources,
                    &resource_ref,
                    Authorization::Authorized,
                )
                .and_then(|descriptor| self.snapshot(descriptor, declaration_now)),
                Resource::Declare {
                    resource_ref,
                    declaration,
                } => self.declare(&principal, &resource_ref, declaration, declaration_now),
                mutation => {
                    let resource_ref = match &mutation {
                        Resource::Register { resource_ref, .. }
                        | Resource::Update { resource_ref, .. }
                        | Resource::Claim { resource_ref, .. }
                        | Resource::Renew { resource_ref, .. }
                        | Resource::Release { resource_ref, .. } => resource_ref,
                        _ => return None,
                    };
                    // Exact grants follow the installed administrator decision,
                    // never the resource's supplied scope or attachment metadata.
                    let grants = [Action::Read, Action::Write]
                        .into_iter()
                        .map(|action| Grant {
                            principal: principal.clone(),
                            resource: PrivateResource::Resource(resource_ref.0.clone()),
                            action,
                        })
                        .collect();
                    return WorkspaceApplication::new(self.config.resources.clone(), grants)
                        .call(identity, catalog::Request::Resource(mutation))
                        .await;
                }
            };
            Some(match result {
                Ok(value) => CallToolResult::structured(value),
                Err(error) => error_result(error),
            })
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExpiryDecision {
    Current,
    Expired,
}

type ExpiryError = io::Error;

/// Preserve the claim timestamp parser's second precision, including rounded
/// down fractional deadlines, without reading a clock or multiplying expiry.
fn declaration_expiry(expires_at: &str, now_ms: u128) -> Result<ExpiryDecision, ExpiryError> {
    let expires_at_seconds = claim::parse_expiry_seconds(expires_at)?;
    Ok(if u128::from(expires_at_seconds) <= now_ms / 1_000 {
        ExpiryDecision::Expired
    } else {
        ExpiryDecision::Current
    })
}

/// Advisory coordination only. Expiry marks a declaration stale for readers;
/// it does not acquire, renew, release or authorize any authoritative lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdvisoryDeclaration {
    declaration_ref: String,
    resource_ref: ResourceRef,
    principal_ref: String,
    worktree: String,
    scope: String,
    purpose: String,
    expires_at: String,
}

/// A validated Set record or an exact declaration reference to remove.
enum PreparedDeclaration {
    Set(AdvisoryDeclaration),
    Remove { declaration_ref: String },
}

#[derive(Debug, PartialEq, Eq)]
enum DeclarationDecision {
    Insert(AdvisoryDeclaration),
    Replace {
        index: usize,
        record: AdvisoryDeclaration,
    },
    Remove {
        index: usize,
        declaration_ref: String,
    },
    RejectOtherPrincipal,
    NotFound,
}

/// Select the advisory mutation from data; canonical ownership is not a grant.
fn decide_declaration(
    principal: &PrincipalId,
    operation: PreparedDeclaration,
    existing: &[AdvisoryDeclaration],
) -> DeclarationDecision {
    match operation {
        PreparedDeclaration::Set(record) => match existing
            .iter()
            .position(|item| item.declaration_ref == record.declaration_ref)
        {
            Some(index) => DeclarationDecision::Replace { index, record },
            None => DeclarationDecision::Insert(record),
        },
        PreparedDeclaration::Remove { declaration_ref } => match existing
            .iter()
            .position(|item| item.declaration_ref == declaration_ref)
        {
            None => DeclarationDecision::NotFound,
            Some(index) if existing[index].principal_ref != principal.0 => {
                DeclarationDecision::RejectOtherPrincipal
            }
            Some(index) => DeclarationDecision::Remove {
                index,
                declaration_ref,
            },
        },
    }
}

fn write_declarations(dir: &Path, records: &[AdvisoryDeclaration]) -> io::Result<()> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let temp = dir.join(format!(
        ".declarations-{}-{}.tmp",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&serde_json::to_vec(records).map_err(invalid)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, dir.join("declarations.json"))?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn declaration_unavailable(error: impl std::fmt::Display) -> Value {
    json!({"status":"unavailable","advisory":true,"reason":error.to_string()})
}

fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}
fn error_result(error: io::Error) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(error.to_string())])
}

#[cfg(test)]
mod tests {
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
            ProcessResourceApplication::new(self.config.clone()).unwrap()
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

    #[test]
    fn declaration_decision_table() {
        let record = |reference: &str, principal: &str, purpose: &str| AdvisoryDeclaration {
            declaration_ref: reference.into(),
            resource_ref: ResourceRef("fixture-resource".into()),
            principal_ref: principal.into(),
            worktree: "/fixture/worktree".into(),
            scope: "src".into(),
            purpose: purpose.into(),
            expires_at: "2099-01-01T00:00:00Z".into(),
        };
        let alice = record("declaration-alice", "alice", "review");
        let bob = record("declaration-bob", "bob", "build");
        let after = record("declaration-after", "carol", "docs");
        let updated = record("declaration-alice", "alice", "updated purpose");
        let another = record("declaration-new", "alice", "another scope");
        let mut expired = alice.clone();
        expired.expires_at = "2000-01-01T00:00:00Z".into();
        let remove = |reference: &str| PreparedDeclaration::Remove {
            declaration_ref: reference.into(),
        };
        let cases = [
            (
                "new alice set",
                "alice",
                PreparedDeclaration::Set(alice.clone()),
                vec![],
                DeclarationDecision::Insert(alice.clone()),
            ),
            (
                "same set still replaces and persists",
                "alice",
                PreparedDeclaration::Set(alice.clone()),
                vec![bob.clone(), alice.clone(), after.clone()],
                DeclarationDecision::Replace {
                    index: 1,
                    record: alice.clone(),
                },
            ),
            (
                "changed purpose replaces exact declaration",
                "alice",
                PreparedDeclaration::Set(updated.clone()),
                vec![bob.clone(), alice.clone(), after.clone()],
                DeclarationDecision::Replace {
                    index: 1,
                    record: updated,
                },
            ),
            (
                "new reference does not replace caller's other declaration",
                "alice",
                PreparedDeclaration::Set(another.clone()),
                vec![alice.clone(), bob.clone()],
                DeclarationDecision::Insert(another),
            ),
            (
                "another authorized principal may declare",
                "bob",
                PreparedDeclaration::Set(bob.clone()),
                vec![alice.clone()],
                DeclarationDecision::Insert(bob.clone()),
            ),
            (
                "owner removes middle item",
                "alice",
                remove("declaration-alice"),
                vec![bob.clone(), alice.clone(), after.clone()],
                DeclarationDecision::Remove {
                    index: 1,
                    declaration_ref: "declaration-alice".into(),
                },
            ),
            (
                "owner removes first item",
                "bob",
                remove("declaration-bob"),
                vec![bob.clone(), alice.clone()],
                DeclarationDecision::Remove {
                    index: 0,
                    declaration_ref: "declaration-bob".into(),
                },
            ),
            (
                "foreign principal cannot remove",
                "bob",
                remove("declaration-alice"),
                vec![bob.clone(), alice.clone(), after],
                DeclarationDecision::RejectOtherPrincipal,
            ),
            (
                "principal prefix is not an owner",
                "alice-extra",
                remove("declaration-alice"),
                vec![alice.clone()],
                DeclarationDecision::RejectOtherPrincipal,
            ),
            (
                "principal is case sensitive",
                "Alice",
                remove("declaration-alice"),
                vec![alice.clone()],
                DeclarationDecision::RejectOtherPrincipal,
            ),
            (
                "missing remove from empty store",
                "alice",
                remove("missing"),
                vec![],
                DeclarationDecision::NotFound,
            ),
            (
                "missing remove from nonempty store",
                "alice",
                remove("missing"),
                vec![alice, bob],
                DeclarationDecision::NotFound,
            ),
            (
                "owner may remove expired advisory metadata",
                "alice",
                remove("declaration-alice"),
                vec![expired],
                DeclarationDecision::Remove {
                    index: 0,
                    declaration_ref: "declaration-alice".into(),
                },
            ),
        ];
        for (name, principal, operation, existing, expected) in cases {
            assert_eq!(
                decide_declaration(&PrincipalId(principal.into()), operation, &existing),
                expected,
                "{name}",
            );
        }
    }

    #[test]
    fn declaration_expiry_preserves_second_precision_and_timestamp_validation() {
        let cases = [
            (
                "before deadline",
                "unix-seconds:2",
                1_999,
                Ok(ExpiryDecision::Current),
            ),
            (
                "at deadline",
                "unix-seconds:2",
                2_000,
                Ok(ExpiryDecision::Expired),
            ),
            (
                "after deadline",
                "unix-seconds:2",
                2_001,
                Ok(ExpiryDecision::Expired),
            ),
            (
                "fractional deadline rounds down",
                "1970-01-01T00:00:02.999Z",
                2_000,
                Ok(ExpiryDecision::Expired),
            ),
            (
                "leap day",
                "2024-02-29T00:00:00Z",
                1_709_164_799_999,
                Ok(ExpiryDecision::Current),
            ),
            (
                "leap day boundary",
                "2024-02-29T00:00:00Z",
                1_709_164_800_000,
                Ok(ExpiryDecision::Expired),
            ),
            (
                "utc offset",
                "1970-01-01T01:00:02+01:00",
                2_000,
                Ok(ExpiryDecision::Expired),
            ),
            (
                "largest unix timestamp",
                "unix-seconds:18446744073709551615",
                u128::from(u64::MAX) * 1_000 - 1,
                Ok(ExpiryDecision::Current),
            ),
            ("empty", "", 0, Err(io::ErrorKind::InvalidInput)),
            (
                "invalid timestamp",
                "not-a-time",
                0,
                Err(io::ErrorKind::InvalidInput),
            ),
            (
                "invalid leap day",
                "2023-02-29T00:00:00Z",
                0,
                Err(io::ErrorKind::InvalidInput),
            ),
        ];
        for (case, expires_at, now_ms, expected) in cases {
            assert_eq!(
                declaration_expiry(expires_at, now_ms).map_err(|error| error.kind()),
                expected,
                "{case}"
            );
        }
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
}
