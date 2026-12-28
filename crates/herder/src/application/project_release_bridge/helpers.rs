use super::*;

pub(crate) fn validate_binding(binding: &ExecutionBinding, guard: &HeldGuard) -> Result<()> {
    if binding.resource_ref != guard.mapping.resource_ref
        || binding.claim_id != guard.claim_id
        || binding.principal_ref != guard.evidence.principal_ref
        || binding.resource_revision != guard.mapping.revision
        || binding.execution_ref != guard.evidence.execution_ref
    {
        return Err(proof_error());
    }
    Ok(())
}
pub(crate) fn public_claim(claim: &ResourceClaim) -> Value {
    json!({"resourceRef":claim.resource_ref,"claimId":claim.claim_id,"principalRef":claim.principal_ref,
        "sessionRef":claim.session_ref,"acquiredAt":claim.acquired_at,"expiresAt":claim.expires_at})
}
pub(crate) fn remaining_seconds(claim: &ResourceClaim, now: u64) -> Result<u64> {
    match &claim.expires_at {
        Some(v) => Ok(claim::parse_expiry_seconds(v)
            .map_err(unavailable)?
            .saturating_sub(now)),
        None => Ok(0),
    }
}
pub(crate) fn ttl(value: Option<u64>) -> Result<u64> {
    let value = value.unwrap_or(300);
    if !(30..=1800).contains(&value) {
        return Err(invalid());
    }
    Ok(value)
}
pub(crate) fn checked_token(value: &str) -> Result<String> {
    if value.len() != 64 || !value.bytes().all(|v| v.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    Ok(value.to_owned())
}
/// Secret token -> stable UUID nonce. The nonce is an identifier, never proof.
pub fn token_claim_id(token: &str) -> Result<String> {
    let token = checked_token(token)?;
    let digest = Sha256::digest(token.as_bytes());
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    id[6] = (id[6] & 0x0f) | 0x50;
    id[8] = (id[8] & 0x3f) | 0x80;
    let h = hex(&id);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}
#[cfg(target_os = "linux")]
pub(crate) fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    let mut offset = 0;
    while offset < N {
        let read = unsafe { libc::getrandom(bytes[offset..].as_mut_ptr().cast(), N - offset, 0) };
        if read < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if read == 0 {
            return Err(io::Error::other("entropy unavailable"));
        }
        offset += read as usize;
    }
    Ok(bytes)
}
#[cfg(target_os = "macos")]
pub(crate) fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    // Darwin getentropy fills at most 256 bytes per call, or fails entirely.
    for chunk in bytes.chunks_mut(256) {
        loop {
            let result = unsafe { libc::getentropy(chunk.as_mut_ptr().cast(), chunk.len()) };
            if result == 0 {
                break;
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
    Ok(bytes)
}
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|v| format!("{v:02x}")).collect()
}
pub(crate) fn contains_lease(value: &Value) -> bool {
    match value {
        Value::Object(o) => o.contains_key("lease") || o.values().any(contains_lease),
        Value::Array(a) => a.iter().any(contains_lease),
        _ => false,
    }
}
pub(crate) fn canonical_path(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let actual = path.canonicalize()?;
    if actual != path {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(actual)
}
/// A project path is a stable, explicitly mapped identifier, not authority
/// storage. Moving the repository must not prevent its old owner from cleanup.
pub(crate) fn project_identity(path: &Path, require_exists: bool) -> io::Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    match fs::symlink_metadata(path) {
        Ok(m) => {
            if !m.is_dir() || path.canonicalize()? != path {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound && !require_exists => {
            let mut parent = path
                .parent()
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
            loop {
                match fs::symlink_metadata(parent) {
                    Ok(_) => break,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        parent = parent
                            .parent()
                            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
                    }
                    Err(e) => return Err(e),
                }
            }
            if parent.canonicalize()? != parent {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
        }
        Err(e) => return Err(e),
    }
    Ok(())
}
pub(crate) fn canonical_directory(path: &Path) -> io::Result<()> {
    canonical_path(path)?;
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}
pub(crate) fn validate_target(target: &DeploymentTarget, strict: bool) -> Result<DeploymentTarget> {
    if !target.fleet_dir.is_absolute()
        || target.unit.is_empty()
        || target.unit.len() > 255
        || !target
            .unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.:@-".contains(&b))
    {
        return Err(invalid());
    }
    let actual = target.fleet_dir.canonicalize().map_err(|_| invalid())?;
    if strict && actual != target.fleet_dir {
        return Err(invalid());
    }
    if !actual.is_dir() {
        return Err(invalid());
    }
    Ok(DeploymentTarget {
        fleet_dir: actual,
        unit: target.unit.clone(),
    })
}
pub(crate) fn read_private<T: DeserializeOwned>(path: &Path, strict_snapshot: bool) -> io::Result<T> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || m.nlink() > 1
        || (strict_snapshot && m.nlink() != 1)
        || m.len() > MAX_FILE
    {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    if strict_snapshot {
        let named = fs::symlink_metadata(path)?;
        if (named.dev(), named.ino()) != (m.dev(), m.ino()) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
    }
    let mut bytes = Vec::new();
    f.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(io::Error::from(io::ErrorKind::InvalidData));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}
pub(crate) fn create_private_directory(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    canonical_directory(path)
}
pub(crate) fn entry_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(unavailable(e)),
    }
}

pub(crate) fn peer_intent_exists(peers: &[PathBuf], name: &str) -> Result<bool> {
    for dir in peers {
        if entry_exists(&dir.join("compat-intents").join(name))? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn compat_lock(dir: &Path) -> io::Result<File> {
    let file = open_private_lock(&dir.join("compat.lock"), true)?;
    file.lock()?;
    Ok(file)
}

pub(crate) fn existing_private_lock(path: &Path) -> io::Result<Option<File>> {
    match open_private_lock(path, false) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn open_private_lock(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(create)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let m = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || (m.dev(), m.ino()) != (named.dev(), named.ino())
    {
        return Err(io::Error::from(io::ErrorKind::PermissionDenied));
    }
    Ok(file)
}
pub(crate) fn atomic_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    canonical_directory(parent)?;
    let temp = parent.join(format!(
        ".bridge-{}-{}.tmp",
        std::process::id(),
        hex(&random_bytes::<16>()?)
    ));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temp)?;
    let result = (|| {
        crate::json_file::to_writer(&mut f, value).map_err(io::Error::other)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        fs::rename(&temp, path)?;
        File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
