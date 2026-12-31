//! Explicit single-principal local-owner composition. Never used by default.
use super::{native_reader::NativeReader, owner_enroll::profiles, owner_policy::OwnerPolicy, scoped_profile::OpenedOwner};
use herder::store::Writer;
use herder::{
    adapters::codex::{
        connection::CodexInstance,
        control::RequestReceiptLookup,
        create::CodexCreateControl,
        read::{CodexReader, QuotaConfigReader},
    },
    application::automation_jobs::JobRegistry,
    application::{
        fleet::relay::Relay,
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, BoundedNativeInterrupt, InterruptAttempt,
            ScopeGenerationIssuer, ScopedAuthority, automation_driver,
            create_prompt::FreshSessionGrantPolicy,
            mcp_create::ScopedCreateApplication,
            mcp_deliver::ScopedDeliverApplication,
            mcp_read::{IndexObservationSlot, ScopedMessageReader, ScopedReadApplication},
            mcp_stop::ScopedStopApplication,
            mcp_task_server::{ScopedCreateResolver, ScopedTaskServer},
            process_automation::ProcessAutomationApplication,
            registration::BoundedSessionProbe,
            session_autopilot::SessionAutopilot,
            session_recovery::{
                RecoveryDiscovery, RecoveryListing, RecoveryPage, RecoveryRunner, SessionRecovery,
            },
            wait_automation::{DependencyRegistry, DependencySource, WaitAutomationApplication},
        },
        target::{RegistryUnavailable, SessionRefIssuer},
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SendMode, SessionSnapshot, SubmitError,
        },
        address::{InstanceRef, NodeRef, SessionAddress, SessionRef},
    },
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
    workflows::WorkflowApplication,
    workflows::{
        CloudWorkflowCallback, WorkflowCompletionReader, WorkflowCreateResolver, WorkflowHost,
        WorkflowReadError,
    },
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};


#[path = "owner_launch/hook.rs"]
mod hook;
pub(super) use hook::*;
#[path = "owner_launch/ids.rs"]
mod ids;
pub(super) use ids::*;
#[path = "owner_launch/control.rs"]
mod control;
pub(super) use control::*;
#[path = "owner_launch/metadata_registration.rs"]
mod metadata_registration;
#[path = "owner_launch/workflow_host.rs"]
mod workflow_host;
pub(super) use workflow_host::*;
#[path = "owner_launch/native_session.rs"]
mod native_session;
pub(super) use native_session::*;
#[path = "owner_launch/waits.rs"]
mod waits;
pub(super) use waits::*;
#[path = "owner_launch/routing.rs"]
mod routing;
#[path = "owner_launch/question.rs"]
mod question;
#[path = "owner_launch/export.rs"]
mod export;
#[path = "owner_launch/app.rs"]
mod app;
pub(super) use app::*;
#[path = "owner_launch/boundary.rs"]
mod boundary;
pub(super) use boundary::*;
#[path = "owner_launch/serve.rs"]
mod serve;
pub use serve::*;
#[path = "owner_launch/build.rs"]
mod build;
pub use build::*;

#[path = "wait_registration.rs"]
mod wait_registration;
pub(super) use wait_registration::wait_registration_automation;

#[path = "owner_launch/queued.rs"]
mod queued;
#[cfg(test)]
#[path = "owner_recovery_receipt_tests.rs"]
mod receipt_tests;
#[cfg(test)]
#[path = "owner_launch_process_tests.rs"]
mod process_composition_tests;
