use super::*;
use std::time::Duration;

impl WaitAutomationApplication {
    pub(super) fn state_cas(
        &self,
        rule: &WaitRule,
        revision: u64,
        state: &WaitState,
    ) -> Result<bool> {
        let (actual, current) = self.read_state(rule)?;
        if actual != revision || current == *state {
            return Ok(actual == revision);
        }
        Self::commit_state(&self.authority, rule, revision, state, Duration::ZERO)
    }

    fn commit_state(
        authority: &ScopedAuthority,
        rule: &WaitRule,
        revision: u64,
        state: &WaitState,
        budget: Duration,
    ) -> Result<bool> {
        let (_gate, mut writer) = authority.lock_bounded(budget).map_err(|err| {
            if matches!(err, super::super::GateError::Busy) {
                "scope_busy"
            } else {
                "scope_unavailable"
            }
        })?;
        Self::state_cas_locked(&mut writer, rule, revision, state)
    }

    pub(super) async fn persist_receipt(
        &self,
        rule: &WaitRule,
        revision: u64,
        state: WaitState,
    ) -> Result<()> {
        match self.state_cas(rule, revision, &state) {
            Ok(_) => return Ok(()),
            Err("scope_busy") => (),
            Err(reason) => return Err(reason),
        }
        let authority = self.authority.clone();
        let rule = rule.clone();
        tokio::task::spawn_blocking(move || {
            Self::commit_state(
                &authority,
                &rule,
                revision,
                &state,
                Duration::from_millis(150),
            )
        })
        .await
        .map_err(|_| "scope_unavailable")??;
        Ok(())
    }
}
