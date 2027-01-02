use super::*;
use herder::store::change_signal::{Signal, Topic, Wake};
use std::{path::PathBuf, sync::Arc};

const RETRY_MS: u64 = 2_000;

fn full_interval(value: Option<&str>) -> u64 {
    value
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|seconds| *seconds > 0)
        .unwrap_or(300)
        .clamp(1, 86_400)
        * 1_000
}

fn selected(wake: &Wake, path: &PathBuf, due: Option<u64>, at: u64) -> bool {
    match wake {
        Wake::Full | Wake::Roster => true,
        Wake::Changed(paths) => paths.contains(path) || due.is_some_and(|due| due <= at),
        Wake::Due => due.is_some_and(|due| due <= at),
    }
}

fn probe_and_deliver(
    owner: &BoundOwner,
    owners: &[Arc<BoundOwner>],
    runtime: &tokio::runtime::Handle,
) -> Result<Option<u64>, &'static str> {
    let authority = ScopedAuthority::new(
        owner.policy.db.clone(),
        owner.policy.gate.clone(),
        owner.policy.generation.clone(),
    )
    .map_err(|_| "scope_unavailable")?;
    // If the advisory schedule cannot be read, use the existing validated
    // delivery pass; an observation failure must not block an eligible send.
    if let Ok(due) = completion::next_delivery(&authority)
        && due.is_none_or(|due| due > now())
    {
        return Ok(due);
    }
    deliver_pending(&authority, owners, runtime);
    // Re-read after the pass because it can schedule a backoff, create a
    // notice, or leave a still-due row behind a busy gate or an active hold.
    let due = completion::next_delivery(&authority)?;
    Ok(after_pass(due, now()))
}

fn after_pass(due: Option<u64>, at: u64) -> Option<u64> {
    due.map(|due| {
        if due <= at {
            at.saturating_add(RETRY_MS)
        } else {
            due
        }
    })
}

async fn cloud_deadline(owner: Arc<BoundOwner>) -> Result<Option<u64>, &'static str> {
    tokio::task::spawn_blocking(move || owner.server.next_codex_cloud_poll())
        .await
        .map_err(|_| "cloud_schedule_unavailable")?
}

async fn probe_cloud(owner: Arc<BoundOwner>) -> Result<Option<u64>, &'static str> {
    if let Ok(due) = cloud_deadline(owner.clone()).await
        && due.is_none_or(|due| due > now())
    {
        return Ok(due);
    }
    owner.server.poll_codex_cloud().await;
    Ok(after_pass(cloud_deadline(owner).await?, now()))
}

pub(super) fn configured_interval() -> u64 {
    full_interval(
        std::env::var("HERDER_STORE_FULL_PASS_SECONDS")
            .ok()
            .as_deref(),
    )
}

pub(super) fn start(
    bindings: Weak<Roster<BoundOwner>>,
    topic: Topic,
    signal: Arc<Signal>,
    discovery: Option<Arc<tokio::sync::Notify>>,
    interval: Duration,
) {
    let interval = interval.as_millis() as u64;
    let runtime = tokio::runtime::Handle::current();
    // Cloud jobs are owned by the authority, even when its native adapter is offline.
    let enabled =
        move |owner: &&Arc<BoundOwner>| topic == Topic::CodexCloud || owner.adapter_available;
    tokio::spawn(async move {
        let mut watcher = None;
        let mut directories = HashSet::new();
        let mut deadlines = HashMap::<PathBuf, u64>::new();
        let mut failures = HashSet::new();
        let mut next_full = 0;
        let mut watching = true;
        loop {
            let at = now();
            let wake = signal
                .wait(at, next_full, deadlines.values().copied().min())
                .await;
            let Some(owners) = snapshot(&bindings) else {
                break;
            };
            if matches!(wake, Wake::Full | Wake::Roster) {
                if watcher.is_none() {
                    watcher = signal.watch().ok();
                }
                let paths: HashSet<_> = owners
                    .iter()
                    .filter(enabled)
                    .map(|b| b.policy.db.clone())
                    .collect();
                deadlines.retain(|path, _| paths.contains(path));
                failures.retain(|path| paths.contains(path));
                let active = signal.watch_paths(paths, &mut directories, watcher.as_mut());
                if !active && watching {
                    herder::application::log_queue::line(
                        "SQLite store wake unavailable; using timed reconciliation",
                    );
                }
                watching = active;
                if matches!(wake, Wake::Full) || !watching {
                    let step = if watching { interval } else { RETRY_MS };
                    next_full = now().saturating_add(step);
                }
            }

            if matches!(wake, Wake::Changed(_) | Wake::Roster)
                && let Some(discovery) = &discovery
            {
                discovery.notify_one();
            }

            let at = now();
            let mut seen = HashSet::new();
            let work = owners
                .iter()
                .filter(enabled)
                .filter(|b| seen.insert(b.policy.db.clone()))
                .filter(|b| {
                    selected(
                        &wake,
                        &b.policy.db,
                        deadlines.get(&b.policy.db).copied(),
                        at,
                    )
                })
                .cloned()
                .collect::<Vec<_>>();
            for owner in work {
                let key = owner.policy.db.clone();
                let result = match topic {
                    Topic::Callbacks => {
                        let owners = owners.clone();
                        let runtime = runtime.clone();
                        tokio::task::spawn_blocking(move || {
                            probe_and_deliver(&owner, &owners, &runtime)
                        })
                        .await
                        .map_err(|_| "callback_schedule_unavailable")
                        .and_then(|r| r)
                    }
                    Topic::CodexCloud => probe_cloud(owner).await,
                };
                match result {
                    Ok(due) => {
                        failures.remove(&key);
                        if let Some(due) = due {
                            deadlines.insert(key, due);
                        } else {
                            deadlines.remove(&key);
                        }
                    }
                    _ => {
                        if failures.insert(key.clone()) {
                            herder::application::log_queue::line(
                                "SQLite store check failed; retrying on the normal reconciliation path",
                            );
                        }
                        deadlines.insert(key, now().saturating_add(RETRY_MS));
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_still_due_item_needs_a_retry_floor() {
        assert_eq!(after_pass(None, 100), None);
        assert_eq!(after_pass(Some(100), 100), Some(2_100));
        assert_eq!(after_pass(Some(101), 100), Some(101));
    }

    #[test]
    fn interval_is_runtime_configurable_and_bounded() {
        assert_eq!(full_interval(None), 300_000);
        assert_eq!(full_interval(Some("0")), 300_000);
        assert_eq!(full_interval(Some("30")), 30_000);
        assert_eq!(full_interval(Some("100000")), 86_400_000);
    }

    #[test]
    fn a_change_probes_its_store_and_does_not_starve_other_due_stores() {
        let changed = PathBuf::from("a/state.db");
        let other = PathBuf::from("b/state.db");
        let wake = Wake::Changed(HashSet::from([changed.clone()]));
        assert!(selected(&wake, &changed, None, 10));
        assert!(selected(&wake, &other, Some(10), 10));
        assert!(!selected(&wake, &other, Some(11), 10));
        assert!(!selected(&Wake::Due, &changed, None, 10));
        assert!(selected(&Wake::Full, &other, None, 10));
    }
}
