//! Readback of a dispatching intent never grants permission to submit again.
use crate::domain::adapter::{NativeReceipt, NativeSessionReader, Observation, SendPayload};
use crate::domain::address::{InstanceRef, SessionAddress};
use crate::mcp::catalog::DeliveryPeer;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

/// SHA-256 of canonical, versioned JSON for the exact native submission.
/// The intent must be prepared with this value before invoking the dispatcher.
pub fn dispatch_payload_binding<'a>(
    plan: &crate::domain::adapter::DispatchPlan,
    message: impl Into<SendPayload<'a>>,
) -> String {
    use crate::domain::adapter::SendMode;
    let mode = match plan.mode {
        SendMode::Current => "current",
        SendMode::Queue => "queue",
        SendMode::Start => "start",
    };
    let input = (
        1u8,
        &plan.target,
        mode,
        &plan.expected_turn,
        message.into().binding(),
    );
    let bytes = serde_json::to_vec(&input).expect("serializing a dispatch plan cannot fail");
    binding_hash("sha256-dispatch-v1:", &bytes)
}

/// Sender is durable attribution, not effect identity or authorization. Keep
/// it out of the payload hash so a repeated envelope from another attributed
/// peer returns the original receipt without changing the native effect.
pub fn dispatch_payload_binding_with_sender<'a>(
    plan: &crate::domain::adapter::DispatchPlan,
    message: impl Into<SendPayload<'a>>,
    sender: Option<&DeliveryPeer>,
) -> String {
    let _ = sender;
    dispatch_payload_binding(plan, message)
}

pub(crate) fn create_payload_binding(
    instance: &InstanceRef,
    specification: SendPayload<'_>,
) -> String {
    let bytes = serde_json::to_vec(&(1u8, instance, specification.binding()))
        .expect("instance and create payload serialize");
    binding_hash("create-v1:", &bytes)
}

pub(super) fn binding_hash(prefix: &str, bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(prefix.len() + 64);
    out.push_str(prefix);
    for byte in sha256(bytes) {
        write!(out, "{byte:02x}").expect("writing to String cannot fail");
    }
    out
}

fn sha256(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).into()
}

#[derive(Debug, PartialEq, Eq)]
pub enum DurableDispatch {
    Admitted(NativeReceipt),
    TurnFailed { receipt: Option<NativeReceipt>, reason: String },
    /// A verified hold won the gate before the native handoff: no send occurred.
    StoppedBeforeHandoff,
    /// The native control proved no submission occurred; the key remains consumed.
    DefinitelyNotSent(Option<&'static str>),
    Unknown,
    BrowserOutcomeUnknown(crate::domain::adapter::BrowserSendDiagnostic),
    NotClaimed,
}

impl crate::store::Writer {
    /// Uses this writer's fenced connection; the target binding must be authoritative.
    pub async fn dispatch_once<C: crate::domain::adapter::NativeSessionControl>(
        &mut self,
        binding: &ReceiptBinding<'_>,
        plan: crate::domain::adapter::DispatchPlan,
        message: &str,
        now: &str,
        control: &C,
    ) -> rusqlite::Result<DurableDispatch> {
        dispatch_once(self.connection_mut(), binding, plan, message, now, control).await
    }

    /// Only call after the previous dispatcher is known to have stopped.
    pub fn recover_missing_receipt(
        &mut self,
        intent_id: &str,
        now: &str,
    ) -> rusqlite::Result<MissingReceiptRecovery> {
        recover_missing_receipt(self.connection_mut(), intent_id, now)
    }

    pub fn load_native_receipt(
        &self,
        binding: &ReceiptBinding<'_>,
    ) -> rusqlite::Result<StoredReceipt> {
        load_native_receipt(self.connection(), binding)
    }
}

/// Claim the exact stored intent before a single call to the supplied control.
/// Requires the authoritative target resolution and a control implementation
/// whose returned admission belongs to this invocation. On any uncertainty no
/// second send is attempted. Callers must never run crash recovery while a
/// previous dispatcher is still active for this intent.
pub async fn dispatch_once<C: crate::domain::adapter::NativeSessionControl>(
    connection: &mut Connection,
    binding: &ReceiptBinding<'_>,
    plan: crate::domain::adapter::DispatchPlan,
    message: &str,
    now: &str,
    control: &C,
) -> rusqlite::Result<DurableDispatch> {
    let _ = (connection, plan, message, now, control);
    if !valid_binding(binding) {
        return Ok(DurableDispatch::NotClaimed);
    }
    // Unguarded callers, including pre-v3/imported targets, cannot submit.
    // ScopedAuthority::claim + handoff is the only authorized path.
    Err(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_AUTH),
        Some("scoped HumanStop authority is required".into()),
    ))
}

/// The caller must resolve target_ref to address from an authoritative mapping;
/// neither this type nor the opaque target column establishes that mapping.
#[derive(Clone, Copy)]
pub struct ReceiptBinding<'a> {
    pub intent_id: &'a str,
    pub principal: &'a str,
    pub target_ref: &'a str,
    pub request_key: &'a str,
    pub address: &'a SessionAddress,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ReceiptEnvelope {
    version: u8,
    intent_id: String,
    principal: String,
    target_ref: String,
    request_key: String,
    address: SessionAddress,
    native_id: String,
    /// Optional attribution from the action-less universal envelope. Older
    /// receipts omit this field and remain readable.
    #[serde(default)]
    sender: Option<DeliveryPeer>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StoreReceipt {
    Stored,
    AlreadyStored,
    Mismatch,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StoredReceipt {
    Found(NativeReceipt),
    Unknown,
}

fn valid_binding(b: &ReceiptBinding<'_>) -> bool {
    [
        b.intent_id,
        b.principal,
        b.target_ref,
        b.request_key,
        &b.address.instance.node.0,
        &b.address.instance.instance_id,
        &b.address.native_session_id,
    ]
    .iter()
    .all(|v| !v.is_empty() && v.len() <= 4096)
}

fn valid_peer(peer: &DeliveryPeer) -> bool {
    [&peer.host_id, &peer.harness, &peer.native_session_id]
        .iter()
        .all(|value| {
            !value.is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
        })
}

fn envelope(
    b: &ReceiptBinding<'_>,
    receipt: &NativeReceipt,
    sender: Option<&DeliveryPeer>,
) -> Option<ReceiptEnvelope> {
    if !valid_binding(b)
        || receipt.target != *b.address
        || receipt.native_id.is_empty()
        || receipt.native_id.len() > 4096
        || sender.is_some_and(|peer| !valid_peer(peer))
    {
        return None;
    }
    Some(ReceiptEnvelope {
        version: 1,
        intent_id: b.intent_id.into(),
        principal: b.principal.into(),
        target_ref: b.target_ref.into(),
        request_key: b.request_key.into(),
        address: b.address.clone(),
        native_id: receipt.native_id.clone(),
        sender: sender.cloned(),
    })
}

fn decode_receipt_envelope(raw: &str, b: &ReceiptBinding<'_>) -> Option<ReceiptEnvelope> {
    if raw.len() > 65536 || !valid_binding(b) {
        return None;
    }
    let value: ReceiptEnvelope = serde_json::from_str(raw).ok()?;
    if value.version != 1
        || value.intent_id != b.intent_id
        || value.principal != b.principal
        || value.target_ref != b.target_ref
        || value.request_key != b.request_key
        || value.address != *b.address
        || value.native_id.is_empty()
        || value.native_id.len() > 4096
        || value.sender.as_ref().is_some_and(|peer| !valid_peer(peer))
    {
        return None;
    }
    Some(value)
}

fn decode_receipt(raw: &str, b: &ReceiptBinding<'_>) -> Option<NativeReceipt> {
    let value = decode_receipt_envelope(raw, b)?;
    Some(NativeReceipt {
        target: value.address,
        native_id: value.native_id,
    })
}

/// Encode trusted native readback for a caller that already holds the fenced
/// transaction and has compared the complete intent snapshot after native I/O.
pub(crate) fn encode_native_receipt(
    binding: &ReceiptBinding<'_>,
    receipt: &NativeReceipt,
) -> Option<String> {
    encode_native_receipt_with_sender(binding, receipt, None)
}
pub(crate) fn encode_native_receipt_with_sender(binding: &ReceiptBinding<'_>, receipt: &NativeReceipt, sender: Option<&DeliveryPeer>) -> Option<String> {
    let raw = serde_json::to_string(&envelope(binding, receipt, sender)?).ok()?;
    (raw.len() <= 65536).then_some(raw)
}

/// Save a receipt only for the exact durable intent; never replace existing evidence.
/// The caller supplies a fenced writer connection, an authoritatively resolved
/// binding and the actual receipt of this request. This format is not a signature
/// and cannot establish native origin or bind an untrusted receipt to a request.
pub fn store_native_receipt(
    connection: &mut Connection,
    b: &ReceiptBinding<'_>,
    receipt: &NativeReceipt,
    now: &str,
) -> rusqlite::Result<StoreReceipt> {
    store_native_receipt_with_sender(connection, b, receipt, now, None)
}

/// Save a native receipt with optional envelope attribution. The sender is
/// durable receipt metadata and never participates in authorization.
pub fn store_native_receipt_with_sender(
    connection: &mut Connection,
    b: &ReceiptBinding<'_>,
    receipt: &NativeReceipt,
    now: &str,
    sender: Option<&DeliveryPeer>,
) -> rusqlite::Result<StoreReceipt> {
    let Some(expected) = envelope(b, receipt, sender) else {
        return Ok(StoreReceipt::Mismatch);
    };
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row: Option<Option<String>> = tx.query_row(
        "SELECT native_receipt FROM intents WHERE intent_id=?1 AND principal=?2 AND target=?3 AND request_key=?4 AND state IN ('dispatching','admitted','unknown')",
        params![b.intent_id, b.principal, b.target_ref, b.request_key], |row| row.get(0)).optional()?;
    let result = match row {
        None => StoreReceipt::Mismatch,
        Some(Some(raw)) => {
            if decode_receipt(&raw, b).as_ref() == Some(receipt)
                && decode_receipt_envelope(&raw, b)
                    .is_some_and(|stored| stored.sender == sender.cloned())
            {
                StoreReceipt::AlreadyStored
            } else {
                StoreReceipt::Mismatch
            }
        }
        Some(None) => {
            let raw = serde_json::to_string(&expected)
                .expect("receipt envelope contains only strings and an integer");
            if raw.len() > 65536 {
                StoreReceipt::Mismatch
            } else {
                tx.execute("UPDATE intents SET native_receipt=?2, updated_at=?3 WHERE intent_id=?1 AND native_receipt IS NULL", params![b.intent_id, raw, now])?;
                StoreReceipt::Stored
            }
        }
    };
    tx.commit()?;
    Ok(result)
}

/// Read only the sender attribution stored in the exact durable receipt.
/// A missing sender is valid for the legacy action-based delivery path.
pub fn load_receipt_sender(
    connection: &Connection,
    b: &ReceiptBinding<'_>,
) -> rusqlite::Result<Option<DeliveryPeer>> {
    if !valid_binding(b) {
        return Ok(None);
    }
    let raw: Option<Option<String>> = connection.query_row(
        "SELECT native_receipt FROM intents WHERE intent_id=?1 AND principal=?2 AND target=?3 AND request_key=?4 AND state IN ('dispatching','admitted','unknown','confirmed','rejected')",
        params![b.intent_id, b.principal, b.target_ref, b.request_key], |row| row.get(0)).optional()?;
    Ok(raw
        .flatten()
        .and_then(|raw| decode_receipt_envelope(&raw, b))
        .and_then(|receipt| receipt.sender))
}

/// A missing, invalid or differently bound receipt is UNKNOWN, never evidence to resend.
pub fn load_native_receipt(
    connection: &Connection,
    b: &ReceiptBinding<'_>,
) -> rusqlite::Result<StoredReceipt> {
    if !valid_binding(b) {
        return Ok(StoredReceipt::Unknown);
    }
    let raw: Option<Option<String>> = connection.query_row(
        "SELECT native_receipt FROM intents WHERE intent_id=?1 AND principal=?2 AND target=?3 AND request_key=?4 AND state IN ('dispatching','admitted','unknown','confirmed','rejected')",
        params![b.intent_id, b.principal, b.target_ref, b.request_key], |row| row.get(0)).optional()?;
    Ok(
        match raw.flatten().and_then(|raw| decode_receipt(&raw, b)) {
            Some(receipt) => StoredReceipt::Found(receipt),
            None => StoredReceipt::Unknown,
        },
    )
}

/// Read back only the exact stored receipt; this interface cannot submit.
pub async fn reconcile_stored_receipt<R: NativeSessionReader>(
    connection: &Connection,
    b: &ReceiptBinding<'_>,
    reader: &R,
) -> rusqlite::Result<Reconciliation> {
    Ok(match load_native_receipt(connection, b)? {
        StoredReceipt::Found(receipt) => reconcile_dispatching(reader, Some(&receipt)).await,
        StoredReceipt::Unknown => Reconciliation::Unknown,
    })
}

/// A recovery result is never permission to dispatch again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingReceiptRecovery {
    Unknown,
    /// A stored receipt requires the separately bound read-only reconciliation path.
    ReceiptNeedsDecoding,
    NotFound,
    NotRecoverable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IntentRecoveryState {
    state: String,
    has_receipt: bool,
}

impl IntentRecoveryState {
    fn new(state: impl Into<String>, has_receipt: bool) -> Self {
        Self {
            state: state.into(),
            has_receipt,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MissingReceiptDecision {
    MarkUnknown,
    Unknown,
    ReceiptNeedsDecoding,
    NotFound,
    NotRecoverable,
}

fn missing_receipt_recovery_decision(
    recovery: Option<IntentRecoveryState>,
) -> MissingReceiptDecision {
    use MissingReceiptDecision::*;

    match recovery {
        None => NotFound,
        Some(state)
            if state.has_receipt
                && matches!(state.state.as_str(), "dispatching" | "admitted" | "unknown") =>
        {
            ReceiptNeedsDecoding
        }
        Some(state) if state.state == "unknown" => Unknown,
        Some(state) if matches!(state.state.as_str(), "dispatching" | "admitted") => MarkUnknown,
        Some(_) => NotRecoverable,
    }
}

/// Persist UNKNOWN for interrupted admissions lacking a stored receipt.
/// The caller must provide the store's fenced writer connection after ensuring
/// that no dispatcher for this intent remains active. This is not a native
/// lookup. The scoped task reconciler separately uses the optional exact-key
/// native read port. Stored bytes require an authoritative binding to decode.
pub fn recover_missing_receipt(
    connection: &mut Connection,
    intent_id: &str,
    now: &str,
) -> rusqlite::Result<MissingReceiptRecovery> {
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT state, native_receipt FROM intents WHERE intent_id = ?1",
            [intent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let recovery = row.map(|(state, receipt)| IntentRecoveryState::new(state, receipt.is_some()));
    let result = match missing_receipt_recovery_decision(recovery) {
        MissingReceiptDecision::MarkUnknown => {
            tx.execute(
                "UPDATE intents SET state = 'unknown', updated_at = ?2 WHERE intent_id = ?1 AND state IN ('dispatching', 'admitted') AND native_receipt IS NULL",
                params![intent_id, now],
            )?;
            MissingReceiptRecovery::Unknown
        }
        MissingReceiptDecision::Unknown => MissingReceiptRecovery::Unknown,
        MissingReceiptDecision::ReceiptNeedsDecoding => {
            MissingReceiptRecovery::ReceiptNeedsDecoding
        }
        MissingReceiptDecision::NotFound => MissingReceiptRecovery::NotFound,
        MissingReceiptDecision::NotRecoverable => MissingReceiptRecovery::NotRecoverable,
    };
    tx.commit()?;
    Ok(result)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reconciliation {
    /// No receipt was persisted; this is not evidence that submission did not happen.
    ReceiptAbsent,
    Unknown,
    Pending(NativeReceipt),
    Rejected(NativeReceipt),
    Confirmed(NativeReceipt),
}

/// The caller must supply the receipt persisted for this intent, not one inferred
/// from a transcript or another request. This interface has no submit capability.
pub async fn reconcile_dispatching<R: NativeSessionReader>(
    reader: &R,
    receipt: Option<&NativeReceipt>,
) -> Reconciliation {
    let Some(receipt) = receipt else {
        return Reconciliation::ReceiptAbsent;
    };
    reconcile_bound_receipt(reader, receipt, None).await
}

pub(crate) async fn reconcile_bound_receipt<R: NativeSessionReader>(
    reader: &R,
    receipt: &NativeReceipt,
    admitted_recovery_key: Option<&str>,
) -> Reconciliation {
    let target = &receipt.target;
    if receipt.native_id.is_empty()
        || target.native_session_id.is_empty()
        || target.instance.instance_id.is_empty()
        || target.instance.node.0.is_empty()
    {
        return Reconciliation::Unknown;
    }
    let observed = match admitted_recovery_key {
        Some(key) => reader.reconcile_admitted_recovery(receipt, key).await,
        None => reader.reconcile(receipt).await,
    };
    match observed {
        Ok(Observation::Confirmed { receipt: observed }) if observed == *receipt => {
            Reconciliation::Confirmed(observed)
        }
        Ok(Observation::Rejected { receipt: observed }) if observed == *receipt => {
            Reconciliation::Rejected(observed)
        }
        Ok(Observation::Pending { receipt: observed }) if observed == *receipt => {
            Reconciliation::Pending(observed)
        }
        _ => Reconciliation::Unknown,
    }
}

#[cfg(test)]
#[path = "reconcile_tests.rs"]
mod tests;
