//! A finished ChatGPT turn can end in a GenUI handoff button instead of doing
//! the work. Click that button once per attempt; when clicking is impossible or
//! has no effect, ask the human instead of leaving the chat stalled.
use super::*;
use crate::application::human_request::{Question, Scope, Store};
use serde::Deserialize;

/// Click attempts for one button before the human is asked.
const MAX_ATTEMPTS: u32 = 3;
const RUNNING_SECS: u64 = 120;
const IDLE_SECS: u64 = 300;
/// A click needs a moment to start the next turn; look again before clicking again.
const RECHECK_SECS: u64 = 60;
const ASKED_SECS: u64 = 1800;
/// Only chats Herder touched recently can end in a handoff nobody handled yet.
const RECENT_HOURS: i64 = 48;

/// The pending handoff button, as the adapter's page reported it.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Handoff {
    pub key: String,
    pub text: String,
    /// `continue` for a continue-style label; any other GenUI button is left to a human.
    pub kind: String,
}

/// Everything one handoff decision depends on. Pure input: no I/O and no clock.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandoffView<'a> {
    /// Activity of the chat: "idle", "running", or anything else when unknown.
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
    // A human in control, a busy chat or an unobserved chat is never touched.
    let Some(handoff) = view.handoff.filter(|_| !view.held && !view.question) else {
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

/// The chat's status and pending handoff. Another chat or garbage yields nothing;
/// a malformed handoff yields its status without the handoff.
fn observation(value: &Value, native_session_id: &str) -> Option<(Option<String>, Option<Handoff>)> {
    if value["id"].as_str() != Some(native_session_id) {
        return None;
    }
    let status = || value["status"].as_str().map(str::to_owned);
    let handoff = match &value["handoff"] {
        Value::Null => None,
        Value::Object(fields) => {
            let field = |name: &str| fields.get(name).and_then(Value::as_str);
            // The key and label cross back into the page and into a human question.
            let printable =
                |value: &str, max: usize| !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control);
            match (field("key"), field("text"), field("kind")) {
                (Some(key), Some(text), Some(kind))
                    if printable(key, 512) && printable(text, 200) =>
                {
                    Some(Handoff {
                        key: key.to_owned(),
                        text: text.to_owned(),
                        kind: if kind == "continue" {
                            "continue"
                        } else {
                            "other"
                        }
                        .to_owned(),
                    })
                }
                _ => None,
            }
        }
        _ => None,
    };
    Some((status(), handoff))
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
        let Some(watcher) = &self.handoff else {
            return Ok(rows);
        };
        // Each look takes a few due chats, so one busy chat cannot starve the rest.
        let mut cursor = watcher.cursor.lock().map_err(|_| "scope_unavailable")?;
        let selected = batch(rows, &cursor);
        if let Some(last) = selected.last() {
            *cursor = last.clone();
        }
        Ok(selected)
    }

    pub(super) async fn tick_handoffs(&self, identity: &ConnectionIdentity) {
        if self.handoff.is_none() {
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
        let Some(watcher) = &self.handoff else {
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
        let question = questions.has_outstanding(&human)?;
        let (status, handoff) = tokio::task::spawn_blocking({
            let (control, address) = (watcher.control.clone(), address.clone());
            move || control.handoff_observe(&address)
        })
        .await
        .map_err(|_| "observation_failed")?
        .and_then(|value| observation(&value, &address.native_session_id))
        .unwrap_or_default();
        if state.key.as_deref() != handoff.as_ref().map(|handoff| handoff.key.as_str()) {
            state.key = handoff.as_ref().map(|handoff| handoff.key.clone());
            state.attempts = 0;
            state.asked = None;
        }
        // The owner's own switch for work that continues without a human.
        let automatic = handoff.is_none()
            || self.require_automatic_continuation(&session.0).await.is_ok();
        let plan = handoff_plan(HandoffView {
            status: status.as_deref(),
            handoff: handoff.as_ref(),
            attempts: state.attempts,
            click_supported: watcher.control.handoff_click_supported(),
            held: false,
            question,
            automatic,
        });
        let mut ask = None;
        let mut due = match (&plan, status.as_deref()) {
            (HandoffPlan::Ignore, Some("running")) => RUNNING_SECS,
            (HandoffPlan::Ignore, _) => IDLE_SECS,
            (HandoffPlan::Ask { question }, _) => {
                if let Some(handoff) = &handoff {
                    ask = Some((handoff.key.clone(), question.clone()));
                }
                ASKED_SECS
            }
            (HandoffPlan::Click { key }, _) => {
                let key = key.clone();
                let clicked = tokio::task::spawn_blocking({
                    let (control, address) = (watcher.control.clone(), address.clone());
                    move || control.handoff_click(&address, &key)
                })
                .await
                .map_err(|_| "click_failed")?;
                state.attempts += 1;
                // A confirmation the page does not recognize stays on screen: ask now.
                let unrecognized = clicked
                    .as_ref()
                    .is_some_and(|value| value["clicked"] == true && value["confirmed"] == false);
                if let (true, Some(handoff)) = (unrecognized, &handoff) {
                    ask = Some((
                        handoff.key.clone(),
                        format!(
                            "ChatGPT просит подтвердить передачу после кнопки «{}», но Herder не нашёл кнопку подтверждения. Подтвердите в чате или ответьте, как продолжить.",
                            handoff.text
                        ),
                    ));
                }
                RECHECK_SECS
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
        // A click that is not recorded would be repeated, so wait briefly for the gate.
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
        let raw = serde_json::to_string(&state).map_err(|_| "invalid_handoff_state")?;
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

/// Ticks in its own owner slot (see `WaitAutomationApplication::handoff_tick`).
pub struct HandoffTick(pub(crate) Arc<WaitAutomationApplication>);

impl AutomationTick for HandoffTick {
    fn tick<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(self.0.tick_handoffs(identity))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn observation_accepts_only_this_chat_with_printable_fields() {
        let native = "chatgpt::draft%3Ad4d3aca8-4e09-4d0b-9187-5823fc7737aa";
        let pending = json!({"key": KEY, "text": LABEL, "kind": "continue"});
        let chat = |status: &str, handoff: Option<Handoff>| {
            Some((Some(status.to_owned()), handoff))
        };
        for (name, value, expected) in [
            ("pending", json!({"id": native, "status": "idle", "handoff": pending}), chat("idle", Some(handoff("continue")))),
            ("none", json!({"id": native, "status": "running", "handoff": null}), chat("running", None)),
            ("unknown kind", json!({"id": native, "status": "idle", "handoff": {"key": KEY, "text": LABEL, "kind": "button"}}), chat("idle", Some(handoff("other")))),
            ("control character in label", json!({"id": native, "status": "idle", "handoff": {"key": KEY, "text": "Продолжить\n", "kind": "continue"}}), chat("idle", None)),
            ("oversized key", json!({"id": native, "status": "idle", "handoff": {"key": "k".repeat(513), "text": LABEL, "kind": "continue"}}), chat("idle", None)),
            ("missing key", json!({"id": native, "status": "idle", "handoff": {"text": LABEL, "kind": "continue"}}), chat("idle", None)),
            ("string handoff", json!({"id": native, "status": "idle", "handoff": "yes"}), chat("idle", None)),
            ("no status", json!({"id": native, "handoff": pending}), Some((None, Some(handoff("continue"))))),
            ("another chat", json!({"id": "chatgpt::other", "status": "idle", "handoff": pending}), None),
            ("no id", json!({"status": "idle", "handoff": pending}), None),
        ] {
            assert_eq!(observation(&value, native), expected, "{name}");
        }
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
