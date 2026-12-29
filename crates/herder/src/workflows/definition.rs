use super::*;
pub(super) mod file_format;
pub(super) mod store_cache;
mod repository;
mod release_sync;
#[cfg(test)]
pub(super) use release_sync::release_source_hash;
mod kinds;
#[cfg(test)]
#[path = "definition_tests.rs"]
mod tests;

pub use workflows_core::store_model::{BlockDefinition, WorkflowAutomation, WorkflowDefinition, WorkflowRevision};

pub(super) fn validate_definition(definition: &WorkflowDefinition) -> io::Result<()> {
    if definition.name.is_empty() || definition.name.len() > 128 || definition.source.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid workflow definition",
        ));
    }
    validate_source(&definition.source)
}

