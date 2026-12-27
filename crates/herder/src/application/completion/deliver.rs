use super::*;
use std::collections::HashSet;

/// Errors no retry can cure in this process: there is nothing to send with.
pub(super) const FINAL_CALLBACK_ERRORS: [&str; 1] = ["callback_parent_unknown"];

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
    let Ok(Ok(pending)) = store.read(|writer| pending(writer.connection(), now())) else {
        return 0;
    };
    let mut sent = 0;
    let mut busy_parents = HashSet::new();
    for item in &pending {
        if busy_parents.contains(&item.parent) {
            continue;
        }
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
            if !allowed(item, writer.connection()) {
                return None;
            }
            CompletionCore::new(writer, &now)
                .acquire_lease(&event, lease_ms)
                .ok()
        });
        let Ok(Some(lease)) = lease else {
            continue;
        };
        let mut attempted = send(&lease.item);
        let busy = match &mut attempted {
            Err(error) if error.code == PARENT_BUSY => {
                let observed_at = now();
                let retry_at = observed_at.saturating_add(PARENT_BUSY_RETRY_MS);
                error.retry_at = Some(retry_at);
                busy_parents.insert(item.parent.clone());
                Some((observed_at, retry_at))
            }
            _ => None,
        };
        match &attempted {
            Ok(_) => {}
            Err(error) if error.code == PARENT_BUSY => {}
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
        let mut defer_failed = false;
        let settled = store.settle(|writer| {
            let mut core = CompletionCore::new(writer, &now);
            let result = match &attempted {
                Ok(receipt) => core.complete(&event, lease, receipt.clone()),
                Err(error) if FINAL_CALLBACK_ERRORS.contains(&error.code) => core.complete(
                    &event,
                    lease,
                    Some(
                        json!({"outcome":"unsupported","code":error.code,"message":error.message}),
                    ),
                ),
                Err(error) => core.release(&event, lease, error),
            };
            if matches!(&result, Ok(true)) && let Some((observed_at, retry_at)) = busy {
                for sibling in pending.iter().filter(|sibling| {
                    sibling.parent == item.parent && sibling.request_key != item.request_key
                }) {
                    if allowed(sibling, core.writer.connection())
                        && core.defer_busy(sibling, observed_at, retry_at).is_err()
                    {
                        defer_failed = true;
                    }
                }
            }
            result
        });
        if defer_failed {
            note("parent completion callback busy deferral remains unsettled".into());
        }
        if !matches!(settled, Ok(Ok(true))) {
            note("parent completion callback outcome remains unsettled".into());
        } else if attempted.is_ok() {
            sent += 1;
        }
    }
    // A due row may have just learned that its parent is busy. Judge the
    // stored observation before making a failure notice, not before the probe.
    if let Some(line) =
        overdue_notice_failure(store.read(|writer| enqueue_overdue_notices(writer, &now, timeout)))
    {
        note(line);
    }
    sent
}

/// The log line for a failed overdue-notice pass, if it is worth one. A busy write
/// gate is not a failure: the pass simply runs again on the next tick.
pub(super) fn overdue_notice_failure(
    outcome: Result<Result<(), OutboxError>, &'static str>,
) -> Option<String> {
    match outcome {
        Ok(Ok(())) | Err("callback_store_busy") => None,
        Ok(Err(error)) => Some(format!(
            "parent callback failure notification could not be queued: {error:?}"
        )),
        Err(reason) => Some(format!(
            "parent callback failure notification could not be queued: {reason}"
        )),
    }
}

pub(super) fn enqueue_overdue_notices<F: Fn() -> u64>(
    writer: Writer,
    now: &F,
    timeout: u64,
) -> Result<(), OutboxError> {
    let records = {
        let mut statement = writer
            .connection()
            .prepare("SELECT setting_key,value_json FROM settings WHERE scope=?1")
            .map_err(|_| OutboxError::StoreUnavailable)?;
        let rows = statement
            .query_map([SCOPE], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))
            .map_err(|_| OutboxError::StoreUnavailable)?;
        let mut records = Vec::new();
        for row in rows {
            let (key,raw)=row.map_err(|_|OutboxError::StoreUnavailable)?;
            // An inconsistent item also cannot authorize an overdue notice
            // to the wrong child or parent.
            let Ok(record)=decode_record(&key,&raw) else { continue; };
            if needs_overdue_notice(&record, now(), timeout) {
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
    let record=match decode_record(key,&raw?) {
        Ok(record)=>record,
        Err(reason)=>return Some(json!({"state":"unknown","finished":false,"last_error":reason,"reason":reason})),
    };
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
