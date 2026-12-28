//! Applies a stale plan by compare-and-set and re-decides a row that a concurrent
//! writer changed between planning and apply. `next_step`, `reread_verdict`,
//! `refusal` and `tally` are pure. `apply_plan` is the store edge: it performs the
//! writes, the single-row re-reads and the backoff sleep, and nothing else.
use super::stale::{RowReview, StaleClose, StalePlan, StalePolicy, StaleRow, read_row, review_row};
use super::types::SCOPE;
use crate::store::Writer;
use std::{collections::BTreeMap, time::Duration};

/// The store refuses any value longer than this, and reports the refusal as "no change".
pub const STORE_VALUE_LIMIT: usize = 65_536;
/// Error classes. They name the failure and never carry store text.
const ERROR_VALUE_EMPTY: &str = "value_empty";
pub(super) const ERROR_VALUE_TOO_LARGE: &str = "value_too_large";
const ERROR_STORE: &str = "store_error";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApplyPolicy {
    /// Compare-and-set attempts per row, the first one included.
    pub max_attempts: u32,
    /// Base delay before a retry; the delay grows linearly with the attempt number.
    pub backoff: Duration,
}

impl Default for ApplyPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            backoff: Duration::from_millis(20),
        }
    }
}

/// The outcome of one planned closure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    Closed,
    /// The row became finished or fresh, or it is gone or unreadable now.
    SkippedChanged,
    ConflictExhausted,
    Error(&'static str),
}

/// One compare-and-set as the edge classifies it: `Ok(true)`, `Ok(false)` and `Err`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CasResult {
    Applied,
    Conflict,
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum NextStep {
    Done(CloseOutcome),
    Retry(Duration),
}

/// Pure: a value the store would refuse is an error of its own, never a retry.
pub fn refusal(value: &str) -> Option<&'static str> {
    if value.is_empty() {
        Some(ERROR_VALUE_EMPTY)
    } else if value.len() > STORE_VALUE_LIMIT {
        Some(ERROR_VALUE_TOO_LARGE)
    } else {
        None
    }
}

/// Pure: decides what follows one compare-and-set made on `attempt` (1-based).
pub fn next_step(result: CasResult, attempt: u32, policy: &ApplyPolicy) -> NextStep {
    match result {
        CasResult::Applied => NextStep::Done(CloseOutcome::Closed),
        CasResult::Failed => NextStep::Done(CloseOutcome::Error(ERROR_STORE)),
        CasResult::Conflict if attempt < policy.max_attempts => {
            NextStep::Retry(policy.backoff.saturating_mul(attempt))
        }
        CasResult::Conflict => NextStep::Done(CloseOutcome::ConflictExhausted),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reread {
    /// Leave the row alone: it is finished, fresh, unreadable or gone.
    Changed,
    /// Still stale: close it again on the revision read now.
    Stale(StaleClose),
}

/// Pure: re-decides a row from a fresh read. `None` means the row is gone.
pub fn reread_verdict(fresh: Option<&StaleRow>, now_ms: u64, policy: &StalePolicy) -> Reread {
    match fresh.map(|row| review_row(row, now_ms, policy)) {
        Some(RowReview::Close(close)) => Reread::Stale(close),
        Some(RowReview::Keep | RowReview::Unreadable) | None => Reread::Changed,
    }
}

/// The counts of one apply run. Its fields feed the operator report.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplyTally {
    pub closed: usize,
    pub skipped_changed: usize,
    pub conflict_exhausted: usize,
    pub errors: usize,
    pub error_classes: BTreeMap<&'static str, usize>,
}

/// Pure: the value to write for a planned close, or the class that refuses it.
pub fn writable_value<'a>(
    value: &'a Result<String, &'static str>,
) -> Result<&'a str, &'static str> {
    match value {
        Ok(text) => refusal(text).map_or(Ok(text.as_str()), Err),
        Err(class) => Err(*class),
    }
}

/// Pure fold of per-row outcomes into counts.
pub fn tally(outcomes: impl IntoIterator<Item = CloseOutcome>) -> ApplyTally {
    outcomes
        .into_iter()
        .fold(ApplyTally::default(), |mut tally, outcome| {
            match outcome {
                CloseOutcome::Closed => tally.closed += 1,
                CloseOutcome::SkippedChanged => tally.skipped_changed += 1,
                CloseOutcome::ConflictExhausted => tally.conflict_exhausted += 1,
                CloseOutcome::Error(class) => {
                    tally.errors += 1;
                    *tally.error_classes.entry(class).or_default() += 1;
                }
            }
            tally
        })
}

/// Edge: closes each planned row. A conflict re-reads that one row, re-decides it
/// with `reread_verdict`, and retries the compare-and-set on the new revision.
pub fn apply_plan(
    writer: &mut Writer,
    plan: &StalePlan,
    now_ms: u64,
    stale: &StalePolicy,
    apply: &ApplyPolicy,
) -> ApplyTally {
    let outcomes: Vec<CloseOutcome> = plan
        .closes
        .iter()
        .map(|close| close_one(writer, close.clone(), now_ms, stale, apply))
        .collect();
    tally(outcomes)
}

fn close_one(
    writer: &mut Writer,
    close: StaleClose,
    now_ms: u64,
    stale: &StalePolicy,
    apply: &ApplyPolicy,
) -> CloseOutcome {
    let mut current = close;
    let mut attempt = 1;
    loop {
        let value = match writable_value(&current.value) {
            Ok(value) => value,
            Err(class) => return CloseOutcome::Error(class),
        };
        let result = match writer.compare_and_set_setting(
            SCOPE,
            &current.key,
            current.revision,
            value,
            &now_ms.to_string(),
        ) {
            Ok(true) => CasResult::Applied,
            Ok(false) => CasResult::Conflict,
            Err(_) => CasResult::Failed,
        };
        match next_step(result, attempt, apply) {
            NextStep::Done(outcome) => return outcome,
            NextStep::Retry(delay) => {
                std::thread::sleep(delay);
                let fresh = match read_row(writer, &current.key) {
                    Ok(fresh) => fresh,
                    Err(_) => return CloseOutcome::Error(ERROR_STORE),
                };
                match reread_verdict(fresh.as_ref(), now_ms, stale) {
                    Reread::Changed => return CloseOutcome::SkippedChanged,
                    Reread::Stale(next) => current = next,
                }
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::stale::StaleReason;
    use super::*;
    use serde_json::json;

    const DAY_MS: u64 = 24 * 60 * 60 * 1000;
    const NOW: u64 = 10 * DAY_MS;

    fn policy() -> ApplyPolicy {
        ApplyPolicy {
            max_attempts: 5,
            backoff: Duration::from_millis(10),
        }
    }

    fn row(revision: u64, created_at: Option<u64>, finished: bool) -> StaleRow {
        let raw = json!({
            "item": {
                "child": "child",
                "parent": "claude-web:session_test",
                "event_id": "turn",
                "request_key": "key",
                "payload": {}
            },
            "created_at": created_at,
            "attempts": 3,
            "ready_at": 0,
            "finished": finished,
            "cloud_dispatch_unsettled": null,
            "receipt": null,
            "attempt_log": [],
        })
        .to_string();
        StaleRow {
            key: "row".into(),
            revision,
            raw,
        }
    }

    #[test]
    fn next_step_table() {
        let cases = [
            (CasResult::Applied, 1, NextStep::Done(CloseOutcome::Closed)),
            (
                CasResult::Failed,
                1,
                NextStep::Done(CloseOutcome::Error("store_error")),
            ),
            (
                CasResult::Conflict,
                1,
                NextStep::Retry(Duration::from_millis(10)),
            ),
            (
                CasResult::Conflict,
                4,
                NextStep::Retry(Duration::from_millis(40)),
            ),
            (
                CasResult::Conflict,
                5,
                NextStep::Done(CloseOutcome::ConflictExhausted),
            ),
            (
                CasResult::Conflict,
                6,
                NextStep::Done(CloseOutcome::ConflictExhausted),
            ),
        ];
        for (result, attempt, expected) in cases {
            assert_eq!(
                next_step(result, attempt, &policy()),
                expected,
                "{result:?} {attempt}"
            );
        }
        let single = ApplyPolicy {
            max_attempts: 1,
            ..policy()
        };
        assert_eq!(
            next_step(CasResult::Conflict, 1, &single),
            NextStep::Done(CloseOutcome::ConflictExhausted)
        );
    }

    #[test]
    fn refusal_table() {
        let limit = "a".repeat(STORE_VALUE_LIMIT);
        let over = "a".repeat(STORE_VALUE_LIMIT + 1);
        assert_eq!(refusal(""), Some("value_empty"));
        assert_eq!(refusal("{}"), None);
        assert_eq!(refusal(&limit), None);
        assert_eq!(refusal(&over), Some("value_too_large"));
    }

    #[test]
    fn reread_verdict_table() {
        let stale_close = |revision| {
            matches!(
                reread_verdict(Some(&row(revision, Some(0), false)), NOW, &StalePolicy::default()),
                Reread::Stale(close) if close.revision == revision
                    && close.reason == StaleReason::OlderThanMaxAge
            )
        };
        let policy = StalePolicy::default();
        assert!(stale_close(7));
        assert_eq!(
            reread_verdict(Some(&row(7, Some(NOW - DAY_MS), false)), NOW, &policy),
            Reread::Changed,
            "fresh row"
        );
        assert_eq!(
            reread_verdict(Some(&row(7, Some(0), true)), NOW, &policy),
            Reread::Changed,
            "finished row"
        );
        assert_eq!(
            reread_verdict(None, NOW, &policy),
            Reread::Changed,
            "gone row"
        );
        let unreadable = StaleRow {
            key: "row".into(),
            revision: 7,
            raw: "{".into(),
        };
        assert_eq!(
            reread_verdict(Some(&unreadable), NOW, &policy),
            Reread::Changed,
            "unreadable row"
        );
        assert!(matches!(
            reread_verdict(Some(&row(7, None, false)), NOW, &policy),
            Reread::Stale(close) if close.reason == StaleReason::NoCreatedAt
        ));
    }

    #[test]
    fn writable_value_table() {
        let over = "a".repeat(STORE_VALUE_LIMIT + 1);
        assert_eq!(writable_value(&Ok("{}".into())), Ok("{}"));
        assert_eq!(writable_value(&Ok(String::new())), Err("value_empty"));
        assert_eq!(writable_value(&Ok(over)), Err("value_too_large"));
        assert_eq!(
            writable_value(&Err("value_too_large")),
            Err("value_too_large")
        );
    }

    #[test]
    fn tally_counts_each_outcome_and_error_class() {
        assert_eq!(tally([]), ApplyTally::default());
        let counted = tally([
            CloseOutcome::Closed,
            CloseOutcome::Closed,
            CloseOutcome::SkippedChanged,
            CloseOutcome::ConflictExhausted,
            CloseOutcome::Error("store_error"),
            CloseOutcome::Error("value_too_large"),
            CloseOutcome::Error("store_error"),
        ]);
        assert_eq!(counted.closed, 2);
        assert_eq!(counted.skipped_changed, 1);
        assert_eq!(counted.conflict_exhausted, 1);
        assert_eq!(counted.errors, 3);
        assert_eq!(counted.error_classes.get("store_error"), Some(&2));
        assert_eq!(counted.error_classes.get("value_too_large"), Some(&1));
    }
}
