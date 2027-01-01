//! Ownership belongs to the normal HTTP process; no second listener or runner.
use crate::{fleet_api::Peer, preflight::Reader};
use herder::local_owner::owner_multi::LiveOwners;
use herder::{
    adapters::external_registry::Backend,
    application::adapter_lease::{Journal, Phase, Step, Store},
    cli::launcher::{PanelLauncher, claim_panel},
    local_owner::scoped_profile::OpenedOwner,
};
use serde_json::{Value, json};
use std::{env, fs, io, path::PathBuf, time::Duration};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn rust_owner(enabled: bool, kind: &str, url: bool, native_codex: bool) -> bool {
    enabled
        && match kind {
            "opencode" => url,
            "codex" => native_codex,
            _ => false,
        }
}

#[cfg(all(test, target_os = "linux"))]
mod shutdown;

struct Binding {
    _http_writer: Option<fs::File>,
    startup: Option<OpenedOwner>,
    node: String,
    instance: String,
    kind: String,
    store: Store,
    journal: Journal,
}

fn orphaned_panel(phase: Phase, owner: Backend, pending: bool) -> bool {
    phase == Phase::PanelActive && owner == Backend::Rust && !pending
}

#[derive(Default)]
pub struct Ownership {
    #[cfg(all(test, target_os = "linux"))]
    before_exit: Option<std::sync::mpsc::SyncSender<()>>,
    pub drain: crate::drain::Drain,
    launcher: Option<PanelLauncher>,
    bindings: Vec<Binding>,
    activation: Option<PathBuf>,
}

/// Rust owns production by default. An explicit value other than `rust`
/// (for example `ts`) opts out; without a configured autopilot state
/// directory there is nothing to claim, so it stays off instead of failing.
pub fn owner_enabled(flag: Option<&str>, state_dir_configured: bool) -> bool {
    match flag {
        Some(f) => f == "rust",
        None => state_dir_configured,
    }
}

/// A claim failure is tolerated only when the owner came from the default.
pub fn fail_open_claim(explicit: bool) -> bool {
    !explicit
}

impl Ownership {
    pub fn enabled(&self) -> bool {
        self.launcher.is_some()
    }

    /// Rust owns production by default, but a default must never take the
    /// service down: when the owner was not requested explicitly and the claim
    /// fails (private directory, registry, lock), warn and keep running on the
    /// existing owner. An explicit `AGENT_HERDER_PRODUCTION_OWNER=rust` still fails loudly.
    pub fn claim(&mut self, profiles: &mut [OpenedOwner]) -> Result<()> {
        let explicit = env::var_os("AGENT_HERDER_PRODUCTION_OWNER").is_some();
        let scripts: Vec<_> = profiles
            .iter()
            .map(|o| o.owner.ahap_script.clone())
            .collect();
        let outcome = self.claim_owner(profiles);
        if let Err(e) = &outcome
            && fail_open_claim(explicit)
        {
            herder::qlog!("herder-http: Rust owner not claimed, keeping the existing owner: {e}");
            for (o, script) in profiles.iter_mut().zip(scripts) {
                o.owner.ahap_script = script;
            }
            self.launcher = None;
            self.bindings.clear();
            self.activation = None;
            return Ok(());
        }
        outcome
    }

    fn claim_owner(&mut self, profiles: &mut [OpenedOwner]) -> Result<()> {
        let enabled = owner_enabled(
            env::var("AGENT_HERDER_PRODUCTION_OWNER").ok().as_deref(),
            env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR").is_some(),
        );
        if !enabled {
            return Ok(());
        }
        let dir = PathBuf::from(
            env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR")
                .ok_or("production requires an explicit autopilot state directory")?,
        );
        let mut candidates = vec![];
        for opened in profiles.iter_mut() {
            if opened.adapter_offline_at_launch() {
                continue;
            }
            let p = &mut opened.owner;
            if !rust_owner(
                enabled,
                &p.kind,
                p.ahap_base_url.is_some(),
                p.has_native_codex_binding(),
            ) {
                continue;
            }
            let recovery = if p.kind == "opencode" {
                // Select the existing native HTTP binding instead of launching the TS script.
                p.ahap_script = None;
                &mut p.opencode_recovery
            } else {
                &mut p.codex_recovery
            };
            if let Some(profile) = recovery
                && (!profile.valid_for(&p.kind)
                    || profile.autopilot_state_dir != dir
                    || profile.runner
                        != herder::application::scoped_stop::session_recovery::RecoveryRunner::Mcp)
            {
                return Err(
                    "incompatible recovery authority; drain the existing runner first".into(),
                );
            }
            let store = Store::new(&dir, &p.node, &p.instance)?;
            let journal = store.load()?;
            if journal.pending.is_some()
                || !(journal.phase == Phase::Stopped
                    || journal.http_starting()
                    || journal.phase == Phase::Draining && journal.generation == 0
                    || orphaned_panel(journal.phase, journal.owner, journal.pending.is_some()))
            {
                return Err("adapter generation requires reconciliation".into());
            }
            candidates.push(Binding {
                _http_writer: None,
                startup: None,
                node: p.node.clone(),
                instance: p.instance.clone(),
                kind: p.kind.clone(),
                store,
                journal,
            });
        }
        if candidates.is_empty() {
            return Ok(());
        }
        let configured = env::var("AGENT_HERDER_LAUNCHER_OWNER").ok();
        let launcher = claim_panel(&dir, configured.as_deref())?;
        let registry = &launcher.registry;
        let activation = dir.join(format!(".panel-{}", uuid::Uuid::new_v4()));
        let path = |key: &str, default: PathBuf| {
            env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or(default)
        };
        let stops = path(
            "AGENT_HERDER_HUMAN_STOP_STORE",
            env::home_dir()
                .ok_or("no home")?
                .join(".local/state/agent-herder/human-stops.json"),
        );
        let requests = path(
            "AGENT_HERDER_HUMAN_REQUEST_STORE",
            dir.join("human-requests.json"),
        );
        let choices = path(
            "AGENT_HERDER_AUTOPILOT_CHOICE_STORE",
            dir.join("choices.json"),
        );
        for opened in profiles.iter_mut() {
            let p = &mut opened.owner;
            let Some(binding) = candidates
                .iter_mut()
                .find(|b| b.node == p.node && b.instance == p.instance && b.kind == p.kind)
            else {
                continue;
            };
            let recovery = if p.kind == "opencode" {
                &mut p.opencode_recovery
            } else {
                &mut p.codex_recovery
            };
            // Never widen an explicitly provisioned recovery scope.
            if recovery.is_none() {
                let profile: herder::application::scoped_stop::session_recovery::RecoveryProfile =
                    serde_json::from_value(json!({"autopilot_state_dir":dir,"legacy_handoff":{
                        "instance_wide":true,"activation_file":activation,"unfinished_sessions":registry,
                        "human_stops":stops,"human_requests":requests,"choices":choices
                    }}))?;
                if !profile.valid_for(&p.kind) {
                    return Err("invalid panel handoff".into());
                }
                *recovery = Some(profile);
                self.activation = Some(activation.clone());
            }
            if binding.kind == "opencode" {
                // Only the already claimed profile carries the exact recovery scope.
                binding.startup = Some(opened.clone());
            }
        }
        let launcher = self.launcher.insert(launcher);
        for mut b in candidates {
            // Only this HTTP owner writes PanelBound. The directory lock held
            // through runtime drop proves the former panel has exited; lifecycle
            // compares the exact journal again under the adapter lock.
            if orphaned_panel(
                b.journal.phase,
                b.journal.owner,
                b.journal.pending.is_some(),
            ) {
                b.journal = b.store.lifecycle(&b.journal, || Ok(Step::PanelExited))?;
                herder::qlog!(
                    "herder-http: reconciled exited panel generation {}",
                    b.journal.generation
                );
            }
            if b.journal.phase == Phase::Draining {
                b.journal = b.store.lifecycle(&b.journal, || Ok(Step::FreshReader))?;
            }
            let (journal, writer) = b.store.start_http(&b.journal, launcher)?;
            b.journal = journal;
            b._http_writer = Some(writer);
            self.bindings.push(b);
        }
        // Attach the fence only after all claims succeeded, before constructing any seat.
        for opened in profiles {
            let p = &opened.owner;
            if p.has_native_codex_binding()
                && let Some(b) = self.bindings.iter().find(|b| {
                    b.kind == "codex" && b.kind == p.kind && b.node == p.node && b.instance == p.instance
                })
            {
                opened.codex_http_start = Some(b.journal.clone());
            }
        }
        Ok(())
    }

    pub fn embedded_opencode(&self) -> bool {
        self.bindings.iter().any(|b| b.startup.is_some())
    }

    pub async fn bind(
        &mut self,
        primary: &Peer,
        readers: &[Reader],
        live: Option<&LiveOwners>,
        retry: bool,
    ) -> Result<Option<Value>> {
        let Some(launcher) = &self.launcher else {
            return Ok(None);
        };
        let mut adapters = vec![];
        for b in &mut self.bindings {
            if b.journal.phase == Phase::PanelActive {
                adapters.push(b.report());
                continue;
            }
            if let Some(profile) = &b.startup {
                let owners = live.ok_or("missing embedded owner roster")?;
                let bound = owners.bind_startup(profile, &b.store, &b.journal, retry,
                    |v| verified(v, &b.node, &b.instance, &b.kind)).await;
                match bound {
                    Ok(Some(journal)) => {
                        b.journal = journal;
                        b.startup = None;
                        adapters.push(b.report());
                    }
                    Ok(None) => (),
                    Err(error) if retry => herder::qlog!("herder-http: OpenCode still unavailable: {error}"),
                    Err(error) => return Err(error.into()),
                }
                continue;
            }
            let args = json!({"node_ref":b.node});
            let discovery = async {
                if readers.is_empty() {
                    return primary.call("discover_instances", args).await;
                }
                let (_, _, _, server) = readers
                    .iter()
                    .find(|(host, id, kind, _)| {
                        host == &b.node && id == &b.instance && kind == &b.kind
                    })
                    .ok_or("unbound profile")?;
                let req = herder::mcp::catalog::dispatch("discover_instances", args)
                    .map_err(|_| "invalid discovery")?;
                let result = server.panel_call(req).await.ok_or("unavailable")?;
                if result.is_error == Some(true) {
                    return Err("discovery failed");
                }
                result.structured_content.ok_or("missing discovery")
            };
            let response = tokio::time::timeout(Duration::from_secs(15), discovery).await??;
            if !verified(&response, &b.node, &b.instance, &b.kind) {
                return Err("production adapter unavailable or mismatched".into());
            }
            b.journal = b.store.lifecycle(&b.journal, || Ok(Step::PanelBound))?;
            b.startup = None;
            adapters.push(b.report());
        }
        Ok(Some(
            json!({"launcher":"rust","generation":launcher.generation,"adapters":adapters}),
        ))
    }

    pub async fn refresh(
        &mut self,
        live: Option<LiveOwners>,
        primary: &Peer,
        readers: crate::preflight::Readers,
        report: tokio::sync::watch::Sender<Option<Value>>,
    ) {
        let Some(live) = live else { return };
        while self.embedded_opencode() {
            tokio::time::sleep(Duration::from_secs(2)).await;
            match self.bind(primary, &readers(), Some(&live), true).await {
                Ok(value) => {
                    report.send_replace(value);
                }
                Err(error) => herder::qlog!("herder-http: owner refresh failed: {error}"),
            }
        }
    }

    pub fn activate(&self) -> io::Result<()> {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        if let Some(path) = &self.activation {
            let mut file = fs::File::options()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)?;
            file.write_all(b"true")?;
            file.sync_all()?;
        }
        Ok(())
    }

    pub fn active_panels(&self) -> Vec<String> {
        self.bindings.iter().filter(|b| b.journal.phase == Phase::PanelActive)
            .map(|b| b.store.journal_name().to_owned()).collect()
    }

    pub fn finish(self) -> Result<()> {
        if let Some(path) = self.activation
            && path.try_exists()?
        {
            fs::remove_file(path)?;
        }
        for b in self.bindings {
            #[cfg(all(test, target_os = "linux"))]
            if b.instance == "second" && let Some(reached) = &self.before_exit {
                reached.send(()).unwrap();
                loop {
                    std::thread::park();
                }
            }
            b.store.lifecycle(&b.journal, || Ok(Step::PanelExited))?;
            if b.journal.phase == Phase::PanelActive {
                self.drain.panel_exited();
            }
        }
        Ok(())
    }
}

impl Binding {
    fn report(&self) -> Value {
        json!({"node":self.node,"instance":self.instance,"harness":self.kind,"owner":"rust","generation":self.journal.generation})
    }
}

fn verified(v: &Value, node: &str, id: &str, kind: &str) -> bool {
    let Some([row]) = v["instances"].as_array().map(Vec::as_slice) else {
        return false;
    };
    v["complete"] == true
        && row["node_ref"] == node
        && row["instance_ref"] == id
        && row["harness"] == kind
        && row.get("availability").is_none_or(|a| a == "available")
}

/// Effect: ends the runners of all owners within `left` and names the ones that did not leave.
pub fn dismiss_runners(left: std::time::Duration) {
    use herder::adapters::ahap;
    let started = std::time::Instant::now();
    let stuck = ahap::dismiss_all(ahap::patience(left));
    herder::qlog!(
        "herder-http: runners dismissed in {} ms, still there: {stuck:?}",
        started.elapsed().as_millis()
    );
}

pub fn shutdown(enabled: bool) -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let term = enabled
        .then(|| signal(SignalKind::terminate()))
        .transpose()?;
    Ok(async move {
        if let Some(mut term) = term {
            tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
        // A running callback scan must not hold the stop for its whole pass.
        herder::local_owner::stop_callback_scans();
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bound_rust_panel_without_pending_work_can_be_retired() {
        for (phase, owner, pending, expected) in [
            (Phase::PanelActive, Backend::Rust, false, true),
            (Phase::PanelActive, Backend::Ts, false, false),
            (Phase::PanelActive, Backend::Rust, true, false),
            (Phase::Starting, Backend::Rust, false, false),
            (Phase::Active, Backend::Rust, false, false),
        ] {
            assert_eq!(orphaned_panel(phase, owner, pending), expected);
        }
    }

    #[test]
    fn reject_degraded_owner() {
        let mut v = json!({"complete":true,"instances":[{"node_ref":"n","instance_ref":"i","harness":"opencode"}]});
        assert!(verified(&v, "n", "i", "opencode"));
        assert!(!verified(&v, "n", "other", "opencode"));
        v["instances"][0]["availability"] = json!("unavailable");
        assert!(!verified(&v, "n", "i", "opencode"));
    }

    #[test]
    fn only_verified_bindings_switch() {
        for (kind, script, url, native_codex, expected) in [
            ("opencode", true, true, false, true),
            ("opencode", false, true, false, true),
            ("opencode", true, false, false, false),
            ("codex", true, false, true, true),
            ("codex", true, false, false, false),
            ("claude", true, false, false, false),
            ("chatgpt", false, true, false, false),
            ("zai", true, true, false, false),
            ("minimax-code", true, true, false, false),
            ("zcode", true, true, false, false),
        ] {
            for enabled in [false, true] {
                assert_eq!(
                    rust_owner(enabled, kind, url, native_codex),
                    enabled && expected,
                    "{kind} script={script}"
                );
            }
        }
    }
}

#[cfg(test)]
mod owner_default_tests {
    use super::owner_enabled;

    #[test]
    fn rust_is_default_when_state_dir_is_configured() {
        assert!(owner_enabled(None, true));
        assert!(!owner_enabled(None, false));
        assert!(owner_enabled(Some("rust"), false));
        assert!(!owner_enabled(Some("ts"), true));
        assert!(!owner_enabled(Some(""), true));
        assert!(super::fail_open_claim(false));
        assert!(!super::fail_open_claim(true));
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "rag_worker_lock_tests.rs"]
mod rag_worker_lock;
