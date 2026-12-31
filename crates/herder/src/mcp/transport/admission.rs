use super::*;

impl CreateAdmission {
    pub(super) fn try_acquire(&self) -> Result<Permits, &'static str> {
        let read = self
            .read_slots
            .clone()
            .map(|slots| slots.try_acquire_owned())
            .transpose()
            .map_err(|_| "node_busy")?;
        let node = self
            .node_slots
            .clone()
            .map(|slots| slots.try_acquire_owned())
            .transpose()
            .map_err(|_| "node_busy")?;
        let owner = self
            .isolation
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| "owner_busy")?;
        Ok((owner, node, read))
    }
    pub(crate) fn reserve(
        &self,
        intent: String,
        payload: String,
        waiting: bool,
        record: impl FnOnce() -> Result<String, crate::application::scoped_stop::GateError>,
    ) -> Result<(String, Option<CreateReservation>), &'static str> {
        let mut queued = self.isolation.queued_creates.lock().unwrap();
        if let Some((expected, task)) = queued.get(&intent) {
            return if payload == *expected {
                Ok((task.clone(), None))
            } else {
                Err("idempotency_conflict")
            };
        }
        let pending = waiting
            .then(|| self.isolation.waiters.clone().try_acquire_owned())
            .transpose()
            .map_err(|_| "owner_queue_full")?;
        let task = record().map_err(|error| match error {
            crate::application::scoped_stop::GateError::IdempotencyConflict => {
                "idempotency_conflict"
            }
            _ => "create_queue_unavailable",
        })?;
        queued.insert(intent.clone(), (payload, task.clone()));
        Ok((
            task,
            Some(CreateReservation {
                isolation: self.isolation.clone(),
                intent,
                _pending: pending,
            }),
        ))
    }

    pub(super) async fn acquire_permits(&self) -> Permits {
        let read = match &self.read_slots {
            Some(slots) => Some(slots.clone().acquire_owned().await.expect("read slots stay open")),
            None => None,
        };
        loop {
            let owner = self
                .isolation
                .slots
                .clone()
                .acquire_owned()
                .await
                .expect("owner slots stay open");
            let Some(node) = &self.node_slots else {
                return (owner, None, read);
            };
            if let Ok(permit) = node.clone().try_acquire_owned() {
                return (owner, Some(permit), read);
            }
            drop(owner);
            let node = node
                .clone()
                .acquire_owned()
                .await
                .expect("node slots stay open");
            if let Ok(owner) = self.isolation.slots.clone().try_acquire_owned() {
                return (owner, Some(node), read);
            }
            drop(node);
        }
    }

    pub(crate) async fn acquire(&self) -> ActiveRequest {
        ActiveRequest::new(
            self.acquire_permits().await,
            self.label.clone(),
            self.isolation.clone(),
        )
    }
}

pub(crate) struct CreateReservation {
    isolation: Arc<OwnerIsolation>,
    intent: String,
    _pending: Option<OwnedSemaphorePermit>,
}

impl Drop for CreateReservation {
    fn drop(&mut self) {
        self.isolation
            .queued_creates
            .lock()
            .unwrap()
            .remove(&self.intent);
    }
}
