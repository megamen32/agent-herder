//! Deterministic replay of workflow JavaScript.
//!
//! The JavaScript guest only sees synchronous journal lookups wrapped in
//! native promises. A missing lookup leaves that promise unresolved, so the
//! host can discard the runtime and resume from the beginning after a result
//! is recorded.

use crate::{
    adapters::ahap_dispatch::manifest,
    domain::harness_caps::{leader_model, workflow_target},
    application::automation_jobs::{JobRecord, JobRegistry, JobState, Newest, listed},
    auth::identity::ConnectionIdentity,
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use futures_util::stream::{self, StreamExt};
use rmcp::model::CallToolResult;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

mod deepseek;
mod opencode_model_quota;
mod remote_opencode; mod ask_accepted; mod busy_retry;
pub mod native_exec; mod guest; pub use guest::run_step; use guest::{key_scheme, run_step_interruptible}; #[cfg(test)] use guest::run_step_with_ask_keys; #[cfg(test)] use guest::PRELUDE; mod schedule; mod cron_host; mod cron_watch; pub use cron_watch::{CronHealth, CronWatch}; use schedule::*; mod provider_error; mod retry; mod timers; use provider_error::{AskError, classify, session_is_gone, quota_reset_ms, has_status}; use retry::{retry_at, retry_decision, RetryDecision}; use timers::timer_deadlines; mod state; mod state_store; use state::apply_state_write; mod graph; pub use graph::{definition_graph, execution_graph}; mod blocks; mod block_store; pub use block_store::BlockRepository; pub use blocks::{compose_source, github_wait_ci, resource_wait, bezbrowser_wait_inbox}; use blocks::{validate_fragment, block_declaration}; mod facade; mod compiler; pub use compiler::{validate_source, compile_workflow}; use facade::FACADE_DTS; #[cfg(test)] use compiler::{typescript_module, TYPESCRIPT_DRIVER};
pub mod native_policy; mod definition; mod builtins; mod trigger_bridge; pub use definition::{WorkflowDefinition, WorkflowRevision, WorkflowAutomation, BlockDefinition}; use definition::validate_definition; #[cfg(test)] use definition::release_source_hash; use builtins::{BUILTIN_PREFIX, builtin_workflows}; use trigger_bridge::{source_export_object, workflow_triggers_from_source};
#[cfg(test)]
use crate::auth::identity::Caller;
use native_exec::NativeExec;
use tokio::io::{AsyncRead, AsyncReadExt};
#[cfg(target_os = "linux")]
mod coderabbit;
mod dispatch; mod dispatch_decide; mod cut_call; mod goal_set_cut; pub mod fleet_route; pub(crate) mod autopilot; mod immediate_host; use immediate_host::*; use workflows_core::receipts::*; use workflows_core::journal::{journal_has_unconfirmed_effect, unconfirmed_external_effect}; mod journal; mod resume; pub use journal::{JournalValue, JournalSettlement}; use journal::{sequence_journal, stamp_journal}; pub use resume::resume_journal; use resume::native_resume_journal;

mod webhook;
pub use webhook::*;
mod core_types;
pub use core_types::*;
mod read_selection;
mod read_error;
pub use read_error::*;
mod callbacks;
pub use callbacks::*;

mod registry;
pub use registry::*;
mod question_parse;
pub use question_parse::*;
mod effort;
use effort::*;
mod structured;
pub use structured::*;

mod http;
use http::*;
mod browser_relay;
pub use browser_relay::*;
mod remote_poll; mod remote_pace; use remote_pace::*;
pub use remote_poll::*;
mod sent_prompt;
mod ask_timing;
pub use ask_timing::*;
mod app_types;
pub use app_types::*;

mod util;
use util::*;
mod git;
use git::*;
mod git_branches;
use git_branches::*;
mod run_view;
mod run_query;
use run_view::*;
mod port;
pub mod runtime_mount;
mod kinds_view;
use kinds_view::{SaveRequest, save_request};

mod app_artifacts;
mod app_open;
mod admission_receipts;
mod app_admit;
use admission_receipts::{DefaultReceiptKeys, request_key_conflicts, select_default_receipt};
mod app_resume;
mod resume_dispatch_guard;

mod app_tick;
mod archive_policy;
mod handoff;
mod archive_sweep;
mod app_resource;
mod app_cancel;
mod cancel_pause;
mod app_record;
mod app_immediate;
#[cfg(unix)]
mod memory_tidy;

mod app_answer;
mod hand_out_revision;
mod app_leader;
mod app_form;
pub use app_form::FormReply;
mod app_question;
mod app_coordinator_question;
mod app_ask_poll;

mod app_dispatch;
mod ask_target;
mod app_ask_fail;
#[path = "workflow_http_policy.rs"] mod http_policy; use http_policy::request::{WorkflowHttpRequest, MaterializedHttpRequest, validate_http_url_with_policy, pinned_target, materialize_http_request}; pub use http_policy::request::validate_http_url;
#[path = "workflow_event_merge.rs"] mod event_merge;
#[path = "workflow_immediate_receipts.rs"] mod immediate_receipts;
#[path = "workflow_questions.rs"] mod questions;

#[cfg(test)]
mod tests;

pub use autopilot::{InstanceSource, publish_running_source};
