use super::*;
use herder::application::scoped_stop::{
    registration::discovery::{ActiveSync, NativeActiveInventory},
    session_recovery::{RecoveryListing, RecoveryPage},
};
use std::collections::BTreeSet;

impl NativeActiveInventory for NativeControl {
    fn active_ids(&self) -> Result<BTreeSet<String>, ReadError> {
        let reader = OpenCodeSessionReader::new(self.control.connection().clone());
        self.block(reader.active_ids())
    }
}

impl OwnerApp {
    pub(super) fn sync_native_inventory(
        &self,
        identity: ConnectionIdentity,
        known: BTreeSet<String>,
    ) -> tokio::task::JoinHandle<ActiveSync> {
        let authority = self.authority.clone();
        let adapter = self.interrupt.clone();
        let grants = self.grants.clone();
        tokio::task::spawn_blocking(move || {
            authority.sync_active_inventory(&identity, &grants, adapter.as_ref(), &known)
        })
    }
}

impl RecoveryListing for NativeControl {
    fn confirms_absence(&self, native_id: &str) -> bool {
        let reader = OpenCodeSessionReader::new(self.control.connection().clone());
        let native_id = native_id.to_owned();
        thread_block_on(async move { reader.confirms_missing_session(&native_id).await })
    }

    fn list_recent(&self, cursor: Option<&str>, limit: u32) -> Result<RecoveryPage, ReadError> {
        let reader = OpenCodeSessionReader::new(self.control.connection().clone());
        let page =
            self.block(reader.list_recent_sessions("herder-owner-recovery-list", cursor, limit))?;
        Ok(RecoveryPage {
            sessions: page
                .sessions
                .into_iter()
                .filter(|s| {
                    s.time.archived.is_none() && s.time.updated.is_finite() && s.time.updated > 0.
                })
                .map(|s| (s.address.native_session_id, s.time.updated as u64))
                .collect(),
            next_cursor: page.next,
        })
    }
}
