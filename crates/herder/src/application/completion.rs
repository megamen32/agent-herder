//! One durable outbox row per child and turn. The row is inserted before I/O.
//! A versioned lease separates a bounded send from its durable acknowledgment.
use crate::{
    domain::{address::SessionRef, completion::ChildCompletion},
    store::{Writer, intents::SettingAdmission},
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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
    TooLarge,
}

#[derive(Debug, Serialize, Deserialize)]
struct Record {
    item: OutboxItem,
    #[serde(default)]
    created_at: Option<u64>,
    attempts: u64,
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
    attempt: u64,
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
/// The newest attempts kept on a row; older ones are dropped.
const ATTEMPT_LOG_LIMIT: usize = 16;

fn cloud_callback(record: &Record) -> bool {
    record.item.parent.0.starts_with("claude-web:")
}

fn completed_outcome(receipt: Option<&str>) -> &'static str {
    match receipt {
        Some("cloud_session_not_found") => "failed",
        _ => "delivered",
    }
}

fn callback_state(
    finished: bool,
    unsettled: bool,
    sending: bool,
    receipt: Option<&str>,
) -> &'static str {
    if finished {
        if completed_outcome(receipt) == "failed" || receipt == Some("unsupported") {
            "failed"
        } else {
            "acked"
        }
    } else if sending {
        "sent"
    } else if unsettled {
        "unknown"
    } else {
        "queued"
    }
}

fn release_decision(cloud: bool, error: &ParentSinkError) -> (bool, &'static str) {
    (
        cloud && error.retry_at.is_none() && error.code != "cloud_sender_unreachable",
        if error.retry_at.is_some() {
            "retrying"
        } else {
            "failed"
        },
    )
}

fn key(event: &ChildCompletion) -> String {
    outbox_key(&event.child.0, &event.event_id)
}

/// Stable identity of one child turn: the caller learns it from create and
/// reads the receipt by it.
pub fn outbox_key(child: &str, event_id: &str) -> String {
    let address = serde_json::to_vec(&(child, event_id)).expect("string tuple");
    format!(
        "parent-callback:{}",
        Sha256::digest(address)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

/// A binding of this process that can deliver a parent callback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackRoute {
    pub host: String,
    pub harness: String,
}

static CALLBACK_ROUTES: std::sync::RwLock<Vec<CallbackRoute>> = std::sync::RwLock::new(Vec::new());
static CALLBACK_PREFIX: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// The composition registers its bindings and the owner's message prefix
/// once, so create can say whether a named parent can be served.
pub fn configure_callback_delivery(routes: Vec<CallbackRoute>, message_prefix: Option<String>) {
    *CALLBACK_ROUTES.write().expect("callback routes lock") = routes;
    *CALLBACK_PREFIX.write().expect("callback prefix lock") = message_prefix;
}

pub fn callback_message_prefix() -> String {
    CALLBACK_PREFIX
        .read()
        .expect("callback prefix lock")
        .clone()
        .unwrap_or_default()
}

/// OpenChamber sessions are OpenCode sessions: the sender names the app, the
/// binding names the adapter.
pub fn harness_serves(binding_harness: &str, parent_harness: &str) -> bool {
    binding_harness == parent_harness
        || (parent_harness == "openchamber" && binding_harness == "opencode")
}

pub fn callback_route(
    parent: &crate::mcp::catalog::DeliveryPeer,
) -> Result<CallbackRoute, &'static str> {
    CALLBACK_ROUTES
        .read()
        .expect("callback routes lock")
        .iter()
        .find(|route| {
            route.host == parent.host_id && harness_serves(&route.harness, &parent.harness)
        })
        .cloned()
        .ok_or("no_callback_route")
}

/// What happens to a child's completion notification, read from the ledger.
pub fn callback_descriptor(
    connection: &rusqlite::Connection,
    child: &str,
    delivery_task: Option<&str>,
) -> Option<Value> {
    use crate::application::scoped_stop::attribution::AttributionRecord;
    use rusqlite::{OptionalExtension, params};
    let setting = |scope: String, key: &str| -> Option<String> {
        connection
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                params![scope, key],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten()
    };
    let enrolled: Option<String> = connection
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 LIMIT 1",
            params![json!(["cloud-completion", child]).to_string()],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    if enrolled.is_some() {
        return Some(json!({"state":"enrolled","transport":"claude_web"}));
    }
    let record: AttributionRecord =
        setting(json!(["attribution", child]).to_string(), "created_by")
            .and_then(|raw| serde_json::from_str(&raw).ok())?;
    if record.callback_disabled {
        return Some(json!({"state":"disabled"}));
    }
    // The explicit sender of create, or the caller session of a stdio owner.
    let Some(parent) = record.created_by_session.or(record.parent_session) else {
        return Some(json!({"state":"unsupported","reason":"no_parent"}));
    };
    let turn = delivery_task.and_then(|task| {
        connection
            .query_row(
                "SELECT json_extract(native_receipt,'$.native_id') FROM intents WHERE task_id=?1 AND state IN ('admitted','confirmed')",
                params![task],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
            .filter(|turn| !turn.is_empty())
    });
    // The key names the stored notification in either state, so the caller
    // can read what happened to it.
    let mut value = match callback_route(&parent) {
        Ok(route) => {
            json!({"state":"enrolled","transport":route.harness,"parent":parent})
        }
        Err(reason) => json!({"state":"unsupported","reason":reason,"parent":parent}),
    };
    if let Some(turn) = turn {
        value["key"] = json!(outbox_key(child, &turn));
    }
    Some(value)
}

/// Unfinished rows whose back-off has elapsed, in storage order.
pub fn pending(
    connection: &rusqlite::Connection,
    now: u64,
) -> Result<Vec<OutboxItem>, OutboxError> {
    let mut statement = connection
        .prepare("SELECT value_json FROM settings WHERE scope=?1")
        .map_err(|_| OutboxError::StoreUnavailable)?;
    let rows = statement
        .query_map([SCOPE], |row| row.get::<_, String>(0))
        .map_err(|_| OutboxError::StoreUnavailable)?;
    let mut pending = Vec::new();
    for row in rows {
        let record: Record = serde_json::from_str(&row.map_err(|_| OutboxError::StoreUnavailable)?)
            .map_err(|_| OutboxError::StoreUnavailable)?;
        if !record.finished && now >= record.ready_at {
            pending.push(record.item);
        }
    }
    Ok(pending)
}

/// Errors no retry can cure in this process: there is nothing to send with.
const FINAL_CALLBACK_ERRORS: [&str; 1] = ["callback_parent_unknown"];

/// Two short gate sections per row: nothing holds the owner's gate while a
/// parent is contacted.
pub trait OutboxStore {
    fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str>;
    fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str>;
}

impl OutboxStore for crate::application::scoped_stop::ScopedAuthority {
    fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.callback_store(f)
    }
    fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.settle_callback(f)
    }
}

/// Sends each due row once under its lease and records the answer, the
/// back-off, or the final reason. A lost answer meets the stored intent of
/// the same delivery key on the next attempt, never a second submit.
pub fn deliver_due<S: OutboxStore>(
    store: &S,
    now: impl Fn() -> u64,
    mut send: impl FnMut(&OutboxItem) -> Result<Option<Value>, ParentSinkError>,
    mut note: impl FnMut(String),
) -> usize {
    deliver_due_if(store, now, |_, _| true, &mut send, &mut note)
}

/// As [`deliver_due`], with an admission check performed under the same store
/// gate immediately before the lease is acquired.
pub fn deliver_due_if<S: OutboxStore>(
    store: &S,
    now: impl Fn() -> u64,
    mut allowed: impl FnMut(&OutboxItem, &rusqlite::Connection) -> bool,
    mut send: impl FnMut(&OutboxItem) -> Result<Option<Value>, ParentSinkError>,
    mut note: impl FnMut(String),
) -> usize {
    let timeout = std::env::var("HERDER_CALLBACK_FAILURE_MINUTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(5)
        .saturating_mul(60_000);
    if !matches!(
        store.read(|writer| enqueue_overdue_notices(writer, &now, timeout)),
        Ok(Ok(()))
    ) {
        note("parent callback failure notification could not be queued".into());
    }
    let Ok(Ok(pending)) = store.read(|writer| pending(writer.connection(), now())) else {
        return 0;
    };
    let mut sent = 0;
    for item in pending {
        let lease_ms = if item.parent.0.starts_with("claude-web:") {
            600_000
        } else {
            120_000
        };
        let event = ChildCompletion {
            event_id: item.event_id.clone(),
            child: item.child.clone(),
            parent: Some(item.parent.clone()),
            confirmed: true,
            parent_stopped: false,
        };
        let lease = store.read(|writer| {
            if !allowed(&item, writer.connection()) {
                return None;
            }
            CompletionCore::new(writer, &now)
                .acquire_lease(&event, lease_ms)
                .ok()
        });
        let Ok(Some(lease)) = lease else {
            continue;
        };
        let attempted = send(&lease.item);
        match &attempted {
            Ok(_) => {}
            Err(error) if FINAL_CALLBACK_ERRORS.contains(&error.code) => {
                note(format!(
                    "parent completion callback unsupported: {}",
                    error.code
                ));
            }
            Err(error) => note(format!(
                "parent completion callback unconfirmed: {}: {}",
                error.code, error.message
            )),
        }
        let settled = store.settle(|writer| {
            let mut core = CompletionCore::new(writer, &now);
            match &attempted {
                Ok(receipt) => core.complete(&event, lease, receipt.clone()),
                Err(error) if FINAL_CALLBACK_ERRORS.contains(&error.code) => core.complete(
                    &event,
                    lease,
                    Some(
                        json!({"outcome":"unsupported","code":error.code,"message":error.message}),
                    ),
                ),
                Err(error) => core.release(&event, lease, error),
            }
        });
        if !matches!(settled, Ok(Ok(true))) {
            note("parent completion callback outcome remains unsettled".into());
        } else if attempted.is_ok() {
            sent += 1;
        }
    }
    sent
}

fn enqueue_overdue_notices<F: Fn() -> u64>(
    writer: Writer,
    now: &F,
    timeout: u64,
) -> Result<(), OutboxError> {
    let records = {
        let mut statement = writer
            .connection()
            .prepare("SELECT value_json FROM settings WHERE scope=?1")
            .map_err(|_| OutboxError::StoreUnavailable)?;
        let rows = statement
            .query_map([SCOPE], |row| row.get::<_, String>(0))
            .map_err(|_| OutboxError::StoreUnavailable)?;
        let mut records = Vec::new();
        for row in rows {
            let record: Record =
                serde_json::from_str(&row.map_err(|_| OutboxError::StoreUnavailable)?)
                    .map_err(|_| OutboxError::StoreUnavailable)?;
            let failed = record
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt["outcome"] == "unsupported");
            let created = record
                .created_at
                .or_else(|| record.attempt_log.first().map(|attempt| attempt.started_at));
            if (!record.finished || failed)
                && record.item.payload["kind"] != "callback_delivery_failure"
                && created.is_some_and(|created| now().saturating_sub(created) >= timeout)
            {
                records.push(record.item);
            }
        }
        records
    };
    let mut core = CompletionCore::new(writer, now);
    for item in records {
        let event = ChildCompletion {
            event_id: format!("delivery-failure:{}", item.request_key),
            child: item.child.clone(),
            parent: Some(item.parent.clone()),
            confirmed: true,
            parent_stopped: false,
        };
        let mut payload = item.payload.clone();
        if !payload.is_object() {
            return Err(OutboxError::StoreUnavailable);
        }
        payload["kind"] = json!("callback_delivery_failure");
        payload["sender_kind"] = json!("service");
        payload["message"] = json!(format!(
            "[herder callback] Delivery of a child completion notification could not be confirmed. Check its callback status. Child: {}",
            item.child.0
        ));
        core.accept_payload(&event, payload)?;
    }
    Ok(())
}

/// The stored state of one callback, for the delivery receipt tool.
pub fn outbox_status(connection: &rusqlite::Connection, key: &str) -> Option<Value> {
    let raw: Option<String> = connection
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params![SCOPE, key],
            |row| row.get(0),
        )
        .optional()
        .ok()?;
    let record: Record = serde_json::from_str(&raw?).ok()?;
    let last = record.attempt_log.last();
    let state = callback_state(
        record.finished,
        record.cloud_dispatch_unsettled == Some(true),
        last.is_some_and(|attempt| attempt.finished_at.is_none()),
        record
            .receipt
            .as_ref()
            .and_then(|receipt| receipt["outcome"].as_str()),
    );
    let mut value = json!({
        "child": record.item.child,
        "parent": record.item.parent,
        "event_id": record.item.event_id,
        "attempts": record.attempts,
        "finished": record.finished,
        "state": state,
        "last_attempt_at": last.map(|attempt| attempt.started_at),
        "last_error": last.and_then(|attempt| attempt.error.as_deref()).or_else(|| {
            record.receipt.as_ref().filter(|_| state == "failed").and_then(|receipt| receipt["message"].as_str())
        }),
    });
    if let Some(receipt) = record.receipt {
        value["receipt"] = receipt;
    }
    if !record.finished && record.cloud_dispatch_unsettled != Some(true) {
        value["retry_at"] = json!(record.ready_at);
    }
    if let Some(last) = record.attempt_log.last() {
        value["last_attempt"] = json!({"started_at": last.started_at, "finished_at": last.finished_at, "outcome": last.outcome, "error": last.error});
    }
    Some(value)
}

/// Delivery records for a child whose session has already been authorized.
pub fn outbox_for_child(
    connection: &rusqlite::Connection,
    child: &str,
) -> rusqlite::Result<Vec<Value>> {
    let mut statement = connection.prepare(
        "SELECT setting_key FROM settings WHERE scope=?1 AND json_valid(value_json) AND json_extract(value_json, '$.item.child')=?2 ORDER BY updated_at DESC, setting_key",
    )?;
    let keys = statement.query_map(rusqlite::params![SCOPE, child], |row| {
        row.get::<_, String>(0)
    })?;
    let mut result = Vec::new();
    for key in keys {
        if let Some(status) = outbox_status(connection, &key?) {
            result.push(status);
        }
    }
    Ok(result)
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

    fn accept(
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
            ready_at: 0,
            finished: false,
            cloud_dispatch_unsettled: None,
            receipt: None,
            attempt_log: Vec::new(),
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
    fn callback_outcome_table() {
        for (finished, unsettled, sending, receipt, state, outcome) in [
            (false, true, false, None, "unknown", "delivered"),
            (false, false, false, None, "queued", "delivered"),
            (false, true, true, None, "sent", "delivered"),
            (
                true,
                false,
                false,
                Some("cloud_session_not_found"),
                "failed",
                "failed",
            ),
            (
                true,
                false,
                false,
                Some("unsupported"),
                "failed",
                "delivered",
            ),
            (true, false, false, None, "acked", "delivered"),
        ] {
            assert_eq!(callback_state(finished, unsettled, sending, receipt), state);
            assert_eq!(completed_outcome(receipt), outcome);
        }
    }

    #[test]
    fn release_decision_table() {
        for (cloud, code, retry_at, expected) in [
            (true, "cloud_send_failed", None, (true, "failed")),
            (true, "cloud_sender_unreachable", None, (false, "failed")),
            (true, "cloud_send_failed", Some(42), (false, "retrying")),
            (false, "cloud_send_failed", None, (false, "failed")),
        ] {
            let error = ParentSinkError {
                code,
                retry_at,
                message: "detail".into(),
            };
            assert_eq!(release_decision(cloud, &error), expected);
        }
    }

    #[test]
    fn ambiguous_cloud_error_is_recorded_without_allowing_replay() {
        let now = Cell::new(100);
        let mut core = CompletionCore::new(Writer::temporary().unwrap(), || now.get());
        let event = ChildCompletion {
            event_id: "error".into(),
            child: SessionRef("child".into()),
            parent: Some(SessionRef("claude-web:session_fixture".into())),
            confirmed: true,
            parent_stopped: false,
        };
        core.accept_payload(&event, json!({"message":"done"}))
            .unwrap();
        let lease = core.acquire_lease(&event, 1).unwrap();
        assert!(
            core.release(
                &event,
                lease,
                &ParentSinkError::unknown("cloud_send_failed")
            )
            .unwrap()
        );
        let (_, record) = core.load(&key(&event)).unwrap().unwrap();
        let attempt = record.attempt_log.last().unwrap();
        assert_eq!(attempt.finished_at, Some(100));
        assert_eq!(attempt.error.as_deref(), Some("cloud_send_failed"));
        assert_eq!(record.cloud_dispatch_unsettled, Some(true));
        let status = outbox_status(core.writer.connection(), &key(&event)).unwrap();
        assert_eq!(status["state"], "unknown");
        assert!(status.get("retry_at").is_none());
        now.set(10_000);
        assert!(core.acquire_lease(&event, 1).is_err());
    }

    #[test]
    fn missing_cloud_session_is_final_failure() {
        let mut core = CompletionCore::new(Writer::temporary().unwrap(), || 100);
        let event = ChildCompletion {
            event_id: "missing".into(),
            child: SessionRef("child".into()),
            parent: Some(SessionRef("claude-web:session_fixture".into())),
            confirmed: true,
            parent_stopped: false,
        };
        core.accept_delivery(&event, json!({"message":"done"}))
            .unwrap();
        let lease = core.acquire_lease(&event, 1).unwrap();
        assert!(
            core.complete(
                &event,
                lease,
                Some(json!({"outcome":"cloud_session_not_found"}))
            )
            .unwrap()
        );
        let status = outbox_status(core.writer.connection(), &key(&event)).unwrap();
        assert_eq!(status["state"], "failed");
        assert_eq!(status["last_attempt"]["outcome"], "failed");
        assert_eq!(status["last_attempt"]["error"], "cloud_session_not_found");
        assert!(status.get("retry_at").is_none());
        assert!(core.acquire_lease(&event, 1).is_err());
    }

    #[test]
    fn explicit_delivery_reuses_its_key_and_rejects_changed_content() {
        let mut core = CompletionCore::new(Writer::temporary().unwrap(), || 0);
        let event = ChildCompletion {
            event_id: "request-key".into(),
            child: SessionRef("cloud-delivery:caller".into()),
            parent: Some(SessionRef("claude-web:session_target".into())),
            confirmed: true,
            parent_stopped: false,
        };
        assert_eq!(
            core.accept_delivery(&event, json!({"message":"first"}))
                .unwrap(),
            Admission::Accepted
        );
        assert_eq!(
            core.accept_delivery(&event, json!({"message":"first"}))
                .unwrap(),
            Admission::Duplicate
        );
        assert_eq!(
            core.accept_delivery(&event, json!({"message":"changed"}))
                .unwrap(),
            Admission::Conflict
        );

        let large = ChildCompletion {
            event_id: "large-key".into(),
            ..event
        };
        assert_eq!(
            core.accept_delivery(&large, json!({"message":"x".repeat(61 * 1024)}))
                .unwrap(),
            Admission::TooLarge
        );
    }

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
    fn a_long_retry_keeps_the_row_writable() {
        let path = std::env::temp_dir().join(format!(
            "herder-callback-retry-{}-{}.sqlite",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        drop(Writer::create_file(&path).unwrap());
        let now = Cell::new(100);
        let mut core = CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
        let event = ChildCompletion {
            event_id: "offline-turn".into(),
            child: SessionRef("native-child".into()),
            parent: Some(SessionRef("claude-web:session_fixture".into())),
            confirmed: true,
            parent_stopped: false,
        };
        core.accept_payload(&event, json!({"message": "x".repeat(2000)}))
            .unwrap();
        let offline = ParentSinkError {
            code: "cloud_sender_unreachable",
            retry_at: None,
            message: "browser_chat_tool_error before send ".repeat(8),
        };
        for _ in 0..600 {
            let lease = core.acquire_lease(&event, 600_000).unwrap();
            assert!(core.release(&event, lease, &offline).unwrap());
            now.set(now.get() + 200_000);
        }
        let (_, record) = core.load(&key(&event)).unwrap().unwrap();
        assert_eq!(record.attempt_log.len(), ATTEMPT_LOG_LIMIT);
        assert_eq!(json!(record.attempts), json!(600));
        let lease = core.acquire_lease(&event, 600_000).unwrap();
        assert!(
            core.complete(&event, lease, Some(json!({"ok": true})))
                .unwrap()
        );
        std::fs::remove_file(path).unwrap();
    }

    struct Store(std::path::PathBuf);
    impl OutboxStore for Store {
        fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
            let writer = Writer::open_file(&self.0).map_err(|_| "unavailable")?;
            Ok(f(writer))
        }
        fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
            let writer = Writer::open_file(&self.0).map_err(|_| "unavailable")?;
            Ok(f(writer))
        }
    }

    #[test]
    fn denied_admission_preserves_outbox_then_delivers_once() {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("outbox.sqlite");
        drop(Writer::create_file(&path).unwrap());
        let now = Cell::new(100);
        let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
        let event = ChildCompletion {
            event_id: "admission-fixture".into(),
            child: SessionRef("cloud-delivery:fixture".into()),
            parent: Some(SessionRef("claude-web:session_fixture".into())),
            confirmed: true,
            parent_stopped: false,
        };
        assert_eq!(
            open()
                .accept_delivery(
                    &event,
                    json!({"kind": "explicit_cloud_delivery", "message": "fixture"}),
                )
                .unwrap(),
            Admission::Accepted
        );
        let snapshot = || {
            let (revision, record) = open().load(&key(&event)).unwrap().unwrap();
            (revision, serde_json::to_value(record).unwrap())
        };
        let before = snapshot();
        let store = Store(path.clone());
        let sends = Cell::new(0);
        let mut send = |_: &OutboxItem| -> Result<Option<Value>, ParentSinkError> {
            sends.set(sends.get() + 1);
            Ok(Some(json!({"native_receipt_id": "fixture-receipt"})))
        };
        assert_eq!(
            deliver_due_if(&store, || now.get(), |_, _| false, &mut send, |_| {}),
            0
        );
        assert_eq!(sends.get(), 0);
        assert_eq!(snapshot(), before);
        assert_eq!(
            deliver_due_if(&store, || now.get(), |_, _| true, &mut send, |_| {}),
            1
        );
        assert_eq!(sends.get(), 1);
        let (_, finished) = snapshot();
        assert_eq!(finished["attempts"], 1);
        assert_eq!(finished["finished"], true);
        assert_eq!(finished["receipt"]["native_receipt_id"], "fixture-receipt");
        assert_eq!(
            deliver_due_if(&store, || now.get(), |_, _| true, &mut send, |_| {}),
            0
        );
        assert_eq!(sends.get(), 1);
    }

    #[test]
    fn each_due_row_is_sent_once_and_a_retry_after_backoff_never_duplicates() {
        let path = std::env::temp_dir().join(format!(
            "herder-outbox-worker-{}-{}.sqlite",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        drop(Writer::create_file(&path).unwrap());
        let now = Cell::new(100);
        let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
        let event = |turn: &str| ChildCompletion {
            event_id: turn.into(),
            child: SessionRef("child".into()),
            parent: Some(SessionRef("callback-parent:openchamber:h:ses_1".into())),
            confirmed: true,
            parent_stopped: false,
        };
        let lost = event("lost");
        let refused = event("refused");
        let unroutable = event("unroutable");
        let mut core = open();
        core.accept_payload(&lost, json!({"message":"a"})).unwrap();
        core.accept_payload(&refused, json!({"message":"b"}))
            .unwrap();
        core.accept_payload(&unroutable, json!({"message":"c"}))
            .unwrap();
        let queued = outbox_status(core.writer.connection(), &outbox_key("child", "lost")).unwrap();
        assert_eq!(queued["state"], "queued");
        let store = Store(path.clone());
        let sends = Cell::new(0);
        let mut send = |item: &OutboxItem| match item.event_id.as_str() {
            // The first answer is lost after the parent accepted the message.
            "lost" if sends.get() == 0 => {
                sends.set(sends.get() + 1);
                Err(ParentSinkError::unknown("delivery_unconfirmed"))
            }
            "lost" => {
                // A retry meets the stored intent of the same key: no second submit.
                Ok(Some(
                    json!({"outcome":"confirmed","native_receipt_id":"msg_1"}),
                ))
            }
            "refused" => {
                sends.set(sends.get() + 1);
                Ok(Some(
                    json!({"outcome":"confirmed","native_receipt_id":"msg_2"}),
                ))
            }
            _ => Err(ParentSinkError::unknown("no_callback_route")),
        };
        let mut notes = Vec::new();
        assert_eq!(
            deliver_due(&store, || now.get(), &mut send, |line| notes.push(line)),
            1
        );
        let status = |turn: &str| {
            let core = open();
            let (key, record) = core.load(&outbox_key("child", turn)).unwrap().unwrap();
            (key, record.finished, record.receipt.clone())
        };
        // "lost": released with back-off, nothing finished; "refused": delivered once.
        assert!(!status("lost").1);
        assert_eq!(status("lost").2, None);
        let failed = outbox_status(core.writer.connection(), &outbox_key("child", "lost")).unwrap();
        assert_eq!(failed["state"], "queued");
        assert_eq!(failed["last_error"], "delivery_unconfirmed");
        assert_eq!(failed["last_attempt_at"], 100);
        assert_eq!(status("refused").2.unwrap()["native_receipt_id"], "msg_2");
        let acked =
            outbox_status(core.writer.connection(), &outbox_key("child", "refused")).unwrap();
        assert_eq!(acked["state"], "acked");
        // A route can return after a temporary outage, so retain the row.
        let unroutable = status("unroutable");
        assert!(!unroutable.1);
        let failed =
            outbox_status(core.writer.connection(), &outbox_key("child", "unroutable")).unwrap();
        assert_eq!(failed["state"], "queued");
        assert_eq!(failed["last_error"], "no_callback_route");
        assert!(
            notes
                .iter()
                .any(|line| line.contains("unconfirmed: delivery_unconfirmed"))
        );
        assert!(
            notes
                .iter()
                .any(|line| line.contains("unconfirmed: no_callback_route"))
        );
        // Before the back-off elapses nothing is sent.
        assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
        assert_eq!(sends.get(), 2);
        now.set(100_000);
        assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 1);
        assert!(status("lost").1);
        // Every row is closed: a further pass touches nothing.
        assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
        assert_eq!(sends.get(), 2);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn openchamber_sender_is_served_by_the_opencode_binding_of_its_host() {
        let peer = |harness: &str, host: &str| crate::mcp::catalog::DeliveryPeer {
            host_id: host.into(),
            harness: harness.into(),
            native_session_id: "ses_1".into(),
        };
        configure_callback_delivery(
            vec![
                CallbackRoute {
                    host: "h".into(),
                    harness: "opencode".into(),
                },
                CallbackRoute {
                    host: "h".into(),
                    harness: "codex".into(),
                },
            ],
            None,
        );
        assert_eq!(
            callback_route(&peer("openchamber", "h")).unwrap().harness,
            "opencode"
        );
        assert_eq!(
            callback_route(&peer("opencode", "h")).unwrap().harness,
            "opencode"
        );
        assert_eq!(
            callback_route(&peer("codex", "h")).unwrap().harness,
            "codex"
        );
        assert_eq!(
            callback_route(&peer("claude", "h")),
            Err("no_callback_route")
        );
        assert_eq!(
            callback_route(&peer("openchamber", "other")),
            Err("no_callback_route")
        );
        assert_eq!(callback_message_prefix(), "");
    }

    #[test]
    fn descriptor_reports_the_callback_of_a_child_from_the_ledger() {
        configure_callback_delivery(
            vec![CallbackRoute {
                host: "h".into(),
                harness: "opencode".into(),
            }],
            None,
        );
        let path = std::env::temp_dir().join(format!(
            "herder-callback-descriptor-{}-{}.sqlite",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let mut writer = Writer::create_file(&path).unwrap();
        let parent = json!({"callback_disabled":false,"created_by_session":{"hostId":"h","harness":"openchamber","nativeSessionId":"ses_1"},"parent_session":null,"first_delivered_by_session":null,"created_by_label":null});
        writer.connection_mut().execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,'created_by',?2,1,'1')", rusqlite::params![json!(["attribution","session:c"]).to_string(), parent.to_string()]).unwrap();
        writer.connection_mut().execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('create-prompt-task:t','owner','prepared','n','n')", []).unwrap();
        writer.connection_mut().execute("INSERT INTO intents(intent_id,task_id,principal,target,request_key,payload_hash,state,native_receipt,created_at,updated_at,retain_until) VALUES ('create-prompt-intent:t','create-prompt-task:t','owner','session:c','create-prompt:t','sha','admitted',?1,'n','n','9999')", rusqlite::params![json!({"native_id":"turn-1"}).to_string()]).unwrap();
        let none = json!({"callback_disabled":false,"created_by_session":null,"parent_session":null,"first_delivered_by_session":null,"created_by_label":null});
        writer.connection_mut().execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,'created_by',?2,1,'1')", rusqlite::params![json!(["attribution","session:none"]).to_string(), none.to_string()]).unwrap();
        let connection = writer.connection();
        let callback =
            callback_descriptor(connection, "session:c", Some("create-prompt-task:t")).unwrap();
        assert_eq!(callback["state"], "enrolled");
        assert_eq!(callback["key"], outbox_key("session:c", "turn-1"));
        assert_eq!(callback["parent"]["harness"], "openchamber");
        // The prompt is not admitted yet: no key, still enrolled.
        assert!(
            callback_descriptor(connection, "session:c", None)
                .unwrap()
                .get("key")
                .is_none()
        );
        // No parent named: the caller learns it instead of waiting for a message.
        assert_eq!(
            callback_descriptor(connection, "session:none", None).unwrap()["reason"],
            "no_parent"
        );
        drop(writer);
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
