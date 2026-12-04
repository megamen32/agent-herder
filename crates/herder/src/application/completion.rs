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
        Self {
            code,
            retry_at: None,
            message: code.into(),
        }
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
    #[serde(default)]
    cloud_dispatch_unsettled: Option<bool>,
    receipt: Option<Value>,
    #[serde(default)]
    attempt_log: Vec<AttemptRecord>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct AttemptRecord {
    attempt: u8,
    started_at: u64,
    finished_at: Option<u64>,
    outcome: String,
    error: Option<String>,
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
const LEGACY_CLOUD_LEASE_MS: u64 = 600_000;

fn cloud_callback(record: &Record) -> bool {
    record.item.parent.0.starts_with("claude-web:")
}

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
            cloud_dispatch_unsettled: None,
            receipt: None,
            attempt_log: Vec::new(),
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
        Ok(self
            .load(&key(event))?
            .is_some_and(|(_, record)| record.finished))
    }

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
        record.ready_at = now.saturating_add(ttl_ms);
        record.attempts = record.attempts.saturating_add(1);
        record.attempt_log.push(AttemptRecord {
            attempt: record.attempts,
            started_at: now,
            finished_at: None,
            outcome: "sending".into(),
            error: None,
        });
        if !self.update(&key, revision, &record)? {
            return Err(OutboxError::LeaseUnavailable);
        }
        Ok(Lease {
            item: record.item.clone(),
            revision: revision + 1,
            record,
        })
    }
    fn legacy_unsettled_cloud_dispatch(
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
        let mut record = lease.record;
        record.finished = true;
        record.cloud_dispatch_unsettled = None;
        record.receipt = receipt;
        if let Some(attempt) = record.attempt_log.last_mut() {
            attempt.finished_at = Some((self.clock)());
            attempt.outcome = "delivered".into();
        }
        self.update(&key(event), lease.revision, &record)
    }
    pub fn release(
        &mut self,
        event: &ChildCompletion,
        lease: Lease,
        error: &ParentSinkError,
    ) -> Result<bool, OutboxError> {
        let mut record = lease.record;
        let delay = (1000u64 << record.attempts.saturating_sub(1).min(6)).min(180_000);
        if cloud_callback(&record) {
            if error.retry_at.is_none() && error.code != "cloud_sender_unreachable" {
                // Preserve ambiguous dispatch for reconciliation instead of
                // treating lease expiry as proof the parent got no message.
                return Ok(false);
            }
            record.cloud_dispatch_unsettled = Some(false);
        }
        if let Some(attempt) = record.attempt_log.last_mut() {
            attempt.finished_at = Some((self.clock)());
            attempt.outcome = if error.retry_at.is_some() {
                "retrying"
            } else {
                "failed"
            }
            .into();
            attempt.error = Some(error.message.clone());
        }
        record.ready_at = error
            .retry_at
            .unwrap_or_else(|| (self.clock)().saturating_add(delay));
        self.update(&key(event), lease.revision, &record)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::Cell;

    #[test]
    fn cloud_dispatch_is_not_replayed_after_a_restart_without_an_ack() {
        let path = std::env::temp_dir().join(format!(
            "herder-cloud-callback-{}-{}.sqlite",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        drop(Writer::create_file(&path).unwrap());
        let now = Cell::new(100);
        let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
        let event = ChildCompletion {
            event_id: "native-turn".into(),
            child: SessionRef("native-child".into()),
            parent: Some(SessionRef("claude-web:session_fixture".into())),
            confirmed: true,
            parent_stopped: false,
        };
        let mut core = open();
        assert_eq!(
            core.accept_payload(&event, json!({"message":"completion"}))
                .unwrap(),
            Admission::Accepted
        );
        let dispatched = core.acquire_lease(&event, 600_000).unwrap();
        drop(core);
        now.set(700_000);
        let mut restarted = open();
        assert!(restarted.acquire_lease(&event, 600_000).is_err());
        assert!(
            restarted
                .complete(&event, dispatched, Some(json!({"ok":true})))
                .unwrap()
        );
        assert!(open().acquire_lease(&event, 600_000).is_err());

        let legacy = ChildCompletion {
            event_id: "legacy-turn".into(),
            ..event.clone()
        };
        restarted
            .accept_payload(&legacy, json!({"message":"legacy"}))
            .unwrap();
        restarted.acquire_lease(&legacy, 600_000).unwrap();
        let legacy_key = key(&legacy);
        let (revision, mut record) = restarted.load(&legacy_key).unwrap().unwrap();
        record.cloud_dispatch_unsettled = None;
        assert!(restarted.update(&legacy_key, revision, &record).unwrap());
        now.set(1_400_000);
        assert!(open().acquire_lease(&legacy, 600_000).is_err());

        let rejected = ChildCompletion {
            event_id: "rejected-turn".into(),
            ..event
        };
        restarted
            .accept_payload(&rejected, json!({"message":"retry"}))
            .unwrap();
        let rejected_lease = restarted.acquire_lease(&rejected, 600_000).unwrap();
        let rate_limit = ParentSinkError {
            code: "cloud_send_failed",
            retry_at: Some(1_410_000),
            message: "rate limited".into(),
        };
        assert!(
            restarted
                .release(&rejected, rejected_lease, &rate_limit)
                .unwrap()
        );
        assert!(open().acquire_lease(&rejected, 600_000).is_err());
        now.set(1_410_000);
        assert!(open().acquire_lease(&rejected, 600_000).is_ok());
        std::fs::remove_file(path).unwrap();
    }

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
        assert!(
            core.release(&event, retry, &ParentSinkError::unknown("test"))
                .unwrap()
        );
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
