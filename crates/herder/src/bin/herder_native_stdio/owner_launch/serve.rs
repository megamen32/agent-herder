use super::*;

pub async fn serve(opened: OpenedOwner) -> Result<(), Box<dyn std::error::Error>> {
    if opened.adapter_offline_at_launch() || opened.owner.is_extra_harness() {
        return super::super::owner_multi::serve(vec![opened]).await;
    }
    if has_native_opencode_binding(&opened.owner) {
        return super::super::owner_native_opencode::serve(opened).await;
    }
    // Codex profiles may retain an AHAP field for older manifests, but their
    // exact native executable/profile binding is now consumed directly by the
    // Rust app-server adapter. Both forms of browser runner use the AHAP port.
    if !opened.owner.has_native_codex_binding() && opened.owner.has_ahap_runner() {
        return super::super::owner_opencode::serve(opened).await;
    }
    opened.authority.enable_wal()?;
    let registry = Arc::new(DependencyRegistry::new());
    let fallback = opened.clone();
    let harness = opened.owner.kind.clone();
    let instance = opened.owner.instance.clone();
    let binding = match build_with_registry(opened, registry.clone()) {
        Ok(binding) => binding,
        Err(error) => {
            let reason = error.to_string();
            herder::qlog!(
                "owner adapter startup unavailable harness={harness} instance={instance} cause={reason}"
            );
            super::super::owner_unavailable::build_with_reason(fallback, registry.clone(), reason)?
        }
    };
    registry.configure(vec![binding.source.clone()])?;
    automation_driver::start(vec![binding.driver_owner()])?;
    super::super::owner_multi::serve_bindings(vec![binding]).await
}

/// Run the protected native owner under an OS supervisor without an MCP transport.
pub async fn run_recovery(opened: OpenedOwner) -> Result<(), Box<dyn std::error::Error>> {
    use tokio::signal::unix::{SignalKind, signal};

    let owner = &opened.owner;
    if owner
        .codex_recovery
        .as_ref()
        .is_none_or(|profile| profile.runner != RecoveryRunner::Service)
    {
        return Err("Codex recovery service requires codex_recovery.runner=service".into());
    }
    let code_home = Path::new(&owner.ahap_env["CODEX_HOME"]).canonicalize()?;
    let directory = code_home.metadata()?;
    if !directory.is_dir()
        || directory.uid() != unsafe { libc::geteuid() }
        || directory.mode() & 0o077 != 0
    {
        return Err("Codex recovery service requires a private Codex home".into());
    }
    let lock = code_home.join(".agent-herder-codex-recovery.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&lock)?;
    let metadata = file.metadata()?;
    let _owner =
        herder::application::target_gate::acquire_pinned(&lock, metadata.dev(), metadata.ino())
            .map_err(|error| {
                if error.kind() == io::ErrorKind::WouldBlock {
                    io::Error::new(error.kind(), "Codex recovery service is already running")
                } else {
                    error
                }
            })?;
    drop(file);

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let binding = build(opened, RecoveryRunner::Service)?;
    let recovery = binding
        .session_recovery
        .as_ref()
        .ok_or("Codex recovery is not configured")?;
    let owner =
        automation_driver::AutomationOwner::new(binding.identity.clone(), vec![recovery.clone()]);
    let shutdown = async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    };
    automation_driver::start_until_shutdown(vec![owner], shutdown)?.await?;
    drop(binding);
    Ok(())
}
