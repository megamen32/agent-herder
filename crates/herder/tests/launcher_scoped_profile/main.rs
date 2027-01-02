#![cfg(target_os = "linux")]
#![allow(dead_code)]
#[path = "../support/fixture_root.rs"]
mod fixture_root;
mod owner_enroll {
    pub use herder::adapters::profiles;
} // scoped_profile.rs expects the binary's re-export
#[path = "../../src/bin/herder_native_stdio/scoped_profile.rs"]
mod scoped_profile;
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};
use std::{
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

mod ahap_isolation;
mod ahap_public;
mod authority_store;
mod chatgpt_vibe;
mod claude_web_listing;
mod codex_cloud;
mod codex_links;
mod codex_primary_shared;
mod fake_opencode;
mod fast_agent_hand_out_recovery;
mod fast_agent_workflow;
mod hand_out;
mod opencode_archive;
mod opencode_messages;
mod opencode_wait;
mod wait_next_turn;
mod owner_exec_cwd;
mod owner_enroll_all;
mod owner_launcher;
mod recovery_flow;
mod sdk_profiles;
mod support;
mod zcode_writer_lease;

use recovery_flow::*;
use support::*;

#[path = "../connector/contract.rs"]
mod connector_contract;
