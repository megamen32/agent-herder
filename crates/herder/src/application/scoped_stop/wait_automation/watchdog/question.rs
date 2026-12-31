//! Ask only after the receipt path ran out of evidence or the stall retry budget was exhausted.
use super::{Result, Scope, Store};
use crate::application::human_request::{Kind, Question};

pub(super) fn ask(store: &Store, scope: &Scope, key: &str, detail: &str) -> Result<()> {
    // Keep an ambiguous continuation's key so the watchdog can see when its
    // question was answered. A repeated sample must not create another request.
    store.create(
        scope,
        key,
        &Question {
            kind: Kind::User,
            question: detail.into(),
            incident_ref: None,
            choices: Default::default(),
        },
    )?;
    Ok(())
}
