//! A native OpenCode owner whose server could not be reached at start is tried again in the
//! background, with growing pauses, until the server answers. The seat stays as it is (the
//! unavailable owner answers meanwhile) and is replaced only by an available owner. The pauses
//! and the decision to stop come from `herder::adapters::opencode::start_retry`.
use super::*;
use herder::adapters::opencode::start_retry::{StartFailure, next_pause};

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
        while let Some(pause) = next_pause(StartFailure::Unreachable, failures) {
            tokio::time::sleep(pause).await;
            if !self.still_down(&profile) {
                herder::qlog!("owner native start retry ends instance={id} cause=seat changed");
                return;
            }
            match self.rebuild(profile.clone()).await {
                Ok(()) => {
                    herder::qlog!("owner native start retry succeeded instance={id} tries={failures}");
                    return;
                }
                Err((reason, true)) => {
                    failures = failures.saturating_add(1);
                    if failures.is_power_of_two() {
                        herder::qlog!("owner native start retry instance={id} tries={failures} cause={reason}");
                    }
                }
                Err((reason, false)) => {
                    herder::qlog!("owner native start retry stops instance={id} cause={reason}");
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
