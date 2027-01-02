use super::*;
use super::roster::Roster;
use herder::application::scoped_stop::{
    automation_driver::{self, GrowableDriver},
    mcp_task_server::node_list_slots::configured_node_list_slots,
    wait_automation::DependencyRegistry,
};
use std::collections::HashMap;
use crate::local_owner::owner_refresh::{plan::Seat, runner::Launch};
use herder::adapters::ahap::{ReplaceError, RunnerLaunch};
use herder::workflows::{InstanceSource, publish_running_source};
use std::time::Duration;

#[path = "publication.rs"]
mod publication;

#[path = "start_retry.rs"]
mod start_retry;

/// Why a runner swap did not happen.
#[derive(Debug)]
pub enum SwapError {
    /// Another swap or a call in flight outlasted the patience. Not a failure: try again.
    Busy,
    /// The new runner started but was rolled back: the old one was stopped and started again.
    Refused(String),
    Failed(String),
}

/// The planner's view of one running owner.
fn seat_of(binding: &BoundOwner) -> Seat {
    Seat {
        instance: binding.instance.instance_id.clone(),
        principal: binding.policy.principal.0.clone(),
        fingerprint: binding.seat.fingerprint.clone(),
        launch: binding.seat.ahap.as_ref().map(|client| Launch {
            executable: client.runner_executable(),
            args: client.runner_args(),
        }),
        available: binding.adapter_available,
        runner: binding.seat.runner(),
        reason: binding.startup_reason.clone(),
    }
}

/// Pure: whether one more owner may join a running process. All owners share
/// one principal, each instance appears once, and the owner limit holds.
pub(super) fn admissible(
    existing: &[(&str, &str)],
    new: (&str, &str),
) -> Result<(), &'static str> {
    if existing.len() >= automation_driver::MAX_AUTOMATION_OWNERS {
        return Err("invalid_owner_count");
    }
    if existing.first().is_some_and(|(principal, _)| *principal != new.0) {
        return Err("ambiguous_owner_profile");
    }
    if existing.iter().any(|(_, instance)| *instance == new.1) {
        return Err("duplicate_instance");
    }
    Ok(())
}

/// Session-list limits per canonical host. The last profile of a host wins.
fn list_configs(profiles: &[OpenedOwner]) -> HashMap<String, serde_json::Value> {
    profiles
        .iter()
        .filter_map(|p| {
            p.owner
                .session_list_node_slots
                .clone()
                .map(|v| (canonical_host_id(&p.owner.node).to_owned(), v))
        })
        .collect()
}

use herder::application::scoped_stop::mcp_task_server::node_list_slots::{NODE_READ_SLOTS, NODE_SLOTS};

/// Node-wide limits shared by every owner of one canonical host, so an owner
/// added later draws from the same semaphores as the owners at start.
#[derive(Default)]
pub(super) struct NodeLimits {
    slots: HashMap<String, Arc<tokio::sync::Semaphore>>,
    read_slots: HashMap<String, Arc<tokio::sync::Semaphore>>,
    list_slots: HashMap<String, Arc<tokio::sync::Semaphore>>,
}

impl NodeLimits {
    fn apply(
        &mut self,
        binding: &mut BoundOwner,
        list_config: &HashMap<String, serde_json::Value>,
    ) {
        let host = canonical_host_id(&binding.instance.node.0).to_owned();
        let slots = self
            .slots
            .entry(host.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(NODE_SLOTS)))
            .clone();
        let read_slots = self
            .read_slots
            .entry(host.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(NODE_READ_SLOTS)))
            .clone();
        let list_slots = self
            .list_slots
            .entry(host.clone())
            .or_insert_with(|| {
                Arc::new(tokio::sync::Semaphore::new(configured_node_list_slots(
                    list_config.get(&host),
                )))
            })
            .clone();
        binding.server.set_node_slots(slots);
        binding.server.set_node_read_slots(read_slots);
        binding.server.set_node_list_slots(list_slots);
    }
}

/// One built owner, and its profile when the owner is a native OpenCode server that could not
/// be reached: that one is tried again in the background.
type Built = (BoundOwner, Option<OpenedOwner>);

/// Builds one owner from its profile. A profile whose adapter fails to start
/// comes up as an unavailable owner, so the other owners keep serving.
fn build_one(
    profile: OpenedOwner,
    registry: Arc<DependencyRegistry>,
    runtime: &tokio::runtime::Handle,
) -> Result<Built, String> {
    let fingerprint = profile.fingerprint.clone();
    let ahap_runner = crate::local_owner::owner_refresh::run::runs_ahap(&profile.owner);
    let seat = move |mut binding: BoundOwner| {
        binding.seat.fingerprint = fingerprint.clone();
        binding.seat.ahap_runner = ahap_runner;
        binding
    };
    let fallback = profile.clone();
    let harness = profile.owner.kind.clone();
    let instance = profile.owner.instance.clone();
    let native_opencode = owner_launch::has_native_opencode_binding(&profile.owner);
    let result = if profile.adapter_offline_at_launch() || profile.owner.is_extra_harness() {
        super::super::owner_unavailable::build(profile, registry.clone())
    } else if profile.owner.has_native_codex_binding() {
        owner_launch::build_with_registry(profile, registry.clone())
    } else if native_opencode {
        runtime.block_on(owner_native_opencode::build_with_startup_retry(profile, registry.clone()))
    } else {
        owner_opencode::build_with_registry(profile, registry.clone())
    };
    match result {
        Ok(binding) => Ok((seat(binding), None)),
        Err(error) => {
            let unreachable = native_opencode
                && owner_native_opencode::start_failure(error.as_ref())
                    == Some(herder::adapters::opencode::start_retry::StartFailure::Unreachable);
            let reason = error.to_string();
            herder::qlog!(
                "owner adapter startup unavailable harness={} instance={} cause={reason}",
                harness, instance
            );
            let retry = unreachable.then(|| fallback.clone());
            super::super::owner_unavailable::build_with_reason(fallback, registry, reason)
                .map(|binding| (seat(binding), retry))
                .map_err(|error| error.to_string())
        }
    }
}

/// Capture the actual launch profile, before it is consumed by the owner builder.
fn launched_source(profile: &OpenedOwner) -> InstanceSource {
    InstanceSource::launched(&profile.owner.instance, &profile.owner.ahap_env, &profile.owner.code_home)
}

/// What a multi-owner start produces before anything serves.
struct Assembled {
    bindings: Vec<BoundOwner>,
    registry: Arc<DependencyRegistry>,
    driver: GrowableDriver,
    limits: NodeLimits,
    /// Native OpenCode owners that could not reach their server at start.
    retrying: Vec<OpenedOwner>,
}

/// Pure: keep the serving profiles whose own authority admitted them and
/// retain each refusal, without letting a failed authority stop another.
fn partition_authority_admissions<T>(
    outcomes: impl IntoIterator<Item = (T, Result<(), String>)>,
) -> (Vec<T>, Vec<(T, String)>) {
    let mut admitted = Vec::new();
    let mut refused = Vec::new();
    for (profile, outcome) in outcomes {
        match outcome {
            Ok(()) => admitted.push(profile),
            Err(reason) => refused.push((profile, reason)),
        }
    }
    (admitted, refused)
}

async fn assemble(
    profiles: Vec<OpenedOwner>,
) -> Result<Assembled, Box<dyn std::error::Error>> {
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
            || (!native_binding && !profile.owner.has_ahap_runner() && !profile.adapter_offline_at_launch())
            || !instances.insert(profile.owner.instance.clone())
        {
            return Err(
                "multi-owner requires one principal and distinct AHAP instance refs".into(),
            );
        }
    }
    let (mut profiles, refused) =
        partition_authority_admissions(profiles.into_iter().map(|profile| {
            let outcome = profile.authority.enable_wal();
            (profile, outcome)
        }));
    let first_refusal = refused.first().map(|(_, reason)| reason.clone());
    for (profile, reason) in refused {
        herder::qlog!(
            "owner authority startup refused harness={} instance={} cause={reason}",
            profile.owner.kind,
            profile.owner.instance
        );
    }
    // An entirely refused roster is still a startup error, not an empty
    // serving process. Preserve the precise existing refusal for one owner.
    if profiles.is_empty() {
        return Err(first_refusal
            .unwrap_or_else(|| "owner profiles required".into())
            .into());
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
    let registry = Arc::new(DependencyRegistry::new());
    // Read before the profiles move into their owners.
    let message_prefix = profiles
        .iter()
        .find_map(|profile| profile.owner.callback_message_prefix.clone());
    let list_config = list_configs(&profiles);
    let sources: Vec<_> = profiles.iter().map(launched_source).collect();
    // Independent owner handshakes share wall-clock startup time. Keep the
    // MCP runtime free to drive async native owners while AHAP waits on pipes.
    let runtime = tokio::runtime::Handle::current();
    let pending = profiles
        .into_iter()
        .map(|profile| {
            let registry = registry.clone();
            let runtime = runtime.clone();
            tokio::task::spawn_blocking(move || build_one(profile, registry, &runtime))
        })
        .collect::<Vec<_>>();
    // Join every startup before propagating a static configuration failure.
    let results = futures_util::future::join_all(pending).await;
    let mut limits = NodeLimits::default();
    let mut bindings = Vec::with_capacity(results.len());
    let mut retrying = Vec::new();
    for result in results {
        let (mut binding, retry) = result??;
        limits.apply(&mut binding, &list_config);
        bindings.push(binding);
        retrying.extend(retry);
    }
    registry.configure(bindings.iter().map(|b| b.source.clone()).collect())?;
    crate::local_owner::configure_callback_delivery(bindings.iter(), message_prefix);
    for (binding, source) in bindings.iter().zip(sources) {
        if binding.adapter_available { publish_running_source(source); }
    }
    let driver = automation_driver::start_growable(
        bindings.iter().map(BoundOwner::driver_owner).collect(),
    )?;
    Ok(Assembled {
        bindings,
        registry,
        driver,
        limits,
        retrying,
    })
}

/// The owners of one multi-owner process. `add` starts one more while the
/// process serves; each request reads the owners as they are at that moment.
#[derive(Clone)]
pub struct LiveOwners {
    retries: Arc<std::sync::RwLock<HashMap<String, String>>>,
    /// Native OpenCode owners tried again in the background: instance and profile fingerprint.
    native_retries: Arc<std::sync::RwLock<HashMap<String, String>>>,
    desired_profiles: Arc<std::sync::RwLock<Option<std::collections::HashMap<String, String>>>>,
    roster: Arc<Roster<BoundOwner>>,
    caller_instances: Arc<std::sync::RwLock<Option<std::collections::HashSet<String>>>>,
    registry: Arc<DependencyRegistry>,
    driver: Arc<GrowableDriver>,
    waker: super::super::owner_callbacks::CallbackWaker,
    limits: Arc<std::sync::Mutex<NodeLimits>>,
    admission: Arc<tokio::sync::Mutex<()>>,
    runtime: tokio::runtime::Handle,
}

/// Pure: an owner counts as a caller when no owner list was loaded yet, or when
/// the list names its instance. A removed runner is not in the list any more.
fn caller_owner_counts(
    caller_instances: Option<&std::collections::HashSet<String>>,
    instance_id: &str,
) -> bool {
    caller_instances.is_none_or(|ids| ids.contains(instance_id))
}

impl LiveOwners {
    pub(crate) fn set_desired_profiles(&self, profiles: std::collections::HashMap<String, String>) {
        *self.desired_profiles.write().unwrap_or_else(|e| e.into_inner()) = Some(profiles);
    }

    // Removed runners stay alive until restart, but cannot vouch for new callers.
    pub(crate) fn set_caller_instances(&self, instances: std::collections::HashSet<String>) {
        *self.caller_instances.write().unwrap_or_else(|e| e.into_inner()) = Some(instances);
    }

    /// Match the harness, node and principal of an admitted, still configured owner.
    pub fn any_caller_owner(&self, matches: impl Fn(&str, &str, &str) -> bool) -> bool {
        let owners = self.roster.owners();
        let configured = self.caller_instances.read().unwrap_or_else(|e| e.into_inner());
        owners.iter().any(|b| {
            caller_owner_counts(configured.as_ref(), &b.instance.instance_id)
                && matches(&b.harness, &b.instance.node.0, &b.policy.principal.0)
        })
    }

    /// A handler over the owners as they are now.
    pub fn server_handler(&self) -> impl ServerHandler + use<> {
        MultiOwner {
            bindings: self.roster.owners(),
        }
    }

    /// The owner that answers when no single owner is named.
    pub fn primary(&self) -> Arc<ScopedTaskServer> {
        Arc::new(primary_of(&self.roster.owners()).server.clone())
    }

    /// (node, instance, harness, server) of each owner as they are now.
    pub fn readers(&self) -> Vec<(String, String, String, ScopedTaskServer)> {
        self.roster
            .owners()
            .iter()
            .map(|b| {
                (
                    b.instance.node.0.clone(),
                    b.instance.instance_id.clone(),
                    b.harness.clone(),
                    b.server.clone(),
                )
            })
            .collect()
    }

    /// Starts one more owner. Nothing is left half added on error: the owner is
    /// pushed to the roster last, after every registration has succeeded.
    pub async fn add(&self, profile: OpenedOwner) -> Result<(), String> {
        self.check_add(&profile.owner.principal, &profile.owner.instance)?;
        let authority = profile.authority.clone();
        let list_config = list_configs(std::slice::from_ref(&profile));
        let source = launched_source(&profile);
        let registry = self.registry.clone();
        let runtime = self.runtime.clone();
        let (mut binding, _) = tokio::task::spawn_blocking(move || build_one(profile, registry, &runtime))
            .await
            .map_err(|error| error.to_string())??;
        if !binding.adapter_available {
            return Err(unavailable_reason(&binding));
        }
        let _admission = self.admission.lock().await;
        self.check_add(&binding.policy.principal.0, &binding.instance.instance_id)?;
        authority.enable_wal()?;
        self.admit_new(&mut binding, &list_config)?;
        self.roster.push(binding);
        self.waker.roster_changed();
        publish_running_source(source);
        super::port::FleetPort::attach(&self.roster);
        Ok(())
    }

    fn check_add(&self, principal: &str, instance: &str) -> Result<(), String> {
        let current = self.roster.owners();
        let existing: Vec<(&str, &str)> = current
            .iter()
            .map(|b| (b.policy.principal.0.as_str(), b.instance.instance_id.as_str()))
            .collect();
        admissible(&existing, (principal, instance)).map_err(str::to_owned)
    }

    fn admit_new(&self, binding: &mut BoundOwner, list_config: &HashMap<String, serde_json::Value>) -> Result<(), String> {
        self.limits
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .apply(binding, list_config);
        // The registry is the first registration: it can still refuse the owner.
        self.registry
            .add(binding.source.clone())
            .map_err(str::to_owned)?;
        self.driver
            .add(binding.driver_owner())
            .map_err(str::to_owned)?;
        herder::application::completion::extend_callback_delivery(
            crate::local_owner::callback_routes(std::iter::once(&*binding)),
        );
        self.waker.admit(binding);
        Ok(())
    }

    /// The owners as the planner sees them now.
    pub fn seats(&self) -> Vec<Seat> {
        self.roster.owners().iter().map(|binding| seat_of(binding)).collect()
    }

    /// Replaces the runner behind one owner. Runs off the async runtime: the wait for a call in
    /// flight blocks.
    pub async fn swap(&self, instance: &str, launch: Launch, patience: Duration) -> Result<(), SwapError> {
        let owner = self
            .roster
            .owners()
            .iter()
            .find(|binding| binding.instance.instance_id == instance)
            .cloned()
            .ok_or_else(|| SwapError::Failed("no such owner".into()))?;
        let client = owner
            .seat
            .ahap
            .clone()
            .ok_or_else(|| SwapError::Failed("owner has no AHAP runner".into()))?;
        let replacement = RunnerLaunch { executable: launch.executable, args: launch.args };
        let result = tokio::task::spawn_blocking(move || client.replace_runner(replacement, patience))
            .await
            .map_err(|error| SwapError::Failed(error.to_string()))?;
        match result {
            Ok(()) => Ok(()),
            Err(ReplaceError::Busy) => Err(SwapError::Busy),
            Err(error @ ReplaceError::RolledBack(_)) => Err(SwapError::Refused(error.to_string())),
            Err(error) => Err(SwapError::Failed(error.to_string())),
        }
    }

    /// Rebuilds one owner from its profile. Nothing changes unless the new owner is available;
    /// otherwise the old seat stays and the reason comes back.
    pub async fn reconnect(&self, profile: OpenedOwner) -> Result<(), String> {
        self.rebuild(profile).await.map_err(|(reason, _)| reason)
    }

    /// `reconnect`, and whether a failure was a native server that could not be reached.
    async fn rebuild(&self, profile: OpenedOwner) -> Result<(), (String, bool)> {
        let instance = profile.owner.instance.clone();
        let snapshot = self.roster.owners();
        let index = snapshot
            .iter()
            .position(|binding| binding.instance.instance_id == instance)
            .ok_or_else(|| ("no such owner".to_owned(), false))?;
        let fingerprint = profile.fingerprint.clone();
        let authority = profile.authority.clone();
        let list_config = list_configs(std::slice::from_ref(&profile));
        let source = launched_source(&profile);
        let registry = self.registry.clone();
        let runtime = self.runtime.clone();
        let built = tokio::task::spawn_blocking(move || build_one(profile, registry, &runtime))
            .await
            .map_err(|error| (error.to_string(), false))?;
        let (binding, retry) = built.map_err(|reason| (reason, false))?;
        if !binding.adapter_available {
            return Err((unavailable_reason(&binding), retry.is_some()));
        }
        let _admission = self.admission.lock().await;
        if !Arc::ptr_eq(&snapshot[index], &self.roster.owners()[index]) {
            return Err(("owner changed during reconnect".into(), false));
        }
        let desired = self.desired_profiles.read().unwrap_or_else(|e| e.into_inner());
        if !publication::wanted(desired.as_ref(), &instance, fingerprint.as_deref()) {
            return Err(("owner profile is no longer desired".into(), false));
        }
        authority.enable_wal().map_err(|reason| (reason, false))?;
        self.replace(index, binding, list_config, source).map_err(|reason| (reason, false))
    }

    fn replace(&self, index: usize, mut binding: BoundOwner, list_config: HashMap<String, serde_json::Value>, source: InstanceSource) -> Result<(), String> {
        self.limits
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .apply(&mut binding, &list_config);
        self.registry
            .replace_after(binding.source.clone(), || self.driver.replace(binding.driver_owner()))
            .map_err(str::to_owned)?;
        herder::application::completion::extend_callback_delivery(
            crate::local_owner::callback_routes(std::iter::once(&binding)),
        );
        self.waker.admit(&binding);
        self.roster.replace_at(index, binding);
        self.waker.roster_changed();
        publish_running_source(source);
        super::port::FleetPort::attach(&self.roster);
        Ok(())
    }
}

/// The reason an owner is not available: its startup failure.
fn unavailable_reason(binding: &BoundOwner) -> String {
    binding
        .startup_reason
        .clone()
        .unwrap_or_else(|| "adapter unavailable".to_owned())
}

/// Pure: the index of the owner that answers for the process. The first one whose
/// adapter is up, else the first one at all.
fn primary_index(available: impl Iterator<Item = bool>) -> usize {
    available.enumerate().find(|(_, up)| *up).map_or(0, |(index, _)| index)
}

fn primary_of(owners: &[Arc<BoundOwner>]) -> &BoundOwner {
    &owners[primary_index(owners.iter().map(|owner| owner.adapter_available))]
}

pub async fn build_http(
    profiles: Vec<OpenedOwner>,
) -> Result<LiveOwners, Box<dyn std::error::Error>> {
    let Assembled {
        bindings,
        registry,
        driver,
        limits,
        retrying,
    } = assemble(profiles).await?;
    let roster = Arc::new(Roster::new(bindings));
    super::super::outboxes::start();
    let waker = super::super::owner_callbacks::start(Arc::downgrade(&roster));
    super::port::FleetPort::attach(&roster);
    let live = LiveOwners {
        retries: Default::default(),
        native_retries: Default::default(),
        desired_profiles: Default::default(),
        roster,
        caller_instances: Arc::new(std::sync::RwLock::new(None)),
        registry,
        driver: Arc::new(driver),
        waker,
        limits: Arc::new(std::sync::Mutex::new(limits)),
        admission: Arc::new(tokio::sync::Mutex::new(())),
        runtime: tokio::runtime::Handle::current(),
    };
    for profile in retrying {
        live.retry_native_start(profile);
    }
    Ok(live)
}

pub async fn serve(profiles: Vec<OpenedOwner>) -> Result<(), Box<dyn std::error::Error>> {
    let assembled = assemble(profiles).await?;
    serve_bindings(assembled.bindings).await
}
pub(in super::super) async fn serve_bindings(
    bindings: Vec<BoundOwner>,
) -> Result<(), Box<dyn std::error::Error>> {
    let roster = Arc::new(Roster::new(bindings));
    let _waker = super::super::owner_callbacks::start(Arc::downgrade(&roster));
    super::port::FleetPort::attach(&roster);
    let owners = roster.owners();
    if let Some(address) = std::env::var_os("AGENT_HERDER_WORKFLOW_HOOK_ADDR") {
        let address = address.to_string_lossy().into_owned();
        let secret = std::env::var_os("AGENT_HERDER_GITHUB_WEBHOOK_SECRET_FILE")
            .map(std::path::PathBuf::from)
            .ok_or("AGENT_HERDER_GITHUB_WEBHOOK_SECRET_FILE is required with workflow hooks")?;
        let server = primary_of(&owners).server.clone();
        super::super::owner_launch::start_workflow_hook_server(&address, secret, server).await?;
    }
    MultiOwner { bindings: owners }
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[test]
    fn authority_admissions_keep_order_and_independent_owners() {
        let failed = || Err("authority refused".to_owned());
        let cases = [
            (
                vec![("bad", failed()), ("good", Ok(())), ("next", Ok(()))],
                vec!["good", "next"],
                vec![("bad", "authority refused".to_owned())],
            ),
            (
                vec![("good", Ok(())), ("bad", failed())],
                vec!["good"],
                vec![("bad", "authority refused".to_owned())],
            ),
            (
                vec![("bad", failed())],
                vec![],
                vec![("bad", "authority refused".to_owned())],
            ),
            (vec![], vec![], vec![]),
        ];
        for (outcomes, admitted, refused) in cases {
            assert_eq!(partition_authority_admissions(outcomes), (admitted, refused));
        }
    }

    #[test]
    fn primary_is_the_first_owner_that_is_up() {
        let cases: Vec<(Vec<bool>, usize)> = vec![
            (vec![true], 0),
            (vec![false, true, true], 1),
            (vec![false, false], 0),
            (vec![], 0),
        ];
        for (available, want) in cases {
            assert_eq!(primary_index(available.into_iter()), want);
        }
    }

    #[test]
    fn admission_table() {
        let names: Vec<String> = (0..64).map(|i| format!("i{i}")).collect();
        let full: Vec<(&str, &str)> = names.iter().map(|n| ("p", n.as_str())).collect();
        let almost_full = &full[..63];
        let cases: Vec<(&str, Vec<(&str, &str)>, (&str, &str), Result<(), &'static str>)> = vec![
            ("first owner", vec![], ("p", "a"), Ok(())),
            ("second instance", vec![("p", "a")], ("p", "b"), Ok(())),
            ("same instance", vec![("p", "a")], ("p", "a"), Err("duplicate_instance")),
            (
                "another principal",
                vec![("p", "a")],
                ("q", "b"),
                Err("ambiguous_owner_profile"),
            ),
            ("room for one more", almost_full.to_vec(), ("p", "z"), Ok(())),
            ("at the limit", full, ("p", "z"), Err("invalid_owner_count")),
        ];
        for (name, existing, new, want) in cases {
            assert_eq!(admissible(&existing, new), want, "{name}");
        }
    }
}

#[cfg(test)]
mod caller_owner_tests {
    use super::*;

    #[test]
    fn caller_owner_counts_table() {
        let listed = std::collections::HashSet::from(["kept".to_owned()]);
        let cases: Vec<(&str, Option<&std::collections::HashSet<String>>, &str, bool)> = vec![
            ("no list loaded yet", None, "kept", true),
            ("instance in the list", Some(&listed), "kept", true),
            ("instance removed from the list", Some(&listed), "removed", false),
        ];
        for (name, list, instance, want) in cases {
            assert_eq!(caller_owner_counts(list, instance), want, "{name}");
        }
    }
}
