use super::*;

impl NativeSessionReader for OwnerNativeReader {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        let thread = self
            .control
            .create
            .native_control()
            .read_delivery_snapshot(target)?;
        Ok(super::super::native_reader::snapshot_from_metadata(
            target, &thread,
        ))
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        self.reopened.reconcile(receipt).await
    }

    async fn reconcile_admitted_recovery(
        &self,
        receipt: &NativeReceipt,
        key: &str,
    ) -> Result<Observation, ReadError> {
        self.reopened
            .reconcile_admitted_recovery(receipt, key)
            .await
    }

    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        match self
            .control
            .create
            .native_control()
            .lookup_request(target, key)
        {
            Ok(RequestReceiptLookup::Found(receipt)) => Ok(Some(receipt)),
            Ok(_) => Ok(None),
            Err(_) => Err(ReadError("Codex request correlation unavailable".into())),
        }
    }
    async fn mailbox_delivery_state(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<RequestDeliveryState, ReadError> {
        match self
            .control
            .create
            .native_control()
            .request_delivery_state(target, key)
        {
            Ok(herder::adapters::codex::control::RequestDeliveryState::Delivered) => {
                Ok(RequestDeliveryState::Delivered)
            }
            Ok(herder::adapters::codex::control::RequestDeliveryState::Running) => {
                Ok(RequestDeliveryState::Running)
            }
            Ok(herder::adapters::codex::control::RequestDeliveryState::MissingAfterTurn) => {
                Ok(RequestDeliveryState::MissingAfterTurn)
            }
            Err(_) => Err(ReadError("Codex request delivery lookup unavailable".into())),
        }
    }
}
pub(crate) struct SharedRead(pub(crate) Arc<Mutex<CodexReader>>);
impl ScopedMessageReader for SharedRead {
    fn read_index_observation(
        &mut self,
        address: &SessionAddress,
        deadline: std::time::Instant,
    ) -> Result<Option<serde_json::Value>, ()> {
        ScopedMessageReader::read_index_observation(
            &mut *self.0.try_lock().map_err(|_| ())?,
            address,
            deadline,
        )
    }
    fn read_message_snapshot(
        &mut self,
        a: &SessionAddress,
    ) -> Result<Option<Vec<serde_json::Value>>, ()> {
        ScopedMessageReader::read_message_snapshot(&mut *self.0.lock().map_err(|_| ())?, a)
    }
    fn read_workflow_turn(
        &mut self,
        address: &SessionAddress,
        expected_turn: Option<&str>,
    ) -> Result<Option<serde_json::Value>, WorkflowReadError> {
        ScopedMessageReader::read_workflow_turn(
            &mut *self
                .0
                .lock()
                .map_err(|_| WorkflowReadError::ConnectionUnavailable)?,
            address,
            expected_turn,
        )
    }

    fn read_messages(&mut self, a: &SessionAddress) -> Result<serde_json::Value, ()> {
        let mut r = self.0.lock().map_err(|_| ())?;
        ScopedMessageReader::read_messages(&mut *r, a)
    }
}
