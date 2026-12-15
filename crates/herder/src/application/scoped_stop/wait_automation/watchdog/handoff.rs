//! A finished ChatGPT turn can end in a GenUI handoff button instead of doing
//! the work. Click that button once per attempt; when clicking is impossible or
//! has no effect, ask the human instead of leaving the chat stalled.
use super::*;
use crate::adapters::chatgpt::{Handoff, classify};
use crate::application::human_request::{Question, Scope, Store};
use serde::{Deserialize, Serialize};

/// Click attempts for one button before the human is asked.
const MAX_ATTEMPTS: u32 = 3;
const RUNNING_SECS: u64 = 120;
const IDLE_SECS: u64 = 300;
/// A click needs a moment to start the next turn; look again before clicking again.
const RECHECK_SECS: u64 = 60;
const ASKED_SECS: u64 = 1800;
/// Only chats Herder touched recently can end in a handoff nobody handled yet.
const RECENT_HOURS: i64 = 48;

/// Everything one handoff decision depends on. Pure input: no I/O and no clock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandoffView<'a> {
    /// Activity of the chat: "idle", "running", or nothing when it could not be observed.
    pub status: Option<&'a str>,
    pub handoff: Option<&'a Handoff>,
    /// Click attempts already made for this handoff.
    pub attempts: u32,
    /// The transport can click in the page.
    pub click_supported: bool,
    /// A human stop is active on the chat.
    pub held: bool,
    /// A human question about this chat is still open.
    pub question: bool,
    /// A wait rule of this chat blocks until the current turn settles.
    pub waiting: bool,
    /// The owner lets this session continue without a human.
    pub automatic: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum HandoffPlan {
    Click {
        key: String,
    },
    Ask {
        question: String,
    },
    Ignore,
}

pub fn handoff_plan(view: HandoffView) -> HandoffPlan {
    // A human in control, a busy chat, a chat under a wait rule or an unobserved
    // chat is never touched.
    let Some(handoff) = view
        .handoff
        .filter(|_| !view.held && !view.question && !view.waiting)
    else {
        return HandoffPlan::Ignore;
    };
    if view.status != Some("idle") {
        return HandoffPlan::Ignore;
    }
    let ask = |question: String| HandoffPlan::Ask { question };
    if handoff.kind != "continue" {
        return ask(format!(
            "ChatGPT закончил ответ кнопкой «{}», которую Herder не узнаёт. Нажать её в чате или ответить, как продолжить?",
            handoff.text
        ));
    }
    if !view.automatic {
        return ask(format!(
            "ChatGPT ждёт нажатия кнопки «{}», но автоматическое продолжение сессии выключено. Нажать её в чате или ответить, как продолжить?",
            handoff.text
        ));
    }
    if !view.click_supported {
        return ask(format!(
            "ChatGPT ждёт нажатия кнопки «{}», но этот транспорт не умеет её нажать. Нажмите её в чате или ответьте, как продолжить.",
            handoff.text
        ));
    }
    if view.attempts >= MAX_ATTEMPTS {
        return ask(format!(
            "Herder пытался нажать кнопку «{}» {} раза, ChatGPT не отреагировал. Как продолжить работу?",
            handoff.text, view.attempts
        ));
    }
    HandoffPlan::Click {
        key: handoff.key.clone(),
    }
}

/// The chat's status and handoff, classified again here rather than trusted
/// from the wire. Another chat or a shape this is not yields nothing.
fn observation(value: &Value, native_session_id: &str) -> Option<(Option<String>, Option<Handoff>)> {
    if value["id"].as_str() != Some(native_session_id) {
        return None;
    }
    let handoff = match &value["handoff"] {
        Value::Null => None,
        Value::Object(_) => Some(classify(
            value["handoff"]["key"].as_str()?,
            value["handoff"]["text"].as_str()?,
        )),
        _ => return None,
    };
    Some((value["status"].as_str().map(str::to_owned), handoff))
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Unix seconds of the next look.
    due: u64,
    /// The handoff the attempts below belong to.
    key: Option<String>,
    attempts: u32,
    /// The question already asked for that handoff: the human is not asked twice.
    asked: Option<String>,
}

/// A busy canonical gate is not an error for a periodic look: the next tick looks again.
fn uncontended<T>(result: std::result::Result<T, GateError>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(GateError::Busy) => Ok(None),
        Err(_) => Err("scope_unavailable"),
    }
}

/// One human question per chat, handoff button and wording.
fn question_key(session: &str, key: &str, question: &str) -> String {
    format!(
        "handoff:{}",
        hex(&Sha256::digest(
            json!([session, key, question]).to_string()
        ))
    )
}

impl WaitAutomationApplication {
    async fn handoff_targets(&self, identity: &ConnectionIdentity, now: u64) -> Result<Vec<String>> {
        let principal = self.source.principal(identity)?;
        let instance = &self.source.instance;
        let Some(watcher) = &self.watchdog else {
            return Ok(Vec::new());
        };
        let Some((_gate, writer)) = uncontended(self.authority.lock())? else {
            return Ok(Vec::new());
        };
        let scope = json!(["handoff", principal, instance.instance_id]).to_string();
        let since = (Utc::now() - chrono::Duration::hours(RECENT_HOURS))
            .to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut stmt = writer
            .connection()
            .prepare(
                "SELECT i.target FROM intents i
                 JOIN session_bindings b ON b.session_ref=i.target
                 JOIN humanstop_sessions h ON h.session_ref=b.session_ref
                 LEFT JOIN settings s ON s.scope=?5 AND s.setting_key=i.target
                 WHERE i.principal=?1 AND i.state IN ('dispatching','admitted','confirmed','unknown')
                   AND b.node_ref=?2 AND b.instance_id=?3 AND h.authority_generation=?4
                   AND i.updated_at>=?6 AND COALESCE(json_extract(s.value_json,'$.due'),0)<=?7
                 GROUP BY i.target ORDER BY i.target",
            )
            .map_err(|_| "store_unavailable")?;
        let rows = stmt
            .query_map(
                rusqlite::params![
                    principal,
                    instance.node.0,
                    instance.instance_id,
                    self.authority.generation,
                    scope,
                    since,
                    now
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(|_| "store_unavailable")?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| "store_unavailable")?;
        // Each look takes a few due chats, so one busy chat cannot starve the rest.
        let mut cursor = watcher.handoff.lock().map_err(|_| "scope_unavailable")?;
        let selected = batch(rows, &cursor);
        if let Some(last) = selected.last() {
            *cursor = last.clone();
        }
        Ok(selected)
    }

    pub(super) async fn tick_handoffs(&self, identity: &ConnectionIdentity) {
        // Only a ChatGPT adapter reports handoffs; other harnesses with a stall watchdog skip this.
        if self.source.harness() != "chatgpt" || self.watchdog.is_none() {
            return;
        }
        let now = Utc::now().timestamp() as u64;
        match self.handoff_targets(identity, now).await {
            Ok(targets) => {
                for session in targets {
                    if let Err(code) = self.check_handoff(identity, &session).await {
                        eprintln!("ChatGPT handoff watchdog: {code}");
                    }
                }
            }
            Err(code) => eprintln!("ChatGPT handoff watchdog: {code}"),
        }
    }

    /// The chat may have changed while its tab was read: a stop, a question or a
    /// wait rule that appeared since keeps the handoff to the human.
    fn handoff_still_allowed(
        &self,
        identity: &ConnectionIdentity,
        proof: &SessionProof,
        human: &Scope,
        questions: &Store,
    ) -> Result<bool> {
        let principal = self.source.principal(identity)?;
        let session = SessionRef(proof.session_ref.clone());
        let Some((_gate, writer)) = uncontended(self.authority.lock())? else {
            return Ok(false);
        };
        if self.source.validate_locked(proof, &writer).is_err() {
            return Ok(false);
        }
        Ok(!questions.has_outstanding(human)?
            && Self::blocking_rules_locked(&writer, principal, &session.0, &self.source.instance)?
                .is_empty())
    }

    /// A click that is not recorded would be repeated, so the gate is waited for briefly.
    async fn save_handoff_state(&self, scope: &str, session: &str, state: &State, now: u64) -> Result<()> {
        let (_gate, writer) = {
            let mut waits = 0..50;
            loop {
                if let Some(locked) = uncontended(self.authority.lock())? {
                    break locked;
                }
                if waits.next().is_none() {
                    return Err("state_not_saved");
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        let raw = serde_json::to_string(state).map_err(|_| "invalid_handoff_state")?;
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

    async fn check_handoff(&self, identity: &ConnectionIdentity, session_ref: &str) -> Result<()> {
        let principal = self.source.principal(identity)?;
        let session = SessionRef(session_ref.to_owned());
        let now = Utc::now().timestamp() as u64;
        let scope = json!(["handoff", principal, self.source.instance.instance_id]).to_string();
        let lock = format!(
            "wait-rule:{}",
            hex(&Sha256::digest(json!(["handoff", session.0]).to_string()))
        );
        let Some(_lock) = wake_lock(&self.authority, &lock)? else {
            return Ok(());
        };
        let Some(watcher) = &self.watchdog else {
            return Ok(());
        };
        // A human stop on the chat is the human's decision: never click past it.
        let proof = match self.source.capture(identity, &session, true) {
            Err("human_stop_active") => return Ok(()),
            result => result?,
        };
        let address = proof.owner.address();
        let human = Scope {
            principal: principal.into(),
            generation: proof.scope_generation.clone(),
            instance: address.instance.instance_id.clone(),
            session_ref: session.0.clone(),
            native_session_id: address.native_session_id.clone(),
        };
        let questions = Store::open(&self.authority.db.with_extension("human-requests.sqlite"))?;
        let mut state: State = {
            let Some((_gate, writer)) = uncontended(self.authority.lock())? else {
                return Ok(());
            };
            writer
                .get_setting_versioned(&scope, &session.0)
                .map_err(|_| "store_unavailable")?
                .map(|(_, raw)| serde_json::from_str(&raw))
                .transpose()
                .map_err(|_| "invalid_handoff_state")?
                .unwrap_or_default()
        };
        if now < state.due {
            return Ok(());
        }
        let native = address.native_session_id.clone();
        let (status, handoff) = tokio::task::spawn_blocking({
            let (control, address) = (watcher.control.clone(), address.clone());
            move || control.handoff_observe(&address)
        })
        .await
        .map_err(|_| "observation_failed")?
        .and_then(|value| observation(&value, &native))
        .unwrap_or_default();
        // Only a real look resets the attempts: a chat that could not be observed keeps them.
        if status.is_some() && state.key.as_deref() != handoff.as_ref().map(|handoff| handoff.key.as_str()) {
            state.key = handoff.as_ref().map(|handoff| handoff.key.clone());
            state.attempts = 0;
        }
        // The question about a handoff that is gone was answered by hand or by the chat.
        let withdrawn = if status.is_some() && handoff.is_none() { state.asked.take() } else { None };
        if let Some(asked) = &withdrawn {
            questions.withdraw(&human, asked)?;
        }
        let waiting = {
            let Some((_gate, writer)) = uncontended(self.authority.lock())? else {
                return Ok(());
            };
            !Self::blocking_rules_locked(&writer, principal, &session.0, &self.source.instance)?
                .is_empty()
        };
        // The owner's own switch for work that continues without a human.
        let automatic = handoff.is_none()
            || self.require_automatic_continuation(&session.0).await.is_ok();
        let plan = handoff_plan(HandoffView {
            status: status.as_deref(),
            handoff: handoff.as_ref(),
            attempts: state.attempts,
            click_supported: watcher.control.handoff_click_supported(),
            held: false,
            question: questions.has_outstanding(&human)?,
            waiting,
            automatic,
        });
        // Every plan ends in the next look's delay and, at most, one question.
        let (mut due, ask): (u64, Option<(String, String)>) = match (&plan, status.as_deref()) {
            (HandoffPlan::Ignore, Some("running")) => (RUNNING_SECS, None),
            (HandoffPlan::Ignore, _) => (IDLE_SECS, None),
            (HandoffPlan::Ask { question }, _) => (
                ASKED_SECS,
                handoff.as_ref().map(|handoff| (handoff.key.clone(), question.clone())),
            ),
            (HandoffPlan::Click { key }, _) => {
                if !self.handoff_still_allowed(identity, &proof, &human, &questions)? {
                    state.due = now.saturating_add(IDLE_SECS);
                    return self.save_handoff_state(&scope, &session.0, &state, now).await;
                }
                // The attempt is counted before it is made: a crash never buys a fourth click.
                state.attempts += 1;
                state.due = now.saturating_add(RECHECK_SECS);
                self.save_handoff_state(&scope, &session.0, &state, now).await?;
                let key = key.clone();
                let clicked = tokio::task::spawn_blocking({
                    let (control, address) = (watcher.control.clone(), address.clone());
                    move || control.handoff_click(&address, &key)
                })
                .await
                .map_err(|_| "click_failed")?;
                // A confirmation the page does not recognize stays on screen: ask now.
                let unrecognized = clicked
                    .as_ref()
                    .is_some_and(|value| value["clicked"] == true && value["confirmed"] == false);
                (
                    RECHECK_SECS,
                    handoff.as_ref().filter(|_| unrecognized).map(|handoff| {
                        (
                            handoff.key.clone(),
                            format!(
                                "ChatGPT просит подтвердить передачу после кнопки «{}», но Herder не нашёл кнопку подтверждения. Подтвердите в чате или ответьте, как продолжить.",
                                handoff.text
                            ),
                        )
                    }),
                )
            }
        };
        if let Some((key, question)) = &ask {
            let asked = question_key(&session.0, key, question);
            if state.asked.as_deref() != Some(asked.as_str()) {
                self.ask_handoff(&questions, &human, &session.0, &asked, question)?;
                state.asked = Some(asked);
            }
            due = ASKED_SECS;
        }
        state.due = now.saturating_add(due);
        self.save_handoff_state(&scope, &session.0, &state, now).await
    }

    fn ask_handoff(
        &self,
        questions: &Store,
        human: &Scope,
        session: &str,
        key: &str,
        question: &str,
    ) -> Result<()> {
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
            "ChatGPT handoff watchdog: human_request_get session_ref={} request_id={}",
            session, record.request_id
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::printable;

    const KEY: &str = r#"["m1","Продолжить разработку PR 1"]"#;
    const LABEL: &str = "Продолжить разработку PR 1";

    fn handoff(kind: &str) -> Handoff {
        Handoff {
            key: KEY.into(),
            text: LABEL.into(),
            kind: kind.into(),
        }
    }

    #[test]
    fn handoff_plan_clicks_each_attempt_and_fails_open_to_a_question() {
        let button = handoff("continue");
        let other = handoff("other");
        let base = HandoffView {
            status: Some("idle"),
            handoff: Some(&button),
            attempts: 0,
            click_supported: true,
            held: false,
            question: false,
            waiting: false,
            automatic: true,
        };
        let click = || HandoffPlan::Click { key: KEY.into() };
        let ask = |question: &str| HandoffPlan::Ask {
            question: question.into(),
        };
        for (name, view, expected) in [
            ("pending continue", base.clone(), click()),
            ("later attempt", HandoffView { attempts: MAX_ATTEMPTS - 1, ..base.clone() }, click()),
            ("no handoff", HandoffView { handoff: None, ..base.clone() }, HandoffPlan::Ignore),
            ("running chat", HandoffView { status: Some("running"), ..base.clone() }, HandoffPlan::Ignore),
            ("unobserved chat", HandoffView { status: None, ..base.clone() }, HandoffPlan::Ignore),
            ("human stop", HandoffView { held: true, ..base.clone() }, HandoffPlan::Ignore),
            ("open human question", HandoffView { question: true, ..base.clone() }, HandoffPlan::Ignore),
            ("blocking wait rule", HandoffView { waiting: true, ..base.clone() }, HandoffPlan::Ignore),
            (
                "out of attempts",
                HandoffView { attempts: MAX_ATTEMPTS, ..base.clone() },
                ask("Herder пытался нажать кнопку «Продолжить разработку PR 1» 3 раза, ChatGPT не отреагировал. Как продолжить работу?"),
            ),
            (
                "cannot click",
                HandoffView { click_supported: false, ..base.clone() },
                ask("ChatGPT ждёт нажатия кнопки «Продолжить разработку PR 1», но этот транспорт не умеет её нажать. Нажмите её в чате или ответьте, как продолжить."),
            ),
            (
                "continuation disabled",
                HandoffView { automatic: false, ..base.clone() },
                ask("ChatGPT ждёт нажатия кнопки «Продолжить разработку PR 1», но автоматическое продолжение сессии выключено. Нажать её в чате или ответить, как продолжить?"),
            ),
            (
                "unknown button",
                HandoffView { handoff: Some(&other), ..base.clone() },
                ask(&format!("ChatGPT закончил ответ кнопкой «{LABEL}», которую Herder не узнаёт. Нажать её в чате или ответить, как продолжить?")),
            ),
            ("stop wins over unknown button", HandoffView { handoff: Some(&other), held: true, ..base.clone() }, HandoffPlan::Ignore),
            ("running wins over disabled continuation", HandoffView { status: Some("running"), automatic: false, ..base.clone() }, HandoffPlan::Ignore),
        ] {
            assert_eq!(handoff_plan(view), expected, "{name}");
        }
    }

    #[test]
    fn observation_accepts_only_this_chat_and_classifies_the_button_itself() {
        let native = "chatgpt::draft%3Ad4d3aca8-4e09-4d0b-9187-5823fc7737aa";
        let pending = json!({"key": KEY, "text": LABEL, "kind": "continue"});
        let chat = |status: Option<&str>, handoff: Option<Handoff>| {
            (status.map(str::to_owned), handoff)
        };
        for (name, value, expected) in [
            ("pending", json!({"id": native, "status": "idle", "handoff": pending}), Some(chat(Some("idle"), Some(handoff("continue"))))),
            ("none", json!({"id": native, "status": "running", "handoff": null}), Some(chat(Some("running"), None))),
            ("kind is not trusted from the wire", json!({"id": native, "status": "idle", "handoff": {"key": KEY, "text": LABEL, "kind": "button"}}), Some(chat(Some("idle"), Some(handoff("continue"))))),
            ("unknown label is a question, not nothing", json!({"id": native, "status": "idle", "handoff": {"key": KEY, "text": "Открыть PR", "kind": "continue"}}),
                Some(chat(Some("idle"), Some(Handoff { key: KEY.into(), text: "Открыть PR".into(), kind: "other".into() })))),
            ("odd label is cleaned, not hidden", json!({"id": native, "status": "idle", "handoff": {"key": KEY, "text": "Продолжить\n", "kind": "continue"}}),
                Some(chat(Some("idle"), Some(Handoff { key: KEY.into(), text: "Продолжить".into(), kind: "continue".into() })))),
            ("missing key", json!({"id": native, "status": "idle", "handoff": {"text": LABEL, "kind": "continue"}}), None),
            ("string handoff", json!({"id": native, "status": "idle", "handoff": "yes"}), None),
            ("another chat", json!({"id": "chatgpt::other", "status": "idle", "handoff": pending}), None),
            ("no id", json!({"status": "idle", "handoff": pending}), None),
        ] {
            assert_eq!(observation(&value, native), expected, "{name}");
        }
        assert_eq!(printable(" a\u{0}b \n c  d ", 10), "a b c d");
    }

    #[test]
    fn question_key_is_stable_per_chat_button_and_wording() {
        let first = question_key("session:a", KEY, "Вопрос");
        assert_eq!(first, question_key("session:a", KEY, "Вопрос"));
        assert_ne!(first, question_key("session:b", KEY, "Вопрос"));
        assert_ne!(first, question_key("session:a", KEY, "Другой вопрос"));
        assert_eq!(first.len(), "handoff:".len() + 64);
    }
}
