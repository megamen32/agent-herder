//! Shared building blocks for the Herder daemon.

/// What this binary calls itself to MCP clients: the release tag or `dev-<commit>` that CI put
/// into the build, the crate version for a local build.
pub const VERSION: &str = build_version(option_env!("HERDER_RELEASE_VERSION"), env!("CARGO_PKG_VERSION"));

const fn build_version(release: Option<&'static str>, package: &'static str) -> &'static str {
    match release {
        Some(version) if !version.is_empty() => version,
        _ => package,
    }
}

#[cfg(test)]
mod version_tests {
    #[test]
    fn a_ci_build_reports_its_release() {
        assert_eq!(super::build_version(Some("v0.3.0"), "0.1.0"), "v0.3.0");
        assert_eq!(super::build_version(Some(""), "0.1.0"), "0.1.0");
        assert_eq!(super::build_version(None, "0.1.0"), "0.1.0");
    }
}

pub(crate) mod child_env;
pub mod owner_profile_list;
pub mod owner_profile_merge;
#[cfg(unix)]
pub mod protected_read;
pub mod pr_patch;
#[cfg(test)]
pub(crate) mod test_ports;
pub mod adapters {
    pub mod activity_statistics;
    pub mod limit_files;
    pub mod openchamber_project;
    mod legacy_autopilot;
    pub mod omniroute_credits;
    pub mod opencode_auth;
    pub mod opencodex_live_quota;
    pub mod openrouter_credits;
    pub mod quota_envelope;
    pub mod plan_pool;
    pub mod quota_providers;
    #[cfg(unix)]
    pub mod worker_accounts;
    #[cfg(unix)]
    pub mod worker_usage;
    pub(crate) use legacy_autopilot::legacy_autopilot_harness;
    pub mod ahap;
    pub mod ahap_contract;
    pub mod ahap_dispatch;
    pub mod ahap_opencode;
    pub mod browser;
    pub mod cdp;
    pub mod claude;
    pub mod fast_agent;
    pub mod fast_agent_port;
    pub mod profiles;
    pub mod qoder;
    pub mod minimax_code {
        pub mod read;
    }
    pub mod acp_port;
    pub mod hermes_port;
    pub mod qoder_port;
    pub mod codex {
        pub mod ahap_projection;
        pub mod connection;
        pub mod control;
        pub mod create;
        pub mod inventory;
        #[cfg(target_os = "linux")]
        pub mod isolated_worker;
        pub mod read;
    }
    pub mod opencode {
        pub mod connection;
        pub mod control;
        pub mod archive;
        pub mod interrupt;
        pub mod create;
        pub mod extension_edit;
        pub mod extension_files;
        pub mod extension_set;
        pub mod extensions;
        pub mod read;
        mod recovery_quota;
        pub mod watchdog;
    }
    pub mod chatgpt;
    pub mod deepseek;
    pub mod external_registry;
    pub mod legacy_launcher;
    pub(crate) mod limit_resets;
    pub mod caller_meta;
    pub mod unfinished;
    pub mod zai;
    pub mod zcode {
        pub mod admission;
        pub mod admission_read;
        pub mod ahap_config;
        pub mod ahap_projection;
        pub mod cold_continuation;
        pub mod cold_handoff;
        pub mod cold_send;
        pub mod send_attachments;
        pub mod send_plan;
        pub mod send_sync;
        pub mod write_route;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        pub mod write_serve;
        pub mod cold_read;
        pub mod app_server;
        pub mod archive;
        pub mod connection;
        pub mod create;
        pub mod create_args;
        pub mod create_flow;
        pub mod create_mcp;
        pub mod create_model;
        pub mod create_pin;
        pub mod create_project;
        pub mod directory;
        pub mod human_stop;
        pub mod message_view;
        pub mod native_api;
        pub mod native_transcript;
        pub mod native_transcript_db;
        pub mod stored_messages;
        pub mod official_overlay;
        pub mod events;
        pub mod events_edge;
        pub mod permission_rpc;
        pub mod permissions;
        pub mod official_running;
        pub mod official_running_edge;
        pub mod raw_transcript;
        pub mod read;
    }
}
pub mod application {
    pub mod lock_blip;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod adapter_lease;
    pub mod autopilot_hold;
    pub mod automation_jobs;
    pub mod browser_chat_parent;
    pub(crate) mod browser_mcp;
    pub mod cadence;
    pub mod log_queue;
    #[cfg(unix)]
    pub mod session_mirror;
    pub mod read_census;
    pub mod claude_project_export;
    pub mod claude_web_parent;
    pub mod codex_cloud;
    pub mod completion;
    pub mod completion_message;
    pub mod codex_create_options;
    pub mod excerpt;
    pub mod coordination;
    pub mod cron_schedule;
    pub mod delivery_keys;
    pub mod found_keys;
    pub mod found_keys_hook;
    pub mod fleet;
    pub mod harness_hook;
    pub mod human_request;
    pub mod interface_quota;
    pub mod launcher_admission;
    pub mod launcher_cold;
    pub mod launcher_context;
    pub mod launcher_facade;
    pub mod launcher_identity;
    pub mod launcher_judge;
    pub mod launcher_models;
    pub mod launcher_mutation;
    pub mod launcher_observation;
    pub mod launcher_plan;
    pub mod launcher_quota;
    pub mod limit_resets;
    pub mod launcher_read;
    pub mod launcher_registry;
    pub mod launcher_settings;
    pub mod launcher_turn;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod lease_command;
    pub mod lease_queue;
    pub mod list;
    pub mod model_quotas;
    pub mod models;
    pub mod plan_accounts;
    pub mod plan_credentials;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod process_bindings;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod process_diagnostics;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod process_evidence;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod lease_announce;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod lease_turn;
    // Installed process-owner registry/lease application requires the same
    // canonical bindings and private owner store as its native runtime.
    // OS process identity/telemetry cannot establish a resource claim.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod process_resources;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod project_release_bridge;
    pub mod provider_failure;
    pub mod recent;
    pub mod reconcile;
    pub mod resource;
    pub mod router_quota;
    pub mod gate_error;
    pub mod interrupt_contract;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub mod scoped_stop;
    pub mod session_children;
    pub mod settings;
    pub mod target;
    pub mod target_gate;
    pub mod text_commands;
    pub mod workspace;
}
pub mod auth {
    pub mod identity;
}
pub mod cli;
pub mod config;
pub mod domain {
    pub mod adapter;
    pub mod address;
    pub mod attachment;
    pub mod auto_continue;
    pub mod completion;
    pub mod extension_change;
    pub mod extensions;
    pub mod harness_caps;
    pub mod lease_holder;
    pub mod recovery;
    pub mod resource;
    pub mod stall_watchdog;
    pub mod transcript;
    pub mod turn_settings;
    pub mod poll_backoff;
    pub mod session_title;
    pub mod unfinished;
    pub mod unobserved;
}

pub mod process_identity;
pub mod process_request;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod process;
/// Windows currently exposes only native read-only identity. There is no
/// Windows execution, authority, stop or storage backend in this module.
#[cfg(windows)]
pub mod process {
    pub use crate::process_identity::{
        ProcessIdentity, ProcessObservation, capture_process,
        observe_process as observe_process_for_node, read_process_resources, ProcessResourceSample,
    };
}

pub mod deepseek_workflow;
pub mod error;
pub mod json_file;
pub mod search;
pub mod store;
pub mod workflow_resource;
pub mod workflows;

pub mod ownership {
    pub mod claim;
    pub mod manifest;
    pub mod migration_hold;
    pub mod release_receipt;
    pub mod release_runner;
    pub mod resource;
}

pub mod mcp {
    pub mod await_turn;
    pub mod catalog;
    pub mod catalog_watch;
    pub mod lax_int;
    pub mod limits;
    pub mod transport;
}

extern crate self as herder;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "bin/herder_native_stdio/local_owner.rs"]
pub mod local_owner;
pub mod rag;
