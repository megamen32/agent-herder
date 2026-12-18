//! Continuation effects of the stall watchdog. A stalled turn is interrupted
//! first; a finished turn that did not report completion continues at once.
use super::*;
use crate::application::scoped_stop::attribution::AttributionRecord;
use crate::domain::auto_continue::{
    self as policy, Mode, NOT_CONFIRMED, NOT_DELIVERED, Observation, Plan,
};
use crate::domain::stall_watchdog::Status;

pub(super) use policy::KEY;

pub(super) fn observe_order(
    history: policy::History,
    previous: i64,
    current: i64,
    initial: Option<i64>,
) -> policy::History {
    // Stop and blocked ticks can leave a persisted row without an observed order.
    policy::History {
        fresh: policy::fresh_since(history.fresh, previous, current, initial),
        order: previous.max(current),
        ..history
    }
}

#[test]
fn watchdog_saved_empty_history_keeps_startup_boundary() {
    for (previous, current, fresh) in [(0, 11, true), (0, 10, false), (11, 11, false)] {
        let history = observe_order(policy::History::default(), previous, current, Some(10));
        assert_eq!((history.fresh, history.order), (fresh, current));
    }
}

type Input = (String, String, String, Option<String>);

#[derive(Clone, Copy)]
pub(super) struct Config {
    pub mode: Mode,
    pub max: u32,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::NotifyParent,
            max: policy::DEFAULT_MAX_CONTINUES,
        }
    }
}

/// The fences of one stall check, kept for the decisions made under its lock.
#[derive(Clone)]
pub(super) struct Turn {
    pub scope: String,
    pub session: String,
    pub revision: u64,
    pub now: u64,
    pub interval: u64,
    pub max: u32,
}

pub(super) fn save(writer: &Writer, scope: &str, session: &str, s: &State, now: u64) -> Result<()> {
    let raw = serde_json::to_string(s).map_err(|_| "invalid_stall_state")?;
    writer
        .connection()
        .execute(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
             VALUES(?1,?2,?3,1,?4) ON CONFLICT(scope,setting_key) DO UPDATE SET
             value_json=excluded.value_json,revision=revision+1,updated_at=excluded.updated_at",
            rusqlite::params![scope, session, raw, now.to_string()],
        )
        .map_err(|_| "store_unavailable")?;
    Ok(())
}

/// Only a session with a parent to notify continues on its own by default. A
/// claude.ai parent qualifies too: its sender is not an attributed session but a
/// `cloud-completion` enrollment, and it reads the callback in its thread while
/// the watchdog continues the run between callbacks.
fn notify_parent(record: &AttributionRecord, cloud_parent: bool) -> bool {
    !record.callback_disabled
        && (cloud_parent
            || [&record.created_by_session, &record.parent_session]
                .into_iter()
                .flatten()
                .next()
                .is_some())
}

/// Whether a claude.ai parent enrolled a callback for this session.
fn cloud_parent(c: &rusqlite::Connection, session: &str) -> Result<bool> {
    c.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE scope=?1)",
        rusqlite::params![json!(["cloud-completion", session]).to_string()],
        |r| r.get(0),
    )
    .map_err(|_| "store_unavailable")
}

impl Watchdog {
    /// Only a capable adapter, and by default only a session created with
    /// `on_complete=notify_parent` for a parent session.
    pub(super) fn enabled(
        &self,
        harness: &str,
        c: &rusqlite::Connection,
        session: &str,
    ) -> Result<bool> {
        use crate::adapters::ahap_dispatch::manifest;
        let caps = manifest::caps(harness);
        if !(caps.single_turn || caps.idle_continuation) {
            return Ok(false);
        }
        let raw: Option<String> = c
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key='created_by'",
                rusqlite::params![json!(["attribution", session]).to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| "store_unavailable")?;
        let record = raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<AttributionRecord>(raw).ok());
        let cloud = cloud_parent(c, session)?;
        Ok(policy::enabled(
            self.auto.mode,
            super::parent::to_notify(record.as_ref().map(|record| notify_parent(record, cloud)), cloud),
        ))
    }
}

/// What the tick does after looking at a continuation sent on an earlier tick.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Reconciled {
    /// Go on with the latest input.
    Proceed,
    /// State saved, nothing to do before the next check.
    Stop,
    /// It never left; the same key may be sent again.
    Redeliver,
}

pub(super) fn reconcile(
    turn: &Turn,
    writer: &Writer,
    principal: &str,
    address: &SessionAddress,
    input: &Input,
    s: &mut State,
) -> Result<Reconciled> {
    use Reconciled::*;
    use policy::Pending::*;
    let key = s.pending.clone().unwrap_or_default();
    if super::settle::stale_unknown(writer.connection(), principal, &turn.session, "create-prompt:", turn.now).is_ok_and(|n| n > 0) { warn("continuation_unknown_settled"); }
    let delivery: Option<(String, String)> = writer
        .connection()
        .query_row(
            "SELECT intent_id,state FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3",
            rusqlite::params![principal, turn.session, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| "store_unavailable")?;
    let receipt = delivery.as_ref().is_some_and(|(intent, _)| {
        matches!(
            load_native_receipt(
                writer.connection(),
                &ReceiptBinding {
                    intent_id: intent,
                    principal,
                    target_ref: &turn.session,
                    request_key: &key,
                    address,
                },
            ),
            Ok(StoredReceipt::Found(_))
        )
    });
    // Another input took over only when the latest one is neither ours nor the one we watched.
    let outcome = policy::pending(
        input.1 == key,
        input.0 != s.input && input.1 != key,
        delivery.as_ref().map(|(_, state)| state.as_str()),
        receipt,
        s.auto.waits,
    );
    if outcome == Unproven && super::refusal::held(writer.connection(), principal, &turn.session, &key, turn.now) { s.due = turn.now.saturating_add(policy::POLL); save(writer, &turn.scope, &turn.session, s, turn.now)?; return Ok(Stop); }
    if outcome == Unproven { warn("continuation_unproven; going on"); }
    match outcome {
        // The continuation is the latest input now; its history carries over.
        Delivered | Unproven => {
            s.pending = None;
            s.input = input.0.clone();
            s.auto.attempts = 0;
            s.auto.waits = 0;
            return Ok(Proceed);
        }
        Displaced => { s.pending = None; return Ok(Proceed); }
        // Nothing was sent, so the same key may be; the caller decides whether to.
        NotSent => {
            s.auto.waits = 0;
            return Ok(Redeliver);
        }
        Wait => s.due = turn.now.saturating_add(policy::POLL),
        Settling => { s.auto.waits = s.auto.waits.saturating_add(1); s.due = turn.now.saturating_add(policy::POLL) }
        // The parent can reconcile this handoff without resending the input.
        HandingOff => {
            s.auto.waits = s.auto.waits.saturating_add(1);
            if policy::waited_out(s.auto.waits) {
                if !s.auto.asked {
                    warn("handoff_unconfirmed");
                }
                record_readiness(writer, &turn.session, &key, turn.now, Readiness::GaveUp(NOT_CONFIRMED));
                s.auto.asked = true;
                s.due = turn
                    .now
                    .saturating_add(policy::delay(true, false, turn.interval));
            } else {
                s.due = turn.now.saturating_add(policy::POLL);
            }
        }
        Ask => {
            if !s.auto.asked {
                warn("continuation_unconfirmed");
                record_readiness(writer, &turn.session, &key, turn.now, Readiness::GaveUp(NOT_CONFIRMED));
            }
            s.auto.asked = true;
            s.due = turn
                .now
                .saturating_add(policy::delay(true, false, turn.interval));
        }
    }
    save(writer, &turn.scope, &turn.session, s, turn.now)?;
    Ok(Stop)
}

/// One stall check that ended in a continuation to deliver.
#[derive(Clone, Copy)]
pub(super) struct Delivery<'a> {
    pub id: &'a ConnectionIdentity,
    pub watchdog: &'a Watchdog,
    pub target: &'a Target,
    pub proof: &'a SessionProof,
    pub human: &'a Scope,
    pub principal: &'a str,
    pub session: &'a SessionRef,
    pub input_key: &'a str,
    pub now: u64,
}

impl WaitAutomationApplication {
    /// Deliver one continuation: after an acknowledged stall interrupt, or at
    /// once for a finished turn that did not report completion.
    pub(super) async fn deliver_continuation(
        &self,
        d: Delivery<'_>,
        key: &str,
        questions: Store,
    ) -> Result<()> {
        let Delivery {
            id,
            watchdog: w,
            target,
            proof,
            human,
            principal,
            session,
            input_key,
            now,
        } = d;
        self.require_automatic_continuation(&session.0).await?;
        // A finished turn needs no interrupt; only a stalled one is stopped first.
        let automatic = key.starts_with(KEY);
        let delivery_proof = proof.clone();
        let acknowledged = if automatic {
            true
        } else {
            let grants = self.source.grants(id, session, true)?;
            let authority = self.authority.clone();
            let control = w.control.clone();
            let identity = id.clone();
            let session = session.clone();
            let stop_key = key.to_string();
            let now = now.to_string();
            let input_key = input_key.to_string();
            let proof = proof.clone();
            let result = tokio::task::spawn_blocking(move || {
                authority.watchdog_interrupt_browser(
                    &identity,
                    &grants,
                    &session,
                    &proof.owner.address().instance,
                    &stop_key,
                    &now,
                    &input_key,
                    control.as_ref(),
                    Some(&proof),
                )
            })
            .await
            .map_err(|_| "interrupt_failed")?;
            matches!(result, Ok(InterruptDisposition::InterruptAcknowledged))
        };
        if !acknowledged {
            return Ok(());
        }
        let response = self
            .deliver
            .call(
                id,
                catalog::Request::Deliver(catalog::Deliver::Session {
                    settings: None,
                    attachments: None,
                    session_ref: target.session_ref.clone(),
                    message: if automatic {
                        policy::PROMPT.into()
                    } else {
                        "продолжи".into()
                    },
                    mode: self.delivery_mode.clone(),
                    request_key: key.to_string(),
                    sender: None,
                    expected_turn: None,
                }),
            )
            .await;
        let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
        self.source.validate_locked(&delivery_proof, &writer)?;
        if pending::should_ask(
            rejected(&writer, principal, &target.session_ref, key)?,
            questions.has_outstanding(human)?,
            !Self::blocking_rules_locked(
                &writer,
                principal,
                &target.session_ref,
                &self.source.instance,
            )?
            .is_empty(),
        ) {
            warn("continuation_rejected");
        } else if response.is_none_or(|r| r.is_error == Some(true)) {
            return Err("continuation_not_confirmed");
        }
        Ok(())
    }
}
/// Send again a delivery that never left, under the same key. The pause grows
/// with every attempt, then the parent receives the outcome.
/// `Ok(None)`: saved, nothing to deliver.
pub(super) fn retry(turn: &Turn, writer: &Writer, s: &mut State) -> Result<Option<String>> {
    let key = s.pending.clone().unwrap_or_default();
    if policy::gave_up(s.auto.attempts, turn.interval) {
        if !s.auto.asked {
            warn("continuation_retry_limit");
            record_readiness(
                writer,
                &turn.session,
                &key,
                turn.now,
                Readiness::GaveUp(NOT_DELIVERED),
            );
        }
        s.auto.asked = true;
        s.due = turn
            .now
            .saturating_add(policy::delay(true, false, turn.interval));
        save(writer, &turn.scope, &turn.session, s, turn.now)?;
        return Ok(None);
    }
    s.auto.attempts = s.auto.attempts.saturating_add(1);
    s.auto.waits = 0;
    s.due = turn
        .now
        .saturating_add(policy::attempt_delay(s.auto.attempts, turn.interval));
    save(writer, &turn.scope, &turn.session, s, turn.now)?;
    Ok(Some(key))
}

pub(super) fn continuation_key(turn: &Turn, intent: &str) -> String {
    let id = json!([turn.scope, turn.session, intent, turn.revision]);
    format!("{KEY}{}", hex(&Sha256::digest(id.to_string())))
}

/// The caller persists the decision before delivering any continuation.
pub(super) fn admit(
    turn: &Turn,
    writer: &Writer,
    s: &mut State,
    intent: &str,
    answer: &str,
    held: bool,
    idle_only: bool,
) -> Option<String> {
    let (plan, history) = policy::plan(
        Observation {
            status: Status::Idle,
            answer,
            human_stop: held,
            human_question: false,
        },
        &hex(&Sha256::digest(answer.as_bytes())),
        &s.auto,
        turn.max,
    );
    record_readiness(
        writer,
        &turn.session,
        intent,
        turn.now,
        finished_readiness(plan, answer, idle_only),
    );
    let asked = std::mem::replace(&mut s.auto, history).asked;
    s.due = turn
        .now
        .saturating_add(policy::delay(true, plan == Plan::Continue, turn.interval));
    let key = continuation_key(turn, intent);
    // Only a real delivery may enter receipt recovery.
    if plan == Plan::Continue {
        s.pending = Some(key.clone());
        s.auto.attempts = 1;
    }
    s.auto.waits = 0;
    if let Plan::Ask(_) = plan
        && !asked
    {
        warn("continuation_parent_handoff");
    }
    (plan == Plan::Continue).then_some(key)
}

/// Why the run is ready for its parent: the plan for a finished answer, or the
/// watchdog handing an unresolved continuation back to its parent.
#[derive(Clone, Copy)]
pub(super) enum Readiness<'a> {
    Planned(Plan, &'a str),
    GaveUp(&'a str),
}

fn finished_readiness(plan: Plan, answer: &str, idle_only: bool) -> Readiness<'_> {
    // Verified idle is terminal on this port. Settle the callback, not the policy history.
    if idle_only && plan == Plan::Wait {
        let detail = if answer.trim().is_empty() {
            "completed without an assistant response"
        } else {
            answer
        };
        Readiness::Planned(Plan::Stop, detail)
    } else {
        Readiness::Planned(plan, answer)
    }
}

/// The callback a readiness asks for: its plan and the text the parent reads.
/// `None` while the run goes on by itself.
fn readiness_callback(readiness: Readiness<'_>) -> Option<(&'static str, String)> {
    match readiness {
        Readiness::Planned(Plan::Continue | Plan::Wait, _) => None,
        Readiness::Planned(Plan::Stop, answer) => Some(("stop", answer.trim().to_owned())),
        Readiness::Planned(Plan::Ask(reason), answer) => {
            Some(("ask", policy::question(reason, answer)))
        }
        Readiness::GaveUp(question) => Some(("ask", question.to_owned())),
    }
}

/// The run reached readiness: the parent hears one callback, not one per turn.
/// The record is a request for the callback scan, which renders and sends it.
/// Best effort: without a readable parent attribution nothing is recorded.
pub(super) fn record_readiness(
    writer: &Writer,
    session: &str,
    event: &str,
    now: u64,
    readiness: Readiness<'_>,
) {
    let Some((plan, detail)) = readiness_callback(readiness) else {
        return;
    };
    let connection = writer.connection();
    let Ok(raw) = connection.query_row(
        "SELECT value_json FROM settings WHERE scope=?1 AND setting_key='created_by'",
        rusqlite::params![json!(["attribution", session]).to_string()],
        |row| row.get::<_, String>(0),
    ) else {
        return;
    };
    let Ok(record) = serde_json::from_str::<AttributionRecord>(&raw) else {
        return;
    };
    if !notify_parent(&record, cloud_parent(connection, session).unwrap_or(false)) {
        return;
    }
    let scope = json!(["stall-readiness", session]).to_string();
    let value = json!({"plan": plan, "detail": detail, "name": record.created_by_label}).to_string();
    if writer.get_setting(&scope, event).ok().flatten().as_ref() == Some(&value) {
        return;
    }
    // Only the newest run keeps a record; an older one is settled history.
    let Ok(tx) = connection.unchecked_transaction() else { return };
    if tx.execute(
        "DELETE FROM settings WHERE scope=?1 AND setting_key<>?2",
        rusqlite::params![scope, event],
    ).is_err() { return; }
    if tx.execute(
        "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
         VALUES(?1,?2,?3,1,?4) ON CONFLICT(scope,setting_key) DO UPDATE SET
         value_json=excluded.value_json,revision=revision+1,updated_at=excluded.updated_at",
        rusqlite::params![scope, event, value, now.to_string()],
    ).is_ok() {
        let _ = tx.commit();
    }
}

/// A finished turn settled from the protected history after the live page
/// probe missed three times: the same read the parent notifier trusts.
pub(super) fn settled_from_history(
    reader: &dyn NativeTurnReader,
    address: &SessionAddress,
    input: &str,
) -> Option<Value> {
    let turn = reader.observed_turn(address, input).ok()?;
    let turn = turn.filter(|turn| turn.turn_id == input && turn.status.terminal())?;
    Some(json!({
        "status": "idle",
        "input": turn.turn_id,
        "assistant": turn.last_assistant.unwrap_or_default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::catalog::DeliveryPeer;

    fn record(parent: Option<(&str, &str)>, callback_disabled: bool) -> AttributionRecord {
        let peer = parent.map(|(harness, host_id)| DeliveryPeer {
            host_id: host_id.into(),
            harness: harness.into(),
            native_session_id: "session_parent".into(),
        });
        AttributionRecord {
            callback_disabled,
            created_by_session: peer.clone(),
            parent_session: peer,
            first_delivered_by_session: None,
            created_by_label: None,
        }
    }

    mod readiness;

    #[test]
    fn a_parent_attribution_continues_and_a_muted_or_root_session_does_not() {
        let agent = record(Some(("codex", "node")), false);
        let (root, silent, chat, muted_chat, misplaced) = (
            record(None, false),
            record(Some(("codex", "node")), true),
            record(Some(("claude", "claude-web")), false),
            record(Some(("claude", "claude-web")), true),
            record(Some(("claude", "node")), false),
        );
        for (record, notify) in [
            (&agent, true),
            (&root, false),
            (&silent, false),
            (&chat, true),
            (&muted_chat, false),
            (&misplaced, true),
        ] {
            assert_eq!(notify_parent(record, false), notify, "{record:?}");
        }
    }

    #[test]
    fn a_claude_web_enrollment_is_a_parent_unless_callbacks_are_off() {
        // session_create from a claude.ai thread attributes no session parent;
        // the thread is only the sender of its cloud-completion enrollment.
        assert!(notify_parent(&record(None, false), true));
        assert!(!notify_parent(&record(None, true), true));
        assert!(!notify_parent(&record(None, false), false));
    }

    #[test]
    fn a_finished_answer_or_a_watchdog_that_gave_up_asks_for_one_callback() {
        for (readiness, expected) in [
            (Readiness::Planned(Plan::Continue, "x"), None),
            (Readiness::Planned(Plan::Wait, "x"), None),
            (
                Readiness::Planned(Plan::Stop, " done \n"),
                Some(("stop", "done".to_owned())),
            ),
            (
                Readiness::GaveUp(NOT_DELIVERED),
                Some(("ask", NOT_DELIVERED.to_owned())),
            ),
            (
                Readiness::GaveUp(NOT_CONFIRMED),
                Some(("ask", NOT_CONFIRMED.to_owned())),
            ),
        ] {
            assert_eq!(readiness_callback(readiness), expected);
        }
    }
}
#[cfg(test)]
mod terminal_tests;
