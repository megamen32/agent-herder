use super::{adapter, browser_backend, bindings::{allowed_adapter_env, validate_browser_binding, validate_codex_native_binding, validate_native_browser}, trust::{invalid, trusted_executable}, types::OwnerProfile, OpenedOwner, Reader, THREAD_OWNER};
use herder::{application::{scoped_stop::{ScopedAuthority, session_recovery::RecoveryRunner}, target_gate::acquire_pinned}, store::Writer};
use serde::Deserialize;
use std::{fs::OpenOptions, io::{self, Read}, os::unix::fs::{MetadataExt, OpenOptionsExt}, path::{Path, PathBuf}};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    database: PathBuf,
    gate: PathBuf,
    generation: String,
    #[serde(default)]
    owner: Option<OwnerProfile>,
}

/// The profile is a local protected file, not MCP arguments or request metadata.
/// Its authority remains subject to the normal generation and hold rechecks.
pub fn open(path: &Path) -> Result<ScopedAuthority, Box<dyn std::error::Error>> {
    Ok(open_profile(path)?.0)
}

/// Explicit opt-in only; an ordinary scoped profile never establishes caller identity.
pub fn open_owner(path: &Path) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    open_bound_owner(path, true)
}

pub fn open_http_owner(path: &Path) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    open_bound_owner(path, false)
}
fn open_bound_owner(path: &Path, stdio: bool) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    let (authority, profile) = open_profile(path)?;
    let mut owner = profile.owner.ok_or_else(invalid)?; owner.request_limit = herder::mcp::limits::resolve_limit(std::env::var("HERDER_OWNER_REQUEST_LIMIT").ok().as_deref(), owner.request_limit, 1, herder::mcp::transport::MAX_OWNER_REQUEST_LIMIT);
    // Local Codex supplies this process-scoped identity to its stdio children.
    // A shared server uses an explicit trusted profile instead.
    if stdio
        && owner.caller_session.is_none()
        && let Some(id) = std::env::var("CODEX_THREAD_ID").ok().filter(|s| {
            s.len() == 36
                && s.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
        })
    {
        owner.caller_session = Some(herder::mcp::catalog::DeliveryPeer {
            host_id: owner.node.clone(),
            harness: THREAD_OWNER.into(),
            native_session_id: id,
        });
    }
    if owner
        .callback_message_prefix
        .as_ref()
        .is_some_and(|prefix| prefix.chars().count() > 64 || prefix.chars().any(char::is_control))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "callback_message_prefix accepts at most 64 characters without control characters",
        )
        .into());
    }
    if !browser_backend::matches_binding(&owner) || [&owner.principal, &owner.node, &owner.instance]
        .iter()
        .any(|s| s.is_empty() || s.len() > 4096 || s.chars().any(char::is_control))
        || !owner.executable.is_absolute()
        || !owner.code_home.is_absolute()
        || !owner.cwd.is_absolute()
    {
        return Err(invalid().into());
    }
    let caps = adapter(&owner.kind);
    match caps.reader {
        reader if reader != Reader::None => {
            let external = reader == Reader::External;
            if owner.ahap_base_url.is_some()
                || (!external && owner.ahap_script.is_some())
                || !owner
                    .ahap_env
                    .iter()
                    .all(|(k, v)| match (reader, k.as_str()) {
                        (Reader::Yaml, "FAST_AGENT_HOME") => Path::new(v).is_absolute(),
                        (Reader::External, "AHAP_HARNESS") => !v.is_empty(),
                        _ => false,
                    })
            {
                return Err(invalid().into());
            }
            if external || matches!(reader, Reader::Acp | Reader::Mcp) {
                trusted_executable(&owner.executable)?;
            }
            if let Some(script) = &owner.ahap_script {
                trusted_executable(script)?;
            }
        }
        _ if caps.thread_binding && owner.ahap_script.is_none()
                && owner.ahap_base_url.is_none()
                && owner.ahap_env.is_empty() => {}
        _ if caps.browser && owner.ahap_script.is_none() => {
            validate_native_browser(&owner)?
        }
        _ if caps.http_binding && owner.ahap_script.is_none() && owner.ahap_base_url.is_some() => {
            trusted_executable(&owner.executable)?;
            let url = reqwest::Url::parse(owner.ahap_base_url.as_deref().ok_or_else(invalid)?)?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(invalid().into());
            }
            for (key, value) in &owner.ahap_env {
                if !allowed_adapter_env(&owner.kind, key)
                    || value.contains('\0')
                    || value.len() > 8192
                {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,
                        format!("unsupported adapter environment key {key}; use the documented keys for owner.kind, without process loader or identity overrides")).into());
                }
            }
        }
        // A Rust runner executable with no script: the owner claims the writer lease for it.
        _ if caps.lease_writer.is_some() && owner.ahap_script.is_none() && owner.ahap_base_url.is_none() => {
            trusted_executable(&owner.executable)?;
            validate_adapter_env(&owner)?;
        }
        _ if caps.native_runner && owner.ahap_script.is_none() && owner.ahap_base_url.is_none() => {
            trusted_executable(&owner.executable)?;
            validate_adapter_env(&owner)?;
        }
        _ if caps.http_binding || caps.thread_binding || caps.native_queue || caps.web_inventory || caps.browser => {
            trusted_executable(&owner.executable)?;
            if !owner.ahap_script.as_ref().is_some_and(|p| p.is_absolute()) {
                return Err(invalid().into());
            }
            trusted_executable(owner.ahap_script.as_ref().ok_or_else(invalid)?)?;
            if caps.http_binding {
                let url = reqwest::Url::parse(owner.ahap_base_url.as_deref().ok_or_else(invalid)?)?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.host_str().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err(invalid().into());
                }
            } else if owner.ahap_base_url.is_some() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput,
                    "ahap_base_url belongs to opencode; configure the selected adapter through ahap_env").into());
            }
            for (key, value) in &owner.ahap_env {
                if key == "AGENT_HERDER_WORKLOAD_ISOLATION" && value != "off" {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,
                        "AGENT_HERDER_WORKLOAD_ISOLATION only accepts the exact value \"off\" (direct-child launch without the isolation wrapper)").into());
                }
                if !allowed_adapter_env(&owner.kind, key)
                    || value.contains('\0')
                    || value.len() > 8192
                {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,
                        format!("unsupported adapter environment key {key}; use the documented keys for owner.kind, without process loader or identity overrides")).into());
                }
            }
            if caps.browser {
                validate_browser_binding(&owner.ahap_env)?;
            }
        }
        _ => return Err(invalid().into()),
    }
    validate_existing_sessions(&owner)?;
    validate_codex_native_binding(&owner)?;
    if owner.codex_autopilot.as_ref().is_some_and(|pilot| {
        !caps.thread_binding || !pilot.valid() || !owner.ahap_env.contains_key("AHAP_CODEX_SOCKET")
    }) {
        return Err(invalid().into());
    }
    if owner.codex_recovery.as_ref().is_some_and(|recovery| {
        !caps.thread_binding
            || !recovery.valid()
            || (owner.ahap_script.is_some() && !owner.ahap_env.contains_key("AHAP_CODEX_BIN"))
            || (recovery.runner == RecoveryRunner::Service
                && (!owner.has_native_codex_binding()
                    || !owner
                        .ahap_env
                        .get("AHAP_CODEX_SOCKET")
                        .is_some_and(|socket| Path::new(socket).is_absolute())))
    }) {
        return Err(invalid().into());
    }
    if owner.opencode_recovery.as_ref().is_some_and(|recovery| {
        !caps.http_binding
            || owner.ahap_script.is_some()
            || owner.ahap_base_url.is_none()
            || !recovery.valid_for(&owner.kind)
    }) {
        return Err(invalid().into());
    }
    if owner.browser_recovery.as_ref().is_some_and(|recovery| {
        !caps.browser
            || owner.ahap_script.is_some()
            || !recovery.valid_for_browser()
    }) {
        return Err(invalid().into());
    }
    super::workspace::restore(&owner.instance, &owner.cwd);
    Ok(OpenedOwner::new(authority, owner, profile.database, profile.gate, profile.generation))
}
/// A protected profile grants only exact existing native identities in its
/// pinned account. No wildcard, native draft alias, or cross-provider import.
pub(super) fn validate_existing_sessions(owner: &OwnerProfile) -> io::Result<()> {
    if owner.existing_sessions.is_empty() {
        return Ok(());
    }
    if !adapter(&owner.kind).enroll || owner.existing_sessions.len() > 256 {
        return Err(invalid());
    }
    let scope = owner
        .ahap_env
        .get("AHAP_BROWSER_ACCOUNT_SCOPE")
        .or_else(|| owner.ahap_env.get("AHAP_USERIO_ACCOUNT_SCOPE"))
        .ok_or_else(invalid)?;
    let mut keys = std::collections::BTreeSet::new();
    let mut natives = std::collections::BTreeSet::new();
    for approval in &owner.existing_sessions {
        if !approval.valid()
            || &approval.account_scope != scope
            || !keys.insert(&approval.request_key)
            || !natives.insert(&approval.native_session_id)
        {
            return Err(invalid());
        }
    }
    Ok(())
}
fn open_profile(path: &Path) -> Result<(ScopedAuthority, Profile), Box<dyn std::error::Error>> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let uid = unsafe { geteuid() };
    let parent = path.parent().ok_or_else(invalid)?;
    let canonical_parent = parent.canonicalize()?;
    // Root-owned or current-user-owned ancestors must not be replaceable by
    // another user. Same-UID adversaries and concurrent chmod are out of scope.
    for ancestor in canonical_parent.ancestors() {
        let m = std::fs::symlink_metadata(ancestor)?;
        if !m.is_dir() || (m.uid() != uid && m.uid() != 0) || m.mode() & 0o022 != 0 {
            return Err(invalid().into());
        }
    }
    let dir = parent.metadata()?;
    if !path.is_absolute() || !dir.is_dir() || dir.uid() != uid || dir.mode() & 0o077 != 0 {
        return Err(invalid().into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != uid
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || meta.len() > 16384
    {
        return Err(invalid().into());
    }
    let mut json = String::new();
    (&mut file).take(16385).read_to_string(&mut json)?;
    if json.len() > 16384 {
        return Err(invalid().into());
    }
    let p: Profile = serde_json::from_str(&json)?;
    if p.database.parent() != Some(parent)
        || p.gate.parent() != Some(parent)
        || p.generation.is_empty()
        || p.generation.len() > 4096
        || p.generation.chars().any(char::is_control)
    {
        return Err(invalid().into());
    }
    let gm = std::fs::symlink_metadata(&p.gate)?;
    let _guard = acquire_pinned(&p.gate, gm.dev(), gm.ino())?;
    // O_NOFOLLOW | O_NONBLOCK prevents symlink and special-file blocking.
    let database = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&p.database)?;
    let dm = database.metadata()?;
    let database_parent = p.database.parent().ok_or_else(invalid)?.canonicalize()?;
    if database_parent != canonical_parent
        || !dm.is_file()
        || dm.uid() != uid
        || dm.nlink() != 1
        || dm.mode() & 0o077 != 0
    {
        return Err(invalid().into());
    }
    // Protected ancestors prevent other UIDs from swapping the pathname while
    // SQLite opens it. Pin the file descriptor and compare device/inode again
    // before and after the single read transaction; no same-UID claim is made.
    let db = rusqlite::Connection::open_with_flags(
        &p.database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let same = || -> io::Result<bool> {
        let pinned = database.metadata()?;
        let named = std::fs::symlink_metadata(&p.database)?;
        Ok(pinned.is_file()
            && named.is_file()
            && pinned.dev() == dm.dev()
            && pinned.ino() == dm.ino()
            && named.dev() == dm.dev()
            && named.ino() == dm.ino()
            && named.nlink() == 1
            && named.uid() == uid
            && named.mode() & 0o077 == 0)
    };
    if !same()? {
        return Err(invalid().into());
    }
    db.execute_batch("BEGIN")?;
    let opened_path: String = db.query_row(
        "SELECT file FROM pragma_database_list WHERE name='main'",
        [],
        |r| r.get(0),
    )?;
    let opened_metadata = std::fs::symlink_metadata(&opened_path)?;
    if opened_metadata.dev() != dm.dev() || opened_metadata.ino() != dm.ino() {
        return Err(invalid().into());
    }
    Writer::validate_scoped_schema(&db)?;
    let row: (String, i64, i64, i64, i64) = db.query_row("SELECT generation,gate_device,gate_inode,database_device,database_inode FROM humanstop_authority WHERE singleton=1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    if row
        != (
            p.generation.clone(),
            gm.dev().try_into()?,
            gm.ino().try_into()?,
            dm.dev().try_into()?,
            dm.ino().try_into()?,
        )
        || !same()?
    {
        return Err(invalid().into());
    }
    db.execute_batch("COMMIT")?;
    let mut authority =
        ScopedAuthority::new(p.database.clone(), p.gate.clone(), p.generation.clone())
            .map_err(|_| invalid())?;
    if let Some(owner) = &p.owner {
        authority = authority.with_caller_session(owner.caller_session.clone());
    }
    if let Some(owner) = &p.owner
        && ((adapter(&owner.kind).browser && owner.ahap_script.is_none())
            || (adapter(&owner.kind).thread_binding
                && owner.fresh_remote_codex_authority
                && owner.ahap_script.is_some()))
    {
        match std::env::var("AGENT_HERDER_MIGRATION_NEW_AUTHORITIES") {
            Ok(raw) => {
                let scopes: Vec<[String; 3]> = serde_json::from_str(&raw)?;
                if scopes.iter().any(|[node, instance, generation]| {
                    node == &owner.node
                        && instance == &owner.instance
                        && generation == &p.generation
                }) {
                    authority = authority.without_required_migration_epoch();
                }
            }
            Err(std::env::VarError::NotPresent) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok((authority, p))
}

/// Every configured key is one the selected harness documents.
pub(super) fn validate_adapter_env(owner: &OwnerProfile) -> io::Result<()> {
    for (key, value) in &owner.ahap_env {
        if !allowed_adapter_env(&owner.kind, key) || value.contains('\0') || value.len() > 8192 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput,
                format!("unsupported adapter environment key {key}; use the documented keys for owner.kind, without process loader or identity overrides")));
        }
    }
    Ok(())
}
