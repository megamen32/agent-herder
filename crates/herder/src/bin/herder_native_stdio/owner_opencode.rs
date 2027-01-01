//! Trusted owner composition for one pinned AHAP subprocess.
#[path = "owner_opencode/app.rs"]
mod app;
#[path = "owner_opencode/claude_questions.rs"]
mod claude_questions;
#[path = "owner_opencode/permission_reply.rs"]
mod permission_reply;
#[path = "owner_opencode/session_rename.rs"]
mod session_rename;
#[path = "owner_opencode/bound.rs"]
mod bound;
#[path = "owner_opencode/build.rs"]
mod build;
#[path = "owner_opencode/inventory.rs"]
mod inventory;
#[path = "owner_opencode/deliver.rs"]
mod deliver;
#[path = "owner_human_request.rs"]
pub(super) mod human_request;
#[path = "owner_opencode/probes.rs"]
mod probes;

use super::owner_policy::OwnerPolicy;
pub(super) use bound::merge_wait_status;
pub(super) use build::open_adapter;
pub use build::{build_standalone, build_with_registry, serve};
pub(super) use deliver::deliver_to_owner;
use herder::{
    adapters::ahap_opencode::AhapOpenCode,
    application::scoped_stop::{
        ScopedAuthority,
        automation_driver::AutomationTick,
        mcp_task_server::ScopedTaskServer,
        process_automation::ProcessAutomationApplication,
        wait_automation::{DependencySource, WaitAutomationApplication},
    },
    auth::identity::{ConnectionIdentity, Grant},
    domain::{adapter::SendMode, address::InstanceRef},
    mcp::{
        catalog::{self, DeliveryPeer},
        transport::ApplicationPort,
    },
};
use std::sync::Arc;

struct RegistrationProbe {
    adapter: Arc<AhapOpenCode>,
    zcode_store: Option<super::owner_zcode::Store>,
    instance: InstanceRef,
    harness: String,
}
struct Messages(Arc<AhapOpenCode>);
struct App {
    models: super::owner_policy::models::Reader,
    native_queue: Option<super::owner_zcode::NativeQueue>,
    zcode_store: Option<super::owner_zcode::Store>,
    /// ZCode keeps MCP servers and skills in its own files.
    extension_files: Option<herder::adapters::harness_files::FileHarness>,
    claude_hooks: Option<herder::adapters::hook_profiles::inventory::ClaudeProfile>,
    registration_probe: RegistrationProbe,
    authority: Arc<ScopedAuthority>,
    instance: InstanceRef,
    harness: String,
    grants: Vec<Grant>,
    policy: Arc<OwnerPolicy>,
    adapter: Arc<AhapOpenCode>,
    delivery_mode: SendMode,
    create: Arc<dyn ApplicationPort>,
    deliver: Arc<dyn ApplicationPort>,
    automation: Arc<dyn ApplicationPort>,
    waits: Arc<WaitAutomationApplication>,
    process: Option<Arc<ProcessAutomationApplication>>,
    resources: Option<Arc<dyn ApplicationPort>>,
    /// When the last registration of the whole inventory began.
    inventory: Arc<tokio::sync::Mutex<Option<std::time::Instant>>>,
}
pub(super) struct CallbackCodex {
    pub control: Arc<herder::adapters::codex::control::CodexControl>,
    pub reader: Arc<std::sync::Mutex<herder::adapters::codex::read::CodexReader>>,
}
pub struct BoundOwner {
    pub(super) callback_mode: Option<catalog::DeliveryMode>,
    pub(super) callback_control: Option<CallbackCodex>,
    pub(super) callback_events: Option<herder::adapters::opencode::connection::OpenCodeConnection>,
    pub adapter_available: bool,
    pub canonical_chat_owner: bool,
    pub workflow_engine: bool,
    pub legacy_workflow_owner: bool,
    pub autopilot:
        Option<Arc<herder::application::scoped_stop::session_autopilot::SessionAutopilot>>,
    pub harness: String,
    pub session_recovery: Option<Arc<dyn AutomationTick>>,
    pub process: Option<Arc<ProcessAutomationApplication>>,
    pub waits: Arc<WaitAutomationApplication>,
    pub source: Arc<DependencySource>,
    pub identity: ConnectionIdentity,
    pub server: ScopedTaskServer,
    pub policy: Arc<OwnerPolicy>,
    pub instance: InstanceRef,
    pub caller_session: Option<DeliveryPeer>,
    pub(super) startup_reason: Option<String>,
    /// Refresh facts of the runner behind this owner (see owner_refresh).
    pub seat: super::owner_refresh::seat::SeatInfo,
}
