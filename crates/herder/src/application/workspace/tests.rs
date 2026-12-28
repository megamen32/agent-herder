use super::*;
use crate::{
    auth::identity::{PrincipalId, VerifiedPrincipal},
    cli::ownership,
    domain::{
        address::NodeRef,
        resource::{ResourceDescriptor, ResourceKind, ResourceScope},
    },
    ownership::{
        manifest::{AuthorityRoute, StorageId, StorageMarker},
        resource as registry,
    },
};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Barrier},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

const CLI_CLAIM_ID: &str = "123e4567-e89b-42d3-a456-426614174102";

struct Fixture {
    root: PathBuf,
    authority_path: PathBuf,
    authority: StorageAuthority,
    resource_ref: ResourceRef,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "herder-workspace-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // The offline CLI requires an owner-controlled authority root.
        // Do not let a group-writable test-runner umask invalidate it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        }
        #[cfg(not(unix))]
        fs::create_dir(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let authority = StorageAuthority {
            storage_id: StorageId("workspace-test-storage".into()),
            authority_node: NodeRef("workspace-test-node".into()),
            root: root.clone(),
            schema: "v1".into(),
            route: AuthorityRoute::Local,
        };
        fs::write(
            root.join("storage.json"),
            serde_json::to_vec(&StorageMarker {
                schema: authority.schema.clone(),
                storage_id: authority.storage_id.clone(),
            })
            .unwrap(),
        )
        .unwrap();
        let resource_ref = ResourceRef("fixture-resource".into());
        registry::register_or_update(
            &authority,
            ResourceDescriptor::new(
                resource_ref.clone(),
                ResourceScope::Global,
                ResourceKind::Workspace,
                "fixture:resource".into(),
                authority.storage_id.0.clone(),
                None,
                0,
            ),
            Authorization::Authorized,
            None,
        )
        .unwrap();
        let authority_path = root.join("authority.json");
        fs::write(&authority_path, serde_json::to_vec(&authority).unwrap()).unwrap();
        Self {
            root,
            authority_path,
            authority,
            resource_ref,
        }
    }

    fn cli(&self, action: &str, claim_id: &str) -> Result<serde_json::Value, String> {
        let mut args = vec![
            action.into(),
            "--authority".into(),
            self.authority_path.to_string_lossy().into_owned(),
            "--resource".into(),
            self.resource_ref.0.clone(),
        ];
        if action == "claim" {
            args.extend([
                "--claim-id".into(),
                claim_id.into(),
                "--purpose".into(),
                "test ownership race".into(),
            ]);
        }
        ownership::execute(&args)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn identity(principal: &str) -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(principal.into()),
        }),
        None,
    )
}

fn grant(principal: &str, resource: &ResourceRef, action: Action) -> Grant {
    Grant {
        principal: PrincipalId(principal.into()),
        resource: PrivateResource::Resource(resource.0.clone()),
        action,
    }
}

#[test]
fn mcp_application_and_offline_cli_race_for_the_same_file_owner() {
    let fixture = Arc::new(Fixture::new());
    let barrier = Arc::new(Barrier::new(3));
    let mcp_fixture = Arc::clone(&fixture);
    let mcp_barrier = Arc::clone(&barrier);
    let mcp = thread::spawn(move || {
        mcp_barrier.wait();
        claim_resource(
            &identity("mcp-principal"),
            &[grant(
                "mcp-principal",
                &mcp_fixture.resource_ref,
                Action::Write,
            )],
            &mcp_fixture.authority,
            &mcp_fixture.resource_ref,
            "mcp-test-request",
            "MCP test claim".into(),
            None,
        )
        .unwrap()
    });
    let cli_fixture = Arc::clone(&fixture);
    let cli_barrier = Arc::clone(&barrier);
    let cli = thread::spawn(move || {
        cli_barrier.wait();
        cli_fixture.cli("claim", CLI_CLAIM_ID).unwrap()
    });
    barrier.wait();
    let mcp_result = mcp.join().unwrap();
    let cli_result = cli.join().unwrap();
    let mcp_won = mcp_result == ClaimOutcome::Acquired;
    let cli_won = cli_result["status"] == "acquired";
    assert_ne!(
        mcp_won, cli_won,
        "exactly one consumer must acquire the shared owner"
    );
    assert!(matches!(
        mcp_result,
        ClaimOutcome::Acquired | ClaimOutcome::Busy
    ));
    assert!(cli_result["status"] == "acquired" || cli_result["status"] == "busy");

    let owner_id = if mcp_won {
        claim_id_for(
            &identity("mcp-principal"),
            &fixture.authority,
            &fixture.resource_ref,
            "mcp-test-request",
        )
        .unwrap()
    } else {
        CLI_CLAIM_ID.to_owned()
    };
    let reopened_authority: StorageAuthority =
        serde_json::from_slice(&fs::read(&fixture.authority_path).unwrap()).unwrap();
    let owner = crate::ownership::claim::read_by_claim_id(
        &reopened_authority,
        &fixture.resource_ref,
        Authorization::Authorized,
        &owner_id,
    )
    .unwrap();
    assert!(
        owner.is_some(),
        "winner remains readable from the reopened authority"
    );
    let status = fixture.cli("status", "ignored").unwrap();
    assert_eq!(status["status"], "owned");
}

#[test]
fn only_claim_owner_can_release_and_missing_exact_acl_denies() {
    let fixture = Fixture::new();
    let alice = identity("alice");
    let alice_grants = [grant("alice", &fixture.resource_ref, Action::Write)];
    assert_eq!(
        claim_resource(
            &alice,
            &alice_grants,
            &fixture.authority,
            &fixture.resource_ref,
            "alice-request",
            "owned by alice".into(),
            None,
        )
        .unwrap(),
        ClaimOutcome::Acquired,
    );
    let bob = identity("bob");
    let bob_grants = [grant("bob", &fixture.resource_ref, Action::Write)];
    assert!(matches!(
        release_resource(
            &bob,
            &bob_grants,
            &fixture.authority,
            &fixture.resource_ref,
            &claim_id_for(
                &alice,
                &fixture.authority,
                &fixture.resource_ref,
                "alice-request"
            )
            .unwrap()
        ),
        Err(WorkspaceError::NotOwner)
    ));
    assert!(matches!(
        release_resource(
            &bob,
            &[],
            &fixture.authority,
            &fixture.resource_ref,
            &claim_id_for(
                &alice,
                &fixture.authority,
                &fixture.resource_ref,
                "alice-request"
            )
            .unwrap()
        ),
        Err(WorkspaceError::Unauthorized)
    ));
    release_resource(
        &alice,
        &alice_grants,
        &fixture.authority,
        &fixture.resource_ref,
        &claim_id_for(
            &alice,
            &fixture.authority,
            &fixture.resource_ref,
            "alice-request",
        )
        .unwrap(),
    )
    .unwrap();
    assert!(fixture.cli("status", "ignored").unwrap()["status"] == "free");
}

#[tokio::test]
async fn registered_generic_resource_reaches_authenticated_mutation_dispatch() {
    let fixture = Fixture::new();
    let resource_ref = ResourceRef("new-build-slot".into());
    let alice = identity("alice");
    let alice_grants = vec![grant("alice", &resource_ref, Action::Write)];
    let app = WorkspaceApplication::new(fixture.authority.clone(), alice_grants.clone());
    let register = catalog::Resource::Register {
        resource_ref: resource_ref.clone(),
        scope: ResourceScope::Global,
        kind: ResourceKind::Other("build_slot".into()),
        external_ref: "fixture:build-slot".into(),
        authority_ref: fixture.authority.storage_id.0.clone(),
        attachment: None,
    };
    let denied = WorkspaceApplication::new(fixture.authority.clone(), vec![])
        .call(&alice, catalog::Request::Resource(register.clone()))
        .await
        .unwrap();
    assert_eq!(denied.is_error, Some(true));
    let created = app
        .call(&alice, catalog::Request::Resource(register))
        .await
        .unwrap();
    assert_ne!(created.is_error, Some(true));
    assert_eq!(
        registry::get(&fixture.authority, &resource_ref, Authorization::Authorized)
            .unwrap()
            .revision,
        1
    );
    let update = catalog::Resource::Update {
        resource_ref: resource_ref.clone(),
        revision: 1,
        scope: ResourceScope::Global,
        kind: ResourceKind::Other("build_slot".into()),
        external_ref: "fixture:build-slot".into(),
        attachment: None,
    };
    assert_ne!(
        app.call(&alice, catalog::Request::Resource(update.clone()))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    assert_eq!(
        app.call(&alice, catalog::Request::Resource(update))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    claim_resource(
        &alice,
        &alice_grants,
        &fixture.authority,
        &resource_ref,
        "build-request",
        "test build".into(),
        None,
    )
    .unwrap();
    let claim_id =
        claim_id_for(&alice, &fixture.authority, &resource_ref, "build-request").unwrap();
    let renew = catalog::Resource::Renew {
        resource_ref: resource_ref.clone(),
        claim_id: claim_id.clone(),
        expires_at: "2099-01-01T00:00:00Z".into(),
    };
    let bob = identity("bob");
    let bob_app = WorkspaceApplication::new(
        fixture.authority.clone(),
        vec![grant("bob", &resource_ref, Action::Write)],
    );
    assert_eq!(
        bob_app
            .call(&bob, catalog::Request::Resource(renew.clone()))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    assert_ne!(
        app.call(&alice, catalog::Request::Resource(renew))
            .await
            .unwrap()
            .is_error,
        Some(true)
    );
    let current = claim::read_by_claim_id(
        &fixture.authority,
        &resource_ref,
        Authorization::Authorized,
        &claim_id,
    )
    .unwrap()
    .unwrap();
    assert_eq!(current.principal_ref, "alice");
    assert_eq!(current.expires_at.as_deref(), Some("2099-01-01T00:00:00Z"));
}
