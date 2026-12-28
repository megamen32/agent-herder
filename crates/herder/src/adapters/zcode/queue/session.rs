use super::*;
pub struct QueueSubscription {
    pub(super) transport: Subscription,
    pub(super) snapshot: Snapshot,
}
impl QueueSubscription {
    pub async fn open(
        instance: ZcodeInstance,
        workspace: &Path,
        session_id: &str,
    ) -> Result<Self, Error> {
        let transport = Subscription::open(instance, workspace, session_id).await?;
        Self::subscribe(transport).await
    }

    /// Lease for the cold handoff: subscribes without a prior loaded-runtime read, as the
    /// TS `openOwnedQueueSubscription` does. Callers must prove the state after it.
    pub async fn open_cold(
        instance: ZcodeInstance,
        workspace: &Path,
        session_id: &str,
    ) -> Result<Self, Error> {
        let transport = Subscription::open_cold(instance, workspace, session_id).await?;
        Self::subscribe(transport).await
    }

    pub(super) async fn subscribe(mut transport: Subscription) -> Result<Self, Error> {
        match transport.snapshot().await {
            Ok(snapshot) => Ok(Self {
                transport,
                snapshot,
            }),
            Err(e) => {
                transport.close().await;
                Err(e)
            }
        }
    }

    pub fn state(&self) -> QueueState {
        self.snapshot.state()
    }

    /// The snapshot of the lease, in the native frame shape the cold handoff proves.
    pub fn queue_json(&self) -> Value {
        snapshot_json(&self.snapshot)
    }

    /// Re-syncs the held subscription and returns the fresh snapshot as JSON. The lease's
    /// own snapshot is kept, as the TS `lease.fresh()` returns the next snapshot only.
    pub async fn fresh_queue(&mut self) -> Result<Value, Error> {
        let fresh = self.transport.snapshot().await?;
        Ok(snapshot_json(&fresh))
    }
    pub fn log_epoch(&self) -> &str {
        &self.snapshot.log_epoch
    }
    pub async fn can_resume(&mut self) -> Result<bool, Error> {
        if self.snapshot.queue.items.is_empty()
            || !matches!(
                self.snapshot.control.phase.as_str(),
                "completedSuccess" | "completedInterrupted" | "error"
            )
        {
            return Ok(false);
        }
        Ok(can_send(&self.transport.read_loaded().await?))
    }

    /// Fresh loaded session document: the runtime and messages for the permission gate.
    pub async fn loaded(&mut self) -> Result<Value, Error> {
        self.transport.read_loaded().await
    }

    pub async fn close(self) {
        self.transport.close().await;
    }

    /// Set recovering only when this intent has a dispatch marker for log_epoch().
    /// The callback must durably mark the intent or verify its existing epoch.
    /// An existing marker for another epoch must reject even at the same revision.
    pub async fn resume(
        &mut self,
        input_id: &str,
        expected_revision: u64,
        allow_send: bool,
        recovering: bool,
        before_send: impl FnOnce(&str) -> Result<(), Error>,
    ) -> Result<QueueOutcome, Error> {
        if input_id.trim().is_empty() || expected_revision > MAX_SAFE {
            return Err(Error::InvalidInstance);
        }
        let ack = if let Some(receipt) = self.transport.query(input_id).await? {
            if !recovering {
                return Ok(QueueOutcome {
                    status: QueueStatus::NotSubmitted,
                    state: self.state(),
                });
            }
            receipt
        } else {
            if let Some(status) = decision::blocked(allow_send, expected_revision, &self.snapshot) {
                return Ok(QueueOutcome {
                    status,
                    state: self.state(),
                });
            }
            if !self.can_resume().await? {
                return Ok(QueueOutcome {
                    status: QueueStatus::NotSubmitted,
                    state: self.state(),
                });
            }
            let issued = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| Error::ProtocolError)?
                .as_millis() as u64;
            let sub = &mut self.transport;
            let base = &self.snapshot;
            let envelope = json!({"commandId":input_id,"clientId":"agent-herder","sessionId":sub.session,
                "type":"setAutoDrain","payload":{"autoDrain":true},"baseRevision":base.revision,
                "baseLogEpoch":base.log_epoch,"issuedAt":issued});
            before_send(&base.log_epoch).map_err(|err| match err {
                // No native command has been sent when writing the local marker fails.
                Error::OutcomeUnknown => Error::ProtocolError,
                other => other,
            })?;
            match sub
                .rpc("sendConversationCommandV4", json!({"envelope":envelope}))
                .await
            {
                Ok(ack) => ack,
                Err(_) => sub
                    .query(input_id)
                    .await
                    .ok()
                    .flatten()
                    .ok_or(Error::OutcomeUnknown)?,
            }
        };
        if ack["commandId"] != input_id {
            return Err(Error::OutcomeUnknown);
        }
        if !recovering && ack["status"] == "duplicate" {
            return Ok(QueueOutcome {
                status: QueueStatus::NotSubmitted,
                state: self.state(),
            });
        }
        let base = &self.snapshot;
        let fresh = self
            .transport
            .snapshot()
            .await
            .map_err(|_| Error::OutcomeUnknown)?;
        let status = decision::readback(&ack, base, &fresh)?;
        self.snapshot = fresh;
        Ok(QueueOutcome {
            status,
            state: self.state(),
        })
    }
}

/// Native snapshot as the JSON frame shape: session, revision, queue (items and auto-drain)
/// and control, where the untyped control fields are kept verbatim from the frame.
pub(super) fn snapshot_json(snapshot: &Snapshot) -> Value {
    let mut control = match &snapshot.control.extra {
        Value::Object(fields) => fields.clone(),
        _ => serde_json::Map::new(),
    };
    control.insert("phase".into(), json!(snapshot.control.phase));
    let items: Vec<Value> = snapshot
        .queue
        .items
        .iter()
        .map(|item| json!({"queueItemId": item.queue_item_id}))
        .collect();
    json!({
        "sessionId": snapshot.session_id,
        "revision": snapshot.revision,
        "queue": {"items": items, "autoDrain": snapshot.queue.auto_drain},
        "control": control,
    })
}

pub(super) fn can_send(loaded: &Value) -> bool {
    let runtime = &loaded["runtime"];
    matches!(
        loaded["session"]["status"].as_str(),
        Some("idle" | "completed" | "error" | "paused")
    ) && runtime["pendingRequestIds"]
        .as_array()
        .is_some_and(Vec::is_empty)
        && ["activeTurnId", "activeTurnKind"]
            .iter()
            .all(|k| runtime[k].is_null() || runtime[k] == "")
}

#[cfg(test)]
mod snapshot_json_tests {
    use super::*;

    fn snapshot(items: Value, control: Value) -> Snapshot {
        serde_json::from_value(json!({"sessionId":"s1","revision":4,"seq":5,"logEpoch":"e",
            "control": control, "queue": {"autoDrain": false, "items": items}}))
        .expect("snapshot fixture")
    }

    #[test]
    fn snapshot_json_keeps_items_auto_drain_and_every_control_field_of_the_frame() {
        let settled = json!({"phase":"draft","sessionEnded":false,"activeWorks":[],
            "apiRetry":null,"stopState":"idle","canStop":false});
        let cases = [
            (json!([]), settled.clone(), json!([])),
            (
                json!([{"queueItemId":"x"}]),
                settled.clone(),
                json!([{"queueItemId":"x"}]),
            ),
        ];
        for (items, control, expected_items) in cases {
            let out = snapshot_json(&snapshot(items, control.clone()));
            assert_eq!(out["sessionId"], "s1");
            assert_eq!(out["revision"], 4);
            assert_eq!(
                out["queue"],
                json!({"items": expected_items, "autoDrain": false})
            );
            let mut expected_control = control.as_object().cloned().unwrap();
            expected_control.insert("phase".into(), json!("draft"));
            assert_eq!(out["control"], Value::Object(expected_control));
        }
    }
}
