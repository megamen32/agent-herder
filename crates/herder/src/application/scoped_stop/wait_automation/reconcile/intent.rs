use super::*;

impl WaitAutomationApplication {
    pub(super) async fn reconcile_intent(
        &self,
        identity: &ConnectionIdentity,
        rule: &WaitRule,
        grants: Vec<Grant>,
        mut intent: String,
        revision: u64,
        mut state: WaitState,
    ) -> Result<Value> {
        if matches!(intent.as_str(), "admitted" | "unknown" | "dispatching") {
            let reconciler = self.reconciler.clone();
            let identity = identity.clone();
            let policy = self.policy.clone();
            let task = Self::task_id(rule);
            let _ = tokio::task::spawn_blocking(move || {
                reconciler.reconcile(identity, grants, task, Some(policy))
            })
            .await;
            intent = self.intent_state(rule)?.ok_or("delivery_intent_missing")?;
        }
        state.delivery_task = Some(Self::task_id(rule));
        if !state.wake_cancelled {
            state.apply_intent(rule, &intent)?;
            if needs_completion_timestamp(&state.phase, state.completed_at.as_deref()) {
                state.completed_at = Some(utc_millis(now_ms()?)?);
            }
        }
        self.persist_receipt(rule, revision, state).await?;
        self.snapshot(rule)
    }
}
