//! Reuse the protected launcher and current scoped owner registry, without a
//! native session or new grant. No manifests can manufacture owner membership.
use super::{Record, excluded, paths};
use crate::{
    adapters::profiles::profile,
    application::{scoped_stop::registration, target::SessionRegistry},
    domain::address::{InstanceRef, NodeRef},
    local_owner::scoped_profile,
};
use std::path::{Path, PathBuf};

pub(super) fn verify(record: &Record, denied: &[PathBuf]) -> Result<String, &'static str> {
    // Reuse the same protected, canonical path boundary for both grants and profile.
    let _profile = paths::private_manifest(&record.owner_profile)?;
    let opened = scoped_profile::open_owner(&record.owner_profile)
        .map_err(|_| "RAG owner authority unavailable")?;
    let owner = &opened.owner;
    let instance = InstanceRef {
        node: NodeRef(owner.node.clone()),
        instance_id: owner.instance.clone(),
    };
    if owner.principal != record.principal
        || owner.kind != record.harness
        || instance != record.address.instance
    {
        return Err("RAG owner identity mismatch");
    }
    let read = opened
        .authority
        .read_snapshot()
        .map_err(|_| "RAG owner authority unavailable")?;
    if !registration::is_owned_session_for_harness(
        read.connection(),
        &owner.principal,
        &instance,
        &opened.generation,
        &record.session_ref,
        &owner.kind,
    )
    .map_err(|_| "RAG owner authority unavailable")?
        || read
            .resolve(&record.session_ref)
            .map_err(|_| "RAG owner authority unavailable")?
            .as_ref()
            != Some(&record.address)
    {
        return Err("RAG session identity mismatch");
    }
    let caps = profile(&owner.kind);
    // Use only the protected profile's actual native home; no ambient DB override.
    if caps.rollout {
        let home = owner
            .ahap_env
            .get("CODEX_HOME")
            .map(Path::new)
            .unwrap_or(&owner.code_home);
        if excluded(denied, home, &record.project) {
            return Err("RAG scope denied");
        }
        paths::canonical_dir(home)?;
        let (file, cwd) = crate::adapters::codex::inventory::exact_rollout_metadata(
            home,
            &record.address.native_session_id,
        )?;
        if file != record.file || Path::new(&cwd) != record.project {
            return Err("RAG source identity mismatch");
        }
    } else if let Some((_, relative)) = caps.sqlite {
        if excluded(denied, &owner.code_home, &record.project) {
            return Err("RAG scope denied");
        }
        paths::canonical_dir(&owner.code_home)?;
        if owner.code_home.join(relative) != record.file {
            return Err("RAG source identity mismatch");
        }
    } else {
        return Err("RAG source unsupported");
    }
    Ok(opened.generation)
}
