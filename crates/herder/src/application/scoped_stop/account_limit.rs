//! The accounts a project may use, asked before every create and every turn.
use super::*;
pub use crate::application::coordination::worker_models::allowed::SessionPlace;
use crate::application::coordination::{
    channel_store::ChannelStore,
    worker_models::{allowed, file},
};

impl ScopedAuthority {
    pub fn with_account_limits(mut self, store: Option<ChannelStore>) -> Self {
        self.account_limits = store;
        self
    }

    /// Why this session may not run, or nothing. `place` is asked only when
    /// some project could refuse the instance. A folder that nobody can tell
    /// is let through with a line in the journal.
    pub(super) fn account_refusal(
        &self,
        instance: &crate::domain::address::InstanceRef,
        model: Option<&str>,
        place: impl FnOnce() -> SessionPlace,
    ) -> Option<String> {
        let (models, _) = file::read(self.account_limits.as_ref()?);
        let instance = instance.instance_id.as_str();
        if !allowed::concerns(&models, instance) {
            return None;
        }
        let place = place();
        let Some(folder) = &place.folder else {
            crate::application::log_queue::line(format!("account_limit instance={instance} folder=unknown let_through"));
            return None;
        };
        allowed::refusal(&models, &allowed::paths(folder), instance, model.or(place.model.as_deref()))
            .map(|refusal| refusal.text())
    }
}
