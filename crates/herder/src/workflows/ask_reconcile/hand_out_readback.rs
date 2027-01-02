//! A hand-out keeps its original ask while delivery is uncertain. Only a
//! receipt from the write side can prove that a send cannot still appear.
use super::*;

pub(in crate::workflows) fn applies(call: &PendingCall, dispatch: &Value) -> bool {
    call.args["mutating"] != true
        && dispatch["hand_out_item"][0]
            .as_str()
            .is_some_and(|topic| call.args["coordinator_topic"] == topic)
}

/// Only the first send to a child that this ask just created can use an
/// empty legacy latest window as its pre-send anchor.
pub(super) fn fresh_child(call: &PendingCall, dispatch: &Value, generation: u64) -> bool {
    applies(call, dispatch)
        && dispatch["created_child"] == true
        && dispatch["create_request"].is_object()
        && generation == 0
        && dispatch["attempts"] == 1
        && call.args["continue_key"].is_null()
}

pub(in crate::workflows) fn read_due(dispatch: &Value, now_ms: u64) -> bool {
    dispatch["receipt_readback_at"]
        .as_u64()
        .is_none_or(|at| now_ms >= at)
}

/// A fresh send needs proof for the exact old key, not merely a missing
/// journal record or a refusal of the read itself.
pub(in crate::workflows) fn receipt_proves_absence(
    receipt: &Value,
    session: &str,
    key: &str,
) -> bool {
    receipt["session_ref"] == session && receipt["request_key"] == key && proves_no_send(receipt)
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    AnswerFrom(Value),
    Resend,
    NotSent,
    ReadAt { at: u64, misses: u64 },
    Exhausted,
}

struct Budget {
    receipt_deadline: u64,
    now: u64,
    misses: u64,
    wall_expired: bool,
    may_resend: bool,
}

/// An empty chat (even a complete snapshot) does not fence an in-flight
/// write. A pending, stale or unreadable page must never cause another send.
fn after_read(observed: Option<Value>, proved_absent: bool, budget: Budget) -> Next {
    if let Some(prompt) = observed {
        return Next::AnswerFrom(prompt);
    }
    if proved_absent {
        return if budget.may_resend && !budget.wall_expired {
            Next::Resend
        } else {
            Next::NotSent
        };
    }
    const PAUSES_MS: [u64; 6] = [1_000, 2_000, 4_000, 8_000, 16_000, 30_000];
    let past_receipt_deadline = budget.now >= budget.receipt_deadline;
    if budget.wall_expired || past_receipt_deadline && budget.misses >= PAUSES_MS.len() as u64 {
        return Next::Exhausted;
    }
    let tier = budget.misses.min((PAUSES_MS.len() - 1) as u64) as usize;
    let at = budget.now.saturating_add(PAUSES_MS[tier]);
    Next::ReadAt {
        at: if past_receipt_deadline {
            at
        } else {
            at.min(budget.receipt_deadline)
        },
        misses: budget.misses.saturating_add(1),
    }
}

impl WorkflowApplication {
    pub(in crate::workflows) async fn recover_hand_out_delivery(
        &self,
        id: &str,
        source: &str,
        journal: &Journal,
        call: &PendingCall,
        expected: &Value,
        generation: u64,
        key: &str,
        deadline: u64,
        proved_absent: bool,
        port: Option<&Arc<dyn ApplicationPort>>,
        identity: &ConnectionIdentity,
    ) {
        let Some(session) = expected["session_ref"].as_str() else {
            return;
        };
        let current = |job: &JobRecord| {
            exact_pending(job, call, session, generation)
                && job.result.as_ref().is_some_and(|result| {
                    let active = &result["dispatch"][&call.key];
                    active["delivery_key"] == key
                        && active["ask_delivery_baseline"] == expected["ask_delivery_baseline"]
                        && active["receipt_readback_at"] == expected["receipt_readback_at"]
                        && super::super::delivery_uncertain(active)
                        && !observation_present(active)
                })
        };
        if !self
            .jobs
            .get(id)
            .ok()
            .flatten()
            .is_some_and(|job| current(&job))
        {
            return;
        }

        let wall = wall_deadline(
            call,
            expected["started_at"].as_u64().unwrap_or_else(unix_ms),
        );
        let page = match port {
            Some(port) => read_page(port, identity, session, wall).await,
            None => Value::Null,
        };
        let now = unix_ms();
        let baseline = &expected["ask_delivery_baseline"];
        let observed = baseline["prompt_digest"].as_str().and_then(|digest| {
            baseline_matches(baseline, session, key, generation, digest)
                .then(|| reconcile(baseline, &page, now))
                .flatten()
        });
        let budget = Budget {
            receipt_deadline: deadline,
            now,
            misses: expected["receipt_readback_misses"].as_u64().unwrap_or(0),
            wall_expired: wall.is_some_and(|at| now >= at),
            // Leave room under the existing five-dispatch limit.
            may_resend: expected["attempts"].as_u64().unwrap_or(1)
                <= call.args["retries"].as_u64().unwrap_or(1).min(4)
                && generation < u64::MAX,
        };
        let next = after_read(observed, proved_absent, budget);
        if matches!(next, Next::Exhausted | Next::NotSent) {
            if self
                .jobs
                .get(id)
                .ok()
                .flatten()
                .is_some_and(|job| current(&job))
            {
                let error = if next == Next::NotSent {
                    "deliver failed: definitely not sent after retries".into()
                } else {
                    format!(
                        "{}: {session}",
                        crate::application::coordination::hand_out::receipt_notice::EXHAUSTED
                    )
                };
                self.fail_ask_with_retry(id, source, journal, call, &error, false, Some(expected));
            }
            return;
        }

        let _ = self.jobs.update(id, |job| {
            if !current(job) {
                return;
            }
            let result = job.result.as_mut().expect("a current ask has a result");
            let active = &mut result["dispatch"][&call.key];
            match &next {
                Next::AnswerFrom(prompt) => {
                    // This is read evidence only; it does not mint a native receipt.
                    active["observed_delivery"] = prompt.clone();
                    active["awaiting_receipt"] = json!(false);
                    active["last_activity_at"] = json!(now);
                    active["last_assistant"] = Value::Null;
                }
                Next::Resend => {
                    // Keep the child and the ask's budget. Retire the proven
                    // unsent key atomically before a new send can be claimed.
                    let fields = active
                        .as_object_mut()
                        .expect("a current dispatch is an object");
                    for name in [
                        "dispatched",
                        "dispatched_at",
                        "delivery_key",
                        "awaiting_receipt",
                        "ask_delivery_armed",
                        "ask_delivery_baseline",
                        "ask_observation_retry_at",
                        "receipt_readback_at",
                        "receipt_readback_misses",
                        "expiry_seen_at",
                    ] {
                        fields.remove(name);
                    }
                    result["generations"][&call.key] = json!(generation + 1);
                }
                Next::ReadAt { at, misses } => {
                    active["receipt_readback_at"] = json!(at);
                    active["receipt_readback_misses"] = json!(misses);
                }
                Next::Exhausted | Next::NotSent => unreachable!("terminal readback handled above"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_non_mutating_hand_out_ask_uses_this_readback() {
        let mut call = PendingCall {
            key: "ask".into(),
            kind: "agent.ask".into(),
            issued_rev: 0,
            args: json!({"coordinator_topic":"p"}),
        };
        let dispatch = json!({"hand_out_item":["p","one"],"receipt_readback_at":20});
        assert!(applies(&call, &dispatch));
        assert!(!applies(&call, &json!({"hand_out_item":["other","one"]})));
        assert!(!applies(&call, &Value::Null));
        call.args["mutating"] = json!(true);
        assert!(!applies(&call, &dispatch));
        assert!(!read_due(&dispatch, 19));
        assert!(read_due(&dispatch, 20));
        assert!(read_due(&Value::Null, 20));
    }

    #[test]
    fn only_exact_non_submission_is_proof_of_absence() {
        let mut receipt = json!({"found":true,"session_ref":"s","request_key":"k","state":"rejected",
            "task_status":"completed","task_result":{"isError":true,"structuredContent":{"effect":"none"}}});
        assert!(receipt_proves_absence(&receipt, "s", "k"));
        assert!(!receipt_proves_absence(&receipt, "other", "k"));
        assert!(!receipt_proves_absence(&receipt, "s", "old"));
        receipt["found"] = json!(false);
        assert!(!receipt_proves_absence(&receipt, "s", "k"));
        receipt["found"] = json!(true);
        receipt["native_receipt"] = json!({"native_id":"contradiction"});
        assert!(!receipt_proves_absence(&receipt, "s", "k"));
    }

    #[test]
    fn only_a_newly_created_worker_can_start_from_an_empty_latest_page() {
        let mut call = PendingCall {
            key: "ask".into(),
            kind: "agent.ask".into(),
            issued_rev: 0,
            args: json!({"coordinator_topic":"p"}),
        };
        let dispatch = json!({"hand_out_item":["p","one"],"attempts":1,
            "created_child":true,"create_request":{}});
        assert!(fresh_child(&call, &dispatch, 0));
        assert!(!fresh_child(&call, &dispatch, 1));
        assert!(!fresh_child(
            &call,
            &json!({"hand_out_item":["p","one"],"attempts":1}),
            0
        ));
        call.args["continue_key"] = json!("previous");
        assert!(!fresh_child(&call, &dispatch, 0));
    }

    #[test]
    fn receipt_expiry_backs_off_until_evidence_or_the_end() {
        let decision = |observed, absent, misses, now, wall_expired, may_resend| {
            after_read(
                observed,
                absent,
                Budget {
                    receipt_deadline: 500,
                    now,
                    misses,
                    wall_expired,
                    may_resend,
                },
            )
        };
        assert_eq!(
            decision(None, false, 0, 100, false, true),
            Next::ReadAt { at: 500, misses: 1 }
        );
        assert_eq!(
            decision(None, false, 6, 100, false, true),
            Next::ReadAt { at: 500, misses: 7 }
        );
        for (misses, wait) in [1_000, 2_000, 4_000, 8_000, 16_000, 30_000]
            .into_iter()
            .enumerate()
        {
            assert_eq!(
                decision(None, false, misses as u64, 500, false, true),
                Next::ReadAt {
                    at: 500 + wait,
                    misses: misses as u64 + 1
                }
            );
        }
        assert_eq!(decision(None, false, 6, 500, false, true), Next::Exhausted);
        assert_eq!(decision(None, false, 0, 500, true, true), Next::Exhausted);
        assert_eq!(decision(None, true, 0, 500, false, true), Next::Resend);
        assert_eq!(decision(None, true, 0, 500, false, false), Next::NotSent);
        assert_eq!(decision(None, true, 0, 500, true, true), Next::NotSent);
        let prompt = json!({"prompt_id":"message"});
        assert_eq!(
            decision(Some(prompt.clone()), true, 6, 500, false, true),
            Next::AnswerFrom(prompt)
        );
    }
}
