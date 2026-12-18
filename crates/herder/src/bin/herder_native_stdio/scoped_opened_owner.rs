use super::{OwnerProfile, ScopedAuthority};
use std::path::PathBuf;

#[derive(Clone)]
pub struct OpenedOwner {
    pub authority: ScopedAuthority,
    pub owner: OwnerProfile,
    pub database: PathBuf,
    pub legacy_workflow_owner: bool,
    pub gate: PathBuf,
    pub generation: String,
    pub(crate) owner_host_exec: bool,
}

impl OpenedOwner {
    pub(super) fn new(
        authority: ScopedAuthority,
        owner: OwnerProfile,
        database: PathBuf,
        gate: PathBuf,
        generation: String,
    ) -> Self {
        let legacy_workflow_owner = owner.has_native_codex_binding();
        Self {
            authority,
            owner,
            database,
            legacy_workflow_owner,
            gate,
            generation,
            owner_host_exec: false,
        }
    }

    /// The launch transport has its usual owner boundary. This grants no
    /// request a new identity, and is never read from a profile or payload.
    pub fn enable_service_account_exec(&mut self) {
        self.owner_host_exec = true;
    }
}
