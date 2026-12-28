//! BoundOwner behaviour: callback parent preparation and driver modules.
use super::*;
use herder::{
    application::scoped_stop::{
        ScopedAuthority,
        automation_driver::{AutomationOwner, AutomationTick},
        create_prompt::FreshSessionGrantPolicy,
    },
    auth::identity::{Action, PrivateResource},
    domain::address::SessionAddress,
};
use std::sync::Arc;

impl BoundOwner {
    pub(crate) fn prepare_callback_parent(
        &self,
        target: &SessionAddress,
    ) -> Result<(), &'static str> {
        if target.instance != self.instance || !self.adapter_available {
            return Err("parent_unavailable");
        }
        let (reference, resolved, _) = super::super::owner_reads::authorize_reference(
            &self.identity,
            &self.policy,
            &self.instance,
            &target.native_session_id,
        )?;
        if resolved != *target {
            return Err("parent_mismatch");
        }
        let read = self
            .policy
            .session_read_grant(&self.policy.principal, &self.instance, &reference)
            .map_err(|_| "policy_unavailable")?
            .ok_or("unauthorized")?;
        let write = self
            .policy
            .session_write_grant(&self.policy.principal, &self.instance, &reference)
            .map_err(|_| "policy_unavailable")?
            .ok_or("unauthorized")?;
        self.identity
            .authorize(
                &[write],
                &PrivateResource::Session(reference.clone()),
                Action::Write,
            )
            .map_err(|_| "unauthorized")?;
        let authority = ScopedAuthority::new(
            self.policy.db.clone(),
            self.policy.gate.clone(),
            self.policy.generation.clone(),
        )
        .map_err(|_| "scope_unavailable")?;
        if authority
            .human_stop_held(&self.identity, &[read], &reference, &self.instance)
            .map_err(|_| "scope_unavailable")?
        {
            return Err("parent_stopped");
        }
        if let Some(control) = &self.callback_control {
            control
                .control
                .reattach_idle_thread(target)
                .map_err(|_| "parent_reattach_unavailable")?;
        }
        Ok(())
    }

    pub fn driver_owner(&self) -> AutomationOwner {
        let key = self.instance.instance_id.clone();
        if !self.adapter_available {
            return AutomationOwner::new(self.identity.clone(), vec![]).keyed(key);
        }
        let mut modules: Vec<Arc<dyn AutomationTick>> = Vec::new();
        if let Some(process) = &self.process {
            modules.push(process.clone());
        }
        modules.push(self.waits.clone());
        if let Some(recovery) = &self.session_recovery {
            modules.push(recovery.clone());
        }
        if let Some(autopilot) = &self.autopilot {
            modules.push(autopilot.clone());
        }
        AutomationOwner::new(self.identity.clone(), modules).keyed(key)
    }
}
pub(crate) fn merge_wait_status(
    mut base: rmcp::model::CallToolResult,
    extra: rmcp::model::CallToolResult,
) -> rmcp::model::CallToolResult {
    use serde_json::{Value, json};
    if extra.is_error == Some(true) {
        return extra;
    }
    let fail = || {
        rmcp::model::CallToolResult::structured_error(
            json!({"code":"canonical_wait_unavailable","effect":"none"}),
        )
    };
    let (Some(mut value), Some(extra)) = (base.structured_content.take(), extra.structured_content)
    else {
        return fail();
    };
    for data in [&value, &extra] {
        if data.get("complete") != Some(&json!(true))
            || data.get("configured") != Some(&json!(true))
            || data.get("blocked").and_then(Value::as_bool).is_none()
        {
            return fail();
        }
    }
    let blocked = value["blocked"] == true || extra["blocked"] == true;
    for field in ["sessionRefs", "ruleRefs"] {
        let Some(rows) = value.get_mut(field).and_then(Value::as_array_mut) else {
            return fail();
        };
        let Some(add) = extra.get(field).and_then(Value::as_array) else {
            return fail();
        };
        for item in add {
            if !rows.contains(item) {
                rows.push(item.clone());
            }
        }
    }
    value["mapped"] = json!(
        value["sessionRefs"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    );
    value["blocked"] = json!(blocked);
    if value["reason"] == "human_stop_active" || extra["reason"] == "human_stop_active" {
        value["reason"] = json!("human_stop_active");
    } else {
        value["reason"] = json!(if blocked {
            "canonical_wait_active"
        } else {
            "no_canonical_wait"
        });
    }
    rmcp::model::CallToolResult::structured(value)
}
