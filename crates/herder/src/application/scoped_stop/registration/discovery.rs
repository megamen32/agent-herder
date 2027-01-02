//! Synchronize adapter-owned active sessions into the owner's normal route index.
use super::{RegistrationError, RegistrationRequest, ScopedAuthority, digest, utc_now};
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
        let Some((ids, now)) = inventory_snapshot(adapter) else {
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
            if self
                .register_inventory_id(identity, grants, adapter, &id, &now)
                .is_ok()
            {
                result.active.insert(id);
            } else {
                result.complete = false;
            }
        }
        result
    }

    /// Background listings use one snapshot. An inaccessible or stale route is tried
    /// once per sweep and cannot keep later chats out of the owner's list.
    pub fn register_inventory(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        adapter: &dyn NativeActiveInventory,
        known: BTreeSet<String>,
    ) {
        let Some((ids, now)) = inventory_snapshot(adapter) else {
            return;
        };
        for id in ids.difference(&known) {
            if matches!(
                self.register_inventory_id(identity, grants, adapter, id, &now),
                Err(RegistrationError::Unauthorized)
            ) {
                // The authorization is for the same instance for every id.
                break;
            }
        }
    }

    fn register_inventory_id(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        adapter: &dyn NativeActiveInventory,
        id: &str,
        now: &str,
    ) -> Result<(), RegistrationError> {
        let instance = &adapter.instance().instance_id;
        let hash = match digest(&id) {
            Ok(hash) => hash,
            Err(error) => {
                crate::qlog!("registration inventory key failed instance={instance}: {error:?}");
                return Err(error);
            }
        };
        let key = format!("native-active-v1:{hash}");
        match self.register_existing(
            identity,
            grants,
            adapter,
            RegistrationRequest {
                native_session_id: id,
                workspace: None,
                request_key: &key,
                now,
                wait: std::time::Duration::ZERO,
            },
        ) {
            Ok(_) => Ok(()),
            Err(error) => {
                crate::qlog!(
                    "registration inventory failed instance={instance} key={key}: {error:?}"
                );
                Err(error)
            }
        }
    }
}

fn inventory_snapshot(adapter: &dyn NativeActiveInventory) -> Option<(BTreeSet<String>, String)> {
    let instance = &adapter.instance().instance_id;
    let ids = adapter
        .active_ids()
        .map_err(|error| {
            crate::qlog!("registration inventory unavailable instance={instance}: {error:?}");
        })
        .ok()?;
    let now = utc_now()
        .map_err(|error| {
            crate::qlog!("registration inventory clock unavailable instance={instance}: {error:?}");
        })
        .ok()?;
    Some((ids, now))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fixture, Probe, identity, instance_grants};
    use super::*;

    struct Many {
        probe: Probe,
        snapshots: std::cell::Cell<u32>,
        stale: std::cell::Cell<u32>,
    }

    impl BoundedSessionProbe for Many {
        fn instance(&self) -> &InstanceRef {
            self.probe.instance()
        }
        fn harness(&self) -> &str {
            self.probe.harness()
        }
        fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()> {
            if native_session_id.starts_with("a-stale-") {
                self.stale.set(self.stale.get() + 1);
                return Err(());
            }
            self.probe.probe_session(native_session_id)
        }
    }

    impl NativeActiveInventory for Many {
        fn active_ids(&self) -> Result<BTreeSet<String>, ReadError> {
            self.snapshots.set(self.snapshots.get() + 1);
            Ok((0..20)
                .map(|n| format!("a-stale-{n}"))
                .chain((0..40).map(|n| format!("session-{n}")))
                .collect())
        }
    }

    #[test]
    fn background_inventory_registers_later_chats_even_after_a_batch_of_stale_routes() {
        let f = Fixture::new();
        let adapter = Many {
            probe: Probe::new("instance"),
            snapshots: Default::default(),
            stale: Default::default(),
        };
        let grants = instance_grants("owner", adapter.instance());
        let known = BTreeSet::from(["session-7".to_owned()]);
        f.authority()
            .register_inventory(&identity("owner"), &grants, &adapter, known);
        assert_eq!(adapter.snapshots.get(), 1);
        assert_eq!(adapter.stale.get(), 20);
        assert_eq!(adapter.probe.calls.get(), 39);
        assert_eq!(f.count("session_bindings"), 39);
    }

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
