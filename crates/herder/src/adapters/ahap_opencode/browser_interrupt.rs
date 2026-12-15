use super::{AhapError, AhapOpenCode, ReceiptReference, valid_native_id};
use crate::{
    application::scoped_stop::{InterruptAttempt, mcp_stop::BrowserInputInterrupt},
    domain::address::SessionAddress,
};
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
    fn handoff_call(&self, method: &str, address: &SessionAddress, mut args: Value) -> Option<Value> {
        if !self.handoff_transport() || !self.matches(address) || !self.client.supports(method) {
            return None;
        }
        args["id"] = json!(address.native_session_id);
        let value = self.raw_call(method, args).ok()?;
        (value["id"] == address.native_session_id).then_some(value)
    }
}

impl BrowserInputInterrupt for AhapOpenCode {
    fn watchdog_supported(&self) -> bool {
        self.policy.harness == "chatgpt"
            && self.supports_browser_interrupt()
            && self.client.supports("watchdogObserve")
    }
    fn watchdog_observe(&self, address: &SessionAddress) -> Option<Value> {
        if self.policy.harness != "chatgpt"
            || !self.matches(address)
            || !self.supports_browser_interrupt()
        {
            return None;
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
