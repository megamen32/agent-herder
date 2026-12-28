use super::{ScopedCreateApplication, model_fallback::{Catalog, Verdict, verdict, warning}};
use crate::{application::scoped_stop::{BoundedFreshRootCreate, ScopedAuthority}, auth::identity::Grant};
use serde_json::Value;
use std::sync::Arc;

impl<C, I, G, R, D, P> ScopedCreateApplication<C, I, G, R, D, P> {
    pub fn with_named_cwd(mut self, cwd: Option<std::path::PathBuf>) -> Self {
        self.named_cwd = cwd;
        self
    }
    pub fn with_codex_owner(mut self, principal: String, restrict_cwd: bool) -> Self {
        self.owner = Some((principal, restrict_cwd, crate::adapters::ahap_dispatch::manifest::DEFAULT));
        self
    }
    pub fn with_opencode_owner(mut self, principal: String, restrict_cwd: bool) -> Self {
        self.owner = Some((principal, restrict_cwd, crate::adapters::ahap_dispatch::manifest::CREATE_MODEL_OWNER));
        self
    }
    pub fn new(
        authority: Arc<ScopedAuthority>,
        instance_ref: String,
        grants: Vec<Grant>,
        creator: Arc<C>,
        issuer: Arc<I>,
        generations: Arc<G>,
        reader: Arc<R>,
        delivery: Arc<D>,
        policy: Arc<P>,
        retain_until: String,
    ) -> Result<Self, ()> {
        if instance_ref.is_empty() || retain_until.is_empty() {
            return Err(());
        }
        Ok(Self {
            named_cwd: None,
            owner: None,
            authority,
            instance_ref,
            grants,
            creator,
            issuer,
            generations,
            reader,
            delivery,
            policy,
            retain_until,
        })
    }
}
impl<C: BoundedFreshRootCreate, I, G, R, D, P> ScopedCreateApplication<C, I, G, R, D, P> {
    /// The instance catalog is the only list of models a create may name. An
    /// unusable model falls back to the default with a warning (fail open).
    pub(super) fn settle_model(creator: &C, supported: bool, model: Option<&str>) -> (Option<String>, Vec<Value>) {
        let catalog = || match model.map(|m| creator.model_in_catalog(m)) {
            Some(Ok(true)) => Catalog::Listed,
            Some(Ok(false)) => Catalog::Unlisted,
            _ => Catalog::Unavailable,
        };
        match verdict(model, supported, catalog) {
            Verdict::Keep => (model.map(str::to_owned), vec![]),
            Verdict::Fallback(reason) => (None, vec![warning(reason, model.unwrap_or_default())]),
        }
    }
}
