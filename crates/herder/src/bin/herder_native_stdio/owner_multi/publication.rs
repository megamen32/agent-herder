use super::*;
use herder::application::adapter_lease::{Journal, Store};
use std::{io, sync::RwLock};

#[cfg(test)]
#[path = "publication_tests.rs"]
mod tests;

#[derive(Debug, PartialEq)]
enum Startup {
    Bind,
    Retry,
}

fn startup_action(desired: bool, exact: bool, available: bool, journal: bool) -> Option<Startup> {
    (desired && exact && journal).then_some(if available {
        Startup::Bind
    } else {
        Startup::Retry
    })
}

pub(super) fn wanted(desired: Option<&HashMap<String, String>>, id: &str, fingerprint: Option<&str>) -> bool {
    desired.is_none_or(|profiles| {
        profiles
            .get(id)
            .is_some_and(|f| Some(f.as_str()) == fingerprint)
    })
}

fn exact(binding: &BoundOwner, profile: &OpenedOwner) -> bool {
    binding.instance.instance_id == profile.owner.instance
        && binding.instance.node.0 == profile.owner.node
        && binding.policy.principal.0 == profile.owner.principal
        && binding.harness == herder::adapters::profiles::HTTP_OWNER
        && binding.seat.fingerprint == profile.fingerprint
        && !binding.seat.ahap_runner
        && binding.seat.ahap.is_none()
}

async fn discover_and_publish<T>(
    discovery: impl Future<Output = io::Result<()>>,
    admission: &tokio::sync::Mutex<()>,
    desired: &RwLock<Option<HashMap<String, String>>>,
    id: &str,
    fingerprint: Option<&str>,
    same_seat: impl FnOnce() -> bool,
    publish: impl FnOnce() -> io::Result<T>,
) -> io::Result<Option<T>> {
    discovery.await?;
    let _admission = admission.lock().await;
    let current = desired.read().unwrap_or_else(|e| e.into_inner());
    if !wanted(current.as_ref(), id, fingerprint) || !same_seat() {
        return Ok(None);
    }
    publish().map(Some)
}

impl LiveOwners {
    /// Owners that are tried again without a restart: the production startup retry, and the
    /// background retry of a native server that could not be reached.
    pub(crate) fn active_retries(&self) -> HashMap<String, String> {
        let mut retries = self
            .native_retries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        retries.extend(self.retries.read().unwrap_or_else(|e| e.into_inner()).clone());
        retries
    }

    /// Discover the exact server we will bind. A retry stays private until both
    /// the list watcher and the adapter lease agree with the original claim.
    pub async fn bind_startup(
        &self,
        profile: &OpenedOwner,
        store: &Store,
        journal: &Journal,
        retry: bool,
        verified: impl FnOnce(&serde_json::Value) -> bool,
    ) -> io::Result<Option<Journal>> {
        let id = &profile.owner.instance;
        let fingerprint = profile.fingerprint.as_deref();
        let snapshot = self.roster.owners();
        let seat = snapshot
            .iter()
            .enumerate()
            .find(|(_, b)| b.instance.instance_id == *id);
        let desired = wanted(
            self.desired_profiles
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref(),
            id,
            fingerprint,
        );
        let action = startup_action(
            desired,
            owner_launch::has_native_opencode_binding(&profile.owner)
                && profile.owner.opencode_recovery.is_some()
                && seat.is_some_and(|(_, b)| exact(b, profile)),
            seat.is_some_and(|(_, b)| b.adapter_available),
            store.load().is_ok_and(|current| &current == journal),
        );
        {
            let mut retries = self.retries.write().unwrap_or_else(|e| e.into_inner());
            retries.remove(id);
            if let (Some(Startup::Retry), Some(f)) = (&action, fingerprint) {
                retries.insert(id.clone(), f.to_owned());
            }
        }
        let (Some((index, original)), Some(action)) = (seat, action) else {
            return Ok(None);
        };
        let candidate = match action {
            Startup::Bind => None,
            Startup::Retry if !retry => return Ok(None),
            Startup::Retry => {
                let registry = self.registry.clone();
                let runtime = self.runtime.clone();
                let opened = profile.clone();
                let (mut binding, activate) = tokio::task::spawn_blocking(move || {
                    runtime
                        .block_on(owner_native_opencode::prepare(opened, registry))
                        .map_err(|error| io::Error::other(error.to_string()))
                })
                .await
                .map_err(io::Error::other)??;
                binding.seat.fingerprint = profile.fingerprint.clone();
                Some((binding, activate))
            }
        };
        let binding = candidate.as_ref().map_or(original.as_ref(), |(b, _)| b);
        if !binding.adapter_available || !exact(binding, profile) {
            return Ok(None);
        }
        let request = herder::mcp::catalog::dispatch(
            "discover_instances",
            serde_json::json!({"node_ref":profile.owner.node}),
        )
        .map_err(|_| io::Error::other("invalid discovery"))?;
        let server = binding.server.clone();
        let discovery = async {
            let response =
                tokio::time::timeout(Duration::from_secs(15), server.panel_call(request))
                    .await
                    .map_err(io::Error::other)?;
            if !response
                .filter(|r| r.is_error != Some(true))
                .and_then(|r| r.structured_content)
                .as_ref()
                .is_some_and(verified)
            {
                return Err(io::Error::other(
                    "production adapter unavailable or mismatched",
                ));
            }
            Ok(())
        };
        let result = discover_and_publish(
            discovery,
            &self.admission,
            &self.desired_profiles,
            id,
            fingerprint,
            || Arc::ptr_eq(original, &self.roster.owners()[index]),
            || {
                let mut activation = None;
                let next = store.bind_panel(journal, || {
                    if let Some((binding, activate)) = candidate {
                        self.replace(
                            index,
                            binding,
                            list_configs(std::slice::from_ref(profile)),
                            launched_source(profile),
                        )
                        .map_err(io::Error::other)?;
                        activation = Some(activate);
                    }
                    Ok(())
                })?;
                if let Some(activate) = activation {
                    activate();
                }
                Ok(next)
            },
        )
        .await;
        if result.is_ok() {
            self.retries
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
        }
        result
    }
}
