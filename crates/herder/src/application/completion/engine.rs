use super::*;

impl<F: Fn() -> u64> CompletionCore<F> {
    pub fn new(writer: Writer, clock: F) -> Self {
        Self { writer, clock }
    }

    pub(super) fn load(&self, key: &str) -> Result<Option<(u64, Record)>, OutboxError> {
        self.writer
            .get_setting_versioned(SCOPE, key)
            .map_err(|_| OutboxError::StoreUnavailable)?
            .map(|(revision, raw)| {
                decode_record(key,&raw).map(|record|(revision,record))
                    .map_err(|_|OutboxError::InvalidRecord)
            })
            .transpose()
    }
    pub(super) fn update(
        &mut self,
        key: &str,
        revision: u64,
        record: &Record,
    ) -> Result<bool, OutboxError> {
        if !record_matches_key(key,record) { return Err(OutboxError::InvalidRecord); }
        let raw = serde_json::to_string(record).map_err(|_| OutboxError::StoreUnavailable)?;
        self.writer
            .compare_and_set_setting(SCOPE, key, revision, &raw, &(self.clock)().to_string())
            .map_err(|_| OutboxError::StoreUnavailable)
    }

    pub fn accept_payload(
        &mut self,
        event: &ChildCompletion,
        payload: Value,
    ) -> Result<Admission, OutboxError> {
        self.accept(event, payload, false)
    }

    /// Admit a caller-authored delivery, where replaying a key with different
    /// content is a conflict rather than a renamed callback.
    pub fn accept_delivery(
        &mut self,
        event: &ChildCompletion,
        payload: Value,
    ) -> Result<Admission, OutboxError> {
        self.accept(event, payload, true)
    }

    pub(super) fn accept(
        &mut self,
        event: &ChildCompletion,
        payload: Value,
        strict_payload: bool,
    ) -> Result<Admission, OutboxError> {
        let Some(parent) = event.parent.as_ref() else {
            return Ok(Admission::Invalid);
        };
        if !event.confirmed
            || event.parent_stopped
            || event.event_id.is_empty()
            || parent == &event.child
        {
            return Ok(Admission::Invalid);
        }
        let key = key(event);
        // A rediscovered turn can have a renamed title. Replay the original
        // message stored at admission. Parent identity must still match.
        if let Some((_, old)) = self.load(&key)? {
            return Ok(
                if old.item.parent == *parent && (!strict_payload || old.item.payload == payload) {
                    Admission::Duplicate
                } else {
                    Admission::Conflict
                },
            );
        }
        let item = OutboxItem {
            child: event.child.clone(),
            parent: parent.clone(),
            event_id: event.event_id.clone(),
            request_key: key.clone(),
            payload,
        };
        let record = Record {
            item,
            created_at: Some((self.clock)()),
            attempts: 0,
            resends: 0,
            ready_at: 0,
            finished: false,
            parent_busy: false,
            bundle_key: None,
            bundle_missing: false,
            cloud_dispatch_unsettled: None,
            receipt: None,
            attempt_log: Vec::new(),
            attempt_log_truncated: 0,
        };
        let raw = serde_json::to_string(&record).map_err(|_| OutboxError::StoreUnavailable)?;
        // Leave room for first-lease metadata and a bounded transport receipt.
        if strict_payload && raw.len() > 60 * 1024 {
            return Ok(Admission::TooLarge);
        }
        Ok(
            match self
                .writer
                .put_setting_once(SCOPE, &key, &raw, &(self.clock)().to_string())
                .map_err(|_| OutboxError::StoreUnavailable)?
            {
                SettingAdmission::Stored => Admission::Accepted,
                SettingAdmission::Existing => Admission::Duplicate,
                SettingAdmission::Conflict => Admission::Conflict,
            },
        )
    }

    pub fn is_finished(&self, event: &ChildCompletion) -> Result<bool, OutboxError> {
        Ok(self
            .load(&key(event))?
            .is_some_and(|(_, record)| record.finished))
    }
}
