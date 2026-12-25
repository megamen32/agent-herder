//! Terminal admitted-but-failed turn: exact native proof, distinct from a before-send denial.
use super::*;
use crate::{
    application::reconcile::encode_native_receipt_with_sender, domain::adapter::NativeReceipt,
    mcp::catalog::DeliveryPeer,
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};

pub(super) fn diagnostic(reason: &str, native_id: Option<&str>) -> Value {
    json!({"code":"native_turn_failed","outcome":"turn_failed","admitted":true,"nonRetryable":true,
        "effect":"confirmed","retry":"forbidden","reason":reason,"native_receipt_id":native_id})
}

/// Only the completed, explicit terminal projection is trusted on replay/readback.
pub(super) fn stored(raw: Option<&str>) -> Option<Value> {
    let value: Value = serde_json::from_str(raw?).ok()?;
    let body = value.get("structuredContent")?;
    (value["isError"] == true && crate::error::admitted_turn_failure(body)).then(|| body.clone())
}

/// The native delivery effect was admitted, even if a native receipt is unavailable.
/// Commit task error, phase and optional genuine receipt together. "rejected" means
/// before-send for existing watchdog consumers and would risk repeating the input.
pub(super) fn settle(
    writer: &mut Writer,
    b: &ReceiptBinding<'_>,
    receipt: Option<&NativeReceipt>,
    reason: &str,
    now: &str,
    sender: Option<&DeliveryPeer>,
) -> Result<DurableDispatch, GateError> {
    let encoded = receipt
        .map(|r| encode_native_receipt_with_sender(b, r, sender).ok_or(GateError::Store))
        .transpose()?;
    let mut body = diagnostic(reason, receipt.map(|r| r.native_id.as_str()));
    let tx = writer
        .connection_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| GateError::Store)?;
    if let Some(decision) = super::codex_settings::stored_decision(&tx, b.intent_id)? {
        body["settingsDecision"] = decision;
    }
    let raw = serde_json::to_string(&CallToolResult::structured_error(body))
        .map_err(|_| GateError::Store)?;
    let intent=tx.execute("UPDATE intents SET state='confirmed',native_receipt=?2,updated_at=?3 WHERE intent_id=?1 AND state='dispatching' AND native_receipt IS NULL",params![b.intent_id,encoded,now]).map_err(|_|GateError::Store)?;
    let phase=tx.execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off'",params![b.intent_id,now]).map_err(|_|GateError::Store)?;
    let task=tx.execute("UPDATE tasks SET status='completed',result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1) AND status<>'completed'",params![b.intent_id,raw,now]).map_err(|_|GateError::Store)?;
    if (intent, phase, task) != (1, 1, 1) {
        return Err(GateError::Store);
    }
    tx.commit().map_err(|_| GateError::Store)?;
    Ok(DurableDispatch::TurnFailed {
        receipt: receipt.cloned(),
        reason: reason.into(),
    })
}
