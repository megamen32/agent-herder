use super::*;

pub(super) fn registered_pending(rule: &ProcessRule, code: &str) -> Value {
    json!({"rule_ref":rule.rule_ref,"execution_ref":rule.execution_ref,"session_ref":rule.session_ref,
        "status":"registered","effect":"unknown","reconciliation_required":code,
        "instruction":"Read or reconcile this exact registration. Do not start a replacement command."})
}
pub(super) fn error(code: &str) -> CallToolResult {
    let uncertain = matches!(
        code,
        "execution_launch_unavailable" | "execution_cancel_unavailable" | "binding_failed"
    );
    CallToolResult::structured_error(
        json!({"code":code,"effect":if uncertain{"unknown"}else{"none"}}),
    )
}
pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
