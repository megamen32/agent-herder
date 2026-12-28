//! Terminal admitted-but-failed turn: exact native proof, distinct from a before-send denial.
use super::*;
use crate::{
    application::reconcile::{encode_native_receipt_with_sender,load_receipt_sender}, domain::adapter::NativeReceipt,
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

/// A prior success can be refined only when it was *admission readback* of
/// this still-in-flight handoff, not an ordinary successful terminal task.
fn prior_admission(raw: &str, native_id: &str, generation: &str) -> Option<Value> {
    let result:CallToolResult=serde_json::from_str(raw).ok()?;
    let body=result.structured_content.as_ref()?;
    let proof=body.get("reconciliation")?;
    (result.is_error!=Some(true) && body["outcome"]=="confirmed" && body["native_receipt_id"]==native_id
        && proof["kind"]=="native_admission" && proof["ack_recovered"]==true
        && proof["original_intent_state"]=="dispatching"
        && matches!(proof["original_task_status"].as_str(),Some("prepared"|"working"))
        && proof["original_dispatch_phase"]=="handing_off"
        && proof["dispatch_scope_generation"]==generation)
        .then(||proof.clone())
}

fn refine_reconciled(
    tx:&rusqlite::Transaction<'_>, b:&ReceiptBinding<'_>, generation:&str, authority_generation:&str,
    supplied:Option<&NativeReceipt>, reason:&str, now:&str, sender:Option<&DeliveryPeer>,
) -> Result<NativeReceipt,GateError> {
    // All binding checks and the task refinement share the same writer
    // transaction; never replace the independently observed receipt bytes.
    if !scope_identity_valid(tx,b,generation,authority_generation)? {return Err(GateError::Store);}
    let previous:Option<String>=tx.query_row(
        "SELECT t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id AND t.principal=i.principal
         JOIN humanstop_dispatches d ON d.intent_id=i.intent_id
         WHERE i.intent_id=?1 AND i.principal=?2 AND i.target=?3 AND i.request_key=?4
         AND i.state='confirmed' AND i.native_receipt IS NOT NULL AND t.status='completed'
         AND d.phase='finished' AND d.scope_generation=?5",
        params![b.intent_id,b.principal,b.target_ref,b.request_key,generation],|row|row.get(0)
    ).optional().map_err(|_|GateError::Store)?;
    let previous=previous.ok_or(GateError::Store)?;
    let StoredReceipt::Found(receipt)=load_native_receipt(tx,b).map_err(|_|GateError::Store)? else {return Err(GateError::Store);};
    if supplied.is_some_and(|candidate|*candidate!=receipt)
        || load_receipt_sender(tx,b).map_err(|_|GateError::Store)?.as_ref().is_some_and(|original|Some(original)!=sender) {
        return Err(GateError::Store);
    }
    let proof=prior_admission(&previous,&receipt.native_id,generation).ok_or(GateError::Store)?;
    let mut body=diagnostic(reason,Some(&receipt.native_id));
    body["reconciliation"]=proof;
    body["previous_admission_result_json"]=json!(previous);
    if let Some(decision)=super::codex_settings::stored_decision(tx,b.intent_id)? {
        body["settingsDecision"]=decision;
    }
    let raw=serde_json::to_string(&CallToolResult::structured_error(body)).map_err(|_|GateError::Store)?;
    let changed=tx.execute(
        "UPDATE tasks SET result_json=?2,updated_at=max(updated_at,?3)
         WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1 AND principal=?4 AND target=?5 AND request_key=?6)
         AND principal=?4 AND status='completed' AND result_json=?7",
        params![b.intent_id,raw,now,b.principal,b.target_ref,b.request_key,previous],
    ).map_err(|_|GateError::Store)?;
    if changed!=1 {return Err(GateError::Store);}
    Ok(receipt)
}

/// The native delivery effect was admitted, even if a native receipt is unavailable.
/// Commit task error, phase and optional genuine receipt together. "rejected" means
/// before-send for existing watchdog consumers and would risk repeating the input.
pub(super) fn settle(
    writer: &mut Writer,
    b: &ReceiptBinding<'_>,
    scope_generation: &str,
    authority_generation: &str,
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
    let already_confirmed:bool=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE intent_id=?1 AND principal=?2 AND target=?3 AND request_key=?4 AND state='confirmed')",
        params![b.intent_id,b.principal,b.target_ref,b.request_key],|row|row.get(0)
    ).map_err(|_|GateError::Store)?;
    if already_confirmed {
        let receipt=refine_reconciled(&tx,b,scope_generation,authority_generation,receipt,reason,now,sender)?;
        tx.commit().map_err(|_|GateError::Store)?;
        return Ok(DurableDispatch::TurnFailed{receipt:Some(receipt),reason:reason.into()});
    }
    if let Some(decision) = super::codex_settings::stored_decision(&tx, b.intent_id)? {
        body["settingsDecision"] = decision;
    }
    let raw = serde_json::to_string(&CallToolResult::structured_error(body))
        .map_err(|_| GateError::Store)?;
    let intent=tx.execute("UPDATE intents SET state='confirmed',native_receipt=?2,updated_at=?3 WHERE intent_id=?1 AND state='dispatching' AND native_receipt IS NULL AND principal=?4 AND target=?5 AND request_key=?6",params![b.intent_id,encoded,now,b.principal,b.target_ref,b.request_key]).map_err(|_|GateError::Store)?;
    let phase=tx.execute("UPDATE humanstop_dispatches SET phase='finished',updated_at=?2 WHERE intent_id=?1 AND phase='handing_off' AND scope_generation=?3",params![b.intent_id,now,scope_generation]).map_err(|_|GateError::Store)?;
    let task=tx.execute("UPDATE tasks SET status='completed',result_json=?2,updated_at=?3 WHERE task_id=(SELECT task_id FROM intents WHERE intent_id=?1) AND principal=?4 AND status<>'completed'",params![b.intent_id,raw,now,b.principal]).map_err(|_|GateError::Store)?;
    if (intent, phase, task) != (1, 1, 1) {
        return Err(GateError::Store);
    }
    tx.commit().map_err(|_| GateError::Store)?;
    Ok(DurableDispatch::TurnFailed {
        receipt: receipt.cloned(),
        reason: reason.into(),
    })
}

#[test]
fn only_exact_inflight_admission_readback_can_be_refined() {
    let base=serde_json::to_value(CallToolResult::structured(json!({"outcome":"confirmed","native_receipt_id":"receipt","reconciliation":{
        "kind":"native_admission","ack_recovered":true,"original_intent_state":"dispatching","original_task_status":"prepared",
        "original_dispatch_phase":"handing_off","dispatch_scope_generation":"scope"}}))).unwrap();
    assert!(prior_admission(&base.to_string(),"receipt","scope").is_some());
    assert!(prior_admission(&base.to_string(),"other","scope").is_none());
    assert!(prior_admission(&base.to_string(),"receipt","other").is_none());
    for (field,invalid) in [("kind",json!("unknown")),("ack_recovered",json!(false)),
        ("original_intent_state",json!("confirmed")),("original_task_status",json!("completed")),
        ("original_dispatch_phase",json!("finished"))] {
        let mut bad=base.clone();bad["structuredContent"]["reconciliation"][field]=invalid;
        assert!(prior_admission(&bad.to_string(),"receipt","scope").is_none(),"{field}");
    }
    for invalid in [json!(true),json!("false"),json!(1)] {
        let mut bad=base.clone();bad["isError"]=invalid;
        assert!(prior_admission(&bad.to_string(),"receipt","scope").is_none());
    }
    let mut plain=base;plain["structuredContent"].as_object_mut().unwrap().remove("reconciliation");
    assert!(prior_admission(&plain.to_string(),"receipt","scope").is_none());
}
