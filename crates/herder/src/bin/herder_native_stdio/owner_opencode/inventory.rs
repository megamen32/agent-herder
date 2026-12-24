//! Registers what the connected accounts hold, behind the listings.
use super::super::{owner_enroll::profiles::profile, owner_reads};
use super::*;
use std::time::{Duration, Instant};

/// A listing asks for new sessions no more often than this.
const PAUSE: Duration = Duration::from_secs(15);

fn due(began: Option<Instant>, now: Instant) -> bool {
    began.is_none_or(|at| now.duration_since(at) >= PAUSE)
}

impl App {
    /// The listing that asked is already answered: new sessions show up in the
    /// next one, and a slow account delays nobody.
    pub(super) fn register_inventory(&self, identity: &ConnectionIdentity) {
        if !profile(&self.harness).self_registering {
            return;
        }
        let Ok(mut began) = self.inventory.clone().try_lock_owned() else { return };
        if !due(*began, Instant::now()) {
            return;
        }
        *began = Some(Instant::now());
        let (identity, policy, instance) = (identity.clone(), self.policy.clone(), self.instance.clone());
        let (authority, grants, adapter) = (self.authority.clone(), self.grants.clone(), self.adapter.clone());
        tokio::task::spawn_blocking(move || {
            // Held to the end: one registration at a time.
            let _one = began;
            let limit = owner_reads::listing_limit(true);
            let Ok(corpus) = owner_reads::registered_corpus_with_limit(&identity, &policy, &instance, limit, None)
            else {
                return;
            };
            let known = corpus.sessions.into_iter().map(|(_, address)| address.native_session_id).collect();
            authority.register_inventory(&identity, &grants, adapter.as_ref(), known);
        });
    }
}

#[test]
fn listings_in_a_row_ask_once() {
    let now = Instant::now();
    assert!(due(None, now));
    assert!(!due(Some(now), now + PAUSE / 2));
    assert!(due(Some(now), now + PAUSE));
}
