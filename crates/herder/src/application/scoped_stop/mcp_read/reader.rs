use super::*;

/// Trusted composition supplies a reader for exactly the selected instance.
pub trait ScopedMessageReader: Send {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()>;
    /// File attribution needs native edit receipts; other readers keep their normal page.
    fn read_file_editor_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        self.read_messages(address)
    }
    /// Optional completion metadata must respect the shared absolute deadline.
    /// It is never added to public message pages and may be skipped entirely.
    fn read_index_observation(
        &mut self,
        _address: &SessionAddress,
        _deadline: Instant,
    ) -> Result<Option<Value>, ()> {
        Ok(None)
    }
    fn supports_native_pagination(&self) -> bool {
        false
    }
    fn read_native_page(
        &mut self,
        _address: &SessionAddress,
        _cursor: &str,
    ) -> Result<Option<Value>, ()> {
        Ok(None)
    }
    fn read_message_snapshot(
        &mut self,
        _address: &SessionAddress,
    ) -> Result<Option<Vec<Value>>, ()> {
        Ok(None)
    }
    fn read_workflow_turn(
        &mut self,
        _address: &SessionAddress,
        _expected_turn: Option<&str>,
    ) -> Result<Option<Value>, crate::workflows::WorkflowReadError> {
        Ok(None)
    }
    /// The newest messages back to the prompt of the running or last turn, for
    /// a harness whose native page may be shorter than a turn.
    fn read_turn_messages(&mut self, address: &SessionAddress, _turn: Option<&str>) -> Result<Value, ()> {
        self.read_messages(address)
    }
    fn read_attachment(
        &mut self,
        _address: &SessionAddress,
        _message: &str,
        _file: &str,
    ) -> Result<crate::domain::attachment::InlineAttachment, ()> {
        Err(())
    }
}
