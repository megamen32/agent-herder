//! Closes outbox rows that no delivery can finish. `decide_stale`, `plan_stale`
//! and `stale_report` are pure. `read_rows` and `apply_plan` are the store edge
//! and go through the same settings writer that delivery uses.
use super::stale_apply::ApplyTally;
use super::*;
use std::collections::BTreeMap;

/// The `reason` recorded on every row closed by this pass.
pub const STALE_REASON: &str = "stale";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// Error classes that no retry in this process can cure.
const PERMANENT_ERRORS: [&str; 3] = [
    "no_callback_route",
    "invalid session id",
    "cloud_profile_unauthenticated",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StalePolicy {
    pub max_age_ms: u64,
    pub max_attempts: u64,
}

impl Default for StalePolicy {
    fn default() -> Self {
        Self {
            max_age_ms: 3 * DAY_MS,
            max_attempts: 50,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StaleReason {
    NoCreatedAt,
    OlderThanMaxAge,
    PermanentErrorOverMaxAttempts,
}

impl StaleReason {
    /// A label for the operator report. It names the cause and never the record content.
    pub fn label(self) -> &'static str {
        match self {
            Self::NoCreatedAt => "no_created_at",
            Self::OlderThanMaxAge => "older_than_max_age",
            Self::PermanentErrorOverMaxAttempts => "permanent_error_over_max_attempts",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StaleDecision {
    Keep,
    CloseStale { reason: StaleReason },
}

/// Decides whether an unfinished row is stale. A missing `created_at` fails
/// open into closure, because such a row cannot be aged at all.
pub fn decide_stale(record: &Record, now_ms: u64, policy: &StalePolicy) -> StaleDecision {
    if record.finished {
        return StaleDecision::Keep;
    }
    let Some(created_at) = record.created_at else {
        return StaleDecision::CloseStale {
            reason: StaleReason::NoCreatedAt,
        };
    };
    if now_ms.saturating_sub(created_at) > policy.max_age_ms {
        return StaleDecision::CloseStale {
            reason: StaleReason::OlderThanMaxAge,
        };
    }
    if record.attempts > policy.max_attempts && has_permanent_error(record) {
        return StaleDecision::CloseStale {
            reason: StaleReason::PermanentErrorOverMaxAttempts,
        };
    }
    StaleDecision::Keep
}

pub(super) fn has_permanent_error(record: &Record) -> bool {
    record
        .attempt_log
        .last()
        .and_then(|attempt| attempt.error.as_deref())
        .is_some_and(|error| {
            let error = error.to_ascii_lowercase();
            PERMANENT_ERRORS.iter().any(|needle| error.contains(needle))
        })
}

/// The row as it is left by this pass: finished, with a receipt that names the close.
pub(super) fn close_record(mut record: Record, reason: StaleReason) -> Record {
    record.finished = true;
    record.cloud_dispatch_unsettled = None;
    record.receipt = Some(json!({
        "outcome": "closed",
        "status": "closed",
        "reason": STALE_REASON,
        "code": STALE_REASON,
        "message": format!("closed as {STALE_REASON}: {}", reason.label()),
    }));
    record
}

/// One stored row as read from the settings table, with the revision it was read at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleRow {
    pub key: String,
    pub revision: u64,
    pub raw: String,
}

/// A planned closure. `value` is the full replacement row, written only if
/// the row still holds `revision`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleClose {
    pub key: String,
    pub revision: u64,
    pub value: String,
    pub reason: StaleReason,
}

/// The verdict on one row. Planning and the re-read before a retry share it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum RowReview {
    Keep,
    Unreadable,
    Close(StaleClose),
}

/// Pure review of one row at `now_ms`. Unreadable rows are not closed.
pub(super) fn review_row(row: &StaleRow, now_ms: u64, policy: &StalePolicy) -> RowReview {
    match serde_json::from_str::<Record>(&row.raw) {
        Err(_) => RowReview::Unreadable,
        Ok(record) => match decide_stale(&record, now_ms, policy) {
            StaleDecision::Keep => RowReview::Keep,
            StaleDecision::CloseStale { reason } => RowReview::Close(StaleClose {
                key: row.key.clone(),
                revision: row.revision,
                value: serde_json::to_string(&close_record(record, reason)).unwrap_or_default(),
                reason,
            }),
        },
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct StalePlan {
    pub rows: usize,
    pub unreadable: usize,
    pub kept: usize,
    pub closes: Vec<StaleClose>,
}

/// Pure planning over a snapshot of rows. Unreadable rows are counted and kept.
pub fn plan_stale(rows: &[StaleRow], now_ms: u64, policy: &StalePolicy) -> StalePlan {
    rows.iter().fold(
        StalePlan {
            rows: rows.len(),
            ..Default::default()
        },
        |mut plan, row| {
            match review_row(row, now_ms, policy) {
                RowReview::Keep => plan.kept += 1,
                RowReview::Unreadable => plan.unreadable += 1,
                RowReview::Close(close) => plan.closes.push(close),
            }
            plan
        },
    )
}

/// The operator report. It carries counts, reasons and error classes only, never
/// message text or payloads. Fields are only ever added to this shape.
pub fn stale_report(plan: &StalePlan, applied: Option<&ApplyTally>) -> Value {
    let mut by_reason: BTreeMap<&'static str, usize> = BTreeMap::new();
    for close in &plan.closes {
        *by_reason.entry(close.reason.label()).or_default() += 1;
    }
    let mode = if applied.is_some() {
        "apply"
    } else {
        "dry-run"
    };
    let closed = applied.map_or(0, |tally| tally.closed);
    json!({
        "mode": mode,
        "rows": plan.rows,
        "kept": plan.kept,
        "unreadable": plan.unreadable,
        "stale": plan.closes.len(),
        "stale_by_reason": by_reason,
        "closed": closed,
        "not_closed": applied.map_or(0, |_| plan.closes.len().saturating_sub(closed)),
        "skipped_changed": applied.map_or(0, |tally| tally.skipped_changed),
        "conflict_exhausted": applied.map_or(0, |tally| tally.conflict_exhausted),
        "errors": applied.map_or(0, |tally| tally.errors),
        "error_classes": applied.map(|tally| tally.error_classes.clone()).unwrap_or_default(),
    })
}

/// Edge: reads every row of the outbox scope with its revision.
pub fn read_rows(writer: &Writer) -> Result<Vec<StaleRow>, OutboxError> {
    writer
        .list_settings(SCOPE, "")
        .map_err(|_| OutboxError::StoreUnavailable)?
        .into_iter()
        .map(|(key, _)| read_row(writer, &key)?.ok_or(OutboxError::StoreUnavailable))
        .collect()
}

/// Edge: reads one row with its current revision. `None` when the row is gone.
pub(super) fn read_row(writer: &Writer, key: &str) -> Result<Option<StaleRow>, OutboxError> {
    writer
        .get_setting_versioned(SCOPE, key)
        .map(|found| {
            found.map(|(revision, raw)| StaleRow {
                key: key.to_owned(),
                revision,
                raw,
            })
        })
        .map_err(|_| OutboxError::StoreUnavailable)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 10 * DAY_MS;

    fn record(
        created_at: Option<u64>,
        attempts: u64,
        error: Option<&str>,
        finished: bool,
    ) -> Record {
        Record {
            item: OutboxItem {
                child: SessionRef("child".into()),
                parent: SessionRef("claude-web:session_test".into()),
                event_id: "turn".into(),
                request_key: "key".into(),
                payload: json!({}),
            },
            created_at,
            attempts,
            ready_at: 0,
            finished,
            cloud_dispatch_unsettled: None,
            receipt: None,
            attempt_log: error
                .map(|error| AttemptRecord {
                    attempt: attempts,
                    started_at: 1,
                    finished_at: Some(2),
                    outcome: "retrying".into(),
                    error: Some(error.into()),
                })
                .into_iter()
                .collect(),
        }
    }

    #[test]
    fn decide_stale_branches() {
        let policy = StalePolicy::default();
        let close = |reason| StaleDecision::CloseStale { reason };
        let cases = [
            // finished rows are never closed, whatever their age or error
            (record(None, 1, None, true), StaleDecision::Keep),
            (
                record(Some(0), 999, Some("no_callback_route"), true),
                StaleDecision::Keep,
            ),
            // no created_at fails open into closure
            (
                record(None, 1, Some("cloud_send_failed"), false),
                close(StaleReason::NoCreatedAt),
            ),
            // exactly max_age is still fresh, one millisecond more is stale
            (
                record(Some(NOW - policy.max_age_ms), 1, None, false),
                StaleDecision::Keep,
            ),
            (
                record(Some(NOW - policy.max_age_ms - 1), 1, None, false),
                close(StaleReason::OlderThanMaxAge),
            ),
            (
                record(Some(NOW - 4 * DAY_MS), 3, Some("cloud_send_failed"), false),
                close(StaleReason::OlderThanMaxAge),
            ),
            // fresh rows with transient errors stay
            (
                record(Some(NOW - DAY_MS), 3, Some("cloud_send_failed"), false),
                StaleDecision::Keep,
            ),
            (
                record(Some(NOW - DAY_MS), 500, Some("cloud_send_failed"), false),
                StaleDecision::Keep,
            ),
            // a permanent error closes only once attempts exceed max_attempts
            (
                record(Some(NOW - DAY_MS), 50, Some("no_callback_route"), false),
                StaleDecision::Keep,
            ),
            (
                record(Some(NOW - DAY_MS), 51, Some("no_callback_route"), false),
                close(StaleReason::PermanentErrorOverMaxAttempts),
            ),
            (
                record(
                    Some(NOW - DAY_MS),
                    2400,
                    Some("cloud_profile_unauthenticated"),
                    false,
                ),
                close(StaleReason::PermanentErrorOverMaxAttempts),
            ),
            // a future created_at saturates to age zero and stays
            (
                record(Some(NOW + DAY_MS), 1, None, false),
                StaleDecision::Keep,
            ),
        ];
        for (row, expected) in cases {
            assert_eq!(decide_stale(&row, NOW, &policy), expected);
        }
    }

    #[test]
    fn permanent_error_classes() {
        for (error, expected) in [
            ("no_callback_route", true),
            ("Invalid Session ID: session_abc", true),
            ("cloud_profile_unauthenticated", true),
            ("cloud_send_failed", false),
            ("cloud_sender_unreachable", false),
        ] {
            assert_eq!(
                has_permanent_error(&record(Some(0), 60, Some(error), false)),
                expected,
                "{error}"
            );
        }
        assert!(!has_permanent_error(&record(Some(0), 60, None, false)));
    }

    #[test]
    fn closed_row_is_finished_with_a_stale_receipt() {
        let closed = close_record(
            record(Some(0), 3, Some("no_callback_route"), false),
            StaleReason::PermanentErrorOverMaxAttempts,
        );
        assert!(closed.finished);
        assert_eq!(closed.cloud_dispatch_unsettled, None);
        let receipt = closed.receipt.expect("receipt");
        assert_eq!(receipt["status"], "closed");
        assert_eq!(receipt["reason"], STALE_REASON);
        assert_eq!(
            receipt["message"],
            "closed as stale: permanent_error_over_max_attempts"
        );
        assert_eq!(callback_state(true, false, false, Some("closed")), "failed");
    }

    #[test]
    fn plan_keeps_closes_and_counts_unreadable_rows() {
        let old = record(Some(0), 3, Some("cloud_send_failed"), false);
        let fresh = record(Some(NOW), 3, Some("cloud_send_failed"), false);
        let row = |key: &str, record: &Record, revision| StaleRow {
            key: key.into(),
            revision,
            raw: serde_json::to_string(record).unwrap(),
        };
        let rows = [
            row("fresh", &fresh, 7),
            row("old", &old, 4),
            StaleRow {
                key: "broken".into(),
                revision: 1,
                raw: "{".into(),
            },
        ];
        let plan = plan_stale(&rows, NOW, &StalePolicy::default());
        assert_eq!(plan.rows, 3);
        assert_eq!(plan.kept, 1);
        assert_eq!(plan.unreadable, 1);
        assert_eq!(plan.closes.len(), 1);
        let close = &plan.closes[0];
        assert_eq!(close.key, "old");
        assert_eq!(close.revision, 4);
        assert_eq!(close.reason, StaleReason::OlderThanMaxAge);
        let stored: Record = serde_json::from_str(&close.value).unwrap();
        assert!(stored.finished);
    }

    #[test]
    fn report_counts_reasons_without_message_text() {
        let close = |key: &str, reason| StaleClose {
            key: key.into(),
            revision: 1,
            value: "{}".into(),
            reason,
        };
        let plan = StalePlan {
            rows: 5,
            unreadable: 1,
            kept: 1,
            closes: vec![
                close("a", StaleReason::NoCreatedAt),
                close("b", StaleReason::NoCreatedAt),
                close("c", StaleReason::OlderThanMaxAge),
            ],
        };
        let dry = stale_report(&plan, None);
        assert_eq!(dry["mode"], "dry-run");
        assert_eq!(dry["stale"], 3);
        assert_eq!(dry["closed"], 0);
        assert_eq!(dry["stale_by_reason"]["no_created_at"], 2);
        assert_eq!(dry["stale_by_reason"]["older_than_max_age"], 1);
        assert!(!dry.to_string().contains("message"));
        let tally = ApplyTally {
            closed: 2,
            skipped_changed: 1,
            ..Default::default()
        };
        let applied = stale_report(&plan, Some(&tally));
        assert_eq!(applied["mode"], "apply");
        assert_eq!(applied["closed"], 2);
        assert_eq!(applied["not_closed"], 1);
        assert_eq!(applied["skipped_changed"], 1);
        assert_eq!(applied["conflict_exhausted"], 0);
        assert_eq!(applied["errors"], 0);
        assert_eq!(applied["error_classes"], json!({}));
    }
}
