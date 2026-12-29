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
    pub(crate) profile_path: Option<PathBuf>,
    pub(crate) owner_host_exec: bool,
    pub codex_http_start: Option<herder::application::adapter_lease::Journal>,
    /// Fingerprint of the profile file as it was read (see owner_refresh::fingerprint).
    pub fingerprint: Option<String>,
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
            profile_path: None,
            owner_host_exec: false,
            codex_http_start: None,
            fingerprint: None,
        }
    }

    pub(super) fn with_fingerprint(mut self, fingerprint: Option<String>) -> Self {
        self.fingerprint = fingerprint;
        self
    }

    /// The launch transport has its usual owner boundary. This grants no
    /// request a new identity, and is never read from a profile or payload.
    pub fn enable_service_account_exec(&mut self) {
        self.owner_host_exec = true;
    }
}
