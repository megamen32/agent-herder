//! Portable adapter interrupt/observation contracts. The scoped authority and
//! durable stop gate remain separate, and these types grant no authorization.
use crate::domain::address::SessionAddress;

/// An exact, bounded interrupt for the known native turn. Failure, including a
/// timeout or lost reply, is UNKNOWN and never confirms cancellation.
pub trait BoundedNativeInterrupt {
    fn interrupt_exact(
        &self,
        target: &crate::domain::address::SessionAddress,
        native_turn_id: &str,
    ) -> InterruptAttempt;
}

#[derive(Debug, PartialEq, Eq)]
pub enum InterruptAttempt {
    Interrupted,
    DefinitelyNotSent,
    OutcomeUnknown,
}

/// An instance-bound browser port. The receipt codec belongs to the adapter.
pub trait BrowserInputInterrupt: Send + Sync {
    fn watchdog_supported(&self) -> bool {
        false
    }
    fn watchdog_observe(&self, _address: &SessionAddress) -> Option<serde_json::Value> {
        None
    }
    /// The pending GenUI handoff of the last assistant turn, read from a tab
    /// that already shows the chat: `{id, status, handoff}`.
    fn handoff_observe(&self, _address: &SessionAddress) -> Option<serde_json::Value> {
        None
    }
    /// Click one exact pending handoff button: `{id, key, clicked, confirmed}`.
    fn handoff_click(&self, _address: &SessionAddress, _key: &str) -> Option<serde_json::Value> {
        None
    }
    fn handoff_click_supported(&self) -> bool {
        false
    }
    fn input_message_id(&self, stored_native_id: &str) -> Option<String>;
    fn interrupt_input(&self, address: &SessionAddress, input_message_id: &str)
    -> InterruptAttempt;
}
