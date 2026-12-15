//! Continuation effects of the stall watchdog. A stalled turn is interrupted
//! first; a finished turn that did not report completion continues at once.
use super::*;
use crate::application::scoped_stop::attribution::AttributionRecord;
use crate::domain::auto_continue::{
    self as policy, Mode, NOT_CONFIRMED, NOT_DELIVERED, Observation, Plan,
};
use crate::domain::stall_watchdog::Status;

pub(super) const KEY: &str = "auto-continue:";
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
    pub human: Scope,
    pub scope: String,
    pub session: String,
    pub revision: u64,
    pub now: u64,
    pub interval: u64,
    pub max: u32,
}

pub(super) fn save(
    writer: &Writer,
    scope: &str,
    session: &str,
    s: &State,
    now: u64,
) -> Result<()> {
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

/// A session with a parent to notify continues on its own by default: an
/// agent that created it, or a claude.ai chat that enrolled for its callback.
/// The parent hears the final answer only, so it never has to say «продолжай».
fn notify_parent(record: &AttributionRecord) -> bool {
    !record.callback_disabled
        && [&record.created_by_session, &record.parent_session]
            .into_iter()
            .any(Option::is_some)
}

/// The parent the notifier reports every turn of this session to: its creator.
fn creator_hears(record: &AttributionRecord) -> bool {
    !record.callback_disabled && record.created_by_session.is_some()
}

impl Watchdog {
    /// A single-turn adapter only, and by default only a session with a parent
    /// to notify. Returns whether it continues and whether that parent hears it.
    /// `input` is the latest input and its ids; a claude.ai chat enables only
    /// the input it enrolled for and the continuations that follow it.
    pub(super) fn enabled(
        &self,
        harness: &str,
        c: &rusqlite::Connection,
        session: &str,
        input: Option<(&Input, &[String])>,
    ) -> Result<Audience> {
        use crate::adapters::ahap_dispatch::manifest;
        if !manifest::caps(harness).single_turn {
            return Ok(Audience::default());
        }
        let raw: Option<String> = c
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key='created_by'",
                rusqlite::params![json!(["attribution", session]).to_string()],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| "store_unavailable")?;
        let record = raw.as_deref().and_then(|raw| serde_json::from_str::<AttributionRecord>(raw).ok());
        let creator = record.as_ref().is_some_and(creator_hears);
        let enrolled = match input {
            Some((_, ids)) => super::callback::enrolled_for(c, session, ids)?,
            None => false,
        };
        // Our own continuation carries on a chain that was enabled before it.
        let ours = input.is_some_and(|(input, _)| input.1.starts_with(KEY));
        let parent = record.as_ref().is_some_and(notify_parent) || enrolled || ours;
        let enabled = policy::enabled(self.auto.mode, Some(parent));
        Ok(Audience {
            enabled,
            creator: enabled && creator,
        })
    }
}

/// Whether a session continues on its own, and whether its creator hears every
/// final answer. A claude.ai chat hears only the inputs it enrolled for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Audience {
    pub enabled: bool,
    pub creator: bool,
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
    questions: &Store,
    writer: &Writer,
    principal: &str,
    address: &SessionAddress,
    input: &Input,
    s: &mut State,
    alias: &dyn Fn(&str) -> Option<String>,
) -> Result<Reconciled> {
    use policy::Pending::*;
    use Reconciled::*;
    let key = s.pending.clone().unwrap_or_default();
    let delivery: Option<(String, String)> = writer
        .connection()
        .query_row(
            "SELECT intent_id,state FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3",
            rusqlite::params![principal, turn.session, key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|_| "store_unavailable")?;
    let receipt = delivery.as_ref().and_then(|(intent, _)| {
        match load_native_receipt(
            writer.connection(),
            &ReceiptBinding {
                intent_id: intent,
                principal,
                target_ref: &turn.session,
                request_key: &key,
                address,
            },
        ) {
            Ok(StoredReceipt::Found(receipt)) => Some(receipt.native_id),
            _ => None,
        }
    });
    // Another input took over only when the latest one is neither ours nor the one we watched.
    match policy::pending(
        input.1 == key,
        input.0 != s.input && input.1 != key,
        delivery.as_ref().map(|(_, state)| state.as_str()),
        receipt.is_some(),
    ) {
        // The continuation is the latest input now; its history carries over.
        Delivered => {
            // A claude.ai parent waits for the answer that follows it now.
            super::callback::carry_enrollments(
                writer.connection(),
                &turn.session,
                &super::callback::input_ids(writer.connection(), &s.input, alias)?,
                receipt.as_deref().unwrap_or_default(),
                turn.now,
            )?;
            s.pending = None;
            s.input = input.0.clone();
            s.auto.attempts = 0;
            s.auto.waits = 0;
            return Ok(Proceed);
        }
        Displaced => {
            s.pending = None;
            return Ok(Proceed);
        }
        // Nothing was sent, so the same key may be; the caller decides whether to.
        NotSent => {
            s.auto.waits = 0;
            return Ok(Redeliver);
        }
        Wait => s.due = turn.now.saturating_add(policy::POLL),
        // Nobody else reconciles this key: a handoff that does not finish is brought to a person.
        HandingOff => {
            s.auto.waits = s.auto.waits.saturating_add(1);
            if policy::waited_out(s.auto.waits) {
                ask(questions, &turn.human, &key, NOT_CONFIRMED)?;
                s.auto.asked = true;
                s.due = turn.now.saturating_add(policy::delay(true, false, turn.interval));
            } else {
                s.due = turn.now.saturating_add(policy::POLL);
            }
        }
        Ask => {
            if !s.auto.asked {
                ask(questions, &turn.human, &key, NOT_CONFIRMED)?;
            }
            s.auto.asked = true;
            s.due = turn.now.saturating_add(policy::delay(true, false, turn.interval));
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
            ask(
                &questions,
                human,
                key,
                if automatic {
                    "«Продолжай» не доставлено в ChatGPT. Как продолжить работу?"
                } else {
                    "ChatGPT остановлен, но продолжение отклонено. Как продолжить работу?"
                },
            )?;
        } else if response.is_none_or(|r| r.is_error == Some(true)) {
            return Err("continuation_not_confirmed");
        }
        Ok(())
    }
}
/// Send again a delivery that never left, under the same key. The pause grows
/// with every attempt, and a person decides once it would cover the stall interval.
/// `Ok(None)`: saved, nothing to deliver.
pub(super) fn retry(
    turn: &Turn,
    questions: &Store,
    writer: &Writer,
    s: &mut State,
) -> Result<Option<String>> {
    let key = s.pending.clone().unwrap_or_default();
    if policy::gave_up(s.auto.attempts, turn.interval) {
        if !s.auto.asked {
            ask(questions, &turn.human, &key, NOT_DELIVERED)?;
        }
        s.auto.asked = true;
        s.due = turn.now.saturating_add(policy::delay(true, false, turn.interval));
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

/// Apply the pure plan to a finished answer. `Ok(None)`: saved, nothing to deliver.
pub(super) fn admit(
    turn: &Turn,
    questions: &Store,
    writer: &Writer,
    s: &mut State,
    intent: &str,
    answer: &str,
    held: bool,
    parent: bool,
    ids: &[String],
) -> Result<Option<String>> {
    // A settled answer stays final until a newer input arrives. A parent left
    // to answer that never got it is replaced by a person: fail open.
    if s.auto.settled.as_deref() == Some(intent) && !held {
        // Reached only with nothing pending, so a person is asked once.
        if let Some(note) = s.auto.note.clone()
            && policy::callback::parent_missed(
                super::callback::parent_state(writer.connection(), &turn.session, ids).as_deref(),
                turn.now.saturating_sub(s.auto.settled_at),
            )
        {
            let key = format!(
                "{KEY}{}",
                hex(&Sha256::digest(json!([turn.scope, turn.session, intent, "parent"]).to_string()))
            );
            ask(questions, &turn.human, &key, &policy::callback::escalation(&note, answer))?;
            s.auto.asked = true;
            s.pending = Some(key);
        }
        s.due = turn.now.saturating_add(policy::delay(true, false, turn.interval));
        save(writer, &turn.scope, &turn.session, s, turn.now)?;
        return Ok(None);
    }
    let fresh = s.auto.fresh;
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
    let asked = std::mem::replace(&mut s.auto, history).asked;
    s.due = turn
        .now
        .saturating_add(policy::delay(true, plan == Plan::Continue, turn.interval));
    let key = format!(
        "{KEY}{}",
        hex(&Sha256::digest(
            json!([turn.scope, turn.session, intent, turn.revision]).to_string()
        ))
    );
    // The parent hears a final answer once; an answer it is asked about tells it why.
    if policy::callback::settles(plan, fresh) {
        s.auto.settled = Some(intent.to_owned());
        s.auto.settled_at = turn.now;
        s.auto.note = match plan {
            Plan::Ask(reason) if parent => Some(policy::callback::note(reason).to_owned()),
            _ => None,
        };
    }
    // The key stays pending after a question so that the person's resume resets
    // the history. A parent answers in place of a person: its next input does.
    if plan == Plan::Continue || matches!(plan, Plan::Ask(_)) && !parent {
        s.pending = Some(key.clone());
    }
    s.auto.waits = 0;
    if plan == Plan::Continue {
        s.auto.attempts = 1;
    }
    if let Plan::Ask(reason) = plan
        && !asked
        && !parent
    {
        ask(questions, &turn.human, &key, &policy::question(reason, answer))?;
    }
    save(writer, &turn.scope, &turn.session, s, turn.now)?;
    Ok((plan == Plan::Continue).then_some(key))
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

    #[test]
    fn any_parent_is_notified_unless_its_callback_is_disabled() {
        for (record, notify) in [
            (record(Some(("codex", "node")), false), true),
            (record(None, false), false),
            (record(Some(("codex", "node")), true), false),
            (record(Some(("claude", "claude-web")), false), true),
            (record(Some(("claude", "claude-web")), true), false),
            (record(Some(("claude", "node")), false), true),
        ] {
            assert_eq!(notify_parent(&record), notify, "{record:?}");
            assert_eq!(creator_hears(&record), notify, "{record:?}");
        }
        let mut only_parent = record(Some(("codex", "node")), false);
        only_parent.created_by_session = None;
        assert!(notify_parent(&only_parent));
        assert!(!creator_hears(&only_parent), "the notifier reports to the creator only");
    }
}
