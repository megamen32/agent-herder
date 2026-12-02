//! One durable outbox row per child and turn. The row is inserted before I/O.
//! A versioned lease separates a bounded send from its durable acknowledgment.
use crate::{
    domain::{address::SessionRef, completion::ChildCompletion},
    store::{Writer, intents::SettingAdmission},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub trait ParentSink {
    fn send(&self, item: &OutboxItem) -> Result<Option<Value>, ParentSinkError>;
}
#[derive(Debug)]
pub struct ParentSinkError {
    pub code: &'static str,
    pub retry_at: Option<u64>,
    pub message: String,
}
impl ParentSinkError {
    pub fn unknown(code: &'static str) -> Self {
        Self { code, retry_at: None, message: code.into() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutboxItem {
    pub child: SessionRef,
    pub parent: SessionRef,
    pub event_id: String,
    pub request_key: String,
    pub payload: Value,
}
#[derive(Debug, PartialEq, Eq)]
pub enum Admission {
    Accepted,
    Duplicate,
    Conflict,
    Invalid,
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    item: OutboxItem,
    attempts: u8,
    ready_at: u64,
    finished: bool,
    receipt: Option<Value>,
}
pub struct Lease {
    pub item: OutboxItem,
    revision: u64,
    record: Record,
}
pub struct CompletionCore<F> {
    writer: Writer,
    clock: F,
}
#[derive(Debug)]
pub enum OutboxError {
    StoreUnavailable,
    LeaseUnavailable,
}

const SCOPE: &str = "completion-outbox-v1";

fn key(event: &ChildCompletion) -> String {
    let address = serde_json::to_vec(&(&event.child.0, &event.event_id)).expect("string tuple");
    format!(
        "parent-callback:{}",
        Sha256::digest(address)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

impl<F: Fn() -> u64> CompletionCore<F> {
    pub fn new(writer: Writer, clock: F) -> Self {
        Self { writer, clock }
    }

    fn load(&self, key: &str) -> Result<Option<(u64, Record)>, OutboxError> {
        self.writer
            .get_setting_versioned(SCOPE, key)
            .map_err(|_| OutboxError::StoreUnavailable)?
            .map(|(revision, raw)| {
                serde_json::from_str(&raw)
                    .map(|record| (revision, record))
                    .map_err(|_| OutboxError::StoreUnavailable)
            })
            .transpose()
    }
    fn update(&mut self, key: &str, revision: u64, record: &Record) -> Result<bool, OutboxError> {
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
            return Ok(if old.item.parent == *parent {
                Admission::Duplicate
            } else {
                Admission::Conflict
            });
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
            attempts: 0,
            ready_at: 0,
            finished: false,
            receipt: None,
        };
        let raw = serde_json::to_string(&record).map_err(|_| OutboxError::StoreUnavailable)?;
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
        Ok(self.load(&key(event))?.is_some_and(|(_, record)| record.finished))
    }

    pub fn acquire_lease(
        &mut self,
        event: &ChildCompletion,
        ttl_ms: u64,
    ) -> Result<Lease, OutboxError> {
        let key = key(event);
        let (revision, mut record) = self.load(&key)?.ok_or(OutboxError::LeaseUnavailable)?;
        let now = (self.clock)();
        if record.finished || now < record.ready_at
            || ttl_ms == 0
        {
            return Err(OutboxError::LeaseUnavailable);
        }
        record.ready_at = now.saturating_add(ttl_ms);
        record.attempts = record.attempts.saturating_add(1);
        if !self.update(&key, revision, &record)? {
            return Err(OutboxError::LeaseUnavailable);
        }
        Ok(Lease {
            item: record.item.clone(),
            revision: revision + 1,
            record,
        })
    }
    pub fn complete(
        &mut self,
        event: &ChildCompletion,
        lease: Lease,
        receipt: Option<Value>,
    ) -> Result<bool, OutboxError> {
        let mut record = lease.record;
        record.finished = true;
        record.receipt = receipt;
        self.update(&key(event), lease.revision, &record)
    }
    pub fn release(&mut self, event: &ChildCompletion, lease: Lease, error: &ParentSinkError) -> Result<bool, OutboxError> {
        let mut record = lease.record;
        let delay = (1000u64 << record.attempts.saturating_sub(1).min(6)).min(180_000);
        record.ready_at = error.retry_at.unwrap_or_else(|| (self.clock)().saturating_add(delay));
        self.update(&key(event), lease.revision, &record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    #[test]
    fn restart_and_unknown_preserve_the_original_wake_and_fence_stale_ack() {
        let path = std::env::temp_dir().join(format!(
            "herder-callback-{}-{}.sqlite",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        drop(Writer::create_file(&path).unwrap());
        let now = Cell::new(100);
        let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
        let event = ChildCompletion {
            event_id: "turn".into(),
            child: SessionRef("child".into()),
            parent: Some(SessionRef("parent".into())),
            confirmed: true,
            parent_stopped: false,
        };
        let mut core = open();
        assert_eq!(
            core.accept_payload(&event, json!({"message":"first"}))
                .unwrap(),
            Admission::Accepted
        );
        let stale = core.acquire_lease(&event, 2000).unwrap();
        drop(core);
        let mut core = open();
        assert!(core.acquire_lease(&event, 2000).is_err());
        now.set(2101);
        let retry = core.acquire_lease(&event, 2000).unwrap();
        assert_eq!(stale.item.request_key, retry.item.request_key);
        assert!(!core.complete(&event, stale, None).unwrap());
        assert!(core.release(&event, retry, &ParentSinkError::unknown("test")).unwrap());
        assert!(core.acquire_lease(&event, 2000).is_err());
        now.set(5000);
        assert_eq!(
            core.accept_payload(&event, json!({"message":"renamed"}))
                .unwrap(),
            Admission::Duplicate
        );
        let retry = core.acquire_lease(&event, 2000).unwrap();
        assert_eq!(retry.item.payload["message"], "first");
        assert!(
            core.complete(&event, retry, Some(json!("native receipt")))
                .unwrap()
        );
        assert!(open().acquire_lease(&event, 2000).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
