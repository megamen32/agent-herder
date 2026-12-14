use super::*;
use crate::application::{
    human_request::{Question, Scope, Store},
    reconcile::{ReceiptBinding, StoredReceipt, load_native_receipt},
    scoped_stop::{
        InterruptDisposition,
        mcp_stop::{BrowserInputInterrupt, latest_input},
    },
};
use crate::domain::stall_watchdog::{Action, Config, History, Snapshot, Status, Strategy, decide};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    session_ref: String,
    interval_secs: Option<u64>,
    cooldown_secs: Option<u64>,
}
pub(super) struct Watchdog {
    control: Arc<dyn BrowserInputInterrupt>,
    targets: Vec<Target>,
}

#[derive(Default, Serialize, Deserialize)]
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
}
fn ask(questions: &Store, human: &Scope, key: &str, question: &str) -> Result<()> {
    let record = questions.create(
        human,
        key,
        &Question {
            kind: Default::default(),
            incident_ref: None,
            question: question.into(),
        },
    )?;
    eprintln!(
        "ChatGPT stall watchdog: human_request_get session_ref={} request_id={}",
        human.session_ref, record.request_id
    );
    Ok(())
}

fn rejected(writer: &Writer, principal: &str, session: &str, key: &str) -> Result<bool> {
    writer.connection().query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3 AND state='rejected')",rusqlite::params![principal,session,key],|r|r.get(0)).map_err(|_|"store_unavailable")
}
fn undelivered_ack(writer: &Writer, principal: &str, session: &str, key: &str) -> Result<bool> {
    let c = writer.connection();
    let attempted:bool=c.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3)",
        rusqlite::params![principal,session,key],|r|r.get(0)
    ).map_err(|_|"store_unavailable")?;
    if attempted {
        return Ok(false);
    }
    crate::application::scoped_stop::mcp_stop::stall::cancelled(c, principal, session, key)
        .map(|blocked| !blocked)
        .map_err(|_| "store_unavailable")
}

fn runtime(action: Action) -> Action {
    match action {
        Action::StartFreshChat => Action::Escalate,
        other => other,
    }
}
fn advance(
    mut s: State,
    now: u64,
    text: Option<&str>,
    interval: u64,
    cooldown: u64,
) -> (State, Action) {
    let hash = text.map(|t| hex(&Sha256::digest(t.as_bytes())));
    let snapshot = |message, at| Snapshot {
        message,
        at,
        status: Status::Working,
        human_question: false,
        human_stop: false,
    };
    let action = runtime(decide(
        s.hash
            .as_deref()
            .filter(|_| !s.interrupted_sample)
            .map(|h| snapshot(Some(h), s.at)),
        snapshot(hash.as_deref(), now),
        now,
        Config {
            interval,
            cooldown,
            max_attempts: 3,
            strategy: Strategy::Continue,
        },
        History {
            attempts: s.attempts,
            last_restart: s.last_restart,
            escalated: s.escalated,
        },
    ));
    s.interrupted_sample = false;
    if s.hash != hash && hash.is_some() {
        s.attempts = 0;
        s.escalated = false;
    }
    if action == Action::StopAndContinue {
        s.last_restart = Some(now);
    }
    if action == Action::Escalate {
        s.escalated = true;
    }
    if hash.is_none() {
        s.interrupted_sample = true;
    }
    if action != Action::Noop {
        s.at = now;
        s.hash = hash;
    }
    s.failures = 0;
    s.due = now.saturating_add(interval);
    (s, action)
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
    pub fn with_stall_watchdog(
        mut self,
        control: Arc<dyn BrowserInputInterrupt>,
        raw: Option<&str>,
    ) -> Self {
        if self.source.harness() == "chatgpt"
            && let Some(raw) = raw
        {
            if !control.watchdog_supported() {
                eprintln!(
                    "ChatGPT stall watchdog disabled: transport needs watchdogObserve and cancelTurn"
                );
                return self;
            }
            let Ok(targets) = serde_json::from_str::<Vec<Target>>(raw) else {
                eprintln!("Invalid AGENT_HERDER_STALL_WATCHDOG targets");
                return self;
            };
            self.watchdog = Some(Watchdog { control, targets });
        }
        self
    }
    pub(super) async fn tick_with_watchdog(&self, identity: &ConnectionIdentity) {
        self.reconcile_registered(identity).await;
        if let Some(w) = &self.watchdog {
            for target in &w.targets {
                if let Err(code) = self.check_stall(identity, w, target).await {
                    eprintln!("stall watchdog: {code}");
                }
            }
        }
    }
    async fn check_stall(
        &self,
        id: &ConnectionIdentity,
        w: &Watchdog,
        target: &Target,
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
        let mut s: State = {
            let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
            match writer
                .get_setting(&scope, &session.0)
                .map_err(|_| "store_unavailable")?
            {
                Some(raw) => serde_json::from_str(&raw).map_err(|_| "invalid_stall_state")?,
                None => State::default(),
            }
        };
        if now < s.due {
            return Ok(());
        }
        let proof = self.source.capture(id, &session, true)?;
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
        let save = |writer: &Writer, s: &State| -> Result<()> {
            let raw = serde_json::to_string(s).map_err(|_| "invalid_stall_state")?;
            writer
                .connection()
                .execute(
                    "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
                 VALUES(?1,?2,?3,1,?4) ON CONFLICT(scope,setting_key) DO UPDATE SET
                 value_json=excluded.value_json,revision=revision+1,updated_at=excluded.updated_at",
                    rusqlite::params![scope, session.0, raw, now.to_string()],
                )
                .map_err(|_| "store_unavailable")?;
            Ok(())
        };
        let input = {
            let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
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
                s.due = now.saturating_add(interval);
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
            input
        };
        if s.generation != generation
            || (s.input != input.0 && s.pending.as_ref() != Some(&input.1))
        {
            s = State::default();
        } else if s.input != input.0 && s.pending.as_ref() == Some(&input.1) {
            s.attempts = s.attempts.saturating_add(1);
            s.pending = None;
        }
        s.generation = generation;
        s.input = input.0.clone();
        let control = w.control.clone();
        let observation = tokio::task::spawn_blocking(move || control.watchdog_observe(&address))
            .await
            .map_err(|_| "observation_failed")?;
        let key = {
            let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
            self.source.validate_locked(&proof, &writer)?;
            if latest_input(writer.connection(), &session.0)
                .map_err(|_| "store_unavailable")?
                .as_ref()
                != Some(&input)
                || questions.has_outstanding(&human)?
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
            if let Some(pending) = s.pending.as_deref() {
                let outcome:Option<String>=writer.connection().query_row(
                    "SELECT json_extract(value_json,'$.state') FROM settings WHERE scope='stall:interrupt'
                     AND setting_key=?1 AND json_extract(value_json,'$.intent')=?2",
                    rusqlite::params![pending,input.0],|r|r.get(0)).optional().map_err(|_|"store_unavailable")?;
                match outcome.as_deref() {
                    Some("not_sent") => {
                        s.attempts = s.attempts.saturating_add(1);
                        s.pending = None;
                    }
                    Some("dispatching" | "unknown") => {
                        if !s.escalated {
                            ask(
                                &questions,
                                &human,
                                pending,
                                "Не удалось подтвердить остановку ChatGPT. Как продолжить работу?",
                            )?;
                        }
                        s.escalated = true;
                        s.due = now.saturating_add(interval);
                        return save(&writer, &s);
                    }
                    _ => {}
                }
            }
            if let Some(pending) = s.pending.as_deref()
                && rejected(&writer, principal, &session.0, pending)?
            {
                if !s.escalated {
                    ask(
                        &questions,
                        &human,
                        pending,
                        "ChatGPT остановлен, но продолжение отклонено. Как продолжить работу?",
                    )?;
                }
                s.escalated = true;
                s.due = now.saturating_add(interval);
                return save(&writer, &s);
            }
            let observed_address = proof.owner.address();
            let binding = ReceiptBinding {
                intent_id: &input.0,
                principal,
                target_ref: &session.0,
                request_key: &input.1,
                address: &observed_address,
            };
            let stored = load_native_receipt(writer.connection(), &binding)
                .map_err(|_| "store_unavailable")?;
            let expected = match stored {
                StoredReceipt::Found(r) => w.control.input_message_id(&r.native_id),
                _ => None,
            };
            let Some(value) = observation.filter(|v| {
                expected.is_some()
                    && v["input"].as_str() == expected.as_deref()
                    && matches!(v["status"].as_str(), Some("running" | "idle"))
            }) else {
                s.failures = (s.failures + 1).min(10);
                s.due = now.saturating_add(interval.saturating_mul(1 << s.failures));
                s.interrupted_sample = true;
                return save(&writer, &s);
            };
            let text = if value["status"] == "running" {
                value["assistant"].as_str()
            } else {
                None
            };
            // A crash after the interrupt ACK may leave an idle page and no delivery intent.
            // Resume only that exact handoff; never infer an ACK from idle alone.
            if value["status"] == "idle"
                && let Some(key) = s.pending.as_ref()
                && input.1 != *key
                && undelivered_ack(&writer, principal, &session.0, key)?
            {
                s.due = now.saturating_add(interval);
                save(&writer, &s)?;
                key.clone()
            } else {
                let (mut next, action) = advance(s, now, text, interval, cooldown);
                let key = format!(
                    "stall-continue:{}",
                    hex(&Sha256::digest(
                        json!([scope, session.0, input.0, next.attempts]).to_string()
                    ))
                );
                match action {
                    Action::Escalate => {
                        ask(
                            &questions,
                            &human,
                            &key,
                            "ChatGPT не продвигается после трёх попыток продолжения. Как поступить?",
                        )?;
                        return save(&writer, &next);
                    }
                    Action::StopAndContinue => {
                        next.pending = Some(key.clone());
                        save(&writer, &next)?;
                        key
                    }
                    _ => return save(&writer, &next),
                }
            }
        };
        self.require_automatic_continuation(&session.0).await?;
        let grants = self.source.grants(id, &session, true)?;
        let authority = self.authority.clone();
        let control = w.control.clone();
        let identity = id.clone();
        let stop_key = key.clone();
        let delivery_proof = proof.clone();
        let result = tokio::task::spawn_blocking(move || {
            authority.watchdog_interrupt_browser(
                &identity,
                &grants,
                &session,
                &proof.owner.address().instance,
                &stop_key,
                &now.to_string(),
                &input.1,
                control.as_ref(),
                Some(&proof),
            )
        })
        .await
        .map_err(|_| "interrupt_failed")?;
        if matches!(result, Ok(InterruptDisposition::InterruptAcknowledged)) {
            let response = self
                .deliver
                .call(
                    id,
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        settings: None,
                        attachments: None,
                        session_ref: target.session_ref.clone(),
                        message: "продолжи".into(),
                        mode: self.delivery_mode.clone(),
                        request_key: key.clone(),
                        sender: None,
                        expected_turn: None,
                    }),
                )
                .await;
            let (_gate, writer) = self.authority.lock().map_err(|_| "scope_unavailable")?;
            self.source.validate_locked(&delivery_proof, &writer)?;
            if rejected(&writer, principal, &target.session_ref, &key)?
                && !questions.has_outstanding(&human)?
            {
                ask(
                    &questions,
                    &human,
                    &key,
                    "ChatGPT остановлен, но продолжение отклонено. Как продолжить работу?",
                )?;
            } else if response.is_none_or(|r| r.is_error == Some(true)) {
                return Err("continuation_not_confirmed");
            }
        }
        Ok(())
    }
}

#[test]
fn watchdog_debounces_escalates_once_and_resets_on_progress() {
    let mut state = State::default();
    for (now, text, action) in [
        (1, "a", Action::TakeSnapshot),
        (5, "a", Action::Noop),
        (11, "a", Action::StopAndContinue),
        (21, "a", Action::Noop),
        (31, "a", Action::StopAndContinue),
        (51, "a", Action::StopAndContinue),
        (71, "a", Action::Escalate),
        (91, "a", Action::Noop),
        (111, "b", Action::TakeSnapshot),
        (131, "b", Action::StopAndContinue),
    ] {
        let (next, actual) = advance(state, now, Some(text), 10, 20);
        assert_eq!(actual, action, "at {now}");
        state = next;
        if actual == Action::StopAndContinue {
            state.attempts += 1;
        }
    }
    assert_eq!(state.attempts, 1);
    assert_eq!(runtime(Action::StartFreshChat), Action::Escalate);
}

#[test]
fn watchdog_missing_sample_requires_new_baseline_without_resetting_attempts() {
    let (mut state, _) = advance(State::default(), 1, Some(""), 10, 10);
    state.attempts = 3;
    state.interrupted_sample = true;
    let (state, action) = advance(state, 11, Some(""), 10, 10);
    assert_eq!(action, Action::TakeSnapshot);
    assert_eq!(advance(state, 21, Some(""), 10, 10).1, Action::Escalate);
}
