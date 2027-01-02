use super::{
    adapter,
    bindings::{
        allowed_adapter_env, validate_browser_binding, validate_codex_native_binding,
        validate_native_browser,
    },
    browser_backend, launch_decide,
    trust::{ExecutableError, invalid, trusted_executable},
    types::OwnerProfile,
    AdapterStartup, OpenedOwner, Reader, THREAD_OWNER,
};
use herder::{
    application::{
        scoped_stop::{session_recovery::RecoveryRunner, ScopedAuthority},
        target_gate::acquire_pinned_soon,
    },
    store::Writer,
};
use serde::Deserialize;
#[cfg(target_os = "linux")]
use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};
use std::{
    io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    database: PathBuf,
    gate: PathBuf,
    generation: String,
    #[serde(default)]
    owner: Option<OwnerProfile>,
    #[serde(default)]
    local_cabinet: bool,
}

/// The profile is a local protected file, not MCP arguments or request metadata.
/// Its authority remains subject to the normal generation and hold rechecks.
pub fn open(path: &Path) -> Result<ScopedAuthority, Box<dyn std::error::Error>> {
    Ok(open_profile(path)?.0)
}

/// Explicit opt-in only; an ordinary scoped profile never establishes caller identity.
pub fn open_owner(path: &Path) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    open_bound_owner(path, true, true)
}

pub fn open_http_owner(path: &Path) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    open_bound_owner(path, false, true)
}
/// The same checked owner profile without the startup workspace repair.
pub fn open_read_owner(path: &Path) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    open_bound_owner(path, false, false)
}
fn open_bound_owner(
    path: &Path,
    stdio: bool,
    restore_workspace: bool,
) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    let (authority, profile, raw) = open_profile(path)?;
    let mut owner = profile.owner.ok_or_else(invalid)?;
    let raw_limit = std::env::var("HERDER_OWNER_REQUEST_LIMIT").ok();
    owner.request_limit = launch_decide::request_limit(
        raw_limit.as_deref(),
        owner.request_limit,
        herder::mcp::transport::MAX_OWNER_REQUEST_LIMIT,
    );
    // Local Codex supplies this process-scoped identity to its stdio children.
    // A shared server uses an explicit trusted profile instead.
    let codex_thread_id =
        if launch_decide::should_read_codex_thread_id(stdio, owner.caller_session.is_some()) {
            std::env::var("CODEX_THREAD_ID").ok()
        } else {
            None
        };
    if let Some(id) = launch_decide::codex_thread_id(
        stdio,
        owner.caller_session.is_some(),
        codex_thread_id.as_deref(),
    ) {
        owner.caller_session = Some(herder::mcp::catalog::DeliveryPeer {
            host_id: owner.node.clone(),
            harness: THREAD_OWNER.into(),
            native_session_id: id.to_owned(),
        });
    }
    if !launch_decide::callback_prefix_valid(owner.callback_message_prefix.as_deref()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "callback_message_prefix accepts at most 64 characters without control characters",
        )
        .into());
    }
    if !launch_decide::owner_identity_valid(
        browser_backend::matches_binding(&owner),
        &owner.principal,
        &owner.node,
        &owner.instance,
        owner.executable.is_absolute(),
        owner.code_home.is_absolute(),
        owner.cwd.is_absolute(),
    ) {
        return Err(invalid().into());
    }
    let caps = adapter(&owner.kind);
    let mode = launch_decide::launch_mode(
        caps.reader,
        caps.thread_binding,
        caps.browser,
        caps.http_binding,
        caps.lease_writer.is_some(),
        caps.native_runner,
        caps.native_queue,
        caps.web_inventory,
        owner.ahap_script.is_some(),
        owner.ahap_base_url.is_some(),
        owner.ahap_env.is_empty(),
    );
    // A personal cabinet can retain its protected authority without a binding.
    // Configured bindings still pass the same validation, and an untrusted
    // executable is never launched.
    let mut adapter_startup = if profile.local_cabinet
        && owner.ahap_env.is_empty()
        && owner.ahap_script.is_none()
        && owner.ahap_base_url.is_none()
        && owner.adapter_backend.is_none()
    {
        let executable = owner.executable.metadata().ok();
        Some(launch_decide::local_adapter(
            mode,
            owner.executable == Path::new("/bin/false"),
            executable.is_some_and(|file| file.is_file() && file.mode() & 0o111 != 0),
            trusted_executable(&owner.executable).is_ok(),
            caps.runner_paths.is_empty(),
        ))
    } else {
        None
    };
    if matches!(adapter_startup, None | Some(AdapterStartup::Ready)) {
        for result in [
            validate_launch_binding(&owner, mode),
            validate_codex_native_binding(&owner).map_err(Into::into),
        ] {
            if let Err(error) = result {
                let io = error.downcast_ref::<io::Error>();
                let missing = io.is_some_and(|error| error.kind() == io::ErrorKind::NotFound);
                let executable = io
                    .and_then(io::Error::get_ref)
                    .is_some_and(|cause| cause.is::<ExecutableError>());
                // HTTP can keep the verified owner visible without launching its adapter.
                // Stdio and read-only callers keep their previous trust behaviour.
                if !stdio && restore_workspace && executable {
                    adapter_startup = Some(if missing {
                        AdapterStartup::ExecutableMissing
                    } else {
                        AdapterStartup::ExecutableRefused
                    });
                } else if missing {
                    if matches!(adapter_startup, None | Some(AdapterStartup::Ready)) {
                        adapter_startup = Some(AdapterStartup::NotInstalled);
                    }
                } else {
                    return Err(error);
                }
            }
        }
    }
    validate_existing_sessions(&owner)?;
    let autopilot_present = owner.codex_autopilot.is_some();
    let autopilot_valid = owner
        .codex_autopilot
        .as_ref()
        .is_none_or(|pilot| pilot.valid());
    if !launch_decide::codex_autopilot_valid(
        autopilot_present,
        caps.thread_binding,
        autopilot_valid,
        owner.ahap_env.contains_key("AHAP_CODEX_SOCKET"),
    ) {
        return Err(invalid().into());
    }
    let codex_recovery_present = owner.codex_recovery.is_some();
    let codex_recovery_valid = owner
        .codex_recovery
        .as_ref()
        .is_none_or(|recovery| recovery.valid());
    let service_runner = owner
        .codex_recovery
        .as_ref()
        .is_some_and(|recovery| recovery.runner == RecoveryRunner::Service);
    if !launch_decide::codex_recovery_valid(
        codex_recovery_present,
        caps.thread_binding,
        codex_recovery_valid,
        owner.ahap_script.is_some(),
        owner.ahap_env.contains_key("AHAP_CODEX_BIN"),
        service_runner,
        owner.has_native_codex_binding(),
        owner
            .ahap_env
            .get("AHAP_CODEX_SOCKET")
            .is_some_and(|socket| Path::new(socket).is_absolute()),
    ) {
        return Err(invalid().into());
    }
    let opencode_recovery_present = owner.opencode_recovery.is_some();
    let opencode_recovery_valid = owner
        .opencode_recovery
        .as_ref()
        .is_none_or(|recovery| recovery.valid_for(&owner.kind));
    if !launch_decide::opencode_recovery_valid(
        opencode_recovery_present,
        caps.http_binding,
        owner.ahap_script.is_some(),
        owner.ahap_base_url.is_some(),
        opencode_recovery_valid,
    ) {
        return Err(invalid().into());
    }
    let browser_recovery_present = owner.browser_recovery.is_some();
    let browser_recovery_valid = owner
        .browser_recovery
        .as_ref()
        .is_none_or(|recovery| recovery.valid_for_browser());
    if !launch_decide::browser_recovery_valid(
        browser_recovery_present,
        caps.browser,
        owner.ahap_script.is_some(),
        browser_recovery_valid,
    ) {
        return Err(invalid().into());
    }
    if restore_workspace {
        super::workspace::restore(&owner.instance, &owner.cwd);
    }
    let fingerprint = super::fingerprint::fingerprint(&raw).ok();
    let mut opened = OpenedOwner::new(
        authority,
        owner,
        profile.database,
        profile.gate,
        profile.generation,
    )
    .with_fingerprint(fingerprint);
    opened.adapter_startup = adapter_startup;
    opened.local_cabinet = profile.local_cabinet;
    opened.legacy_workflow_owner |= opened.local_cabinet;
    opened.profile_path = Some(path.to_path_buf());
    Ok(opened)
}
fn validate_launch_binding(
    owner: &OwnerProfile,
    mode: launch_decide::LaunchMode,
) -> Result<(), Box<dyn std::error::Error>> {
    let caps = adapter(&owner.kind);
    match mode {
        launch_decide::LaunchMode::Reader => {
            if !launch_decide::reader_profile_valid(
                caps.reader,
                owner.ahap_base_url.is_some(),
                owner.ahap_script.is_some(),
                &owner.ahap_env,
            ) {
                return Err(invalid().into());
            }
            if launch_decide::reader_requires_trusted_executable(caps.reader) {
                trusted_executable(&owner.executable)?;
            }
            if let Some(script) = &owner.ahap_script {
                trusted_executable(script)?;
            }
        }
        launch_decide::LaunchMode::ThreadNative => {}
        launch_decide::LaunchMode::BrowserNative => validate_native_browser(&owner)?,
        launch_decide::LaunchMode::HttpNative => {
            trusted_executable(&owner.executable)?;
            let raw = owner.ahap_base_url.as_deref().ok_or_else(invalid)?;
            let url = reqwest::Url::parse(raw)?;
            if !launch_decide::http_url_valid(&url) {
                return Err(invalid().into());
            }
            if let Some(launch_decide::EnvIssue::Unsupported(key)) =
                launch_decide::adapter_env_issue(&owner.kind, &owner.ahap_env, allowed_adapter_env)
            {
                return Err(io::Error::new(io::ErrorKind::InvalidInput,
                    format!("unsupported adapter environment key {key}; use the documented keys for owner.kind, without process loader or identity overrides")).into());
            }
        }
        launch_decide::LaunchMode::LeaseNative | launch_decide::LaunchMode::NativeRunner => {
            trusted_executable(&owner.executable)?;
            validate_adapter_env(&owner)?;
        }
        launch_decide::LaunchMode::Scripted => {
            trusted_executable(&owner.executable)?;
            if !launch_decide::script_path_valid(
                owner.ahap_script.is_some(),
                owner
                    .ahap_script
                    .as_ref()
                    .is_some_and(|path| path.is_absolute()),
            ) {
                return Err(invalid().into());
            }
            trusted_executable(owner.ahap_script.as_ref().ok_or_else(invalid)?)?;
            if !launch_decide::scripted_url_binding_valid(
                caps.http_binding,
                owner.ahap_base_url.is_some(),
            ) {
                if !caps.http_binding && owner.ahap_base_url.is_some() {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,
                        "ahap_base_url belongs to opencode; configure the selected adapter through ahap_env").into());
                }
                return Err(invalid().into());
            }
            if caps.http_binding {
                let raw = owner.ahap_base_url.as_deref().ok_or_else(invalid)?;
                let url = reqwest::Url::parse(raw)?;
                if !launch_decide::http_url_valid(&url) {
                    return Err(invalid().into());
                }
            }
            match launch_decide::scripted_env_issue(
                &owner.kind,
                &owner.ahap_env,
                allowed_adapter_env,
            ) {
                Some(launch_decide::EnvIssue::WorkloadIsolation) => {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,
                        "AGENT_HERDER_WORKLOAD_ISOLATION only accepts the exact value \"off\" (direct-child launch without the isolation wrapper)").into());
                }
                Some(launch_decide::EnvIssue::Unsupported(key)) => {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,
                        format!("unsupported adapter environment key {key}; use the documented keys for owner.kind, without process loader or identity overrides")).into());
                }
                None => {}
            }
            if caps.browser {
                validate_browser_binding(&owner.ahap_env)?;
            }
        }
        launch_decide::LaunchMode::Reject => return Err(invalid().into()),
    }
    Ok(())
}
/// A protected profile grants only exact existing native identities in its
/// pinned account. No wildcard, native draft alias, or cross-provider import.
pub(super) fn validate_existing_sessions(owner: &OwnerProfile) -> io::Result<()> {
    if launch_decide::existing_sessions_valid(
        adapter(&owner.kind).enroll,
        &owner.existing_sessions,
        owner
            .ahap_env
            .get("AHAP_BROWSER_ACCOUNT_SCOPE")
            .map(String::as_str),
        owner
            .ahap_env
            .get("AHAP_USERIO_ACCOUNT_SCOPE")
            .map(String::as_str),
    ) {
        Ok(())
    } else {
        Err(invalid())
    }
}
fn open_profile(
    path: &Path,
) -> Result<(ScopedAuthority, Profile, String), Box<dyn std::error::Error>> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let uid = unsafe { geteuid() };
    let parent = path.parent().ok_or_else(invalid)?;
    let canonical_parent = super::protected_read::protected_parent(path)?;
    let json = super::protected_read::read_protected(path, 16384)?;
    let p: Profile = serde_json::from_str(&json)?;
    if !launch_decide::profile_shape_valid(parent, &p.database, &p.gate, &p.generation) {
        return Err(invalid().into());
    }
    let gm = std::fs::symlink_metadata(&p.gate)?;
    let _guard = acquire_pinned_soon(&p.gate, gm.dev(), gm.ino())?;
    // Closing a normal descriptor here drops *all* this process's POSIX
    // locks for the inode, including those held by its live SQLite pool.
    // Linux O_PATH pins the inode without participating in record locking.
    #[cfg(target_os = "linux")]
    let database = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
        .open(&p.database)?;
    #[cfg(target_os = "linux")]
    let metadata = || database.metadata();
    #[cfg(not(target_os = "linux"))]
    let metadata = || std::fs::symlink_metadata(&p.database);
    let dm = metadata()?;
    let database_parent = p.database.parent().ok_or_else(invalid)?.canonicalize()?;
    if !launch_decide::database_metadata_valid(
        &canonical_parent,
        &database_parent,
        dm.is_file(),
        dm.uid(),
        uid,
        dm.nlink(),
        dm.mode(),
    ) {
        return Err(invalid().into());
    }
    // Protected ancestors prevent other UIDs from swapping the pathname while
    // SQLite opens it. Compare device/inode again before and after the single
    // read transaction; no same-UID replacement protection is claimed here.
    // Even a read-only SQLite opener can create WAL/SHM in a writable
    // directory. Keep it away from a detached generation pending rescue.
    herder::store::authority::check_named_files(&p.database)?;
    let db = rusqlite::Connection::open_with_flags(
        &p.database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let same = || -> io::Result<bool> {
        let pinned = metadata()?;
        let named = std::fs::symlink_metadata(&p.database)?;
        Ok(launch_decide::database_identity_valid(
            pinned.is_file(),
            named.is_file(),
            pinned.dev(),
            pinned.ino(),
            named.dev(),
            named.ino(),
            dm.dev(),
            dm.ino(),
            named.nlink(),
            named.uid(),
            uid,
            named.mode(),
        ))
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
    if !launch_decide::opened_database_identity_matches(
        opened_metadata.dev(),
        opened_metadata.ino(),
        dm.dev(),
        dm.ino(),
    ) {
        return Err(invalid().into());
    }
    Writer::validate_scoped_schema(&db)?;
    let row: (String, i64, i64, i64, i64) = db.query_row("SELECT generation,gate_device,gate_inode,database_device,database_inode FROM humanstop_authority WHERE singleton=1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    if !launch_decide::authority_row_matches(
        &row,
        &p.generation,
        gm.dev().try_into()?,
        gm.ino().try_into()?,
        dm.dev().try_into()?,
        dm.ino().try_into()?,
    ) || !same()?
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
        && launch_decide::migration_exemption_applies(
            adapter(&owner.kind).browser,
            adapter(&owner.kind).thread_binding,
            owner.fresh_remote_codex_authority,
            owner.ahap_script.is_some(),
        )
    {
        match std::env::var("AGENT_HERDER_MIGRATION_NEW_AUTHORITIES") {
            Ok(raw) => {
                let scopes: Vec<[String; 3]> = serde_json::from_str(&raw)?;
                if launch_decide::migration_scope_matches(
                    &scopes,
                    &owner.node,
                    &owner.instance,
                    &p.generation,
                ) {
                    authority = authority.without_required_migration_epoch();
                }
            }
            Err(std::env::VarError::NotPresent) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok((authority, p, json))
}

/// Every configured key is one the selected harness documents.
pub(super) fn validate_adapter_env(owner: &OwnerProfile) -> io::Result<()> {
    let runner_paths = herder::adapters::profiles::profile(&owner.kind).runner_paths;
    if let Some(key) = launch_decide::missing_runner_path(runner_paths, &owner.ahap_env) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected absolute {key}"),
        ));
    }
    if let Some(launch_decide::EnvIssue::Unsupported(key)) =
        launch_decide::adapter_env_issue(&owner.kind, &owner.ahap_env, allowed_adapter_env)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,
            format!("unsupported adapter environment key {key}; use the documented keys for owner.kind, without process loader or identity overrides")));
    }
    Ok(())
}
