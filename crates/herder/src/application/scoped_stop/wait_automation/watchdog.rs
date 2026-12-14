use super::*;
use crate::application::{
    human_request::{Question, Scope, Store},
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
    let hash = text
        .filter(|t| !t.trim().is_empty())
        .map(|t| hex(&Sha256::digest(t.as_bytes())));
    let snapshot = |message, at| Snapshot {
        message,
        at,
        status: Status::Working,
        human_question: false,
        human_stop: false,
    };
    let action = runtime(decide(
        s.hash.as_deref().map(|h| snapshot(Some(h), s.at)),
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
    if s.hash != hash {
        s.attempts = 0;
        s.escalated = false;
    }
    if action == Action::StopAndContinue {
        s.attempts += 1;
        s.last_restart = Some(now);
    }
    if action == Action::Escalate {
        s.escalated = true;
    }
    if action != Action::Noop || hash.is_none() {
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
            && let Ok(targets) = serde_json::from_str::<Vec<Target>>(raw)
        {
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
                s.hash = None;
                s.pending = None;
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
            {
                return Ok(());
            }
            let Some(value) =
                observation.filter(|v| matches!(v["status"].as_str(), Some("running" | "idle")))
            else {
                s.failures = (s.failures + 1).min(10);
                s.due = now.saturating_add(interval.saturating_mul(1 << s.failures));
                s.hash = None;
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
                        json!([scope, session.0, input.0]).to_string()
                    ))
                );
                match action {
                    Action::Escalate => {
                        questions.create(&human,&key,&Question{
                        kind:Default::default(),incident_ref:None,
                        question:"ChatGPT не продвигается после трёх попыток продолжения. Как поступить?".into()
                    })?;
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
            self.deliver
                .call(
                    id,
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        settings: None,
                        attachments: None,
                        session_ref: target.session_ref.clone(),
                        message: "продолжи".into(),
                        mode: self.delivery_mode.clone(),
                        request_key: key,
                        sender: None,
                        expected_turn: None,
                    }),
                )
                .await;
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
    }
    assert_eq!(state.attempts, 1);
    assert_eq!(runtime(Action::StartFreshChat), Action::Escalate);
}
