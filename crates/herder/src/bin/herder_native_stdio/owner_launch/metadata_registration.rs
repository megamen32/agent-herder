//! Self-registration from one trusted Codex home's persisted index.
use super::*;
use herder::{
    adapters::codex::inventory::registerable_metadata_ids,
    application::scoped_stop::registration::discovery::NativeActiveInventory,
    domain::adapter::SessionActivity,
};
use std::{collections::BTreeSet, path::PathBuf};

struct MetadataInventory {
    instance: InstanceRef,
    ids: Result<BTreeSet<String>, ReadError>,
}

impl MetadataInventory {
    fn read(home: &Path, instance: &InstanceRef) -> Self {
        Self {
            instance: instance.clone(),
            ids: registerable_metadata_ids(home).map_err(ReadError),
        }
    }
}

impl BoundedSessionProbe for MetadataInventory {
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }

    fn harness(&self) -> &str {
        profiles::THREAD_OWNER
    }

    fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()> {
        // The index proves that this exact eligible thread belongs to this
        // profile. It doesn't prove live state or delivery readiness.
        if !self
            .ids
            .as_ref()
            .map_err(|_| ())?
            .contains(native_session_id)
        {
            return Err(());
        }
        Ok(SessionSnapshot {
            address: SessionAddress {
                instance: self.instance.clone(),
                native_session_id: native_session_id.to_owned(),
            },
            human_stop: false,
            activity: SessionActivity::Unknown,
            capabilities: Vec::new(),
        })
    }
}

impl NativeActiveInventory for MetadataInventory {
    fn active_ids(&self) -> Result<BTreeSet<String>, ReadError> {
        self.ids.clone()
    }
}

pub(super) fn start(
    home: PathBuf,
    instance: InstanceRef,
    authority: Arc<ScopedAuthority>,
    identity: ConnectionIdentity,
    grants: Vec<Grant>,
) {
    // Make the first bounded registration round part of startup, before any
    // listing can race it. A large backlog is drained by the periodic scan.
    authority.sync_active_inventory(
        &identity,
        &grants,
        &MetadataInventory::read(&home, &instance),
        &BTreeSet::new(),
    );
    tokio::spawn(async move {
        let pause = Duration::from_secs(60);
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + pause, pause);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let (scan_home, scan_instance) = (home.clone(), instance.clone());
            let (authority, identity, grants) =
                (authority.clone(), identity.clone(), grants.clone());
            let scan = tokio::task::spawn_blocking(move || {
                let inventory = MetadataInventory::read(&scan_home, &scan_instance);
                authority.register_inventory(&identity, &grants, &inventory, BTreeSet::new());
            });
            if let Err(error) = scan.await {
                herder::qlog!(
                    "Codex metadata registration task failed instance={}: {error}",
                    instance.instance_id
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_observed_ids_have_a_profile_bound_proof_without_live_capabilities() {
        let instance = InstanceRef {
            node: NodeRef("local".into()),
            instance_id: "codex-test".into(),
        };
        let ids = BTreeSet::from(["app-chat".to_owned()]);
        let mut inventory = MetadataInventory {
            instance: instance.clone(),
            ids: Ok(ids.clone()),
        };
        assert_eq!(inventory.instance(), &instance);
        assert_eq!(inventory.harness(), profiles::THREAD_OWNER);
        assert_eq!(inventory.active_ids(), Ok(ids));
        let snapshot = inventory.probe_session("app-chat").unwrap();
        assert_eq!(snapshot.address.instance, instance);
        assert_eq!(snapshot.address.native_session_id, "app-chat");
        assert_eq!(snapshot.activity, SessionActivity::Unknown);
        assert!(snapshot.capabilities.is_empty());
        assert!(!snapshot.human_stop);
        assert_eq!(inventory.probe_session("other-chat"), Err(()));
        inventory.ids = Err(ReadError("missing index".into()));
        assert!(inventory.active_ids().is_err());
        assert_eq!(inventory.probe_session("app-chat"), Err(()));
    }
}
