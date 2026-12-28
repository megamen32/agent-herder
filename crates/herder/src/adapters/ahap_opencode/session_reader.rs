use super::*;
impl NativeSessionReader for AhapOpenCode {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> { self.read_snapshot(target) }
    fn chatgpt_binding(&self, target:&SessionAddress, input:&str, confirm:Option<&str>) -> Option<Value> {
        chatgpt_callback::binding(self,target,input,confirm) }
    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        if !self.matches(target) || !valid_native_id(&key.0) {
            return Err(ReadError("invalid admission recovery binding".into()));
        }
        let messages = admission_readback::read_messages(self, target, key)?;
        Ok(recovered_message_id(
            &messages,
            &target.native_session_id,
            &key.0,
            &self.policy.harness,
        )
        .map(|id| NativeReceipt {
            target: target.clone(),
            native_id: ReceiptReference::Message(id).encode(),
        }))
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        if !self.matches(&receipt.target) {
            return Err(ReadError("invalid receipt".into()));
        }
        let message_id = match ReceiptReference::decode(&receipt.native_id)? {
            ReceiptReference::Message(id) => id,
            ReceiptReference::Turn(id) => {
                let session =
                    self.raw_call("getSession", json!({"id":receipt.target.native_session_id}))?;
                if session.get("id").and_then(Value::as_str)
                    != Some(receipt.target.native_session_id.as_str())
                    || session.get("harness").and_then(Value::as_str)
                        != Some(self.policy.harness.as_str())
                {
                    return Err(ReadError("AHAP session identity mismatch".into()));
                }
                let turn = session
                    .pointer("/meta/nativeLastTurn")
                    .or_else(|| session.get("nativeLastTurn"));
                let exact = session
                    .pointer("/meta/nativeStateObserved")
                    .and_then(Value::as_bool)
                    != Some(false)
                    && turn.and_then(|t| t.get("turnId")).and_then(Value::as_str)
                        == Some(id.as_str());
                // This confirms native admission only, not turn/task completion.
                return Ok(if exact {
                    Observation::Confirmed {
                        receipt: receipt.clone(),
                    }
                } else {
                    Observation::Unknown {
                        receipt: receipt.clone(),
                    }
                });
            }
        };
        let messages = if self.policy.harness == "chatgpt" {
            self.raw_call("getSessionMessages", chatgpt_callback::receipt_request(&receipt.target.native_session_id, &message_id))?
        } else {
            self.messages(&receipt.target, 200)?
        };
        let matches: Vec<_> = messages
            .as_array()
            .ok_or_else(|| ReadError("AHAP messages incomplete or unavailable".into()))?
            .iter()
            .filter(|m| m.get("id").and_then(Value::as_str) == Some(message_id.as_str()))
            .collect();
        Ok(
            if matches.len() == 1
                && (matches[0].get("role").and_then(Value::as_str) == Some("user")
                    || self.policy.harness == "opencode"
                        && is_opencode_synthetic_input(
                            matches[0],
                            &receipt.target.native_session_id,
                        ))
            {
                Observation::Confirmed {
                    receipt: receipt.clone(),
                }
            } else {
                Observation::Unknown {
                    receipt: receipt.clone(),
                }
            },
        )
    }
}
