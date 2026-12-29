use super::*;
use crate::domain::address::{Availability, NodeRef, SessionRef};
use crate::domain::resource::{Attachment, ResourceDescriptor, ResourceKind};
use crate::ownership::manifest::{AuthorityRoute, ResourceMarker, StorageMarker};
use std::time::{SystemTime, UNIX_EPOCH};

fn fixture() -> (std::path::PathBuf, StorageAuthority) {
    let root = std::env::temp_dir().join(format!(
        "herder-claim-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let resource_dir = root.join("resources/r");
    fs::create_dir_all(&resource_dir).unwrap();
    let authority = StorageAuthority {
        storage_id: StorageId("storage-a".into()),
        authority_node: NodeRef("node-a".into()),
        root: root.clone(),
        schema: "v1".into(),
        route: AuthorityRoute::Local,
    };
    fs::write(
        root.join("storage.json"),
        serde_json::to_vec(&StorageMarker {
            schema: "v1".into(),
            storage_id: authority.storage_id.clone(),
        })
        .unwrap(),
    )
    .unwrap();
    fs::write(
        resource_dir.join("resource.json"),
        serde_json::to_vec(&ResourceMarker {
            schema: "v1".into(),
            storage_id: authority.storage_id.clone(),
            resource_ref: ResourceRef("r".into()),
            scope: ResourceScope::Global,
            descriptor: Some(ResourceDescriptor::new(
                ResourceRef("r".into()),
                ResourceScope::Global,
                ResourceKind::Device,
                "physical-device-r".into(),
                authority.storage_id.0.clone(),
                Some(Attachment {
                    node_ref: NodeRef("node-a".into()),
                    route_ref: Some("device-route".into()),
                    availability: Availability::Available,
                    observed_at: "2026-11-07T00:00:00Z".into(),
                }),
                1,
            )),
        })
        .unwrap(),
    )
    .unwrap();
    (root, authority)
}

fn requested(claim_id: &str) -> ResourceClaim {
    ResourceClaim {
        resource_ref: ResourceRef("r".into()),
        principal_ref: "principal-a".into(),
        session_ref: Some(SessionRef("session-a".into())),
        claim_id: claim_id.into(),
        purpose: "test ownership".into(),
        acquired_at: "2026-11-07T00:00:00Z".into(),
        expires_at: None,
    }
}

#[cfg(unix)]
fn install_legacy_hold(root: &Path, authority: &StorageAuthority) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    let digest = |bytes: &[u8]| {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let lease = serde_json::json!({"owner":{"hostId":"old-node","harness":"codex","nativeSessionId":"old-native"},
        "fence":9,"tokenHash":"a".repeat(64),"acquiredAt":1,"expiresAt":2});
    let archive = root.join("original-ledger.json");
    let raw=serde_json::to_vec(&serde_json::json!({"version":1,"projects":{"/old/project/.git":{"fence":9,"lease":lease}}})).unwrap();
    fs::write(&archive, &raw).unwrap();
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o400)).unwrap();
    let hold = crate::ownership::migration_hold::MigrationHold {
        version: 1,
        kind: "herder-legacy-resource-quarantine".into(),
        epoch: "migration".into(),
        schema: authority.schema.clone(),
        storage_id: authority.storage_id.clone(),
        resource_ref: ResourceRef("r".into()),
        resource_revision: 1,
        source_project: "/old/project/.git".into(),
        source_fence: 9,
        source_owner: lease["owner"].clone(),
        source_token_hash: "a".repeat(64),
        source_lease_sha256: digest(&serde_json::to_vec(&lease).unwrap()),
        archive: crate::ownership::migration_hold::Evidence {
            path: archive.clone(),
            sha256: digest(&raw),
        },
        outcome: "unknown".into(),
    };
    let path = root.join("resources/r/migration-hold.json");
    fs::write(&path, serde_json::to_vec(&hold).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    archive
}

#[test]
#[cfg(unix)]
fn migration_unknown_blocks_claim_and_effect_without_expiry_or_fake_owner() {
    let (root, authority) = fixture();
    let resource_ref = ResourceRef("r".into());
    let first = requested("01234567-89ab-4cde-8fab-0123456789ab");
    assert_eq!(
        claim(
            &authority,
            &resource_ref,
            Authorization::Authorized,
            first.clone()
        )
        .unwrap(),
        ClaimOutcome::Acquired
    );
    let before = fs::read(root.join("resources/r/owner.json")).unwrap();
    let archive = install_legacy_hold(&root, &authority);
    assert_eq!(
        bind_execution(
            &authority,
            &resource_ref,
            Authorization::Authorized,
            &first.claim_id,
            &first.principal_ref,
            1,
            "must-not-launch"
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(!root.join("resources/r/execution-binding.json").exists());
    let marker: ResourceMarker =
        serde_json::from_slice(&fs::read(root.join("resources/r/resource.json")).unwrap()).unwrap();
    let descriptor_bytes = fs::read(root.join("resources/r/resource.json")).unwrap();
    assert_eq!(
        crate::ownership::resource::register_or_update(
            &authority,
            marker.descriptor.unwrap(),
            Authorization::Authorized,
            Some(1)
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        fs::read(root.join("resources/r/resource.json")).unwrap(),
        descriptor_bytes
    );
    assert_eq!(
        claim(
            &authority,
            &resource_ref,
            Authorization::Authorized,
            first.clone()
        )
        .unwrap(),
        ClaimOutcome::Busy
    );
    let lock = crate::ownership::release_runner::TargetExecutionLock::acquire(
        &authority,
        &resource_ref,
        Authorization::Authorized,
    )
    .unwrap();
    assert_eq!(
        lock.verify_current_claim(&authority, Authorization::Authorized, &first.claim_id, 1)
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        fs::read(root.join("resources/r/owner.json")).unwrap(),
        before
    );
    assert_eq!(
        crate::ownership::migration_hold::read(
            &authority,
            &resource_ref,
            Authorization::Authorized
        )
        .unwrap()
        .unwrap()
        .outcome,
        "unknown"
    );
    fs::remove_file(archive).unwrap();
    assert!(
        crate::ownership::migration_hold::read(
            &authority,
            &resource_ref,
            Authorization::Authorized
        )
        .is_err()
    );
    drop(lock);
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(unix)]
fn migration_hold_does_not_block_an_unrelated_resource() {
    let (root, authority) = fixture();
    install_legacy_hold(&root, &authority);
    let other_dir = root.join("resources/other");
    fs::create_dir(&other_dir).unwrap();
    let mut marker: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("resources/r/resource.json")).unwrap()).unwrap();
    marker["resource_ref"] = serde_json::json!("other");
    marker["descriptor"]["resource_ref"] = serde_json::json!("other");
    marker["descriptor"]["external_ref"] = serde_json::json!("other-device");
    fs::write(
        other_dir.join("resource.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    let mut request = requested("01234567-89ab-4cde-8fab-0123456789ab");
    request.resource_ref = ResourceRef("other".into());
    assert_eq!(
        claim(
            &authority,
            &request.resource_ref.clone(),
            Authorization::Authorized,
            request
        )
        .unwrap(),
        ClaimOutcome::Acquired
    );
    assert!(!root.join("resources/r/owner.json").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn claim_writes_one_owner_and_replay_reads_it_without_replacing_guard() {
    let (root, authority) = fixture();
    let resource_ref = ResourceRef("r".into());
    let first = requested("01234567-89ab-4cde-8fab-0123456789ab");
    let dir = root.join("resources/r");

    assert_eq!(
        claim(
            &authority,
            &resource_ref,
            Authorization::Authorized,
            first.clone(),
        )
        .unwrap(),
        ClaimOutcome::Acquired
    );
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let guard_metadata = fs::metadata(dir.join("guard.lock")).unwrap();
    #[cfg(unix)]
    let guard_identity = (guard_metadata.dev(), guard_metadata.ino());
    let owner: OwnerRecord =
        serde_json::from_slice(&fs::read(dir.join("owner.json")).unwrap()).unwrap();
    assert_eq!(owner.claim, first);
    assert_eq!(owner.scope, ResourceScope::Global);
    assert_eq!(owner.storage_id, authority.storage_id);

    assert_eq!(
        claim(&authority, &resource_ref, Authorization::Authorized, first,).unwrap(),
        ClaimOutcome::AlreadyOwned
    );
    assert_eq!(
        claim(
            &authority,
            &resource_ref,
            Authorization::Authorized,
            requested("fedcba98-7654-4321-8abc-fedcba987654"),
        )
        .unwrap(),
        ClaimOutcome::Busy
    );
    #[cfg(unix)]
    {
        let after = fs::metadata(dir.join("guard.lock")).unwrap();
        assert_eq!((after.dev(), after.ino()), guard_identity);
    }
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn claim_requires_a_valid_nonce_and_never_claims_unauthorized_resources() {
    let (root, authority) = fixture();
    let resource_ref = ResourceRef("r".into());
    assert_eq!(
        claim(
            &authority,
            &resource_ref,
            Authorization::Authorized,
            requested("not-a-uuid"),
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        claim(
            &authority,
            &resource_ref,
            Authorization::Denied,
            requested("01234567-89ab-4cde-8fab-0123456789ab"),
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(!root.join("resources/r/owner.json").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn claim_does_not_treat_an_unregistered_marker_as_a_free_resource() {
    let (root, authority) = fixture();
    let marker_path = root.join("resources/r/resource.json");
    let mut marker: ResourceMarker =
        serde_json::from_slice(&fs::read(&marker_path).unwrap()).unwrap();
    marker.descriptor = None;
    fs::write(&marker_path, serde_json::to_vec(&marker).unwrap()).unwrap();
    assert_eq!(
        claim(
            &authority,
            &ResourceRef("r".into()),
            Authorization::Authorized,
            requested("01234567-89ab-4cde-8fab-0123456789ab"),
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::NotFound
    );
    assert!(!root.join("resources/r/owner.json").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn renew_and_release_compare_claim_id_and_preserve_guard() {
    let (root, authority) = fixture();
    let resource_ref = ResourceRef("r".into());
    let claim_id = "01234567-89ab-4cde-8fab-0123456789ab";
    let wrong_id = "fedcba98-7654-4321-8abc-fedcba987654";
    let dir = root.join("resources/r");
    claim(
        &authority,
        &resource_ref,
        Authorization::Authorized,
        requested(claim_id),
    )
    .unwrap();
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    let guard_before = {
        let metadata = fs::metadata(dir.join("guard.lock")).unwrap();
        (metadata.dev(), metadata.ino())
    };

    assert_eq!(
        renew(
            &authority,
            &resource_ref,
            Authorization::Authorized,
            wrong_id,
            Some("2099-11-08T00:00:00Z".into()),
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::PermissionDenied
    );
    let updated = renew(
        &authority,
        &resource_ref,
        Authorization::Authorized,
        claim_id,
        Some("2099-11-08T00:00:00Z".into()),
    )
    .unwrap();
    assert_eq!(updated.expires_at.as_deref(), Some("2099-11-08T00:00:00Z"));

    assert_eq!(
        release(
            &authority,
            &resource_ref,
            Authorization::Authorized,
            wrong_id
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(dir.join("owner.json").exists());
    release(
        &authority,
        &resource_ref,
        Authorization::Authorized,
        claim_id,
    )
    .unwrap();
    assert!(!dir.join("owner.json").exists());
    #[cfg(unix)]
    {
        let metadata = fs::metadata(dir.join("guard.lock")).unwrap();
        assert_eq!((metadata.dev(), metadata.ino()), guard_before);
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn concurrent_claims_have_exactly_one_winner() {
    use std::sync::{Arc, Barrier};
    use std::thread;

    let (root, authority) = fixture();
    let authority = Arc::new(authority);
    let resource_ref = Arc::new(ResourceRef("r".into()));
    let barrier = Arc::new(Barrier::new(3));
    let claims = [
        requested("01234567-89ab-4cde-8fab-0123456789ab"),
        requested("fedcba98-7654-4321-8abc-fedcba987654"),
    ];
    let workers = claims.clone().map(|request| {
        let authority = Arc::clone(&authority);
        let resource_ref = Arc::clone(&resource_ref);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            barrier.wait();
            claim(
                &authority,
                &resource_ref,
                Authorization::Authorized,
                request,
            )
            .unwrap()
        })
    });
    barrier.wait();
    let outcomes: Vec<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == ClaimOutcome::Acquired)
            .count(),
        1,
        "exactly one concurrent caller must acquire the claim"
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == ClaimOutcome::Busy)
            .count(),
        1,
        "the losing caller must observe the existing owner"
    );
    let owner: OwnerRecord =
        serde_json::from_slice(&fs::read(root.join("resources/r/owner.json")).unwrap()).unwrap();
    assert!(
        claims
            .iter()
            .any(|claim| claim.claim_id == owner.claim.claim_id)
    );
    fs::remove_dir_all(root).unwrap();
}
