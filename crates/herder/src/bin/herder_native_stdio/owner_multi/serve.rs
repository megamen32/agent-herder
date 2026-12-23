use super::*;

pub(super) async fn build_bindings(
    mut profiles: Vec<OpenedOwner>,
) -> Result<Vec<BoundOwner>, Box<dyn std::error::Error>> {
    let principal = &profiles
        .first()
        .ok_or("owner profiles required")?
        .owner
        .principal;
    let mut instances = HashSet::new();
    // Validate the complete set before starting any adapter.
    for profile in &profiles {
        let native_binding = profile.owner.is_extra_harness()
            || profile.owner.has_native_codex_binding()
            || owner_launch::has_native_opencode_binding(&profile.owner);
        if &profile.owner.principal != principal
            || (!native_binding && !profile.owner.has_ahap_runner())
            || !instances.insert(profile.owner.instance.clone())
        {
            return Err(
                "multi-owner requires one principal and distinct AHAP instance refs".into(),
            );
        }
    }
    // Match the legacy store's first Codex owner when profiles share a database.
    let mut codex: Vec<_> = profiles
        .iter_mut()
        .filter(|profile| profile.legacy_workflow_owner)
        .collect();
    codex.sort_by(|a, b| a.owner.instance.cmp(&b.owner.instance));
    let mut databases = HashSet::new();
    for profile in codex {
        profile.legacy_workflow_owner = databases.insert(profile.database.clone());
    }
    let registry =
        Arc::new(herder::application::scoped_stop::wait_automation::DependencyRegistry::new());
    // Read before the profiles move into their owners.
    let message_prefix = profiles
        .iter()
        .find_map(|profile| profile.owner.callback_message_prefix.clone());
    let list_config: std::collections::HashMap<_, _> = profiles
        .iter()
        .filter_map(|p| {
            p.owner
                .session_list_node_slots
                .clone()
                .map(|v| (canonical_host_id(&p.owner.node).to_owned(), v))
        })
        .collect();
    // Independent owner handshakes share wall-clock startup time. Keep the
    // MCP runtime free to drive async native owners while AHAP waits on pipes.
    let runtime = tokio::runtime::Handle::current();
    let pending = profiles
        .into_iter()
        .map(|profile| {
            let registry = registry.clone();
            let runtime = runtime.clone();
            tokio::task::spawn_blocking(move || {
                let fallback = profile.clone();
                let harness = profile.owner.kind.clone();
                let instance = profile.owner.instance.clone();
                let result = if profile.owner.is_extra_harness() {
                    super::super::owner_unavailable::build(profile, registry.clone())
                } else if profile.owner.has_native_codex_binding() {
                    owner_launch::build_with_registry(profile, registry.clone())
                } else if owner_launch::has_native_opencode_binding(&profile.owner) {
                    runtime.block_on(owner_native_opencode::build(profile, registry.clone()))
                } else {
                    owner_opencode::build_with_registry(profile, registry.clone())
                }
                .map_err(|error| error.to_string());
                match result {
                    Ok(binding) => Ok(binding),
                    Err(error) => {
                        let reason = error.to_string();
                        herder::qlog!(
                            "owner adapter startup unavailable harness={} instance={} cause={reason}",
                            harness, instance
                        );
                        super::super::owner_unavailable::build_with_reason(
                            fallback,
                            registry,
                            reason,
                        )
                        .map_err(|error| error.to_string())
                    }
                }
            })
        })
        .collect::<Vec<_>>();
    // Join every startup before propagating a static configuration failure.
    let results = futures_util::future::join_all(pending).await;
    let mut bindings = Vec::with_capacity(results.len());
    let (mut nodes, mut node_lists) = (
        std::collections::HashMap::new(),
        std::collections::HashMap::new(),
    );
    for result in results {
        let mut binding = result??;
        let slots = nodes
            .entry(canonical_host_id(&binding.instance.node.0).to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(8)));
        binding.server.set_node_slots(slots.clone());
        let list_slots = node_lists
            .entry(canonical_host_id(&binding.instance.node.0).to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(herder::application::scoped_stop::mcp_task_server::node_list_slots::configured_node_list_slots(list_config.get(canonical_host_id(&binding.instance.node.0))))));
        binding.server.set_node_list_slots(list_slots.clone());
        bindings.push(binding);
    }
    registry.configure(bindings.iter().map(|b| b.source.clone()).collect())?;
    crate::local_owner::configure_callback_delivery(&bindings, message_prefix);
    herder::application::scoped_stop::automation_driver::start(
        bindings.iter().map(BoundOwner::driver_owner).collect(),
    )?;
    Ok(bindings)
}

pub async fn build_http(
    profiles: Vec<OpenedOwner>,
) -> Result<
    (
        Arc<impl ServerHandler>,
        Arc<ScopedTaskServer>,
        Vec<(String, String, String, ScopedTaskServer)>,
    ),
    Box<dyn std::error::Error>,
> {
    let bindings = Arc::new(build_bindings(profiles).await?);
    let primary = bindings
        .iter()
        .find(|binding| binding.adapter_available)
        .unwrap_or(&bindings[0])
        .server
        .clone();
    let readers = bindings
        .iter()
        .map(|b| {
            (
                b.instance.node.0.clone(),
                b.instance.instance_id.clone(),
                b.harness.clone(),
                b.server.clone(),
            )
        })
        .collect();
    super::super::outboxes::start(Arc::downgrade(&bindings));
    super::super::owner_callbacks::start(Arc::downgrade(&bindings));
    FleetPort::attach(&bindings);
    Ok((
        Arc::new(MultiOwner { bindings }),
        Arc::new(primary),
        readers,
    ))
}

pub async fn serve(profiles: Vec<OpenedOwner>) -> Result<(), Box<dyn std::error::Error>> {
    let bindings = build_bindings(profiles).await?;
    serve_bindings(bindings).await
}
pub(in super::super) async fn serve_bindings(
    bindings: Vec<BoundOwner>,
) -> Result<(), Box<dyn std::error::Error>> {
    let bindings = Arc::new(bindings);
    super::super::owner_callbacks::start(Arc::downgrade(&bindings));
    FleetPort::attach(&bindings);
    if let Some(address) = std::env::var_os("AGENT_HERDER_WORKFLOW_HOOK_ADDR") {
        let address = address.to_string_lossy().into_owned();
        let secret = std::env::var_os("AGENT_HERDER_GITHUB_WEBHOOK_SECRET_FILE")
            .map(std::path::PathBuf::from)
            .ok_or("AGENT_HERDER_GITHUB_WEBHOOK_SECRET_FILE is required with workflow hooks")?;
        let server = bindings
            .iter()
            .find(|binding| binding.adapter_available)
            .unwrap_or(&bindings[0])
            .server
            .clone();
        super::super::owner_launch::start_workflow_hook_server(&address, secret, server).await?;
    }
    MultiOwner { bindings }
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}
