//! The accounts a project may use, asked before every create and every turn.
use super::*;
pub use crate::application::coordination::worker_models::allowed::SessionPlace;
use crate::application::coordination::{
    channel_store::ChannelStore,
    worker_models::{WorkerModels, allowed, file},
};

impl ScopedAuthority {
    pub fn with_account_limits(mut self, store: Option<ChannelStore>) -> Self {
        self.account_limits = store;
        self
    }

    fn account_context(
        &self,
        instance: &str,
        place: impl FnOnce() -> SessionPlace,
    ) -> Option<(WorkerModels, Vec<PathBuf>, Option<String>)> {
        let (models, _) = file::read(self.account_limits.as_ref()?);
        if !allowed::has_rules(&models) {
            return None;
        }
        let place = place();
        let Some(folder) = &place.folder else {
            crate::application::log_queue::line(format!("account_limit instance={instance} folder=unknown let_through"));
            return None;
        };
        Some((models, allowed::paths(folder), place.model))
    }

    pub(super) fn account_refusal(
        &self,
        instance: &crate::domain::address::InstanceRef,
        model: Option<&str>,
        opencode_model_ids: bool,
        place: impl FnOnce() -> SessionPlace,
    ) -> Option<String> {
        let instance = instance.instance_id.as_str();
        let (models, paths, observed) = self.account_context(instance, place)?;
        if opencode_model_ids {
            return allowed::opencode_delivery_refusal(&models, &paths, instance, model, observed.as_deref());
        }
        allowed::start_refusal(&models, &paths, instance, model.or(observed.as_deref()))
            .map(|refusal| refusal.text())
    }

    /// The selected model is an execution detail, not a change to the caller's
    /// request key or payload binding. Recovery never selects an account again.
    pub(super) fn create_account_model<C: BoundedFreshRootCreate>(
        &self,
        control: &C,
        options: &CodexCreateOptions,
        parent: Option<&crate::domain::address::SessionAddress>,
    ) -> Result<Option<String>, String> {
        let instance = control.instance().instance_id.as_str();
        let Some((models, paths, observed)) = self.account_context(instance, || match parent {
            Some(parent) => control.parent_place(parent),
            None => SessionPlace {
                folder: options.cwd.clone().or_else(|| control.default_create_folder()),
                model: None,
            },
        }) else {
            return Ok(None);
        };
        // Child creation submits to the parent's native context. Its options
        // do not set a model, so do not treat a caller's hint as account proof.
        let model = if parent.is_some() { observed.as_deref() } else { options.model.as_deref() };
        match allowed::start_refusal(&models, &paths, instance, model) {
            None => Ok(None),
            Some(refusal @ allowed::StartRefusal::Unknown { .. }) if parent.is_none() => {
                let catalog = control.account_create_models();
                allowed::allowed_create_model(&models, &paths, instance, &catalog)
                    .map(|model| Some(model.to_owned()))
                    .ok_or_else(|| refusal.text())
            }
            Some(refusal) => Err(refusal.text()),
        }
    }
}
