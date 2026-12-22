use super::*;
mod advance;
mod anchor;
mod settle;
mod sample;
mod refusal;
mod parent;
mod auto_continue;
mod fail_open;
mod pending;
mod store;
use store::{rejected, undelivered_ack};
use crate::application::{
    human_request::{Scope, Store, escalation::warn},
    reconcile::{ReceiptBinding, StoredReceipt, load_native_receipt},
    scoped_stop::{
        InterruptDisposition,
        mcp_stop::{BrowserInputInterrupt, latest_input},
    },
};
use crate::domain::auto_continue::{delay, retry_due};
use crate::domain::stall_watchdog::{Action, Config, History, Snapshot, Status, Strategy, decide};

mod handoff;
mod idle;
mod targets;
mod tick;
mod unknown_sends;
use advance::advance;
use auto_continue::Turn;
use targets::{Sample, Selection, Target, Targets, batch, parse_targets, select};
pub(super) struct Watchdog {
    initial_order: Option<i64>,
    control: Arc<dyn BrowserInputInterrupt>,
    targets: Targets,
    cursors: std::sync::Mutex<[String; 2]>,
    handoff: std::sync::Mutex<String>,
    idle_stall: idle::Schedule,
    idle_handoff: idle::Schedule,
    empty_ticks: std::sync::atomic::AtomicUsize, gate_busy: tick::GateBusy,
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
}

impl AutomationTick for WaitAutomationApplication {
    fn tick<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(self.tick_with_watchdog(identity))
    }
}

impl WaitAutomationApplication {
    pub fn with_owner_watchdog(self, control: Arc<dyn BrowserInputInterrupt>) -> Self {
        let targets = std::env::var("AGENT_HERDER_STALL_WATCHDOG").ok();
        let prefix = format!("AGENT_HERDER_{}_AUTO_CONTINUE", self.source.harness().to_ascii_uppercase());
        self.with_stall_watchdog(control, targets.as_deref()).with_auto_continue(
            std::env::var(&prefix).ok().as_deref(),
            std::env::var(format!("{prefix}_LIMIT")).ok().as_deref(),
        )
    }
    pub fn with_stall_watchdog(
        mut self,
        control: Arc<dyn BrowserInputInterrupt>,
        raw: Option<&str>,
    ) -> Self {
        // A GenUI handoff is watched even when the stall watchdog itself is off.
        if crate::adapters::ahap_dispatch::manifest::caps(self.source.harness()).gen_ui_handoff {
            self.watchdog = Some(Watchdog {
                initial_order: None,
                control: control.clone(),
                targets: Targets::Explicit(Vec::new()),
                cursors: Default::default(),
                handoff: Default::default(),
                idle_stall: Default::default(),
                idle_handoff: Default::default(),
                empty_ticks: Default::default(), gate_busy: Default::default(),
                failures: Default::default(),
                auto: Default::default(),
            });
        }
        let caps = crate::adapters::ahap_dispatch::manifest::caps(self.source.harness());
        if (caps.single_turn || caps.idle_continuation)
            && let Some(raw) = raw
        {
            if !control.watchdog_supported() {
                crate::application::log_queue::line(format!(
                    "stall watchdog disabled: transport lacks required observation or delivery support"
                ));
                return self;
            }
            let Some(targets) = parse_targets(raw) else {
                crate::application::log_queue::line(format!("Invalid AGENT_HERDER_STALL_WATCHDOG targets"));
                return self;
            };
            // Fast turns can finish between ticks. Never wake old resting inputs on startup.
            let initial_order = if crate::domain::auto_continue::tracks_boundary(caps.single_turn, caps.idle_continuation) {
                self.authority.read_snapshot().ok().and_then(|writer| writer.connection()
                    .query_row("SELECT coalesce(max(rowid),0) FROM intents", [], |r| r.get(0)).ok())
            } else { None };
            if crate::domain::auto_continue::tracks_boundary(caps.single_turn, caps.idle_continuation) && initial_order.is_none() {
                crate::application::log_queue::line(format!("stall watchdog: initial input order unavailable; watching observed turns only"));
            }
            self.watchdog = Some(Watchdog {
                initial_order,
                control,
                targets,
                cursors: Default::default(),
                handoff: Default::default(),
                idle_stall: Default::default(),
                idle_handoff: Default::default(),
                empty_ticks: Default::default(), gate_busy: Default::default(),
                failures: Default::default(),
                auto: Default::default(),
            });
        }
        self
    }
    /// Follows `with_stall_watchdog`, which owns the configuration.
    pub fn with_auto_continue(mut self, mode: Option<&str>, max: Option<&str>) -> Self {
        if let Some(watchdog) = self.watchdog.as_mut() {
            watchdog.auto = auto_continue::Config {
                mode: crate::domain::auto_continue::Mode::parse(mode),
                max: crate::domain::auto_continue::parse_max(max),
            };
        }
        self
    }
    /// Whether the stall watchdog continues finished turns of this session on
    /// its own. The callback scan keeps such interim turns quiet: the parent
    /// hears one readiness callback per run instead of one per turn.
    pub fn auto_continues_session(
        &self,
        harness: &str,
        db: &std::path::Path,
        session: &str,
    ) -> bool {
        let Some(watchdog) = &self.watchdog else {
            return false;
        };
        let caps = crate::adapters::ahap_dispatch::manifest::caps(harness);
        if !(caps.single_turn || caps.idle_continuation)
            || !watchdog.targets.covers(session)
        {
            return false;
        }
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()
            .and_then(|connection| watchdog.enabled(harness, &connection, session).ok())
            .unwrap_or(false)
    }
    // Same registered corpus as session_list. Browser listSessions is capped and
    // reports unknown for bound drafts; get activity from the mounted cache below.
    fn registered_candidates(
        &self,
        identity: &ConnectionIdentity,
        w: &Watchdog,
    ) -> Result<Vec<Target>> {
        let principal = self.source.principal(identity)?;
        let instance = &self.source.instance;
        // Parallel owners share the write gate. Discovery only reads pinned state.
        let writer = self
            .authority
            .read_snapshot()
            .map_err(|_| "scope_unavailable")?;
        let mut stmt = writer
            .connection()
            .prepare(
                "SELECT b.session_ref, json_extract(s.value_json,'$.pending') IS NOT NULL
             FROM session_bindings b
             JOIN lineage l USING(session_ref) JOIN humanstop_sessions h USING(session_ref)
             LEFT JOIN settings s ON s.scope=?5 AND s.setting_key=b.session_ref
             WHERE l.creator_ref=?1 AND b.node_ref=?2 AND b.instance_id=?3
               AND h.authority_generation=?4
               AND b.session_ref IN (SELECT target FROM intents WHERE principal=?1
                   AND state IN ('dispatching','admitted','confirmed','unknown'))
               AND COALESCE(json_extract(s.value_json,'$.due'),0)<=?6
             ORDER BY b.session_ref",
            )
            .map_err(|_| "store_unavailable")?;
        let rows = stmt
            .query_map(
                rusqlite::params![
                    principal,
                    instance.node.0,
                    instance.instance_id,
                    self.authority.generation,
                    json!(["stall", principal, instance.instance_id]).to_string(),
                    Utc::now().timestamp()
                ],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )
            .map_err(|_| "store_unavailable")?;
        let mut queues = [Vec::new(), Vec::new()];
        for row in rows {
            let (id, pending) = row.map_err(|_| "store_unavailable")?;
            queues[usize::from(!pending)].push(id);
        }
        w.idle_stall.filter(&mut queues[1], Utc::now().timestamp() as u64);
        let mut cursors = w.cursors.lock().map_err(|_| "scope_unavailable")?;
        let mut targets = Vec::new();
        for (queue, cursor) in queues.into_iter().zip(cursors.iter_mut()) {
            let selected = batch(queue, cursor);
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
        // A row saved while the session was blocked names no input yet.
        let order = s.auto.order;
        if now < s.due || (s.pending.is_none() && w.idle_stall.waiting(&session.0, now)) {
            return Ok(());
        }
        let proof = match self
            .source
            .capture_watch(id, &session)
        {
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
        let turn = Turn {
            scope: scope.clone(),
            session: session.0.clone(),
            revision,
            now,
            interval,
            max: w.auto.max,
        };
        let enabled;
        let mut again = None;
        let input_order;
        let input = {
            let ((_gate, writer), _) = w.gate_busy.gated(|wait| self.authority.lock_bounded(wait))?;
            self.source.validate_locked(&proof, &writer)?;
            enabled = w.enabled(self.source.harness(), writer.connection(), &session.0)?;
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
                    Rejected | Ask(_) => {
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
        if s.generation != generation
            || (s.input != input.0 && s.pending.as_ref() != Some(&input.1))
        {
            s = State::default();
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
        let idle_only = crate::adapters::ahap_dispatch::manifest::caps(self.source.harness()).idle_continuation;
        if idle_only && !enabled { return Ok(()); }
        let control = w.control.clone();
        let observation = tokio::task::spawn_blocking(move || control.watchdog_observe(&address))
            .await
            .map_err(|_| "observation_failed")?;
        // Native history can take tens of seconds to read, so it is never read while the
        // write gate is held: the first pass asks for it, releases the gate, and the
        // second pass decides with the answer.
        let mut history: Option<Option<Value>> = None;
        let key = loop {
        let backup = s.clone();
        let pass: std::result::Result<String, (SessionAddress, String)> = 'decided: {
            let ((_gate, writer), busy) = w.gate_busy.gated(|wait| self.authority.lock_bounded(wait))?;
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
            let selection = select(matches!(w.targets, Targets::Auto), sample, now, interval);
            match selection {
                Selection::Skip => return Ok(()),
                Selection::Defer(due) => {
                    if idle_only && observation.is_none() && !s.interrupted_sample {
                        crate::application::log_queue::line(format!("stall watchdog: no verified terminal answer; retrying observation"));
                    }
                    s.interrupted_sample = true;
                    s.due = due;
                    return save(&writer, &s);
                }
                Selection::Inspect | Selection::Track(_) => {}
            }
            let observed_address = proof.owner.address();
            let expected = anchor::expected(&writer, w, principal, &session.0, &input, &s.input, &observed_address, observation.as_ref());
            let reason = sample::classify(observation.as_ref(), expected.as_deref());
            if reason != sample::Reason::Bound && !idle_only {
                let recorded = sample::unbound(&mut s, observation.as_ref(), now);
                crate::application::log_queue::line(format!("{}", sample::diagnostic(&session.0, reason, recorded)));
            }
            let observed = crate::domain::unobserved::observed(
                observation.as_ref().and_then(|v| v["status"].as_str()),
            );
            let mut need_history = None;
            let value = observation.clone().filter(|_| reason == sample::Reason::Bound).or_else(|| {
                if idle_only && s.failures == 0 {
                    crate::application::log_queue::line(format!("stall watchdog: latest input receipt not confirmed; retrying observation"));
                }
                s.failures = (s.failures + 1).min(10);
                if s.failures < 3 { return None; }
                let expected = expected.as_deref()?;
                match &history {
                    Some(answer) => answer.clone(),
                    None => {
                        need_history = Some(expected.to_owned());
                        None
                    }
                }
            });
            if let Some(expected) = need_history {
                break 'decided Err((observed_address.clone(), expected));
            }
            let Some(value) = value else {
                match fail_open::step(&turn, &writer, &mut s, &input.0, observed, enabled, busy)? {
                    fail_open::Step::Deliver(key) => break 'decided Ok(key),
                    fail_open::Step::Saved => return Ok(()),
                    fail_open::Step::Retry => {}
                }
                s.due = sample::skip_until(&s, &session.0, reason, observation.as_ref(), enabled, now, interval);
                s.interrupted_sample = true;
                return save(&writer, &s);
            };
            s.unbound = None;
            s.failures = 0; s.auto.blind_since = 0;
            if value["status"] == "running" {
                s.auto.fresh = true;
                if let Selection::Track(due) = selection {
                    s.due = due;
                    return save(&writer, &s);
                }
            }
            // A finished turn that did not report completion continues at once.
            // A retry goes only to the finished turn it was decided for, never to a newer one.
            let retry = if again.is_some() {
                if value["status"] != "idle" {
                    s.due = now.saturating_add(crate::domain::auto_continue::POLL);
                    return save(&writer, &s);
                }
                match auto_continue::retry(&turn, &writer, &mut s)? {
                    Some(key) => Some(key),
                    None => return Ok(()),
                }
            } else {
                None
            };
            // A finished turn that did not report completion continues at once.
            let continuation =
                if retry.is_none() && value["status"] == "idle" && enabled && s.pending.is_none() {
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
            let text = if value["status"] == "running" {
                value["assistant"].as_str()
            } else {
                None
            };
            // A crash after the interrupt ACK may leave an idle page and no delivery intent.
            // Resume only that exact handoff; never infer an ACK from idle alone.
            Ok(if let Some(key) = retry.or(continuation) {
                key
            } else if idle_only {
                return Ok(());
            } else if value["status"] == "idle"
                && let Some(key) = s.pending.as_ref()
                && input.1 != *key
                && undelivered_ack(&writer, principal, &session.0, key)?
            {
                s.due = now.saturating_add(delay(enabled, true, interval));
                save(&writer, &s)?;
                key.clone()
            } else {
                let (mut next, action) = advance(s, now, text, interval, cooldown);
                log.record(&target.session_ref, &action);
                // A session that continues on its own is watched closely until it settles.
                next.due = now.saturating_add(delay(
                    enabled,
                    value["status"] == "running" || action == Action::StopAndContinue,
                    interval,
                ));
                let key = next.pending.clone().unwrap_or_else(|| {
                    format!(
                        "stall-continue:{}",
                        hex(&Sha256::digest(
                            json!([scope, session.0, input.0, revision]).to_string()
                        ))
                    )
                });
                match action {
                    Action::Escalate => {
                        warn("stall_restart_limit");
                        return save(&writer, &next);
                    }
                    Action::StopAndContinue => {
                        next.pending = Some(key.clone());
                        save(&writer, &next)?;
                        key
                    }
                    _ => return save(&writer, &next),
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
                        auto_continue::settled_from_history(reader.as_ref(), &address, &expected)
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
