use super::*;

impl ProcessAutomationApplication {
    pub(super) fn principal<'a>(
        &self,
        identity: &'a ConnectionIdentity,
    ) -> Result<&'a str, &'static str> {
        let Caller::Principal(p) = identity.caller() else {
            return Err("unauthorized");
        };
        if !self.config.authorizes_principal(&p.id) {
            return Err("process_grant_required");
        }
        Ok(&p.id.0)
    }
    pub(super) fn grants(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
    ) -> Result<Vec<Grant>, &'static str> {
        self.grants_with_snapshot(identity, session, None)
    }

    pub(super) fn grants_with_snapshot(
        &self,
        identity: &ConnectionIdentity,
        session: &SessionRef,
        snapshot: Option<&rusqlite::Connection>,
    ) -> Result<Vec<Grant>, &'static str> {
        self.principal(identity)?;
        let Caller::Principal(p) = identity.caller() else {
            return Err("unauthorized");
        };
        let mut grants = self.grants.clone();
        for (action, result) in [
            (
                Action::Read,
                match snapshot {
                    Some(db) => self.policy.session_read_grant_in_snapshot(
                        &p.id,
                        &self.instance,
                        session,
                        db,
                    ),
                    None => self
                        .policy
                        .session_read_grant(&p.id, &self.instance, session),
                },
            ),
            (
                Action::Write,
                match snapshot {
                    Some(db) => self.policy.session_write_grant_in_snapshot(
                        &p.id,
                        &self.instance,
                        session,
                        db,
                    ),
                    None => self
                        .policy
                        .session_write_grant(&p.id, &self.instance, session),
                },
            ),
        ] {
            if let Some(g) = result.map_err(|_| "policy_unavailable")? {
                if g.principal != p.id
                    || g.action != action
                    || g.resource != PrivateResource::Session(session.clone())
                {
                    return Err("unauthorized");
                }
                grants.push(g);
            }
            identity
                .authorize(&grants, &PrivateResource::Session(session.clone()), action)
                .map_err(|_| "session_grant_required")?;
        }
        Ok(grants)
    }
    pub(super) fn scope(principal: &str) -> String {
        format!("automation:process-completion:{principal}")
    }
    pub(super) fn rule_key(rule_ref: &str) -> String {
        format!("rule:{rule_ref}")
    }
    pub(super) fn state_key(rule_ref: &str) -> String {
        format!("state:{rule_ref}")
    }
    pub(super) fn read_rule(
        &self,
        principal: &str,
        rule_ref: &str,
    ) -> Result<Option<ProcessRule>, &'static str> {
        let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        let Some(raw) = writer
            .get_setting(&Self::scope(principal), &Self::rule_key(rule_ref))
            .map_err(|_| "store_unavailable")?
        else {
            return Ok(None);
        };
        let rule: ProcessRule = serde_json::from_str(&raw).map_err(|_| "store_unavailable")?;
        if rule.version != 1 || rule.principal != principal || rule.rule_ref != rule_ref {
            return Err("store_unavailable");
        }
        Ok(Some(rule))
    }
    pub(super) fn read_state(&self, rule: &ProcessRule) -> Result<(u64, WaitState), &'static str> {
        let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        let (rev, raw) = writer
            .get_setting_versioned(
                &Self::scope(&rule.principal),
                &Self::state_key(&rule.rule_ref),
            )
            .map_err(|_| "store_unavailable")?
            .ok_or("wait_state_missing")?;
        Ok((
            rev,
            serde_json::from_str(&raw).map_err(|_| "store_unavailable")?,
        ))
    }
    pub(super) fn state_cas(
        &self,
        rule: &ProcessRule,
        rev: u64,
        state: &WaitState,
    ) -> Result<bool, &'static str> {
        let (_gate, mut writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        writer
            .compare_and_set_setting(
                &Self::scope(&rule.principal),
                &Self::state_key(&rule.rule_ref),
                rev,
                &serde_json::to_string(state).map_err(|_| "store_unavailable")?,
                &crate::application::scoped_stop::mcp_deliver::utc_now()
                    .map_err(|_| "clock_unavailable")?,
            )
            .map_err(|_| "store_unavailable")
    }
    pub(super) fn ensure_state(&self, rule: &ProcessRule) -> Result<(), &'static str> {
        let (_gate, mut writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        let key = Self::state_key(&rule.rule_ref);
        if writer
            .get_setting(&Self::scope(&rule.principal), &key)
            .map_err(|_| "store_unavailable")?
            .is_none()
        {
            writer
                .put_setting_once(
                    &Self::scope(&rule.principal),
                    &key,
                    &serde_json::to_string(&WaitState::phase("prepared"))
                        .map_err(|_| "store_unavailable")?,
                    &crate::application::scoped_stop::mcp_deliver::utc_now()
                        .map_err(|_| "clock_unavailable")?,
                )
                .map_err(|_| "store_unavailable")?;
        }
        Ok(())
    }
    pub(super) fn rules(&self, principal: &str) -> Result<Vec<ProcessRule>, &'static str> {
        let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        let rows = writer
            .list_settings(&Self::scope(principal), "rule:")
            .map_err(|_| "store_unavailable")?;
        rows.into_iter()
            .map(|(_, raw)| {
                serde_json::from_str::<ProcessRule>(&raw)
                    .map_err(|_| "store_unavailable")
                    .and_then(|r| {
                        if r.version == 1 && r.principal == principal {
                            Ok(r)
                        } else {
                            Err("store_unavailable")
                        }
                    })
            })
            .collect()
    }
}
