//! The accounts a project may use, asked before every create and every turn.
use super::*;
pub use crate::application::coordination::worker_models::allowed::SessionPlace;
use crate::application::coordination::{
    channel_store::ChannelStore,
    worker_models::{WorkerModels, allowed, file},
};

/// Observation obtained from the adapter without the authority write gate.
#[derive(Default)]
pub(super) struct CreateAccountFacts {
    place: Option<SessionPlace>,
    catalog: Vec<String>,
}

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
        place: impl FnOnce() -> SessionPlace,
    ) -> Option<String> {
        let instance = instance.instance_id.as_str();
        let (models, paths, observed) = self.account_context(instance, place)?;
        allowed::start_refusal(&models, &paths, instance, model.or(observed.as_deref()))
            .map(|refusal| refusal.text())
    }

    /// Collect only the adapter facts that the current settings make necessary.
    /// No authority write guard may be held while asking the adapter.
    pub(super) fn create_account_facts<C: BoundedFreshRootCreate>(
        &self,
        control: &C,
        options: &CodexCreateOptions,
        parent: Option<&crate::domain::address::SessionAddress>,
    ) -> CreateAccountFacts {
        let Some(store) = self.account_limits.as_ref() else {
            return CreateAccountFacts::default();
        };
        let (models, _) = file::read(store);
        if !allowed::has_rules(&models) {
            // An unrestricted request must not need a catalog or remote place.
            return CreateAccountFacts {
                place: if parent.is_none() {
                    options.cwd.clone().map(|folder| SessionPlace {
                        folder: Some(folder),
                        model: None,
                    })
                } else {
                    None
                },
                catalog: Vec::new(),
            };
        }
        let place = match parent {
            Some(parent) => control.parent_place(parent),
            None => SessionPlace {
                folder: options.cwd.clone().or_else(|| control.default_create_folder()),
                model: None,
            },
        };
        let catalog = if parent.is_none()
            && place.folder.as_ref().is_some_and(|folder| {
                matches!(
                    allowed::start_refusal(
                        &models,
                        &allowed::paths(folder),
                        &control.instance().instance_id,
                        options.model.as_deref(),
                    ),
                    Some(allowed::StartRefusal::Unknown { .. })
                )
            }) {
            control.account_create_models()
        } else {
            Vec::new()
        };
        CreateAccountFacts {
            place: Some(place),
            catalog,
        }
    }

    /// The selected model is an execution detail, not a change to the caller's
    /// request key or payload binding. Recovery never selects an account again.
    /// Re-read local policy under the gate; never use an earlier admission or
    /// call the adapter from here. A catalog proves only the listed choices.
    pub(super) fn create_account_model(
        &self,
        instance: &crate::domain::address::InstanceRef,
        options: &CodexCreateOptions,
        is_child: bool,
        facts: &CreateAccountFacts,
    ) -> Result<Option<String>, String> {
        let Some(store) = self.account_limits.as_ref() else {
            return Ok(None);
        };
        let (models, error) = file::read(store);
        if error.is_some() {
            return Err("account_not_allowed: project account policy unavailable".into());
        }
        if !allowed::has_rules(&models) {
            return Ok(None);
        }
        let Some(place) = facts.place.as_ref() else {
            // Rules appeared during admission and we have no place observation.
            return Err("account_not_allowed: project account policy changed; retry".into());
        };
        let Some(folder) = &place.folder else {
            crate::application::log_queue::line(format!(
                "account_limit instance={} folder=unknown let_through", instance.instance_id
            ));
            return Ok(None);
        };
        let paths = allowed::paths(folder);
        let instance = instance.instance_id.as_str();
        // Child creation submits to the parent's native context. Its options
        // do not set a model, so do not treat a caller's hint as account proof.
        let model = if is_child { place.model.as_deref() } else { options.model.as_deref() };
        match allowed::start_refusal(&models, &paths, instance, model) {
            None => Ok(None),
            Some(refusal @ allowed::StartRefusal::Unknown { .. }) if !is_child => {
                allowed::allowed_create_model(&models, &paths, instance, &facts.catalog)
                    .map(|model| Some(model.to_owned()))
                    .ok_or_else(|| refusal.text())
            }
            Some(refusal) => Err(refusal.text()),
        }
    }
}
