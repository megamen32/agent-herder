//! Synchronize adapter-owned active sessions into the owner's normal route index.
use super::{RegistrationRequest, ScopedAuthority, digest, utc_now};
use crate::{
    auth::identity::{ConnectionIdentity, Grant},
    domain::{
        adapter::{ReadError, SessionSnapshot},
        address::InstanceRef,
    },
};
use std::collections::BTreeSet;

/// Implemented by trusted per-instance composition, never from MCP metadata.
/// A successful observation must already verify the configured provider and
/// account. The application additionally checks the full returned address.
pub trait BoundedSessionProbe {
    fn instance(&self) -> &InstanceRef;
    fn harness(&self) -> &str;
    fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()>;
}

/// Optional adapter contract: a fresh, exhaustive active inventory, not a recent
/// history page. An error is unavailable, never evidence of zero active sessions.
pub trait NativeActiveInventory: BoundedSessionProbe {
    fn active_ids(&self) -> Result<BTreeSet<String>, ReadError>;
}

#[derive(Default)]
pub struct ActiveSync {
    pub active: BTreeSet<String>,
    pub complete: bool,
}

impl ScopedAuthority {
    /// Preserve existing bindings and use the ordinary registration path for new
    /// IDs. The probe verifies the exact provider, instance and session again.
    /// No message, stop or resume is performed by discovery itself.
    pub fn sync_active_inventory(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        adapter: &dyn NativeActiveInventory,
        known: &BTreeSet<String>,
    ) -> ActiveSync {
        let (Ok(ids), Ok(now)) = (adapter.active_ids(), utc_now()) else {
            return ActiveSync::default();
        };
        let mut result = ActiveSync {
            active: BTreeSet::new(),
            complete: true,
        };
        let mut budget = 16;
        for id in ids {
            if known.contains(&id) {
                result.active.insert(id);
                continue;
            }
            if budget == 0 {
                result.complete = false;
                continue;
            }
            budget -= 1;
            let Ok(hash) = digest(&id) else {
                result.complete = false;
                continue;
            };
            let key = format!("native-active-v1:{hash}");
            if self
                .register_existing(
                    identity,
                    grants,
                    adapter,
                    RegistrationRequest {
                        native_session_id: &id,
                        workspace: None,
                        request_key: &key,
                        now: &now,
                    },
                )
                .is_ok()
            {
                result.active.insert(id);
            } else {
                result.complete = false;
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fixture, Probe, identity, instance_grants};
    use super::*;

    impl NativeActiveInventory for Probe {
        fn active_ids(&self) -> Result<BTreeSet<String>, ReadError> {
            if self.fail {
                return Err(ReadError("native source offline".into()));
            }
            Ok(BTreeSet::from(["external-session".into()]))
        }
    }

    #[test]
    fn externally_started_session_gets_exact_binding_once_from_native_inventory() {
        let f = Fixture::new();
        let authority = f.authority();
        let owner = identity("owner");
        let mut adapter = Probe::new("instance");
        adapter.harness = "opencode";
        let grants = instance_grants("owner", adapter.instance());
        assert_eq!(f.count("session_bindings"), 0);

        let first = authority.sync_active_inventory(&owner, &grants, &adapter, &BTreeSet::new());
        assert!(first.complete);
        assert!(first.active.contains("external-session"));
        assert_eq!(f.count("session_bindings"), 1);
        assert_eq!(adapter.calls.get(), 1);
        // Reopening the authority still resolves to the same persisted route.
        let second = f
            .authority()
            .sync_active_inventory(&owner, &grants, &adapter, &first.active);
        assert!(second.complete);
        assert_eq!(second.active, first.active);
        assert_eq!(f.count("session_bindings"), 1);
        assert_eq!(adapter.calls.get(), 1);

        adapter.fail = true;
        let unavailable = authority.sync_active_inventory(&owner, &grants, &adapter, &first.active);
        assert!(!unavailable.complete);
        assert!(unavailable.active.is_empty());
        assert_eq!(f.count("session_bindings"), 1);
    }
}
