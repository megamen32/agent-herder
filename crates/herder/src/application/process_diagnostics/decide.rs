use super::*;
pub(super) fn next_action(snapshot: &ExecutionSnapshot, wait: WaitDiagnosticContext<'_>) -> NextAction {
    if wait.hold_active == Some(true) {
        return NextAction::StopHold;
    }
    let receipt = snapshot.record.receipt.as_ref();
    if matches!(snapshot.observation, ExecutionObservation::Unknown)
        || receipt.is_some_and(|r| !r.tree_complete || r.process_may_be_running)
    {
        return NextAction::NoResendUnknown;
    }
    if snapshot.record.finalization_pending
        && receipt.is_some_and(|r| r.tree_complete && !r.process_may_be_running)
    {
        return NextAction::FinalizeClaim;
    }
    match wait.intent_state {
        Err(()) | Ok(Some("unknown")) => return NextAction::NoResendUnknown,
        Ok(Some("dispatching" | "admitted")) => return NextAction::ReconcileOriginal,
        Ok(Some("prepared")) => return NextAction::ReconcileOriginal,
        Ok(Some("confirmed" | "rejected")) | Ok(None) => {}
        Ok(Some(_)) => return NextAction::NoResendUnknown,
    }
    if wait.phase == "paused" {
        return NextAction::ExplicitResumeOrDelete;
    }
    if wait.phase == "rejected" {
        return NextAction::ResolveRejection;
    }
    if wait.native_idle_blocked == Some(true) {
        return NextAction::WaitNativeIdle;
    }
    match wait.phase {
        "armed" if snapshot.confirmed_live || receipt.is_none() => NextAction::EndTurn,
        "armed" => NextAction::ReconcileOriginal,
        "ready" | "confirmed" => NextAction::InspectReceipt,
        "cancelled"
            if receipt.is_some_and(|r| r.tree_complete && !r.process_may_be_running)
                && !snapshot.record.finalization_pending =>
        {
            NextAction::None
        }
        "cancelled" => NextAction::ReconcileOriginal,
        "delivery_unknown" => NextAction::NoResendUnknown,
        _ => NextAction::ReconcileOriginal,
    }
}
