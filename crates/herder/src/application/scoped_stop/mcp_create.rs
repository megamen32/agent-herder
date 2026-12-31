//! Authenticated create + prompt application, using only trusted composition.
use crate::{application::scoped_stop::ScopedAuthority, auth::identity::Grant};
use std::sync::Arc;

#[path = "model_fallback.rs"]
pub(super) mod model_fallback;
mod construct;
mod helpers;
mod port;
#[cfg(test)]
mod model_id_tests;
#[cfg(test)]
use helpers::{EffortRefusal, REASONING_EFFORTS, first_message_settings, model_accepted, reasoning_effort_refusal, unknown_effort_error, effort_without_owner_error, valid_owner_model};

pub struct ScopedCreateApplication<C, I, G, R, D, P> {
    authority: Arc<ScopedAuthority>,
    instance_ref: String,
    named_cwd: Option<std::path::PathBuf>,
    // (principal, cwd restricted, model bound at create rather than on the first send)
    owner: Option<(String, bool, bool)>,
    grants: Vec<Grant>,
    creator: Arc<C>,
    issuer: Arc<I>,
    generations: Arc<G>,
    reader: Arc<R>,
    delivery: Arc<D>,
    policy: Arc<P>,
    retain_until: String,
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod delayed_named_tests;
