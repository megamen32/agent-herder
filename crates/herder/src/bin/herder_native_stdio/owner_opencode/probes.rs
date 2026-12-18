//! Probe and message-reader adapters for the bounded owner ports.
use super::super::owner_enroll::profiles::profile;
use super::*;
use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, SessionAddress},
};

impl herder::application::scoped_stop::registration::BoundedSessionProbe for RegistrationProbe {
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }

    fn harness(&self) -> &str {
        &self.harness
    }

    fn probe_session(
        &self,
        native_session_id: &str,
    ) -> Result<herder::domain::adapter::SessionSnapshot, ()> {
        if profile(&self.harness).task_index
            && let Some(store) = self
                .zcode_store
                .as_ref()
                .filter(|store| store.is_available())
        {
            return store.probe(native_session_id);
        }
        herder::application::scoped_stop::registration::BoundedSessionProbe::probe_session(
            self.adapter.as_ref(),
            native_session_id,
        )
    }
}
impl ScopedMessageReader for Messages {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<serde_json::Value, ()> {
        let messages = self.0.messages(address, 200).map_err(|_| ())?;
        // This legacy API is a bounded tail and has no completeness cursor.
        Ok(serde_json::json!({"messages":messages,"next_cursor":null,"complete":false}))
    }

    fn read_attachment(
        &mut self,
        address: &SessionAddress,
        message: &str,
        file: &str,
    ) -> Result<herder::domain::attachment::InlineAttachment, ()> {
        self.0.attachment(address, message, file).map_err(|_| ())
    }
}
