//! Initialize explicit existing exec policy, or the authenticated owner default.
use super::{
    owner_launch::{private_config_file, trusted_config_ancestor},
    owner_policy::OwnerPolicy,
};
use herder::application::scoped_stop::ScopedAuthority;
use herder::{
    application::process_bindings::ProcessRuntimeConfig,
    auth::identity::ConnectionIdentity,
    process::ExecutionStore,
    workflows::{
        native_exec::NativeExec,
        native_policy::{NativeExecConfig, NativeExecPolicy},
    },
};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
};

/// Open native exec for an owner that stays available. Errors stop this
/// owner's normal build so the caller falls back to the offline owner.
pub(super) fn open(
    selection: (Option<NativeExecConfig>, Option<&Path>),
    runtime: Option<&ProcessRuntimeConfig>,
    owner: &Arc<OwnerPolicy>,
    authority: &Arc<ScopedAuthority>,
    identity: &ConnectionIdentity,
) -> io::Result<Option<Arc<NativeExec>>> {
    open_strict(selection, runtime, owner, authority, identity)
}

/// The offline owner is the last fallback: when native exec cannot open (for
/// example the owner's workspace directory was deleted) it runs without
/// workflows instead of stopping every owner in the process (fail open).
/// Without native exec it opens no workflow engine, so no accepted exec step
/// is answered while the executor is missing.
pub(super) fn open_or_degrade(
    selection: (Option<NativeExecConfig>, Option<&Path>),
    runtime: Option<&ProcessRuntimeConfig>,
    owner: &Arc<OwnerPolicy>,
    authority: &Arc<ScopedAuthority>,
    identity: &ConnectionIdentity,
) -> Option<Arc<NativeExec>> {
    let (native, warning) = degrade(
        &owner.instance.instance_id,
        open_strict(selection, runtime, owner, authority, identity),
    );
    if let Some(warning) = warning {
        herder::qlog!("{warning}");
    }
    native
}

/// Pure decision: an exec failure removes the capability and yields a warning.
pub(super) fn degrade<T>(
    instance: &str,
    opened: io::Result<Option<T>>,
) -> (Option<T>, Option<String>) {
    match opened {
        Ok(native) => (native, None),
        Err(error) => (
            None,
            Some(format!(
                "owner native exec unavailable instance={instance} cause={error}"
            )),
        ),
    }
}

fn open_strict(
    selection: (Option<NativeExecConfig>, Option<&Path>),
    runtime: Option<&ProcessRuntimeConfig>,
    owner: &Arc<OwnerPolicy>,
    authority: &Arc<ScopedAuthority>,
    identity: &ConnectionIdentity,
) -> io::Result<Option<Arc<NativeExec>>> {
    match selection {
        (Some(config), _) => open_configured(Some(config), runtime, owner, authority, identity),
        (None, Some(cwd)) => open_default(cwd, owner, authority, identity),
        (None, None) => Ok(None),
    }
}

fn open_default(
    cwd: &Path,
    owner: &OwnerPolicy,
    authority: &Arc<ScopedAuthority>,
    identity: &ConnectionIdentity,
) -> io::Result<Option<Arc<NativeExec>>> {
    if !cfg!(target_os = "linux") || unsafe { libc::geteuid() == 0 || libc::getegid() == 0 } {
        return Ok(None);
    }
    let parent = owner
        .db
        .parent()
        .ok_or_else(|| io::Error::other("missing authority directory"))?;
    let node_key = Sha256::digest(owner.instance.node.0.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let root = parent.join(format!("native-exec-{node_key}"));
    let policy = NativeExecPolicy::service_account(
        cwd,
        &owner.principal.0,
        &owner.instance.node.0,
        &owner.instance.instance_id,
        &owner.generation,
        &root,
    )
    .map_err(io::Error::other)?;
    let authority = Arc::clone(authority);
    let policy = policy.with_authority_check(Arc::new(move || authority.read_snapshot().is_ok()));
    let store = ExecutionStore::open(&root, &owner.instance.node.0)?;
    Ok(Some(Arc::new(NativeExec::new_service_worker(
        store,
        policy,
        identity.clone(),
        owner.instance.instance_id.clone(),
    ))))
}

/// Native authorization comes from the same protected owner and runtime config
/// used by process automations. A workflow cannot choose a separate process pool.
fn open_configured(
    config: Option<herder::workflows::native_policy::NativeExecConfig>,
    runtime: Option<&herder::application::process_bindings::ProcessRuntimeConfig>,
    owner: &Arc<OwnerPolicy>,
    authority: &Arc<ScopedAuthority>,
    identity: &ConnectionIdentity,
) -> io::Result<Option<Arc<herder::workflows::native_exec::NativeExec>>> {
    let Some(config) = config.filter(|c| c.enabled) else {
        return Ok(None);
    };
    let runtime = runtime.ok_or_else(|| {
        io::Error::other("exec_not_authorized: shared process runtime is not configured")
    })?;
    herder::process::isolation::trusted_executable(&runtime.worker).map_err(|_| {
        io::Error::other(
            "exec_not_authorized: process worker is not a trusted unprivileged executable",
        )
    })?;
    let path = std::env::var_os("HERDER_PROCESS_CONFIG")
        .map(std::path::PathBuf::from)
        .ok_or_else(|| {
            io::Error::other("exec_not_authorized: missing trusted process configuration")
        })?;
    // The existing loader supplies the shared config. Native execution additionally
    // requires its file and ancestors to satisfy the protected-profile boundary.
    if path.canonicalize()? != path {
        return Err(io::Error::other(
            "exec_not_authorized: process config is not canonical",
        ));
    }
    let uid = unsafe { libc::geteuid() };
    for (index, ancestor) in path.ancestors().enumerate() {
        let m = fs::symlink_metadata(ancestor)?;
        if !trusted_config_ancestor(m.uid(), m.mode(), m.is_dir(), index, uid) {
            return Err(io::Error::other(
                "exec_not_authorized: untrusted process configuration path",
            ));
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)?;
    let metadata = file.metadata()?;
    if !private_config_file(
        metadata.is_file(),
        metadata.nlink(),
        metadata.mode(),
        metadata.len(),
    ) {
        return Err(io::Error::other(
            "exec_not_authorized: process configuration must be a private regular file",
        ));
    }
    let parsed: herder::application::process_bindings::ProcessRuntimeConfig =
        serde_json::from_reader(file).map_err(io::Error::other)?;
    if serde_json::to_value(&parsed).map_err(io::Error::other)?
        != serde_json::to_value(runtime).map_err(io::Error::other)?
    {
        return Err(io::Error::other(
            "exec_not_authorized: process configuration changed during admission",
        ));
    }
    let private = vec![
        owner
            .db
            .parent()
            .ok_or_else(|| io::Error::other("missing authority directory"))?
            .to_path_buf(),
        path,
    ];
    let authority = Arc::clone(authority);
    let policy = herder::workflows::native_policy::NativeExecPolicy::new(
        config,
        &owner.principal.0,
        &owner.instance.node.0,
        &owner.instance.instance_id,
        &owner.generation,
        runtime,
        private,
    )
    .map_err(io::Error::other)?
    .with_authority_check(Arc::new(move || authority.read_snapshot().is_ok()));
    let store = herder::process::ExecutionStore::open(&runtime.execution_root, &runtime.node_ref)?;
    Ok(Some(Arc::new(
        herder::workflows::native_exec::NativeExec::new(
            store,
            runtime.worker.clone(),
            policy,
            identity.clone(),
            owner.instance.instance_id.clone(),
        ),
    )))
}

#[cfg(test)]
mod degrade_tests {
    use super::degrade;
    use std::io;

    #[test]
    fn exec_failure_removes_capability_with_warning() {
        let (native, warning) = degrade::<u8>(
            "opencode-1",
            Err(io::Error::other("exec_invalid_cwd: gone")),
        );
        assert_eq!(native, None);
        assert_eq!(
            warning.as_deref(),
            Some("owner native exec unavailable instance=opencode-1 cause=exec_invalid_cwd: gone")
        );
    }

    #[test]
    fn opened_or_absent_exec_passes_through_silently() {
        assert_eq!(degrade("a", Ok(Some(7u8))), (Some(7), None));
        assert_eq!(degrade::<u8>("a", Ok(None)), (None, None));
    }
}
