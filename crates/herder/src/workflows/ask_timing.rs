use super::*;

pub(crate) type SlotKey = (String, String);

#[derive(Default)]
pub(crate) struct ModelSlots {
    pub(crate) limits: BTreeMap<SlotKey, usize>,
}

impl ModelSlots {
    pub(crate) fn maximum() -> usize {
        std::env::var("AGENT_HERDER_WORKFLOW_MODEL_SLOTS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|limit| *limit > 0)
            .unwrap_or(8)
    }

    pub(crate) fn feedback(&mut self, key: SlotKey, max: usize, throttled: bool) {
        let limit = self.limits.entry(key).or_insert(max);
        *limit = if throttled {
            (*limit / 2).max(1)
        } else {
            limit.saturating_add(1).min(max)
        };
    }
}

pub(crate) fn slot_key(call: &PendingCall, host: &WorkflowHost) -> SlotKey {
    (
        call.args["instance"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&host.instance_ref)
            .to_owned(),
        call.args["model"].as_str().unwrap_or_default().to_owned(),
    )
}

pub(crate) fn wall_timeout(call: &PendingCall, dispatch: &Value) -> Option<String> {
    let max = call.args["max_ms"].as_u64()?;
    let started = dispatch["started_at"]
        .as_u64()
        .or_else(|| dispatch["dispatched_at"].as_u64())?;
    (unix_ms() >= started.saturating_add(max))
        .then(|| format!("wall clock limit: ask reached {max} ms"))
}

/// How long an expired ask waits for proof that its turn has stopped.
pub(crate) const STOP_PROOF_GRACE_MS: u64 = 5 * 60 * 1000;

/// An expired ask whose turn never proved its end: the stop stayed without an
/// answer, the delivery without a receipt, or the chat is gone. The clock starts
/// when a tick first saw the expiry, so an ask that expired while the server was
/// down still gets its stop. The run then ends with an unknown outcome instead of
/// waiting for ever, and nothing is sent again. The old turn may still run beside
/// the next one: a model slot limits load, it is no lock.
pub(crate) fn abandoned(dispatch: &Value, now_ms: u64) -> bool {
    dispatch["dispatched"] == true
        && dispatch["terminal_turn"] != true
        && dispatch["expiry_seen_at"]
            .as_u64()
            .is_some_and(|seen| now_ms >= seen.saturating_add(STOP_PROOF_GRACE_MS))
}

pub(crate) fn release_predecessor_slot(previous: &Value, allow_retry: bool, now_ms: u64) -> bool {
    !allow_retry && previous["slot"].is_array() && abandoned(previous, now_ms)
}

#[test]
fn only_an_abandoned_predecessor_still_holding_a_slot_releases_it_on_final_failure() {
    let deadline = 1 + STOP_PROOF_GRACE_MS;
    for (held, retry, now, expected) in [
        (true, false, deadline, true),
        (true, false, deadline - 1, false),
        (false, false, deadline, false),
        (true, true, deadline, false),
    ] {
        let previous = json!({"dispatched": true, "expiry_seen_at": 1, "slot": held.then_some(["host", "sol"])});
        assert_eq!(release_predecessor_slot(&previous, retry, now), expected, "{previous} {retry} {now}");
    }
}

pub(crate) fn idle_delivery_pending(dispatch: &Value) -> bool {
    // Older runs marked the probe without recording its deterministic request key.
    dispatch["idle_probe"] == true
        && dispatch
            .get("idle_delivery_key")
            .is_none_or(Value::is_string)
}

pub(crate) fn delivery_receipt_deadline(call: &PendingCall, dispatch: &Value) -> Option<u64> {
    // A correction may already have opened T2. Keep its slot until we can
    // reconcile the exact turn and, on expiry, stop it before releasing it.
    if dispatch["schema_attempts"].as_u64().unwrap_or(0) > 0 {
        return None;
    }
    let dispatched = dispatch["dispatched_at"].as_u64()?;
    let deadline = dispatched.saturating_add(call.args["timeout_ms"].as_u64().unwrap_or(30_000));
    let started = dispatch["started_at"].as_u64().unwrap_or(dispatched);
    Some(
        call.args["max_ms"]
            .as_u64()
            .map_or(deadline, |max| deadline.min(started.saturating_add(max))),
    )
}

/// How long one look at a receipt may take. On a busy server the first look comes after the deadline
/// (30.12: minutes late); it is still made, else a worker that has its letter is called lost.
pub(crate) fn receipt_look_ms(deadline: u64, now_ms: u64) -> u64 {
    deadline.saturating_sub(now_ms).max(20_000)
}

/// Past the deadline a look that was answered decides; one that got no answer is repeated for five minutes.
pub(crate) fn receipt_given_up(deadline: u64, answered: bool, now_ms: u64) -> bool {
    now_ms >= deadline.saturating_add(if answered { 0 } else { 5 * 60_000 })
}

/// A missing/ambiguous answer to a receipt lookup is not evidence that
/// the message was not submitted. Give the original pinned ask its bounded
/// readback grace, never beyond its existing hard wall-clock limit.
pub(crate) fn original_receipt_readback_deadline(call: &PendingCall, dispatch: &Value, deadline: u64) -> u64 {
    let grace = deadline.saturating_add(5 * 60_000);
    original_receipt_hard_deadline(call, dispatch).map_or(grace, |end| grace.min(end))
}

pub(crate) fn original_receipt_hard_deadline(call: &PendingCall, dispatch: &Value) -> Option<u64> {
    let started = dispatch["started_at"].as_u64().or_else(|| dispatch["dispatched_at"].as_u64());
    started.zip(call.args["max_ms"].as_u64()).map(|(started, max)| started.saturating_add(max))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReceiptReadback {
    Defer,
    Poll { cutoff: Option<u64> },
}

pub(crate) fn receipt_readback(
    grace_end: Option<u64>,
    hard_end: Option<u64>,
    retry_at: Option<u64>,
    now_ms: u64,
) -> ReceiptReadback {
    use ReceiptReadback::{Defer, Poll};

    match grace_end {
        None => Poll { cutoff: None },
        // Scheduling can delay even the first look past grace. Allow that one
        // look, but still cap it at the ask's hard deadline if there is one.
        Some(end) if now_ms >= end && retry_at.is_none() => Poll { cutoff: hard_end },
        Some(end) if now_ms < end && retry_at.is_some_and(|at| at > now_ms) => Defer,
        // At expiry, poll without issuing I/O so the waiting ask can settle.
        Some(end) => Poll { cutoff: Some(end) },
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ObservationBackoff {
    pub(crate) pause_ms: u64,
    pub(crate) retry_at: u64,
}

/// Claim a due read by reserving the next slot before doing any I/O.
pub(crate) fn claim_observation_read(
    now_ms: u64,
    retry_at: Option<u64>,
    previous_pause_ms: Option<u64>,
    cutoff: Option<u64>,
) -> Option<ObservationBackoff> {
    if retry_at.is_some_and(|at| at > now_ms) {
        return None;
    }
    let pause_ms = previous_pause_ms
        .unwrap_or_default()
        .saturating_mul(2)
        .clamp(REMOTE_POLL_MS, 60_000);
    Some(ObservationBackoff {
        pause_ms,
        retry_at: observation_retry_at(now_ms, Some(pause_ms), cutoff),
    })
}

/// After a failed read, anchor the same pause to read completion so slow
/// reads do not consume their own backoff. The cutoff still bounds the wait.
pub(crate) fn observation_retry_at(now_ms: u64, pause_ms: Option<u64>, cutoff: Option<u64>) -> u64 {
    let next = now_ms.saturating_add(pause_ms.unwrap_or(REMOTE_POLL_MS));
    cutoff.map_or(next, |end| next.min(end))
}

#[test]
fn unreadable_transcript_uses_bounded_exponential_backoff() {
    let mut previous = None;
    let mut now_ms = 1_000;
    for expected in [5_000, 10_000, 20_000, 40_000, 60_000, 60_000] {
        let backoff = claim_observation_read(now_ms, Some(now_ms), previous, None).unwrap();
        assert_eq!(backoff.pause_ms, expected);
        assert_eq!(backoff.retry_at, now_ms + expected);
        previous = Some(backoff.pause_ms);
        now_ms = backoff.retry_at;
    }
}

#[test]
fn observation_read_claim_checks_retry_time_and_cutoff() {
    let backoff = |pause_ms, retry_at| Some(ObservationBackoff { pause_ms, retry_at });
    for (now_ms, retry_at, previous, cutoff, expected) in [
        (1_000, None, None, None, backoff(5_000, 6_000)),
        (1_000, None, None, Some(4_000), backoff(5_000, 4_000)),
        (5_999, Some(6_000), Some(5_000), None, None),
        (6_000, Some(6_000), Some(5_000), None, backoff(10_000, 16_000)),
    ] {
        assert_eq!(
            claim_observation_read(now_ms, retry_at, previous, cutoff),
            expected
        );
    }
}

#[test]
fn failed_observation_read_restarts_the_pause_at_completion() {
    let claim = claim_observation_read(1_000, None, None, None).unwrap();
    assert_eq!(claim.retry_at, 6_000);
    for (read_at, pause_ms, cutoff, expected) in [
        (9_000, Some(claim.pause_ms), None, 14_000),
        (9_000, Some(claim.pause_ms), Some(12_000), 12_000),
        (9_000, Some(claim.pause_ms), Some(9_000), 9_000),
        (9_000, Some(claim.pause_ms), Some(8_000), 8_000),
        (9_000, None, None, 14_000),
        (u64::MAX - 1, None, None, u64::MAX),
    ] {
        assert_eq!(observation_retry_at(read_at, pause_ms, cutoff), expected);
    }
}

#[test]
fn original_receipt_readback_respects_backoff_and_deadlines() {
    use ReceiptReadback::{Defer, Poll};

    let poll_until = |end| Poll { cutoff: Some(end) };
    for (grace, hard, retry, now, expected) in [
        (None, Some(40), Some(30), 20, Poll { cutoff: None }),
        (Some(30), Some(40), None, 10, poll_until(30)),
        (Some(30), Some(40), Some(20), 19, Defer),
        (Some(30), Some(40), Some(20), 20, poll_until(30)),
        (Some(30), Some(40), None, 30, poll_until(40)),
        (Some(30), None, None, 30, Poll { cutoff: None }),
        (Some(30), Some(40), Some(35), 30, poll_until(30)),
        (Some(30), Some(40), None, 40, poll_until(40)),
        (Some(25), Some(25), None, 25, poll_until(25)),
        (Some(25), Some(25), Some(25), 26, poll_until(25)),
    ] {
        assert_eq!(receipt_readback(grace, hard, retry, now), expected, "{grace:?} {hard:?} {retry:?} {now}");
    }
}

/// Only unresolved original delivery gets the readback grace. Existing
/// native receipt/explicit no-send outcomes settle before this decision.
pub(crate) fn unresolved_receipt_given_up(
    deadline: u64, answered: bool, original_readback_deadline: Option<u64>, now_ms: u64,
) -> bool {
    original_readback_deadline.map_or_else(
        || receipt_given_up(deadline, answered, now_ms),
        |end| now_ms >= end,
    )
}

#[test]
fn a_receipt_is_given_up_after_an_answered_look_or_five_minutes() {
    assert_eq!((receipt_look_ms(90_000, 30_000), receipt_look_ms(90_000, 80_000), receipt_look_ms(1, 80_000)), (60_000, 20_000, 20_000));
    for (now, answered, expected) in [(999, true, false), (1000, true, true), (1000, false, false), (301_000, false, true)] {
        assert_eq!(receipt_given_up(1000, answered, now), expected, "{now} {answered}");
    }
}

#[test]
fn an_answered_missing_original_receipt_keeps_only_the_bounded_readback_window() {
    let mut call = PendingCall {
        key: "0:agent.ask".into(), kind: "agent.ask".into(), args: json!({}), issued_rev: 0,
    };
    let dispatch = json!({"started_at":1000,"dispatched_at":2000,"ask_delivery_baseline":{}});
    let soft = 3000;
    let end = original_receipt_readback_deadline(&call, &dispatch, soft);
    assert_eq!(end, 303000);
    assert!(!unresolved_receipt_given_up(soft, true, Some(end), soft));
    assert!(!unresolved_receipt_given_up(soft, false, Some(end), end - 1));
    assert!(unresolved_receipt_given_up(soft, false, Some(end), end));
    call.args["max_ms"] = json!(5000);
    let hard = original_receipt_readback_deadline(&call, &dispatch, soft);
    assert_eq!(hard, 6000);
    assert!(!unresolved_receipt_given_up(soft, true, Some(hard), hard - 1));
    assert!(unresolved_receipt_given_up(soft, true, Some(hard), hard));
    // Other receipt kinds retain the previous deadline contract.
    assert!(unresolved_receipt_given_up(soft, true, None, soft));
}

pub(crate) fn ask_timeout(call: &PendingCall, dispatch: &Value) -> Option<String> {
    if let Some(error) = wall_timeout(call, dispatch) {
        return Some(error);
    }
    // A child question parked at the leader or the human pauses the idle clock.
    if dispatch["question"].is_object() {
        return None;
    }
    let now = unix_ms();
    let idle = call.args["timeout_ms"].as_u64()?;
    let activity = dispatch["last_activity_at"]
        .as_u64()
        .or_else(|| dispatch["dispatched_at"].as_u64())?;
    (now >= activity.saturating_add(idle))
        .then(|| format!("idle timeout: no child activity for {idle} ms"))
}

/// Saving a run writes the whole job file, and a working child moves about once a second.
pub(crate) const ACTIVITY_SAVE_MS: u64 = 10_000;

/// Pure: is newly seen child activity worth a write now? A turn that ended (or began again) is; plain movement only
/// when the saved mark is old. A skipped movement still differs from the saved one, so a later look saves it, and the
/// idle clock can only run late by `ACTIVITY_SAVE_MS`, never early.
pub(crate) fn activity_worth_saving(saved: &Value, terminal_turn: bool, now_ms: u64) -> bool {
    (saved["terminal_turn"] == true) != terminal_turn
        || saved["activity"].is_null()
        || saved["last_activity_at"].as_u64().is_none_or(|at| now_ms.abs_diff(at) >= ACTIVITY_SAVE_MS)
}

#[test]
fn plain_movement_is_saved_only_when_the_saved_mark_is_old() {
    let saved = |terminal: bool| json!({"activity": "a", "terminal_turn": terminal, "last_activity_at": 100_000});
    let old = 100_000 + ACTIVITY_SAVE_MS;
    for (saved, terminal, now, expected) in [
        (saved(false), false, old - 1, false),
        (saved(false), false, old, true),
        (saved(false), true, 100_001, true),
        (saved(true), false, 100_001, true),
        (saved(true), true, 100_001, false),
        (saved(false), false, 100_000 - ACTIVITY_SAVE_MS, true),
        (json!({"last_activity_at": 100_000}), false, 100_001, true),
        (json!({"activity": "a"}), false, 100_001, true),
    ] {
        assert_eq!(activity_worth_saving(&saved, terminal, now), expected, "{saved} {terminal} {now}");
    }
}

pub(crate) fn is_question(text: &str) -> bool {
    text.trim_end().ends_with('?')
}

/// Inspect the exact, latest native turn and retain its item stream as the idle cursor.
pub fn codex_ask_observation(
    thread: &Value,
    turn_id: Option<&str>,
    last_message_id: Option<&str>,
) -> AskObservation {
    let Some(turn) = thread["turns"].as_array().and_then(|turns| turns.last()) else {
        return AskObservation::default();
    };
    if turn_id.is_some_and(|id| turn["id"] != id) {
        return AskObservation::default();
    }
    let items = turn["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let tail = items
        .iter()
        .rev()
        .find(|item| !matches!(item["type"].as_str(), Some("reasoning" | "plan")));
    let outcome = match turn["status"].as_str() {
        Some("failed") => {
            let error = &turn["error"];
            let mut safe = crate::application::provider_failure::describe(error);
            // The generic failure projection calls every 429 quota. The workflow
            // requires explicit exhaustion evidence before leaving the route.
            safe.as_object_mut()
                .expect("provider failure is an object")
                .remove("cause");
            if let Some(reset) = quota_reset_ms(&error.to_string()) {
                safe["reset_at_ms"] = json!(reset);
            }
            Err(format!("Codex turn reported an error: {safe}"))
        }
        Some("interrupted") => Err("child turn was interrupted".into()),
        Some("completed") => Ok(tail.and_then(|item| {
            if item["type"] != "agentMessage"
                || !matches!(item["phase"].as_str(), Some("final_answer") | None)
                || item["delivery"] == "async"
                || item["questions"]
                    .as_array()
                    .is_some_and(|questions| !questions.is_empty())
            {
                return None;
            }
            let text = item["text"].as_str()?.trim();
            if text.is_empty() || is_question(text) {
                return None;
            }
            take_unseen_completion(last_message_id, item["id"].as_str()?, Some(text.to_owned()))
        })),
        _ => Ok(None),
    };
    AskObservation {
        opencode_answer_model: None,
        native_question: None,
        activity: Some(digest(turn.to_string().as_bytes())),
        terminal_turn: matches!(
            turn["status"].as_str(),
            Some("completed" | "failed" | "interrupted")
        ),
        last_assistant: items.iter().rev().find_map(|item| {
            (item["type"] == "agentMessage")
                .then(|| item["text"].as_str())
                .flatten()
                .map(str::to_owned)
        }),
        outcome,
        read_error: None,
    }
}

#[cfg(test)]
mod abandoned_tests {
    use super::*;

    #[test]
    fn only_a_sent_ask_without_proof_is_abandoned_after_the_grace() {
        let at = 1_000 + STOP_PROOF_GRACE_MS;
        let ask = |extra: Value| {
            let mut dispatch = json!({"dispatched": true, "started_at": 1, "expiry_seen_at": 1_000});
            dispatch.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            dispatch
        };
        for (dispatch, now, expected) in [
            (ask(json!({})), at, true),
            (ask(json!({})), at - 1, false),
            (ask(json!({"awaiting_receipt": true})), at, true),
            (ask(json!({"stop_retry_at": at + 1})), at, true),
            (ask(json!({"terminal_turn": true})), at, false),
            (ask(json!({"dispatched": false})), at, false),
            // The expiry of an old record is not noticed yet, however old it is.
            (ask(json!({"expiry_seen_at": null})), u64::MAX, false),
            (json!({}), at, false),
        ] {
            assert_eq!(abandoned(&dispatch, now), expected, "{dispatch}");
        }
    }
}
