use super::*;
mod advance;
mod anchor;
mod auto_continue;
mod continues;
mod decisions;
mod fail_open;
mod parent;
mod park;
mod pending;
mod question;
mod refusal;
mod sample;
mod settle;
mod store;
use crate::application::{
    human_request::{escalation::warn, Scope, Store},
    reconcile::{load_native_receipt, ReceiptBinding, StoredReceipt},
    scoped_stop::{
        mcp_stop::{latest_input, BrowserInputInterrupt},
        InterruptDisposition,
    },
};
use crate::domain::auto_continue::delay;
use crate::domain::stall_watchdog::{decide, Action, Config, History, Snapshot, Status, Strategy};
use store::{rejected, undelivered_ack};

mod candidates;
mod configuration;
mod handoff;
mod idle;
mod targets;
mod tick;
pub(super) mod schedule;
mod unknown_sends;
use advance::advance;
use auto_continue::Turn;
use targets::{batch, parse_targets, select, Sample, Selection, Target, Targets};
pub(super) struct Watchdog {
    initial_order: Option<i64>,
    control: Arc<dyn BrowserInputInterrupt>,
    targets: Targets,
    cursors: std::sync::Mutex<[String; 2]>,
    handoff: std::sync::Mutex<String>,
    idle_stall: idle::Schedule,
    idle_handoff: idle::Schedule,
    empty_ticks: std::sync::atomic::AtomicUsize,
    gate_busy: tick::GateBusy,
    failures: std::sync::Mutex<tick::FailureLog>,
    auto: auto_continue::Config,
}

fn gate_failure(error: GateError) -> &'static str {
    match error {
        GateError::Busy => "scope_busy",
        _ => "scope_unavailable",
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
struct State {
    at: u64,
    hash: Option<String>,
    attempts: u32,
    last_restart: Option<u64>,
    escalated: bool,
    input: String,
    generation: String,
    failures: u32,
    due: u64,
    pending: Option<String>,
    #[serde(default)]
    interrupted_sample: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unbound: Option<(u64, String)>,
    #[serde(default)]
    auto: crate::domain::auto_continue::History,
    /// Digest of the answer a continuation was last sent after. Kept across a restart; it only forbids (see `may_continue_on`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sent_for: Option<String>,
}

impl AutomationTick for WaitAutomationApplication {
    fn tick<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(self.reconcile_registered(identity))
    }

    fn wait_for_wake(&self) -> futures_util::future::BoxFuture<'_, ()> {
        Box::pin(self.watchdog_schedule.wait())
    }

    fn tick_on_wake<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
    ) -> futures_util::future::BoxFuture<'a, ()> {
        Box::pin(self.tick_watchdog(identity))
    }
}

impl WaitAutomationApplication {
    // Same registered corpus as session_list. Browser listSessions is capped and
    // reports unknown for bound drafts; get activity from the mounted cache below.
    fn registered_candidates(
        &self,
        identity: &ConnectionIdentity,
        w: &Watchdog,
        next: &mut schedule::Next,
    ) -> Result<Vec<Target>> {
        let principal = self.source.principal(identity)?;
        let instance = &self.source.instance;
        // Parallel owners share the write gate. Discovery only reads pinned state.
        let writer = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        let owner = candidates::Owner {
            principal,
            node: &instance.node.0,
            instance: &instance.instance_id,
            generation: &self.authority.generation,
        };
        let scope = json!(["stall", principal, instance.instance_id]).to_string();
        let rows = candidates::due(writer.connection(), &owner, &scope, Utc::now().timestamp())
            .map_err(|_| "store_unavailable")?;
        let mut queues = [Vec::new(), Vec::new()];
        for (id, pending) in rows {
            queues[usize::from(!pending)].push(id);
        }
        w.idle_stall
            .filter(&mut queues[1], Utc::now().timestamp() as u64);
        let mut cursors = w.cursors.lock().map_err(|_| "scope_unavailable")?;
        let mut targets = Vec::new();
        for (queue, cursor) in queues.into_iter().zip(cursors.iter_mut()) {
            let count = queue.len();
            let selected = batch(queue, cursor);
            if count > selected.len() {
                next.retry();
            }
            if let Some(last) = selected.last() {
                cursor.clone_from(last);
            }
            targets.extend(selected.into_iter().map(|session_ref| Target {
                session_ref,
                interval_secs: None,
                cooldown_secs: None,
            }));
        }
        Ok(targets)
    }
    async fn check_stall(
        &self,
        id: &ConnectionIdentity,
        w: &Watchdog,
        target: &Target,
        log: &mut tick::TickLog,
        next: &mut schedule::Next,
    ) -> Result<()> {
        let principal = self.source.principal(id)?;
        let session = SessionRef(target.session_ref.clone());
        let interval = target.interval_secs.unwrap_or(1800).max(1);
        let cooldown = target.cooldown_secs.unwrap_or(interval).max(1);
        let now = Utc::now().timestamp() as u64;
        let scope = json!(["stall", principal, self.source.instance.instance_id]).to_string();
        let lock = format!(
            "wait-rule:{}",
            hex(&Sha256::digest(json!(["stall", session.0]).to_string()))
        );
        let Some(_lock) = wake_lock(&self.authority, &lock)? else {
            next.retry();
            return Ok(());
        };
        let (mut s, revision): (State, u64) = {
            let writer = self
                .authority
                .read_snapshot()
                .map_err(|_| "scope_unavailable")?;
            match writer
                .get_setting_versioned(&scope, &session.0)
                .map_err(|_| "store_unavailable")?
            {
                Some((revision, raw)) => (
                    serde_json::from_str(&raw).map_err(|_| "invalid_stall_state")?,
                    revision,
                ),
                None => (State::default(), 0),
            }
        };
        let order = s.auto.order;
        if decisions::before_due(now, s.due)
            || decisions::idle_wait_blocks(
                s.pending.is_some(),
                w.idle_stall.waiting(&session.0, now),
            )
        {
            return Ok(());
        }
        let proof = match self.source.capture_watch(id, &session) {
            Err("human_stop_active") => return Ok(()),
            result => result?,
        };
        let address = proof.owner.address();
        let generation = json!([
            proof.authority_generation,
            proof.scope_generation,
            proof.stop_epochs,
            address.native_session_id
        ])
        .to_string();
        let human = Scope {
            principal: principal.into(),
            generation: proof.scope_generation.clone(),
            instance: address.instance.instance_id.clone(),
            session_ref: session.0.clone(),
            native_session_id: address.native_session_id.clone(),
        };
        let questions = Store::open(&self.authority.db.with_extension("human-requests.sqlite"))?;
        let previous = s.clone();
        let save = |writer: &Writer, s: &State| {
            if idle::passive_stall(&previous, s) {
                w.idle_stall.defer(&session.0, s.due);
                return Ok(());
            }
            auto_continue::save(writer, &scope, &session.0, s, now)
        };
        let rules = crate::domain::continue_rules::rules(
            crate::adapters::ahap_dispatch::manifest::caps(self.source.harness())
                .one_continue_in_a_row,
            w.auto.max,
            true,
        );
        let turn = Turn {
            scope: scope.clone(),
            session: session.0.clone(),
            revision,
            now,
            interval,
            max: rules.max,
            unmarked: rules.continue_unmarked,
            stalls: rules.max_stalled,
        };
        let enabled;
        let mut again = None;
        let input_order;
        let input = {
            let ((_gate, writer), _) = w
                .gate_busy
                .gated(|wait| self.authority.lock_bounded(wait))?;
            self.source.validate_locked(&proof, &writer)?;
            enabled = w.enabled(
                self.source.harness(),
                writer.connection(),
                &session.0,
                &continues::held_candidates(&session.0, Some(address.native_session_id.as_str())),
            )?;
            if questions.has_outstanding(&human)?
                || !Self::blocking_rules_locked(
                    &writer,
                    principal,
                    &session.0,
                    &self.source.instance,
                )?
                .is_empty()
            {
                s.interrupted_sample = true;
                s.due = now.saturating_add(delay(enabled, false, interval));
                return save(&writer, &s);
            }
            let Some(input) =
                latest_input(writer.connection(), &session.0).map_err(|_| "store_unavailable")?
            else {
                return Ok(());
            };
            if input.2 != principal {
                return Ok(());
            }
            input_order = writer
                .connection()
                .query_row(
                    "SELECT rowid FROM intents WHERE intent_id=?1",
                    [&input.0],
                    |r| r.get(0),
                )
                .map_err(|_| "store_unavailable")?;
            if let Some(key) = s.pending.as_deref()
                && questions.resumed_for_key(&human, key)?
            {
                s = State::default();
            } else if let Some(key) = s.pending.as_deref()
                && key.starts_with(auto_continue::KEY)
            {
                let pending = key.to_string();
                match auto_continue::reconcile(&turn, &writer, principal, &address, &input, &mut s)?
                {
                    auto_continue::Reconciled::Proceed => {}
                    // A retry is a new send, so a mode switched off holds it.
                    // A retry is a new send: a mode switched off holds it without counting a failure.
                    auto_continue::Reconciled::Redeliver if enabled => again = Some(pending),
                    auto_continue::Reconciled::Redeliver => {
                        s.due = now.saturating_add(interval);
                        return save(&writer, &s);
                    }
                    auto_continue::Reconciled::Stop => return Ok(()),
                }
            } else if let Some(key) = s.pending.as_deref() {
                use pending::Outcome::*;
                let displaced = input.0 != s.input && input.1 != key;
                let outcome =
                    pending::inspect(&writer, &human, &address, key, s.generation != generation)?;
                match pending::superseded(outcome, displaced) {
                    Ask(_) if s.generation == generation => {
                        question::ask(
                            &questions,
                            &human,
                            key,
                            "Не удалось подтвердить остановку или продолжение ChatGPT. Проверьте чат перед повтором. Как продолжить работу?",
                        )?;
                        s.escalated = true;
                        s.due = now.saturating_add(interval);
                        return save(&writer, &s);
                    }
                    HeldByManual | Rejected | Ask(_) => {
                        if !s.escalated {
                            warn("stall_delivery_unconfirmed");
                        }
                        s.escalated = true;
                        s.due = now.saturating_add(interval);
                        return save(&writer, &s);
                    }
                    Count => {
                        s.attempts = s.attempts.saturating_add(1);
                        s.pending = None;
                        s.input = input.0.clone();
                    }
                    Unclaimed => s.pending = None,
                    Resume => {}
                }
            }
            input
        };
        let generation_changed = s.generation != generation;
        let input_changed = s.input != input.0;
        let pending_matches = s.pending.as_ref() == Some(&input.1);
        if decisions::reset_identity(generation_changed, input_changed, pending_matches) {
            // A restart preserves blind-continuation spacing; a new input starts afresh.
            s = decisions::reset_state(&s, generation_changed);
        }
        s.auto = auto_continue::observe_order(s.auto, order, input_order, w.initial_order);
        s.generation = generation;
        s.input = input.0.clone();
        let delivery = auto_continue::Delivery {
            id,
            watchdog: w,
            target,
            proof: &proof,
            human: &human,
            principal,
            session: &session,
            input_key: &input.1,
            now,
        };
        let idle_only =
            crate::adapters::ahap_dispatch::manifest::caps(self.source.harness()).idle_continuation;
        if idle_only && !enabled {
            return Ok(());
        }
        if questions.has_outstanding(&human)? {
            return Ok(());
        } // an open question holds the session: no chat read for it
        let control = w.control.clone();
        let observation =
            tokio::task::spawn_blocking(move || sample::observe(control.as_ref(), &address))
                .await
                .map_err(|_| "observation_failed")?;
        let mut history: Option<Option<Value>> = None;
        let key = loop {
            let backup = s.clone();
            let pass: std::result::Result<String, (SessionAddress, String)> = 'decided: {
                let ((_gate, writer), busy) = w
                    .gate_busy
                    .gated(|wait| self.authority.lock_bounded(wait))?;
                let held = match self.source.validate_locked(&proof, &writer) {
                    Ok(()) => false,
                    Err("human_stop_active") => true,
                    Err(code) => return Err(code),
                };
                let sample = Sample {
                    harness: self.source.harness(),
                    status: observation.as_ref().and_then(|v| v["status"].as_str()),
                    held,
                    question: questions.has_outstanding(&human)?,
                    pending: s.pending.is_some(),
                    continuation: enabled,
                };
                if latest_input(writer.connection(), &session.0)
                    .map_err(|_| "store_unavailable")?
                    .as_ref()
                    != Some(&input)
                    || !Self::blocking_rules_locked(
                        &writer,
                        principal,
                        &session.0,
                        &self.source.instance,
                    )?
                    .is_empty()
                {
                    return Ok(());
                }
                let observed_address = proof.owner.address();
                let expected = anchor::expected(
                    &writer,
                    w,
                    principal,
                    &session.0,
                    &input,
                    &s.input,
                    &observed_address,
                    observation.as_ref(),
                );
                let selection = decisions::select_observation(
                    matches!(w.targets, Targets::Auto),
                    sample,
                    now,
                    interval,
                );
                match selection {
                    Selection::Skip => {
                        s.due = park::park_until(
                            now,
                            park::last_sent_age(writer.connection(), &session.0, now),
                        );
                        return save(&writer, &s);
                    }
                    Selection::Defer(due) => {
                        if idle_only && observation.is_none() && !s.interrupted_sample {
                            crate::application::log_queue::line(format!(
                                "stall watchdog: no verified terminal answer; retrying observation"
                            ));
                        }
                        s.interrupted_sample = true;
                        s.due = due;
                        return save(&writer, &s);
                    }
                    Selection::Inspect | Selection::Track(_) => {}
                }
                let reason = sample::classify(observation.as_ref(), expected.as_deref());
                if reason != sample::Reason::Bound && !idle_only {
                    let recorded = sample::unbound(&mut s, observation.as_ref(), now);
                    crate::application::log_queue::line(format!(
                        "{}",
                        sample::diagnostic(&session.0, reason, recorded)
                    ));
                }
                let observed = crate::domain::unobserved::observed(
                    observation.as_ref().and_then(|v| v["status"].as_str()),
                );
                if idle_only && reason != sample::Reason::Bound && s.failures == 0 {
                    crate::application::log_queue::line(format!(
                        "stall watchdog: latest input receipt not confirmed; retrying observation"
                    ));
                }
                let fallback = decisions::sample_value(
                    observation.clone(),
                    reason == sample::Reason::Bound,
                    s.failures,
                    expected.as_deref(),
                    history.as_ref(),
                );
                s.failures = fallback.failures;
                let value = match fallback.choice {
                    decisions::SampleChoice::Use(value) => Some(value),
                    decisions::SampleChoice::NeedHistory(expected) => {
                        break 'decided Err((observed_address.clone(), expected));
                    }
                    decisions::SampleChoice::Unavailable => None,
                };
                let Some(value) = value else {
                    let stale =
                        park::stale(park::last_sent_age(writer.connection(), &session.0, now));
                    match fail_open::step(
                        &turn,
                        &writer,
                        &mut s,
                        &input.0,
                        observed,
                        enabled && !stale,
                        busy,
                    )? {
                        fail_open::Step::Deliver(key) => break 'decided Ok(key),
                        fail_open::Step::Saved => return Ok(()),
                        fail_open::Step::Retry => {}
                    }
                    let (due, hint) =
                        sample::skip_due(&s, reason, observation.as_ref(), enabled, now, interval);
                    if let Some(ms) = hint {
                        crate::application::log_queue::line(sample::rate_limit_note(
                            &session.0,
                            ms,
                            due.saturating_sub(now),
                        ));
                    }
                    s.due = decisions::unavailable_due(due, stale, now);
                    s.interrupted_sample = true;
                    return save(&writer, &s);
                };
                s.unbound = None;
                s.failures = 0;
                s.auto.blind_since = 0;
                if value["status"] == "running" {
                    s.auto.fresh = true;
                    if let Some(due) = decisions::track_due(value["status"] == "running", selection)
                    {
                        s.due = due;
                        return save(&writer, &s);
                    }
                }
                let retry =
                    match decisions::retry_pending(again.is_some(), value["status"] == "idle") {
                        decisions::RetryDecision::WaitForIdle => {
                            s.due = decisions::retry_wait_due(now);
                            return save(&writer, &s);
                        }
                        decisions::RetryDecision::RetryNow => {
                            match auto_continue::retry(&turn, &writer, &mut s)? {
                                Some(key) => Some(key),
                                None => return Ok(()),
                            }
                        }
                        decisions::RetryDecision::None => None,
                    };
                // A finished turn that did not report completion continues at once.
                let continuation = if decisions::admit_continuation(
                    retry.is_some(),
                    value["status"] == "idle",
                    enabled,
                    s.pending.is_some(),
                ) {
                    let decision = auto_continue::admit(
                        &turn,
                        &writer,
                        &mut s,
                        &input.0,
                        value["assistant"].as_str().unwrap_or_default(),
                        held,
                        idle_only,
                    );
                    save(&writer, &s)?;
                    match decision {
                        Some(key) => Some(key),
                        None => return Ok(()),
                    }
                } else {
                    None
                };
                let text = decisions::progress_text(
                    value["status"] == "running",
                    value["assistant"].as_str(),
                );
                Ok(if let Some(key) = retry.or(continuation) {
                    key
                } else if decisions::resume_only(idle_only) {
                    return Ok(());
                } else if let Some(key) = decisions::ack_candidate(
                    value["status"] == "idle",
                    s.pending.as_deref(),
                    &input.1,
                ) && decisions::resume_ack(
                    Some(key),
                    undelivered_ack(&writer, principal, &session.0, key)?,
                ) {
                    s.due = decisions::resume_due(now, enabled, interval);
                    save(&writer, &s)?;
                    key.to_owned()
                } else {
                    let (mut next, action) = advance(s, now, text, interval, cooldown);
                    log.record(&target.session_ref, &action);
                    next.due = decisions::action_due(
                        now,
                        enabled,
                        value["status"] == "running",
                        &action,
                        interval,
                    );
                    let key = next.pending.clone().unwrap_or_else(|| {
                        format!(
                            "stall-continue:{}",
                            hex(&Sha256::digest(
                                json!([scope, session.0, input.0, revision]).to_string()
                            ))
                        )
                    });
                    match decisions::action_disposition(action) {
                        decisions::ActionDisposition::Escalate => {
                            question::ask(
                                &questions,
                                &human,
                                &format!("stall-limit:{}", input.0),
                                "ChatGPT не продвинулся после трёх попыток продолжения. Как продолжить работу?",
                            )?;
                            return save(&writer, &next);
                        }
                        decisions::ActionDisposition::Deliver => {
                            next.pending = Some(key.clone());
                            save(&writer, &next)?;
                            key
                        }
                        decisions::ActionDisposition::Save => return save(&writer, &next),
                    }
                })
            };
            match pass {
                Ok(key) => break key,
                Err((address, expected)) => {
                    s = backup;
                    let reader = self.source.reader.clone();
                    history = Some(
                        tokio::task::spawn_blocking(move || {
                            auto_continue::settled_from_history(
                                reader.as_ref(),
                                &address,
                                &expected,
                            )
                        })
                        .await
                        .map_err(|_| "observation_failed")?,
                    );
                }
            }
        };
        self.deliver_continuation(delivery, &key, questions).await
    }
}
