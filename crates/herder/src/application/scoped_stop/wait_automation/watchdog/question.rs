//! Ask only after the receipt path ran out of evidence or the stall retry budget was exhausted.
use super::{Result, Scope, Store};
use crate::application::human_request::{Kind, Question};

pub(super) fn ask(store: &Store, scope: &Scope, key: &str, detail: &str) -> Result<()> {
    // The key names either the ambiguous effect or the input that exhausted the retry budget.
    // Repeated samples and restarts must not produce a second request.
    let key = format!("stall-question:{key}");
    store.create(
        scope,
        &key,
        &Question {
            kind: Kind::User,
            question: detail.into(),
            incident_ref: None,
            choices: Default::default(),
        },
    )?;
    Ok(())
}
