//! One-shot universal waits in the canonical authority.
pub use super::wait_sources::{
    ContinuationCheck, DependencyRegistry, DependencySource, NativeOwner, NativeTurn,
    NativeTurnReader, NativeTurnStatus, native_turn,
};
use super::{
    GateError, ScopedAuthority,
    automation_driver::AutomationTick,
    recovery_handoff::LegacyRecoveryHandoff,
    session_recovery::RecoveryListing,
    wait_sources::{self, SessionProof},
};
use crate::{
    application::{
        browser_chat_parent::CloudCallbackSender,
        claude_web_parent::{ClaudeWebParent, cloud_wait_session},
    },
    auth::identity::{ConnectionIdentity, Grant},
    domain::address::{InstanceRef, SessionAddress, SessionRef},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
    store::{Writer, intents::SettingAdmission},
};
use chrono::{DateTime, Datelike, SecondsFormat, Timelike, Utc};
use rmcp::model::CallToolResult;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File, OpenOptions},
    future::Future,
    io,
    os::{
        fd::AsRawFd,
        unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use urlobservation::UrlObservation;
mod access;
mod change;
mod create;
mod cron;
mod helpers;
mod port;
mod reconcile;
mod request_validation;
mod rule;
mod status;
mod stop;
mod wake_lock;
use cron::next_cron_fire;
pub use cron::{CronSchedule, parse_cron};
pub(super) use helpers::hex;
use helpers::{error, now_ms, reject_cycle, utc_millis};
use port::cloud_failure_phase;
use rule::{WaitRule, WaitState};
pub(super) use stop::{cancel_for_stop, migration_origin_key, wake_cancelled};
use wake_lock::wake_lock;
mod ensure;
mod passive;
mod persistence;
mod projection;
pub use projection::armed_session_wait_edges;
mod external_projection;
pub use external_projection::{ExternalWaitProjection, EXTERNAL_WAIT_LIMIT};
#[path = "resume_after.rs"]
pub mod resume_after;
#[path = "wait_url_observation.rs"]
mod urlobservation;
mod watchdog;
use resume_after::{Wait, check_retry, deadline, recover};
type Result<T> = std::result::Result<T, &'static str>;
const CONTINUATION_UNSUPPORTED: &str = "automatic_continuation_unsupported";

pub struct WaitAutomationApplication {
    authority: Arc<ScopedAuthority>,
    source: Arc<DependencySource>,
    registry: Arc<DependencyRegistry>,
    deliver: Arc<dyn ApplicationPort>,
    delivery_mode: catalog::DeliveryMode,
    reconciler: Arc<dyn super::task_reconcile::TaskReconciler>,
    policy: Arc<dyn super::create_prompt::FreshSessionGrantPolicy + Send + Sync>,
    automatic_continuation: AtomicBool,
    recovery_handoff: Option<(LegacyRecoveryHandoff, Arc<dyn RecoveryListing>)>,
    workflow_jobs: Option<Arc<crate::application::automation_jobs::JobRegistry>>,
    external_runtime_available: bool,
    watchdog: Option<watchdog::Watchdog>,
    watchdog_schedule: watchdog::schedule::Schedule,
}
#[path = "wait_evidence.rs"]
mod wait_evidence;
use wait_evidence::workflow_completion_evidence;

#[cfg(test)]
#[path = "wait_evidence_tests.rs"]
mod workflow_evidence_tests;

#[cfg(test)]
mod cloud_failure_tests {
    use super::*;

    #[test]
    pub(super) fn confirmed_pre_send_failure_rearms_but_unknown_send_does_not() {
        assert_eq!(
            cloud_failure_phase(&crate::application::completion::ParentSinkError::unknown(
                "cloud_sender_unreachable"
            )),
            "armed"
        );
        assert_eq!(
            cloud_failure_phase(&crate::application::completion::ParentSinkError::unknown(
                "browser_chat_send_unconfirmed"
            )),
            "delivery_unknown"
        );
    }
}
