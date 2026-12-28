use super::*;

impl<F: Fn() -> u64> CompletionCore<F> {
    pub fn acquire_lease(
        &mut self,
        event: &ChildCompletion,
        ttl_ms: u64,
    ) -> Result<Lease, OutboxError> {
        let key = key(event);
        let (revision, mut record) = self.load(&key)?.ok_or(OutboxError::LeaseUnavailable)?;
        let now = (self.clock)();
        if record.finished || now < record.ready_at || ttl_ms == 0 {
            return Err(OutboxError::LeaseUnavailable);
        }
        if cloud_callback(&record) {
            // The CLI does not send an idempotency key. A restart can lose
            // the acknowledgement after the parent has received the message.
            if record.cloud_dispatch_unsettled == Some(true)
                || (record.cloud_dispatch_unsettled.is_none()
                    && record.attempts > 0
                    && self.legacy_unsettled_cloud_dispatch(&key, record.ready_at)?)
            {
                return Err(OutboxError::LeaseUnavailable);
            }
            record.cloud_dispatch_unsettled = Some(true);
        }
        record.parent_busy = false;
        record.ready_at = now.saturating_add(ttl_ms);
        record.attempts = record.attempts.saturating_add(1);
        record.attempt_log.push(AttemptRecord {
            attempt: record.attempts,
            started_at: now,
            finished_at: None,
            outcome: "sending".into(),
            error: None,
        });
        // A row can retry all night while the parent is offline. The store
        // refuses a value over 64 KiB, which would strand the row mid-send.
        let excess = record.attempt_log.len().saturating_sub(ATTEMPT_LOG_LIMIT);
        record.attempt_log.drain(..excess);
        if !self.update(&key, revision, &record)? {
            return Err(OutboxError::LeaseUnavailable);
        }
        Ok(Lease {
            item: record.item.clone(),
            revision: revision + 1,
            record,
        })
    }
    pub(super) fn legacy_unsettled_cloud_dispatch(
        &self,
        key: &str,
        ready_at: u64,
    ) -> Result<bool, OutboxError> {
        let updated_at: String = self
            .writer
            .connection()
            .query_row(
                "SELECT updated_at FROM settings WHERE scope=?1 AND setting_key=?2",
                rusqlite::params![SCOPE, key],
                |row| row.get(0),
            )
            .map_err(|_| OutboxError::StoreUnavailable)?;
        let updated_at = updated_at
            .parse::<u64>()
            .map_err(|_| OutboxError::StoreUnavailable)?;
        // The old lease and CAS took consecutive wall-clock readings.
        Ok((LEGACY_CLOUD_LEASE_MS - 1000..=LEGACY_CLOUD_LEASE_MS)
            .contains(&ready_at.saturating_sub(updated_at)))
    }

    pub fn complete(
        &mut self,
        event: &ChildCompletion,
        lease: Lease,
        receipt: Option<Value>,
    ) -> Result<bool, OutboxError> {
        let outcome = completed_outcome(
            receipt
                .as_ref()
                .and_then(|receipt| receipt["outcome"].as_str()),
        );
        let mut record = lease.record;
        record.finished = true;
        record.cloud_dispatch_unsettled = None;
        record.receipt = receipt;
        if let Some(attempt) = record.attempt_log.last_mut() {
            attempt.finished_at = Some((self.clock)());
            attempt.outcome = outcome.into();
            if outcome == "failed" {
                attempt.error = record
                    .receipt
                    .as_ref()
                    .and_then(|receipt| {
                        receipt["code"]
                            .as_str()
                            .or_else(|| receipt["outcome"].as_str())
                    })
                    .map(str::to_owned);
            }
        }
        self.update(&key(event), lease.revision, &record)
    }
    pub(super) fn defer_busy(
        &mut self,
        item: &OutboxItem,
        observed_at: u64,
        retry_at: u64,
    ) -> Result<bool, OutboxError> {
        let Some((revision, mut record)) = self.load(&item.request_key)? else {
            return Ok(false);
        };
        if !can_defer_busy(&record, &item.parent, observed_at) {
            return Ok(false);
        }
        record.parent_busy = true;
        record.ready_at = retry_at;
        self.update(&item.request_key, revision, &record)
    }

    pub fn release(
        &mut self,
        event: &ChildCompletion,
        lease: Lease,
        error: &ParentSinkError,
    ) -> Result<bool, OutboxError> {
        let mut record = lease.record;
        let delay = (1000u64 << record.attempts.saturating_sub(1).min(6)).min(180_000);
        let (unsettled, outcome) = release_decision(cloud_callback(&record), error);
        if cloud_callback(&record) {
            record.cloud_dispatch_unsettled = Some(unsettled);
        }
        if let Some(attempt) = record.attempt_log.last_mut() {
            attempt.finished_at = Some((self.clock)());
            attempt.outcome = outcome.into();
            attempt.error = Some(if error.code == error.message {
                error.code.to_owned()
            } else {
                format!("{}: {}", error.code, error.message)
            });
        }
        record.parent_busy = error.code == PARENT_BUSY;
        if error.code == STORED_SEND_REFUSED {
            record.resends = record.resends.saturating_add(1);
        }
        record.ready_at = error.retry_at.unwrap_or_else(|| {
            (self.clock)().saturating_add(if record.parent_busy { PARENT_BUSY_RETRY_MS } else { delay })
        });
        self.update(&key(event), lease.revision, &record)
    }
}
