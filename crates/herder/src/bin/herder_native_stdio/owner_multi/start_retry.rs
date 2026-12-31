//! Recheck an unavailable owner without losing the seat or serving fewer owners.
//! Only a verified start replaces the unavailable binding.
use super::*;
use herder::adapters::opencode::start_retry::{StartFailure, next_pause};

fn startup_pause(ahap: bool, failures: u32) -> Option<Duration> {
    if ahap {
        Some(Duration::from_secs(120))
    } else {
        next_pause(StartFailure::Unreachable, failures)
    }
}

impl LiveOwners {
    /// Starts the background retry of one owner, unless one already runs for it.
    pub(super) fn retry_native_start(&self, profile: OpenedOwner) {
        let id = profile.owner.instance.clone();
        {
            let mut retries = self.native_retries.write().unwrap_or_else(|e| e.into_inner());
            if retries.contains_key(&id) {
                return;
            }
            retries.insert(id.clone(), profile.fingerprint.clone().unwrap_or_default());
        }
        let live = self.clone();
        self.runtime.spawn(async move {
            live.retry_until_up(profile).await;
            live.native_retries.write().unwrap_or_else(|e| e.into_inner()).remove(&id);
        });
    }

    async fn retry_until_up(&self, profile: OpenedOwner) {
        let id = profile.owner.instance.clone();
        let mut failures = 1u32;
        let ahap = crate::local_owner::owner_refresh::run::runs_ahap(&profile.owner);
        while let Some(pause) = startup_pause(ahap, failures) {
            tokio::time::sleep(pause).await;
            if !self.still_down(&profile) {
                herder::qlog!("owner start retry ends instance={id} cause=seat changed");
                return;
            }
            match self.rebuild(profile.clone()).await {
                Ok(()) => {
                    herder::qlog!("owner start retry succeeded instance={id} tries={failures}");
                    return;
                }
                Err((reason, true)) => {
                    failures = failures.saturating_add(1);
                    if failures.is_power_of_two() {
                        herder::qlog!("owner start retry instance={id} tries={failures} cause={reason}");
                    }
                }
                Err((reason, false)) => {
                    herder::qlog!("owner start retry stops instance={id} cause={reason}");
                    return;
                }
            }
        }
    }

    /// The seat is still the unavailable owner of this very profile, and the profile is wanted.
    fn still_down(&self, profile: &OpenedOwner) -> bool {
        let id = &profile.owner.instance;
        let desired = self.desired_profiles.read().unwrap_or_else(|e| e.into_inner());
        publication::wanted(desired.as_ref(), id, profile.fingerprint.as_deref())
            && self.roster.owners().iter().any(|b| {
                b.instance.instance_id == *id
                    && !b.adapter_available
                    && b.seat.fingerprint == profile.fingerprint
            })
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_owner_rechecks_do_not_spin() {
        assert_eq!(startup_pause(true, 1), Some(Duration::from_secs(120)));
        assert_eq!(startup_pause(true, 20), Some(Duration::from_secs(120)));
        assert_eq!(startup_pause(false, 1), Some(Duration::from_millis(250)));
    }
}
