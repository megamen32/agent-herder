use super::*;
use std::collections::HashSet;
use super::bundle::{Claim, plans};

/// Every owner that could serve the parent refused it for good; the message
/// names each owner and its reason.
pub const CALLBACK_ROUTE_REFUSED: &str = "callback_route_refused";
/// Errors no retry can cure in this process: there is nothing to send with.
pub(super) const FINAL_CALLBACK_ERRORS: [&str; 2] = ["callback_parent_unknown", CALLBACK_ROUTE_REFUSED];

/// Two short gate sections per row: nothing holds the owner's gate while a
/// parent is contacted.
pub trait OutboxStore {
    fn look<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str>;
    fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str>;
    fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str>;
}

impl OutboxStore for crate::application::scoped_stop::ScopedAuthority {
    #[track_caller]
    fn look<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        let writer = self.read_snapshot().map_err(|_| "scope_unavailable")?;
        Ok(f(writer))
    }

    #[track_caller]
    fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.callback_store(f)
    }
    #[track_caller]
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
    let timeout = failure_timeout();
    let Ok(Ok(ready)) = store.look(|writer| super::routes::ready_records(writer.connection(), now())) else {
        note("parent completion callback pass skipped: ready records unavailable".into());
        return 0;
    };
    let scanned = ready.len();
    let mut ready = ready;
    ready.retain(|record| !must_refuse_unsettled_cloud(record));
    let cloud_unsettled = scanned - ready.len();
    let mut sent = 0;
    let mut busy_parents = HashSet::new();
    let (mut busy_skipped, mut claim_skipped, mut claim_unavailable) = (0usize, 0usize, 0usize);
    for plan in plans(&ready) {
        let item = &plan.items[0];
        if busy_parents.contains(&item.parent) {
            busy_skipped += 1;
            continue;
        }
        let lease_ms = if item.parent.0.starts_with("claude-web:") {
            600_000
        } else {
            120_000
        };
        let dispatch = match store.read(|writer| {
            CompletionCore::new(writer, &now).claim(&plan, lease_ms, &mut allowed)
        }) {
            Ok(Ok(Claim::Ready(dispatch))) => dispatch,
            Ok(Ok(Claim::Missing(true))) => {
                note("parent completion callback bundle manifest missing; outcome unknown".into());
                continue;
            }
            Ok(Ok(Claim::Skip | Claim::Missing(false))) => {
                claim_skipped += 1;
                continue;
            }
            _ => {
                claim_unavailable += 1;
                continue;
            }
        };
        let count = dispatch.leases.len();
        let mut attempted = send(&dispatch.item);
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
            let result = core.settle_dispatch(dispatch, &attempted);
            if matches!(&result, Ok(true)) && let Some((observed_at, retry_at)) = busy {
                for sibling in ready.iter().map(|record| &record.item).filter(|sibling| {
                    sibling.parent == item.parent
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
            sent += count;
        }
    }
    if cloud_unsettled + busy_skipped + claim_skipped + claim_unavailable > 0 {
        note(format!("parent completion callback claim skipped: cloud_unsettled={cloud_unsettled} parent_busy={busy_skipped} not_claimed={claim_skipped} unavailable={claim_unavailable}"));
    }
    // A due row may have just learned that its parent is busy. Judge the
    // stored observation before making a failure notice, not before the probe.
    let overdue = store.look(|writer| overdue_notice_items(writer.connection(), now(), timeout));
    let overdue = match overdue {
        Ok(Ok(items)) if items.is_empty() => Ok(Ok(())),
        Ok(Ok(items)) => store.read(|writer| enqueue_overdue_notices(writer, items, &now, timeout)),
        Ok(Err(error)) => Ok(Err(error)),
        Err(reason) => Err(reason),
    };
    if let Some(line) = overdue_notice_failure(overdue) {
        note(line);
    }
    sent
}

pub(super) fn failure_timeout() -> u64 {
    std::env::var("HERDER_CALLBACK_FAILURE_MINUTES")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(5)
        .saturating_mul(60_000)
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

pub(super) fn notice_event_id(item: &OutboxItem) -> String {
    format!("delivery-failure:{}", item.request_key)
}

/// Overdue rows whose parent was not told yet. A notice is written once, so a
/// row that has one asks nothing more of the store.
pub(super) fn overdue_notice_items(
    connection: &rusqlite::Connection,
    now: u64,
    timeout: u64,
) -> Result<Vec<OutboxItem>, OutboxError> {
    let Some(cutoff) = super::index::notice_cutoff(now, timeout) else {
        return Ok(Vec::new());
    };
    let mut statement = connection
        .prepare(super::index::OVERDUE_ROWS)
        .map_err(|_| OutboxError::StoreUnavailable)?;
    let rows = statement
        .query_map([super::index::time_bound(cutoff)], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))
        .map_err(|_| OutboxError::StoreUnavailable)?;
    let mut overdue = Vec::new();
    for row in rows {
        let (key,raw)=row.map_err(|_|OutboxError::StoreUnavailable)?;
        // An inconsistent item also cannot authorize an overdue notice
        // to the wrong child or parent.
        let Ok(record)=decode_record(&key,&raw) else { continue; };
        if needs_overdue_notice(&record, now, timeout) {
            let notice = outbox_key(&record.item.child.0, &notice_event_id(&record.item));
            overdue.push((notice, record.item));
        }
    }
    let told = recorded_keys(connection, &overdue.iter().map(|(notice, _)| notice.clone()).collect())?;
    Ok(overdue.into_iter().filter(|(notice, _)| !told.contains(notice)).map(|(_, item)| item).collect())
}

/// The rows were read outside the write gate, so each is judged again here.
pub(super) fn enqueue_overdue_notices<F: Fn() -> u64>(
    writer: Writer,
    items: Vec<OutboxItem>,
    now: &F,
    timeout: u64,
) -> Result<(), OutboxError> {
    let mut core = CompletionCore::new(writer, now);
    for item in items {
        match core.load(&item.request_key) {
            Ok(Some((_, record))) if needs_overdue_notice(&record, now(), timeout) => {}
            Ok(_) | Err(OutboxError::InvalidRecord) => continue,
            Err(error) => return Err(error),
        }
        let event = ChildCompletion {
            event_id: notice_event_id(&item),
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
    Some(status_value(key, &raw?))
}

fn status_value(key: &str, raw: &str) -> Value {
    let record=match decode_record(key,raw) {
        Ok(record)=>record,
        Err(reason)=>return json!({"state":"unknown","finished":false,"last_error":reason,"reason":reason}),
    };
    let last = record.attempt_log.last();
    let state = if !record.finished && record.bundle_missing { "unknown" } else { callback_state(
        record.finished,
        record.cloud_dispatch_unsettled == Some(true),
        last.is_some_and(|attempt| attempt.finished_at.is_none()),
        record
            .receipt
            .as_ref()
            .and_then(|receipt| receipt["outcome"].as_str()),
    ) };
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
    if !record.finished && record.bundle_missing {
        value["last_error"] = json!("bundle_manifest_missing");
    }
    if let Some(receipt) = record.receipt {
        value["receipt"] = receipt;
    }
    if !record.finished && record.cloud_dispatch_unsettled != Some(true) {
        value["retry_at"] = json!(record.ready_at);
    }
    if let Some(last) = record.attempt_log.last() {
        value["last_attempt"] = json!({"started_at": last.started_at, "finished_at": last.finished_at, "outcome": last.outcome, "error": last.error});
    }
    value
}

/// Bounded scope-prefiltered unsettled receipt scan. Binding rows alone are
/// not authority: authorize both endpoints before projecting any receipt.
pub fn pending_callback_rows(
    connection: &rusqlite::Connection, principal: &str, node: &str, instance: &str,
    generation: &str, limit: u32,
) -> rusqlite::Result<(Vec<Value>, bool)> {
    let mut statement = connection.prepare(super::index::WAIT_ROWS)?;
    let rows = statement.query_map(rusqlite::params![principal, node, instance, generation, limit], |row| {
        let key: String = row.get(0)?;
        let raw: String = row.get(1)?;
        Ok(status_value(&key, &raw))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    let incomplete: bool = connection.query_row(super::index::WAIT_INCOMPLETE,
        rusqlite::params![principal, node, instance, generation], |r| r.get(0))?;
    Ok((rows, !incomplete))
}

/// Delivery records for a child whose session has already been authorized.
pub fn outbox_for_child(
    connection: &rusqlite::Connection,
    child: &str,
) -> rusqlite::Result<Vec<Value>> {
    let mut statement = connection.prepare(super::index::CHILD_ROWS)?;
    statement.query_map([child], |row| {
        let key: String = row.get(0)?;
        let raw: String = row.get(1)?;
        Ok(status_value(&key, &raw))
    })?.collect()
}

#[test]
fn status_projection_keeps_invalid_record_evidence() {
    assert_eq!(status_value("key", "{")["last_error"], "callback_record_invalid");
}
