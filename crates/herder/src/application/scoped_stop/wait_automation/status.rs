use super::*;

impl WaitAutomationApplication {
    pub(super) fn wait_status(
        &self,
        identity: &ConnectionIdentity,
        native: &str,
        node: Option<&str>,
    ) -> Result<Value> {
        let _ = (identity, native, node);
        let mut value = self.wait_status_current(identity, native, node)?;
        let Some((handoff, probe)) = &self.recovery_handoff else {
            return Ok(value);
        };
        let mapped = value["mapped"] == true;
        if !mapped && value["reason"] != "native_session_not_registered" {
            return Ok(value);
        }
        if probe.instance() != &self.source.instance || probe.harness() != self.source.harness() {
            return Err("owner_profile_mismatch");
        }
        let target = SessionAddress {
            instance: self.source.instance.clone(),
            native_session_id: native.to_owned(),
        };
        let owned = handoff.owns_native(probe.harness(), &target);
        let observed = match owned {
            Ok(false) => return Ok(value),
            // Workspace ownership already required an exact live metadata read,
            // including for a registered session. Explicit unmapped transfers
            // still need their original proof of presence on this instance.
            Ok(true) if mapped || !handoff.owns_id(native) => true,
            Ok(true) => match probe.probe_session(native) {
                Ok(session) => session.address == target,
                Err(()) if probe.confirms_absence(native) => return Ok(value),
                Err(()) => false,
            },
            Err(_) if !mapped && probe.confirms_absence(native) => return Ok(value),
            Err(_) => false,
        };
        if !observed {
            value["complete"] = false.into();
            value["blocked"] = true.into();
            value["reason"] = "native_recovery_ownership_unavailable".into();
            return Ok(value);
        }
        // Publish the compatibility fence before the new recovery writer is armed.
        value["recoveryOwner"] = "rust".into();
        if value["blocked"] == false {
            value["blocked"] = true.into();
            match handoff.legacy_stop_reason(probe.harness(), native) {
                Ok(reason) => value["reason"] = reason.unwrap_or("rust_recovery_handoff").into(),
                Err(_) => {
                    value["complete"] = false.into();
                    value["reason"] = "legacy_stop_state_unavailable".into();
                }
            }
        }
        Ok(value)
    }

    pub(crate) fn wait_status_current(
        &self,
        identity: &ConnectionIdentity,
        native: &str,
        node: Option<&str>,
    ) -> Result<Value> {
        self.principal(identity)?;
        if node.is_some_and(|n| n != self.source.instance.node.0) {
            return Err("owner_node_mismatch");
        }
        let decision = self
            .authority
            .migration_decision(&self.source.instance, Some(native), None)
            .map_err(|_| "legacy_migration_unavailable")?;
        let mut value = if decision.blocked {
            json!({"version":1,"configured":true,"complete":true,"blocked":true,
                "reason":decision.reason,"mapped":false,"sessionRefs":[],"ruleRefs":[],
                "migrationRecordRefs":decision.record_refs,"observedAt":utc_millis(now_ms()?)?})
        } else {
            self.wait_status_unquarantined(identity, native, node)?
        };
        value["migration"] = decision.proof;
        Ok(value)
    }

    pub(super) fn wait_status_unquarantined(
        &self,
        identity: &ConnectionIdentity,
        native: &str,
        node: Option<&str>,
    ) -> Result<Value> {
        let principal = self.principal(identity)?;
        let observed = utc_millis(now_ms()?)?;
        let global_held = {
            let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
            writer.connection().query_row("SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='global' AND released_at IS NULL) OR EXISTS(SELECT 1 FROM holds WHERE session_ref='global' AND released_at IS NULL)",[],|r|r.get::<_,bool>(0))
                .map_err(|_|"store_unavailable")?
        };
        if global_held {
            return Ok(
                json!({"version":1,"configured":true,"complete":true,"blocked":true,
            "reason":"human_stop_active","mapped":false,"sessionRefs":[],"ruleRefs":[],"observedAt":observed}),
            );
        }
        let value = match self.source.resolve_native(identity, native, node)? {
            Some(v) => v,
            None => {
                return Ok(json!({"version":1,"configured":true,"complete":true,
                "blocked":false,"reason":"native_session_not_registered","mapped":false,"sessionRefs":[],"ruleRefs":[],"observedAt":observed}));
            }
        };
        let session = value
            .get("session_ref")
            .and_then(Value::as_str)
            .ok_or("session_unavailable")?;
        let grants = self
            .source
            .grants(identity, &SessionRef(session.into()), false)?;
        if self
            .authority
            .human_stop_held(
                identity,
                &grants,
                &SessionRef(session.into()),
                &self.source.instance,
            )
            .map_err(|_| "scope_unavailable")?
        {
            return Ok(
                json!({"version":1,"configured":true,"complete":true,"blocked":true,"reason":"human_stop_active",
                "mapped":true,"sessionRefs":[session],"ruleRefs":[],"observedAt":observed}),
            );
        }
        let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        let blocked =
            Self::blocking_rules_locked(&writer, principal, session, &self.source.instance)?;
        Ok(
            json!({"version":1,"configured":true,"complete":true,"blocked":!blocked.is_empty(),
            "reason":if blocked.is_empty(){"no_canonical_wait"}else{"canonical_wait_active"},"mapped":true,
            "sessionRefs":[session],"ruleRefs":blocked,"observedAt":observed}),
        )
    }

    pub(in super::super) fn blocking_rules_locked(
        writer: &Writer,
        principal: &str,
        session: &str,
        instance: &InstanceRef,
    ) -> Result<Vec<String>> {
        let mut blocked = Vec::new();
        for rule in Self::rules_locked(writer, principal, instance)? {
            if rule.session_ref != session {
                continue;
            }
            let state = Self::read_state_locked(writer, &rule);
            let intent = Self::intent_state_locked(writer, &rule)?;
            let clear = match (
                state.as_ref().map(|(_, s)| s.phase.as_str()),
                intent.as_deref(),
            ) {
                (Ok("confirmed"), Some("confirmed")) => true,
                (Ok("failed"), None) => true,
                (Ok("cancelled"), None | Some("confirmed" | "rejected")) => true,
                _ => false,
            };
            if !clear {
                blocked.push(rule.rule_ref);
            }
        }
        blocked.sort();
        Ok(blocked)
    }
}
