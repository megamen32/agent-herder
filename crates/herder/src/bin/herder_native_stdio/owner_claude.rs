//! Claude Code owner composition over the approved scoped AHAP adapter.

use super::{owner_opencode, owner_opencode::BoundOwner, scoped_profile::OpenedOwner};
use herder::application::scoped_stop::wait_automation::DependencyRegistry;
use std::sync::Arc;

pub(super) fn build_with_registry(
    opened: OpenedOwner,
    registry: Arc<DependencyRegistry>,
) -> Result<BoundOwner, Box<dyn std::error::Error>> {
    owner_opencode::build_with_registry(opened, registry)
}
