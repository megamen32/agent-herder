use super::super::model_fallback::with_warnings;
use crate::application::scoped_stop::{GateError, create_recovery::{RecoveredCreate, recorded_reason}};
use crate::error::Diagnostic;
use rmcp::model::CallToolResult;
use serde_json::json;

/// Pure named-create recovery classification (no I/O): the decision is kept
/// out of ApplicationPort::call per the functional-core rule.
pub(super) fn named_create_recovery_response(
    result: Result<Result<RecoveredCreate, GateError>, ()>,
    receipt_ref: &str,
    cwd: &str,
    warnings: &[serde_json::Value],
) -> CallToolResult {
    match result {
        Ok(Ok(RecoveredCreate::Created { session, address, .. })) => CallToolResult::structured(
            with_warnings(
                json!({"state":"created","session_ref":session,"address":address,"launchCwd":cwd}),
                warnings,
            ),
        ),
        Ok(Ok(RecoveredCreate::DefinitelyNotSent { diagnostic, .. })) => {
            let mut body = json!({"code":"create_not_sent","effect":"none"});
            if let Some(reason) = recorded_reason(diagnostic.as_deref()) { body["message"] = json!(reason); }
            CallToolResult::structured_error(body)
        }
        Ok(Err(GateError::IdempotencyConflict)) => CallToolResult::structured_error(
            json!({"code":"idempotency_conflict","effect":"none"}),
        ),
        // The canonical gate was held by another operation. Nothing was
        // created, so the same request stays safe to repeat.
        Ok(Err(GateError::Busy)) => {
            CallToolResult::structured_error(json!(Diagnostic::scope_busy()))
        }
        // Missing is only a read snapshot. A delayed original named request
        // can still reach admission after recover_only returns; only a durable
        // DefinitelyNotSent above proves absence.
        Ok(Ok(_)) | Ok(Err(_)) | Err(()) => CallToolResult::structured_error(json!(
            Diagnostic::create_unknown(Some(receipt_ref.to_string()))
        )),
    }
}
