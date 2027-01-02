//! Fenced delivery adapter for an authenticated NativeServer application.
use super::task_reconcile::{ScopedReceiptReconciler, TaskReconciler};
use crate::{
    application::{
        delivery_keys::DeliveryKeyRegistry,
        reconcile::dispatch_payload_binding_with_sender,
        scoped_stop::{BoundedNativeHandoff, GateError, ScopedAuthority},
        target::{DeliverRequest, deliver_scoped},
    },
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource},
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeSessionReader, RequestKey, SendCommand, SendMode,
            SendPayload, SubmitError,
        },
        address::{InstanceRef, SessionRef},
    },
    error::Diagnostic,
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

mod drift;

/// All dependencies, the exact instance, grants and retention come from trusted
/// server composition, never from request metadata.
pub struct ScopedDeliverApplication<R, C> {
    authority: Arc<ScopedAuthority>,
    instance: InstanceRef,
    grants: Vec<Grant>,
    reader: Arc<R>,
    control: Arc<C>,
    retain_until: String,
    delivery_clock: Arc<dyn Fn() -> Result<String, ()> + Send + Sync>,
    delivery_mode: SendMode,
    automatic_continuation: bool,
    delivery_keys: Option<Arc<DeliveryKeyRegistry>>,
    policy: Option<Arc<dyn super::create_prompt::FreshSessionGrantPolicy + Send + Sync>>,
}

fn is_composed_delivery_mode(mode: SendMode) -> bool {
    matches!(mode, SendMode::Start | SendMode::Queue | SendMode::Current)
}

mod clock;
mod cloud;
mod handoff;
mod inherent;
mod port;
mod refusal;
#[cfg(test)]
mod tests;

use clock::now_ms;
use cloud::{cloud_delivery, cloud_delivery_child, cloud_request_accepted, delivery_suffix};
#[cfg(test)]
use cloud::cloud_delivery_status;
use handoff::KeyBoundHandoff;
use refusal::refusal_reason;

pub(super) use clock::utc_now;
