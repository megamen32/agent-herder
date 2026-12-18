use super::*;

impl WaitAutomationApplication {
    pub(super) fn ensure_state_locked(writer: &mut Writer, rule: &WaitRule) -> Result<()> {
        let scope = Self::scope(&rule.principal);
        let key = Self::state_key(&rule.rule_ref);
        if writer
            .get_setting(&scope, &key)
            .map_err(|_| "store_unavailable")?
            .is_none()
        {
            writer
                .put_setting_once(
                    &scope,
                    &key,
                    &serde_json::to_string(&WaitState::new(rule))
                        .map_err(|_| "store_unavailable")?,
                    &utc_millis(now_ms()?)?,
                )
                .map_err(|_| "store_unavailable")?;
        }
        Ok(())
    }
    pub(super) fn ensure_state(&self, rule: &WaitRule) -> Result<()> {
        if self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?
            .get_setting(
                &Self::scope(&rule.principal),
                &Self::state_key(&rule.rule_ref),
            )
            .map_err(|_| "store_unavailable")?
            .is_some()
        {
            return Ok(());
        }
        let (_gate, mut writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        Self::ensure_state_locked(&mut writer, rule)
    }
}
