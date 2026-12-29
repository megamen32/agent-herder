use super::{AhapError, AhapOpenCode, ReceiptReference, valid_native_id};
use crate::domain::address::SessionAddress;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::application::scoped_stop::{InterruptAttempt, mcp_stop::BrowserInputInterrupt};
use serde_json::{Value, json};

impl AhapOpenCode {
    /// A native runner must guard cancellation by the admitted input identity.
    pub fn supports_browser_interrupt(&self) -> bool {
        (self.native_browser()
            || (self.policy.harness == "claude"
                && self.capabilities()["nativeProtocol"].as_str() == Some("claude-agent-sdk")))
            && self
                .capabilities()
                .pointer("/controlCapabilities/cancelTurn")
                == Some(&Value::Bool(true))
            && self.client.supports("cancelTurn")
    }
}

fn valid_input(id: &str) -> bool {
    valid_native_id(id) && id.len() <= 256 && id.trim() == id
}

impl AhapOpenCode {
    /// The adapter advertises the handoff RPCs only where it can report them.
    fn handoff_transport(&self) -> bool {
        self.client.supports("sessionHandoff")
    }
    /// The reply must name this exact chat; anything else is no observation.
    fn handoff_call(
        &self,
        method: &str,
        address: &SessionAddress,
        mut args: Value,
    ) -> Option<Value> {
        if !self.handoff_transport() || !self.matches(address) || !self.client.supports(method) {
            return None;
        }
        args["id"] = json!(address.native_session_id);
        let value = self.raw_call(method, args).ok()?;
        (value["id"] == address.native_session_id).then_some(value)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl BrowserInputInterrupt for AhapOpenCode {
    fn watchdog_supported(&self) -> bool {
        let caps = crate::adapters::ahap_dispatch::manifest::caps(&self.policy.harness);
        if caps.idle_continuation {
            return self.automatic_continuation_supported()
                && self.client.supports("getSession")
                && self.client.supports("getSessionMessages");
        }
        caps.single_turn
            && self.supports_browser_interrupt()
            && self.client.supports("watchdogObserve")
    }
    fn watchdog_observe(&self, address: &SessionAddress) -> Option<Value> {
        if !self.matches(address) || !self.watchdog_supported() {
            return None;
        }
        if crate::adapters::ahap_dispatch::manifest::caps(&self.policy.harness).idle_continuation {
            let rows = self.messages(address, 200).ok()?;
            let session = self
                .raw_call("getSession", json!({"id":address.native_session_id}))
                .ok()?;
            return observed(
                &address.native_session_id,
                &self.policy.harness,
                &session,
                rows.as_array()?,
            );
        }
        let value = self
            .raw_call("watchdogObserve", json!({"id":address.native_session_id}))
            .ok()?;
        (value["id"] == address.native_session_id).then_some(value)
    }
    fn handoff_observe(&self, address: &SessionAddress) -> Option<Value> {
        self.handoff_call("sessionHandoff", address, json!({}))
    }
    fn handoff_click(&self, address: &SessionAddress, key: &str) -> Option<Value> {
        self.handoff_call("clickHandoff", address, json!({"key": key}))
    }
    fn handoff_click_supported(&self) -> bool {
        self.handoff_transport() && self.client.supports("clickHandoff")
    }
    fn input_message_id(&self, stored_native_id: &str) -> Option<String> {
        match ReceiptReference::decode(stored_native_id).ok()? {
            ReceiptReference::Message(id) if valid_input(&id) => Some(id),
            _ => None,
        }
    }

    fn interrupt_input(&self, target: &SessionAddress, input: &str) -> InterruptAttempt {
        use InterruptAttempt::*;
        if !self.supports_browser_interrupt()
            || !self.matches(target)
            || !valid_input(input)
            || target
                .native_session_id
                .split_once("::")
                .is_some_and(|(provider, _)| provider != self.policy.harness)
        {
            return DefinitelyNotSent;
        }
        let session = &target.native_session_id;
        match self
            .client
            .call("cancelTurn", json!({"id":session,"inputMessageId":input}))
        {
            Ok(reply)
                if reply["sessionId"].as_str() == Some(session)
                    && reply["inputMessageId"].as_str() == Some(input) =>
            {
                match reply["cancelled"].as_bool() {
                    Some(true) => Interrupted,
                    Some(false) => DefinitelyNotSent,
                    None => OutcomeUnknown,
                }
            }
            // Lazy init is read-only and must finish before cancelTurn is written.
            Err(
                AhapError::BeforeSend
                | AhapError::Unavailable
                | AhapError::Unsupported
                | AhapError::InvalidConfig
                | AhapError::Initialization { .. },
            ) => DefinitelyNotSent,
            _ => OutcomeUnknown,
        }
    }
}

#[test]
fn watchdog_rejects_interrupted_idle_even_with_stop_text() {
    let rows = [json!({"role":"user","id":"msg_a","nativeMessageId":"msg_a"}),
        json!({"role":"assistant","phase":"stop","parts":[{"type":"text","text":"next"}]})];
    let session = json!({"id":"ses_x","harness":"port","status":"idle","meta":{"continuationBlocked":true}});
    assert!(observed("ses_x", "port", &session, &rows).is_none());
}

#[test]
fn watchdog_session_guards() {
    let rows = [json!({"role":"user","id":"msg_a","nativeMessageId":"msg_a"})];
    let mut session = json!({"id":"ses_x","harness":"port","status":"running"});
    assert!(observed("ses_x", "port", &session, &rows).is_some());
    assert!(observed("ses_y", "port", &session, &rows).is_none());
    for key in ["needsPermission", "humanStop"] {
        session[key] = json!(true);
        assert!(observed("ses_x", "port", &session, &rows).is_none());
        session[key] = json!(false);
    }
}

fn observed(id: &str, harness: &str, session: &Value, rows: &[Value]) -> Option<Value> {
    if session["id"] != id
        || session["harness"] != harness
        || session["needsPermission"] == true
        || session["humanStop"] == true
        || session["meta"]["humanStop"] == true
        || session["meta"]["automationStop"] == true
        || session["meta"]["automationStop"].is_object()
        || session["meta"]["archived"] == true
        || session["meta"]["continuationBlocked"] == true
        || session["meta"]["nativeStateObserved"] == false
    {
        return None;
    }
    crate::adapters::opencode::watchdog::project(id, session["status"].as_str()?, rows)
}
