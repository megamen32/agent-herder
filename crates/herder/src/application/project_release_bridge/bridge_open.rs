use super::*;

impl Bridge {
    pub fn open(config_path: &Path) -> Result<Self> {
        let executable = std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .map_err(|_| config_error())?;
        Self::open_registered(config_path, &executable)
    }
    // Shared validation for the explicit, separately authenticated reconciler.
    // The ordinary bridge always supplies its actual executable above.
    pub(crate) fn open_registered(config_path: &Path, executable: &Path) -> Result<Self> {
        let path = canonical_path(config_path).map_err(|_| config_error())?;
        let config: BridgeConfig = read_private(&path, true).map_err(|_| config_error())?;
        if !matches!(config.version, 1 | 2)
            || config.seal_id.is_empty()
            || config.seal_id.len() > 256
            || config.principal_ref.is_empty()
            || config.mappings.is_empty()
            || config.mappings.len() > 4096
        {
            return Err(config_error());
        }
        let process_path = canonical_path(&config.process_config).map_err(|_| config_error())?;
        let runtime: ProcessRuntimeConfig =
            read_private(&process_path, true).map_err(|_| config_error())?;
        runtime.validate().map_err(|_| config_error())?;
        if !runtime.authorizes_principal(&PrincipalId(config.principal_ref.clone())) {
            return Err(BridgeError("permission_denied"));
        }
        canonical_directory(&runtime.resources.root).map_err(|_| config_error())?;
        let ledger_path = canonical_path(&config.ledger).map_err(|_| config_error())?;
        let raw: Value = read_private(&ledger_path, true).map_err(|e| {
            if e.kind() == io::ErrorKind::PermissionDenied {
                config_error()
            } else {
                unavailable(e)
            }
        })?;
        if contains_lease(&raw) {
            return Err(config_error());
        }
        let ledger: SealedLedger = serde_json::from_value(raw).map_err(|_| config_error())?;
        if ledger.version != 2
            || ledger.canonical.version != 1
            || ledger.canonical.config != path
            || ledger.canonical.bridge.as_path() != executable
            || ledger.canonical.seal_id != config.seal_id
            || ledger.projects.values().any(|value| !value.is_object())
        {
            return Err(config_error());
        }
        canonical_path(&ledger.canonical.bridge).map_err(|_| config_error())?;
        let binary_meta = fs::metadata(executable).map_err(|_| config_error())?;
        if !binary_meta.is_file()
            || binary_meta.uid() != unsafe { libc::geteuid() }
            || binary_meta.mode() & 0o022 != 0
        {
            return Err(config_error());
        }
        let mut routes = HashSet::new();
        let mut defaults = HashSet::new();
        let mut resources: HashMap<ResourceRef, (u64, Option<DeploymentTarget>)> = HashMap::new();
        let mut units: HashMap<String, (ResourceRef, DeploymentTarget)> = HashMap::new();
        for mapping in &config.mappings {
            project_identity(&mapping.project, false).map_err(|_| config_error())?;
            // V1 has exactly one entry per project and must reject V2 metadata
            // even if someone changes only the version number.
            let route_target = if config.version == 1 {
                if mapping.default_for_project.is_some() {
                    return Err(config_error());
                }
                None
            } else {
                mapping.deployment_target.as_ref()
            };
            if mapping.revision == 0
                || mapping.previous_fence >= MAX_FENCE
                || !routes.insert((&mapping.project, route_target))
                || (mapping.default_for_project == Some(true) && !defaults.insert(&mapping.project))
            {
                return Err(config_error());
            }
            if let Some(target) = &mapping.deployment_target {
                validate_target(target, true).map_err(|_| config_error())?;
                // A systemd unit is the local effect identity even when a
                // different fleet directory or project alias names it.
                let identity = (mapping.resource_ref.clone(), target.clone());
                if units
                    .insert(target.unit.clone(), identity.clone())
                    .is_some_and(|previous| previous != identity)
                {
                    return Err(config_error());
                }
            }
            let value = (mapping.revision, mapping.deployment_target.clone());
            if resources
                .insert(mapping.resource_ref.clone(), value.clone())
                .is_some_and(|old| old != value)
            {
                return Err(config_error());
            }
            let descriptor = resource::get(&runtime.resources, &mapping.resource_ref, AUTH)
                .map_err(|_| config_error())?;
            if descriptor.revision != mapping.revision {
                return Err(BridgeError("revision_mismatch"));
            }
        }
        Ok(Self {
            config,
            authority: runtime.resources,
            guard: None,
            disabled_guard: false,
        })
    }
    pub fn guarded(&self) -> bool {
        self.guard.is_some() || self.disabled_guard
    }
    pub(crate) fn runtime_settings_path(&self) -> Option<PathBuf> {
        if let Some(path) = &self.config.runtime_settings_path {
            return Some(path.clone());
        }
        if let Some(path) = std::env::var_os("AGENT_HERDER_RUNTIME_SETTINGS_PATH") {
            return Some(PathBuf::from(path));
        }
        let state = std::env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR").or_else(|| {
            std::env::var_os("HOME").map(|home| {
                PathBuf::from(home)
                    .join(".local")
                    .join("state")
                    .join("agent-herder")
                    .join("autopilot-live")
                    .into_os_string()
            })
        })?;
        Some(PathBuf::from(state).join("harness-runtime-settings.json"))
    }
    pub(crate) fn release_occupancy_enabled(&self) -> bool {
        let Some(path) = self.runtime_settings_path() else {
            return false;
        };
        read_private::<Value>(&path, false)
            .ok()
            .filter(|value| value.get("version").and_then(Value::as_u64) == Some(1))
            .and_then(|value| {
                value
                    .get("releaseOccupancyEnabled")
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false)
    }
    pub(crate) fn require_live_owner_process(&self, owner: &ReleaseOwner) -> Result<()> {
        let process = owner
            .process
            .as_ref()
            .ok_or(BridgeError("owner_process_identity_required"))?;
        let actual = crate::process::capture_process(process.pid, &self.authority.authority_node.0)
            .map_err(|_| BridgeError("owner_process_identity_unavailable"))?;
        if actual.boot_id != process.boot_id || actual.start_ticks != process.start_ticks {
            return Err(BridgeError("owner_process_identity_mismatch"));
        }
        Ok(())
    }
    pub fn handle(&mut self, request: BridgeRequest) -> Result<Value> {
        if self.guard.is_some() {
            return self.guard_request(request);
        }
        if self.disabled_guard {
            return match release_decide::disabled_guard(&request) {
                release_decide::DisabledGuardDecision::Reject => Err(invalid()),
                release_decide::DisabledGuardDecision::Check => {
                    Ok(json!({"bypassed":true,"releaseOccupancyEnabled":false}))
                }
                release_decide::DisabledGuardDecision::Finish => {
                    self.disabled_guard = false;
                    Ok(json!({"finished":true,"bypassed":true,"releaseOccupancyEnabled":false}))
                }
            };
        }
        let action = match release_decide::request_route(&request) {
            release_decide::RequestDecision::Invalid => return Err(invalid()),
            action => action,
        };
        let mapping = self.mapping(&request)?.clone();
        self.validate_revision(&mapping)?;
        let explicit_only = self.config.version == 2
            && mapping.default_for_project != Some(true)
            && self.config.mappings.iter().any(|other| {
                other.project == mapping.project && other.resource_ref != mapping.resource_ref
            });
        let enabled = self.release_occupancy_enabled();
        if !enabled && action != release_decide::RequestDecision::Status {
            return match release_decide::disabled_occupancy(action, explicit_only) {
                release_decide::DisabledOccupancyDecision::Acquire => Ok(json!({
                    "acquired": false,
                    "disabled": true,
                    "reason": "release_occupancy_disabled",
                    "lease": Value::Null,
                    "remainingSeconds": 0,
                })),
                // Only an explicit secondary route opts into real guards.
                release_decide::DisabledOccupancyDecision::Refuse => {
                    Err(BridgeError("release_occupancy_disabled"))
                }
                release_decide::DisabledOccupancyDecision::Guard => {
                    self.disabled_guard = true;
                    Ok(json!({"guarded":true,"bypassed":true,"releaseOccupancyEnabled":false}))
                }
                release_decide::DisabledOccupancyDecision::Bypass => {
                    Ok(json!({"bypassed":true,"releaseOccupancyEnabled":false}))
                }
                release_decide::DisabledOccupancyDecision::Invalid => Err(invalid()),
            };
        }
        match action {
            release_decide::RequestDecision::Acquire => self.acquire_queued(&mapping, &request),
            release_decide::RequestDecision::Status => {
                let mut status = if enabled {
                    self.status(&mapping)?
                } else {
                    json!({"releaseOccupancyEnabled": false, "disabled": true,
                        "reason": "release_occupancy_disabled", "resourceRef": mapping.resource_ref,
                        "revision": mapping.revision, "deploymentInProgress": false, "lease": Value::Null,
                        "remainingSeconds": 0, "nextFence": 0, "contact": Value::Null})
                };
                if explicit_only {
                    status["deploymentTarget"] = json!(mapping.deployment_target);
                    status["releaseOccupancyEnabled"] = json!(enabled);
                }
                let files = self.queue_action(&mapping, super::super::lease_queue::Operation::Status)?;
                if files["lease"] == "unavailable_proceeding" {
                    return Ok(files);
                }
                status["holder"] = files["holder"].clone();
                status["queue"] = files["queue"].clone();
                Ok(status)
            }
            release_decide::RequestDecision::Check => {
                let (current, _) = self.verify(&mapping, &request, true)?;
                self.lease(&mapping, &current)
            }
            release_decide::RequestDecision::Renew => {
                let (current, _) = self.verify(&mapping, &request, true)?;
                let until = claim::now_seconds()
                    .map_err(unavailable)?
                    .checked_add(ttl(request.ttl_seconds)?)
                    .ok_or_else(invalid)?;
                let current = claim::renew_owned(
                    &self.authority,
                    &mapping.resource_ref,
                    AUTH,
                    &current.claim_id,
                    &self.config.principal_ref,
                    mapping.revision,
                    format!("unix-seconds:{until}"),
                )
                .map_err(claim_error)?;
                let owner = request.owner.as_ref().ok_or_else(invalid)?;
                let heartbeat = self.queue_action(
                    &mapping,
                    super::super::lease_queue::Operation::Heartbeat(owner.native_session_id.clone()),
                )?;
                if heartbeat["lease"] == "unavailable_proceeding" {
                    return Ok(heartbeat);
                }
                self.lease(&mapping, &current)
            }
            release_decide::RequestDecision::Release => {
                let (current, _) = self.verify(&mapping, &request, false)?;
                claim::release(
                    &self.authority,
                    &mapping.resource_ref,
                    AUTH,
                    &current.claim_id,
                )
                .map_err(claim_error)?;
                let owner = request.owner.as_ref().ok_or_else(invalid)?;
                let release = self.queue_action(
                    &mapping,
                    super::super::lease_queue::Operation::Release(owner.native_session_id.clone()),
                )?;
                if release["lease"] == "unavailable_proceeding" {
                    return Ok(release);
                }
                Ok(json!({"released":true}))
            }
            release_decide::RequestDecision::Guard => self.begin_guard(mapping, &request),
            release_decide::RequestDecision::Invalid => Err(invalid()),
        }
    }
}
