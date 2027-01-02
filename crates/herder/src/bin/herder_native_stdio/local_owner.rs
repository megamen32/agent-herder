//! Shared trusted-profile composition for local transports.
#[cfg(test)]
#[path = "test_support.rs"]
pub(crate) mod test_support;
#[path = "native_reader.rs"]
mod native_reader;
#[path = "owner_claude.rs"]
mod owner_claude;
#[path = "owner_codex_inventory.rs"]
mod owner_codex_inventory;
#[path = "owner_coordination.rs"]
mod owner_coordination;
#[path = "owner_enroll.rs"]
pub mod owner_enroll;
#[path = "owner_extra_harnesses.rs"]
mod owner_extra_harnesses;
#[path = "owner_exec.rs"]
mod owner_exec;
#[path = "owner_launch.rs"]
pub mod owner_launch;
#[path = "owner_multi.rs"]
pub mod owner_multi;
#[path = "owner_native_opencode.rs"]
mod owner_native_opencode;
#[path = "owner_opencode.rs"]
mod owner_opencode;
#[path = "owner_policy.rs"]
mod owner_policy;
#[path = "owner_refresh.rs"]
pub mod owner_refresh;
#[path = "owner_rag.rs"]
mod owner_rag;
#[path = "owner_reads.rs"]
mod owner_reads;
#[path = "owner_registration.rs"]
mod owner_registration;
#[path = "owner_unavailable.rs"]
mod owner_unavailable;
#[path = "owner_zcode.rs"]
mod owner_zcode;
#[path = "scoped_profile.rs"]
pub mod scoped_profile;

#[path = "owner_watch.rs"]
mod owner_watch;
#[path = "registry_cleanup.rs"]
mod registry_cleanup;
#[path = "archive_fallback.rs"]
mod archive_fallback;
#[path = "chat_registry.rs"]
mod chat_registry;
#[path = "registry_archive.rs"]
mod registry_archive;

#[path = "owner_callback_turns.rs"]
mod owner_callback_turns;

mod outboxes;
#[path = "owner_callbacks.rs"]
mod owner_callbacks;

/// The process was asked to stop: running parent-callback scans end after the child they are on.
pub fn stop_callback_scans() {
    owner_callbacks::stopping::request();
}

#[path = "transcript_archive.rs"]
mod transcript_archive;
#[path = "session_copies.rs"]
mod session_copies;

#[path = "transcript_digest.rs"]
mod transcript_digest;

use herder::application::scoped_stop::{
    automation_driver, mcp_task_server::ScopedTaskServer, wait_automation::DependencyRegistry,
};
use std::sync::Arc;

pub async fn server(
    opened: scoped_profile::OpenedOwner,
) -> Result<(ScopedTaskServer, impl Send + Sync), Box<dyn std::error::Error>> {
    opened.authority.enable_wal()?;
    let registry = Arc::new(DependencyRegistry::new());
    let message_prefix = opened.owner.callback_message_prefix.clone();
    use herder::application::scoped_stop::mcp_task_server::node_list_slots::{NODE_READ_SLOTS, NODE_SLOTS};
    let list_slots = herder::application::scoped_stop::mcp_task_server::node_list_slots::configured_node_list_slots(opened.owner.session_list_node_slots.as_ref());
    let fallback = opened.clone();
    let result = if opened.adapter_offline_at_launch() || opened.owner.is_extra_harness() {
        owner_unavailable::build(opened, registry.clone())
    } else if owner_launch::has_native_opencode_binding(&opened.owner) {
        owner_native_opencode::build(opened, registry.clone()).await
    } else if !opened.owner.has_native_codex_binding() && opened.owner.has_ahap_runner() {
        owner_opencode::build_with_registry(opened, registry.clone())
    } else {
        owner_launch::build_with_registry(opened, registry.clone())
    };
    let mut binding = match result {
        Ok(binding) => binding,
        Err(error) => {
            let reason = error.to_string();
            herder::qlog!("owner adapter startup unavailable cause={reason}");
            owner_unavailable::build_with_reason(fallback, registry.clone(), reason)?
        }
    };
    binding
        .server
        .set_node_slots(Arc::new(tokio::sync::Semaphore::new(NODE_SLOTS)));
    binding
        .server
        .set_node_read_slots(Arc::new(tokio::sync::Semaphore::new(NODE_READ_SLOTS)));
    binding
        .server
        .set_node_list_slots(Arc::new(tokio::sync::Semaphore::new(list_slots)));
    registry.configure(vec![binding.source.clone()])?;
    automation_driver::start(vec![binding.driver_owner()])?;
    // A single-profile process does not grow: its owner set stays as started.
    let roster = Arc::new(owner_multi::roster::Roster::new(vec![binding]));
    configure_callback_delivery(roster.owners().iter().map(|b| b.as_ref()), message_prefix);
    outboxes::start();
    owner_callbacks::start(Arc::downgrade(&roster));
    let server = roster.owners()[0].server.clone();
    Ok((server, roster))
}

/// create answers from this whether a named parent can be notified.
pub(super) fn configure_callback_delivery<'a>(
    owners: impl IntoIterator<Item = &'a owner_opencode::BoundOwner>,
    message_prefix: Option<String>,
) {
    herder::application::completion::configure_callback_delivery(
        callback_routes(owners),
        message_prefix,
    );
}

/// The callback routes of the owners whose adapter is up.
pub(super) fn callback_routes<'a>(
    owners: impl IntoIterator<Item = &'a owner_opencode::BoundOwner>,
) -> Vec<herder::application::completion::CallbackRoute> {
    routes_from(owners.into_iter().map(|owner| {
        (
            owner.adapter_available,
            owner.instance.node.0.clone(),
            owner.harness.clone(),
        )
    }))
}

/// Pure: one route per row whose adapter is up.
fn routes_from(
    rows: impl Iterator<Item = (bool, String, String)>,
) -> Vec<herder::application::completion::CallbackRoute> {
    rows.filter(|(available, _, _)| *available)
        .map(|(_, host, harness)| herder::application::completion::CallbackRoute { host, harness })
        .collect()
}

#[cfg(test)]
mod route_tests {
    use super::*;

    #[test]
    fn only_owners_with_an_adapter_get_a_route() {
        let rows = || {
            [
                (true, "a".to_string(), "opencode".to_string()),
                (false, "b".to_string(), "codex".to_string()),
            ]
            .into_iter()
        };
        let routes = routes_from(rows());
        assert_eq!(routes.len(), 1);
        assert_eq!((routes[0].host.as_str(), routes[0].harness.as_str()), ("a", "opencode"));
        assert!(routes_from(std::iter::empty()).is_empty());
    }
}
