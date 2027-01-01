//! A receipt deadline ends the fast wait, not the item. Missing or partial
//! history is never permission to send: an accepted input can still be queued
//! or the transcript can lag. Only an exact, positive no-effect receipt grants
//! another delivery generation.

use super::*;

const PAUSES_MS: [u64; 4] = [1_000, 5_000, 20_000, 60_000];
pub(super) const LATE_RECEIPT_LOOK_MS: u64 = 2_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AfterLook {
    RetryAt(u64),
    Exhausted,
}

pub(super) fn after_unresolved_look(looks: u64, now_ms: u64) -> AfterLook {
    if looks >= PAUSES_MS.len() as u64 {
        AfterLook::Exhausted
    } else {
        AfterLook::RetryAt(now_ms.saturating_add(PAUSES_MS[looks as usize]))
    }
}

pub(super) fn enabled(dispatch: &Value, deadline: Option<u64>) -> bool {
    deadline.is_some()
        && dispatch["hand_out_item"].is_array()
        && dispatch["ask_delivery_baseline"].is_object()
}

/// The scoped native OpenCode reader supplies newest-first rows with numeric
/// times; the AHAP owner reader supplies oldest-first rows with RFC3339 times.
/// Adapt the native shape without discarding pagination or inventing a receipt.
pub(super) fn normalize_opencode_page(value: &mut Value) {
    let Some(rows) = value
        .get_mut("page")
        .and_then(|page| page.get_mut("messages"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    if rows.first().and_then(|row| row["created"].as_f64())
        > rows.last().and_then(|row| row["created"].as_f64())
    {
        rows.reverse();
    }
    let final_ids: Vec<_> = rows
        .iter_mut()
        .filter_map(|row| {
            if row["timestamp"].is_null()
                && let Some(at) = row["created"]
                    .as_f64()
                    .filter(|at| *at >= 0.0 && *at <= i64::MAX as f64)
                    .and_then(|at| chrono::DateTime::from_timestamp_millis(at as i64))
            {
                row["timestamp"] = serde_json::json!(at.to_rfc3339());
            }
            (row["role"] == "assistant"
                && row["phase"] == "stop"
                && row["completed"]
                    .as_f64()
                    .zip(row["created"].as_f64())
                    .is_some_and(|(ended, created)| ended >= created)
                && row["partial"] != true
                && row["running_tool"] != true
                && row["error"].is_null())
            .then(|| row["id"].as_str().map(str::to_owned))
            .flatten()
        })
        .collect();
    if !final_ids.is_empty() && value["page"]["ended_message_ids"].is_null() {
        value["page"]["ended_message_ids"] = serde_json::json!(final_ids);
    }
}

impl WorkflowApplication {
    /// Record the next look only for the still-pending uncertain delivery. If
    /// either read found the prompt, its native/observed answer poll takes over.
    pub(super) fn finish_receipt_look(
        &self,
        id: &str,
        call: &PendingCall,
        expected: &Value,
    ) -> bool {
        let now = unix_ms();
        let mut exhausted = false;
        let saved = self.jobs.update(id, |job| {
            if !poll_matches(job, &call.key, expected) {
                return;
            }
            let dispatch =
                &mut job.result.as_mut().expect("pending ask result")["dispatch"][&call.key];
            if !super::delivery_uncertain(dispatch) {
                return;
            }
            let looks = dispatch["ask_recovery_looks"].as_u64().unwrap_or(0);
            match after_unresolved_look(looks, now) {
                AfterLook::RetryAt(at) => {
                    dispatch["ask_recovery_at"] = json!(at);
                    dispatch["ask_recovery_looks"] = json!(looks + 1);
                }
                AfterLook::Exhausted => exhausted = true,
            }
        });
        saved.is_ok() && exhausted
    }

    /// The caller already checked the exact receipt's positive no-effect proof.
    /// Release the old arm and advance the request key in one store update.
    /// The normal dispatch path reuses the saved child and enforces its attempt cap.
    pub(super) fn retry_proven_unsent(
        &self,
        id: &str,
        call: &PendingCall,
        expected: &Value,
        session: &str,
        key: &str,
        generation: u64,
    ) -> bool {
        use super::ask_accepted::reconcile::{arm_matches, exact_pending};
        let mut released = false;
        let saved = self.jobs.update(id, |job| {
            if !exact_pending(job, call, session, generation)
                || !poll_matches(job, &call.key, expected)
            {
                return;
            }
            let result = job.result.as_mut().expect("pending ask result");
            let dispatch = &mut result["dispatch"][&call.key];
            if !arm_matches(dispatch, key, generation)
                || dispatch["attempts"].as_u64().unwrap_or(0) >= 5
            {
                return;
            }
            for field in [
                "ask_delivery_armed",
                "ask_delivery_baseline",
                "ask_observation_retry_at",
                "ask_recovery_at",
                "ask_recovery_looks",
                "delivery_key",
            ] {
                dispatch[field] = Value::Null;
            }
            dispatch["dispatched"] = json!(false);
            dispatch["awaiting_receipt"] = json!(false);
            dispatch["refusal"] = json!({"code":"definitely_not_sent","effect":"none"});
            result["generations"][&call.key] = json!(generation + 1);
            released = true;
        });
        saved.is_ok() && released
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unresolved_reads_back_off_then_release_the_item() {
        use AfterLook::*;
        for (looks, expected) in [
            (0, RetryAt(1020)),
            (1, RetryAt(5020)),
            (2, RetryAt(20020)),
            (3, RetryAt(60020)),
            (4, Exhausted),
            (u64::MAX, Exhausted),
        ] {
            assert_eq!(after_unresolved_look(looks, 20), expected);
        }
    }

    #[test]
    fn recovery_is_only_for_an_original_hand_out_with_baseline_evidence() {
        let dispatch = json!({"hand_out_item":["p","one"],"ask_delivery_baseline":{}});
        assert!(enabled(&dispatch, Some(1)));
        assert!(!enabled(&dispatch, None));
        assert!(!enabled(&json!({"ask_delivery_baseline":{}}), Some(1)));
        assert!(!enabled(&json!({"hand_out_item":["p","one"]}), Some(1)));
    }

    #[test]
    fn native_page_keeps_scope_and_requires_final_evidence_for_the_reply() {
        let mut page = json!({"session_ref":"s","page":{"next_cursor":"older","messages":[
            {"id":"final","role":"assistant","created":120,"completed":121,"phase":"stop"},
            {"id":"partial","role":"assistant","created":113,"completed":114,"phase":"stop","partial":true},
            {"id":"prompt","role":"user","created":100}
        ]}});
        normalize_opencode_page(&mut page);
        assert_eq!(page["page"]["next_cursor"], "older");
        assert_eq!(page["page"]["messages"][0]["id"], "prompt");
        assert_eq!(
            page["page"]["messages"][0]["timestamp"],
            "1970-01-01T00:00:00.100+00:00"
        );
        assert_eq!(page["page"]["ended_message_ids"], json!(["final"]));
        normalize_opencode_page(&mut Value::Null);
    }
}
