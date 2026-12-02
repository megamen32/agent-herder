//! Shared trusted-profile composition for local transports.
#[path = "native_reader.rs"]
mod native_reader;
#[path = "owner_codex_inventory.rs"]
mod owner_codex_inventory;
#[path = "owner_enroll.rs"]
pub mod owner_enroll;
#[path = "owner_coordination.rs"]
mod owner_coordination;
#[path = "owner_launch.rs"]
pub mod owner_launch;
#[path = "owner_multi.rs"]
pub mod owner_multi;
#[path = "owner_zcode.rs"]
mod owner_zcode;
#[path = "owner_native_opencode.rs"]
mod owner_native_opencode;
#[path = "owner_opencode.rs"]
mod owner_opencode;
#[path = "owner_claude.rs"]
mod owner_claude;
#[path = "claude_web_sessions.rs"]
mod claude_web_sessions;
#[path = "owner_policy.rs"]
mod owner_policy;
#[path = "owner_rag.rs"]
mod owner_rag;
#[path = "owner_reads.rs"]
mod owner_reads;
#[path = "owner_registration.rs"]
mod owner_registration;
#[path = "owner_extra_harnesses.rs"]
mod owner_extra_harnesses;
#[path = "owner_unavailable.rs"]
mod owner_unavailable;
#[path = "scoped_profile.rs"]
pub mod scoped_profile;

#[path = "owner_watch.rs"]
mod owner_watch;

#[path = "owner_callback_turns.rs"]
mod owner_callback_turns;

#[path = "owner_callbacks.rs"]
mod owner_callbacks;

#[path = "transcript_archive.rs"]
mod transcript_archive;

#[path = "transcript_digest.rs"]
mod transcript_digest;

use herder::application::scoped_stop::{
    automation_driver, mcp_task_server::ScopedTaskServer, wait_automation::DependencyRegistry,
};
use std::sync::Arc;

pub async fn server(
    opened: scoped_profile::OpenedOwner,
) -> Result<(ScopedTaskServer, impl Send + Sync), Box<dyn std::error::Error>> {
    let registry = Arc::new(DependencyRegistry::new());
    let binding = if opened.owner.is_extra_harness() {
        owner_unavailable::build(opened, registry.clone())?
    } else if owner_launch::has_native_opencode_binding(&opened.owner) {
        owner_native_opencode::build(opened, registry.clone()).await?
    } else if !opened.owner.has_native_codex_binding() && opened.owner.has_ahap_runner() {
        owner_opencode::build_with_registry(opened, registry.clone())?
    } else {
        owner_launch::build_with_registry(opened, registry.clone())?
    };
    registry.configure(vec![binding.source.clone()])?;
    automation_driver::start(vec![binding.driver_owner()])?;
    let bindings = Arc::new(vec![binding]);
    owner_callbacks::start(Arc::downgrade(&bindings));
    Ok((bindings[0].server.clone(), bindings))
}
