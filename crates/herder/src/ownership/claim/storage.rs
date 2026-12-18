use super::*;

pub(super) fn locked_owner(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
) -> io::Result<(
    File,
    std::path::PathBuf,
    crate::ownership::manifest::ResourceMarker,
    OwnerRecord,
)> {
    let (dir, marker) = authority.read_local_resource_marker(resource_ref, authorization)?;
    require_registered(&marker)?;
    let guard = open_guard(&dir)?;
    guard.lock()?;
    let (current_dir, current_marker) =
        authority.read_local_resource_marker(resource_ref, authorization)?;
    if current_dir != dir || current_marker != marker {
        return Err(invalid_data("resource identity changed before binding"));
    }
    let bytes = authority
        .read_owner_bytes(resource_ref, authorization)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "resource has no owner"))?;
    let owner: OwnerRecord =
        serde_json::from_slice(&bytes).map_err(|_| invalid_data("owner record JSON is invalid"))?;
    validate_owner(authority, resource_ref, &owner)?;
    Ok((guard, dir, marker, owner))
}

pub(super) fn check_owner(
    claim: &ResourceClaim,
    claim_id: &str,
    principal_ref: &str,
) -> io::Result<()> {
    if claim.claim_id != claim_id || claim.principal_ref != principal_ref {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "claim principal or generation does not match",
        ));
    }
    Ok(())
}

pub(super) fn read_binding(dir: &Path) -> io::Result<Option<ExecutionBinding>> {
    let Some(bytes) = read_metadata(dir, "execution-binding.json")? else {
        return Ok(None);
    };
    let binding: ExecutionBinding = serde_json::from_slice(&bytes)
        .map_err(|_| invalid_data("execution binding JSON is invalid"))?;
    if dir.file_name().and_then(|v| v.to_str()) != Some(binding.resource_ref.0.as_str())
        || !is_uuid(&binding.claim_id)
        || binding.principal_ref.is_empty()
        || binding.resource_revision == 0
        || binding.execution_ref.is_empty()
        || binding.execution_ref.len() > 4096
        || binding
            .resolved_receipt
            .as_ref()
            .is_some_and(|v| v.is_empty() || v.len() > 4096)
    {
        return Err(invalid_data("execution binding identity is invalid"));
    }
    Ok(Some(binding))
}

pub(super) fn unresolved_binding(dir: &Path) -> io::Result<bool> {
    Ok(read_binding(dir)?.is_some_and(|b| b.resolved_receipt.is_none()))
}

pub(super) fn write_binding_atomic(dir: &Path, binding: &ExecutionBinding) -> io::Result<()> {
    write_metadata_atomic(
        dir,
        "execution-binding.json",
        &serde_json::to_vec(binding)
            .map_err(|_| invalid_data("execution binding cannot encode"))?,
    )
}

pub(super) fn read_acquisition_intent(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    dir: &Path,
    current: &OwnerRecord,
) -> io::Result<Option<ResourceClaim>> {
    let Some(bytes) = read_metadata(dir, "claim-intent.json")? else {
        return Ok(None);
    };
    let intent: OwnerRecord =
        serde_json::from_slice(&bytes).map_err(|_| invalid_data("claim intent JSON is invalid"))?;
    validate_owner(authority, resource_ref, &intent)?;
    if intent.claim.claim_id != current.claim.claim_id {
        return Ok(None);
    }
    let mut effective = intent.claim.clone();
    effective.expires_at = current.claim.expires_at.clone();
    if effective != current.claim || intent.scope != current.scope {
        return Err(invalid_data(
            "claim acquisition intent does not match its owner",
        ));
    }
    Ok(Some(intent.claim))
}

pub(super) fn read_metadata(dir: &Path, name: &str) -> io::Result<Option<Vec<u8>>> {
    let path = dir.join(name);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            Err(invalid_data("lease metadata is not a regular file"))
        }
        Ok(_) => fs::read(path).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn write_metadata_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let temp = dir.join(format!(
        ".lease-meta-{}-{}.tmp",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, dir.join(name))?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub(super) fn retired_nonce(dir: &Path, claim_id: &str) -> io::Result<bool> {
    match fs::symlink_metadata(dir.join("retired-claims").join(claim_id)) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn retire_nonce(dir: &Path, claim_id: &str) -> io::Result<()> {
    let retired = dir.join("retired-claims");
    fs::create_dir_all(&retired)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(retired.join(claim_id)) {
        Ok(mut file) => {
            file.write_all(claim_id.as_bytes())?;
            file.sync_all()?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    File::open(&retired)?.sync_all()?;
    File::open(dir)?.sync_all()
}

pub(super) fn open_guard(resource_dir: &Path) -> io::Result<File> {
    let path = resource_dir.join("guard.lock");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}
