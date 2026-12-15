//! Pure decisions of the handoff watcher: what a look at the chat means, how
//! that folds into the watcher's state and which effect the owner performs next.
//! No I/O and no clock: `now` and every observation arrive as arguments.
use crate::adapters::chatgpt::{Handoff, classify};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Click attempts for one handoff before the human is asked.
pub const MAX_ATTEMPTS: u32 = 3;
pub const RUNNING_SECS: u64 = 120;
pub const IDLE_SECS: u64 = 300;
/// A click needs a moment to start the next turn; look again before clicking again.
pub const RECHECK_SECS: u64 = 60;
pub const ASKED_SECS: u64 = 1800;

/// Everything one handoff decision depends on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandoffView<'a> {
    /// Activity of the chat: "idle", "running", "unknown" or nothing when it
    /// could not be observed.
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

/// A handoff is acted on only in an idle chat that no human or wait rule holds.
pub fn handoff_plan(view: HandoffView) -> HandoffPlan {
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

/// The chat's status and handoff. The handoff is classified again here rather
/// than trusted from the wire, and the wire can only make it less trusted: a
/// button the adapter did not call a continue is never clicked on its word.
/// Another chat or a shape this is not yields nothing.
pub fn observation(value: &Value, native_session_id: &str) -> Option<(Option<String>, Option<Handoff>)> {
    if value["id"].as_str() != Some(native_session_id) {
        return None;
    }
    let handoff = match &value["handoff"] {
        Value::Null => None,
        Value::Object(_) => {
            let mut handoff = classify(
                value["handoff"]["key"].as_str()?,
                value["handoff"]["text"].as_str()?,
            );
            if value["handoff"]["kind"] != "continue" {
                handoff.kind = "other".into();
            }
            Some(handoff)
        }
        _ => return None,
    };
    Some((value["status"].as_str().map(str::to_owned), handoff))
}

/// What the owner remembers about one chat between looks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// Unix seconds of the next look.
    pub due: u64,
    /// The handoff the attempts below belong to.
    pub key: Option<String>,
    pub attempts: u32,
    /// The question already asked in this episode: the human is not asked twice.
    pub asked: Option<String>,
    /// Counts the times the chat showed another handoff (or none), so a button
    /// that comes back after its question was withdrawn gets a fresh question.
    pub episode: u64,
}

/// One human question per chat, handoff episode and wording.
pub fn question_key(session: &str, key: &str, episode: u64, question: &str) -> String {
    let digest = Sha256::digest(json!([session, key, episode, question]).to_string());
    format!("handoff:{}", digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>())
}

/// What the owner does after one look.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Effects {
    /// The question about the previous handoff no longer applies.
    pub withdraw: Option<String>,
    pub act: Option<Action>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Click {
        key: String,
    },
    Ask {
        key: String,
        question: String,
    },
}

/// One look at the chat, folded into the state. A look that says nothing about
/// the chat (no tab, an error) keeps the budget and the question of the handoff
/// seen before; a look that shows another handoff, or none, starts a new
/// episode. A click is reserved here, before it is made, so a crash never buys
/// a fourth click.
pub fn decide(mut state: State, view: HandoffView, session: &str, now: u64) -> (State, Effects) {
    let mut effects = Effects::default();
    if !matches!(view.status, Some("idle" | "running")) {
        state.due = now.saturating_add(IDLE_SECS);
        return (state, effects);
    }
    let key = view.handoff.map(|handoff| handoff.key.as_str());
    if state.key.as_deref() != key {
        state.episode = state.episode.wrapping_add(1);
        state.key = key.map(str::to_owned);
        state.attempts = 0;
        effects.withdraw = state.asked.take();
    }
    // The budget is the state's, not the caller's: the look never brings its own count.
    let view = HandoffView { attempts: state.attempts, ..view };
    let ask = |state: &mut State, question: String| {
        let key = question_key(session, key.unwrap_or_default(), state.episode, &question);
        let fresh = state.asked.as_deref() != Some(key.as_str());
        state.asked = Some(key.clone());
        fresh.then_some(Action::Ask { key, question })
    };
    let running = view.status == Some("running");
    let due = match handoff_plan(view) {
        HandoffPlan::Ignore if running => RUNNING_SECS,
        HandoffPlan::Ignore => IDLE_SECS,
        HandoffPlan::Ask { question } => {
            effects.act = ask(&mut state, question);
            ASKED_SECS
        }
        HandoffPlan::Click { key } => {
            state.attempts += 1;
            effects.act = Some(Action::Click { key });
            RECHECK_SECS
        }
    };
    state.due = now.saturating_add(due);
    (state, effects)
}

/// The owner rechecked the stop, the question and the wait rules after the
/// click was reserved and will not click: give the attempt back.
pub fn release(mut state: State, now: u64) -> State {
    state.attempts = state.attempts.saturating_sub(1);
    state.due = now.saturating_add(IDLE_SECS);
    state
}

/// Fold the page's answer to a click into the state. A confirmation the page
/// does not recognize stays on screen, so the human is asked right away.
pub fn settle(
    mut state: State,
    handoff: Option<&Handoff>,
    clicked: Option<&Value>,
    session: &str,
    now: u64,
) -> (State, Option<Action>) {
    let unrecognized =
        clicked.is_some_and(|value| value["clicked"] == true && value["confirmed"] == false);
    let Some(handoff) = handoff.filter(|_| unrecognized) else {
        return (state, None);
    };
    let question = format!(
        "ChatGPT просит подтвердить передачу после кнопки «{}», но Herder не нашёл кнопку подтверждения. Подтвердите в чате или ответьте, как продолжить.",
        handoff.text
    );
    let key = question_key(session, &handoff.key, state.episode, &question);
    state.asked = Some(key.clone());
    state.due = now.saturating_add(ASKED_SECS);
    (state, Some(Action::Ask { key, question }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = r#"["m1","Продолжить разработку PR 1"]"#;
    const LABEL: &str = "Продолжить разработку PR 1";
    const NATIVE: &str = "chatgpt::draft%3Ad4d3aca8-4e09-4d0b-9187-5823fc7737aa";
    const UNKNOWN: &str = "ChatGPT закончил ответ кнопкой «Продолжить разработку PR 1», которую Herder не узнаёт. Нажать её в чате или ответить, как продолжить?";
    const EXHAUSTED: &str = "Herder пытался нажать кнопку «Продолжить разработку PR 1» 3 раза, ChatGPT не отреагировал. Как продолжить работу?";
    const DIALOG: &str = "ChatGPT просит подтвердить передачу после кнопки «Продолжить разработку PR 1», но Herder не нашёл кнопку подтверждения. Подтвердите в чате или ответьте, как продолжить.";

    fn handoff(kind: &str) -> Handoff {
        Handoff {
            key: KEY.into(),
            text: LABEL.into(),
            kind: kind.into(),
        }
    }

    fn view<'a>(status: Option<&'a str>, handoff: Option<&'a Handoff>) -> HandoffView<'a> {
        HandoffView {
            status,
            handoff,
            attempts: 0,
            click_supported: true,
            held: false,
            question: false,
            waiting: false,
            automatic: true,
        }
    }

    fn asked(key: &str, episode: u64, question: &str) -> Option<Action> {
        Some(Action::Ask {
            key: question_key("s", key, episode, question),
            question: question.into(),
        })
    }

    #[test]
    fn plan_clicks_each_attempt_and_fails_open_to_a_question() {
        let button = handoff("continue");
        let other = handoff("other");
        let base = view(Some("idle"), Some(&button));
        let plan = |question: &str| HandoffPlan::Ask {
            question: question.into(),
        };
        for (name, view, expected) in [
            ("pending continue", base.clone(), HandoffPlan::Click { key: KEY.into() }),
            ("later attempt", HandoffView { attempts: MAX_ATTEMPTS - 1, ..base.clone() }, HandoffPlan::Click { key: KEY.into() }),
            ("no handoff", view(Some("idle"), None), HandoffPlan::Ignore),
            ("running chat", view(Some("running"), Some(&button)), HandoffPlan::Ignore),
            ("unknown chat", view(Some("unknown"), Some(&button)), HandoffPlan::Ignore),
            ("unobserved chat", view(None, Some(&button)), HandoffPlan::Ignore),
            ("human stop", HandoffView { held: true, ..base.clone() }, HandoffPlan::Ignore),
            ("open human question", HandoffView { question: true, ..base.clone() }, HandoffPlan::Ignore),
            ("blocking wait rule", HandoffView { waiting: true, ..base.clone() }, HandoffPlan::Ignore),
            ("out of attempts", HandoffView { attempts: MAX_ATTEMPTS, ..base.clone() }, plan(EXHAUSTED)),
            (
                "cannot click",
                HandoffView { click_supported: false, ..base.clone() },
                plan("ChatGPT ждёт нажатия кнопки «Продолжить разработку PR 1», но этот транспорт не умеет её нажать. Нажмите её в чате или ответьте, как продолжить."),
            ),
            (
                "continuation disabled",
                HandoffView { automatic: false, ..base.clone() },
                plan("ChatGPT ждёт нажатия кнопки «Продолжить разработку PR 1», но автоматическое продолжение сессии выключено. Нажать её в чате или ответить, как продолжить?"),
            ),
            ("unknown button", view(Some("idle"), Some(&other)), plan(UNKNOWN)),
            ("stop wins over unknown button", HandoffView { handoff: Some(&other), held: true, ..base.clone() }, HandoffPlan::Ignore),
            ("running wins over disabled continuation", HandoffView { status: Some("running"), automatic: false, ..base.clone() }, HandoffPlan::Ignore),
        ] {
            assert_eq!(handoff_plan(view), expected, "{name}");
        }
    }

    #[test]
    fn observation_trusts_the_wire_only_to_downgrade_a_button() {
        let pending = json!({"key": KEY, "text": LABEL, "kind": "continue"});
        let mut downgraded = handoff("other");
        downgraded.kind = "other".into();
        for (name, value, expected) in [
            ("pending", json!({"id": NATIVE, "status": "idle", "handoff": pending}), Some((Some("idle".into()), Some(handoff("continue"))))),
            ("none", json!({"id": NATIVE, "status": "running", "handoff": null}), Some((Some("running".into()), None))),
            ("wire kind cannot upgrade", json!({"id": NATIVE, "status": "idle", "handoff": {"key": KEY, "text": "Открыть PR", "kind": "continue"}}),
                Some((Some("idle".into()), Some(Handoff { key: KEY.into(), text: "Открыть PR".into(), kind: "other".into() })))),
            ("wire kind can downgrade", json!({"id": NATIVE, "status": "idle", "handoff": {"key": KEY, "text": LABEL, "kind": "button"}}),
                Some((Some("idle".into()), Some(downgraded)))),
            ("odd label is cleaned, not hidden", json!({"id": NATIVE, "status": "idle", "handoff": {"key": KEY, "text": "Продолжить\n", "kind": "continue"}}),
                Some((Some("idle".into()), Some(Handoff { key: KEY.into(), text: "Продолжить".into(), kind: "continue".into() })))),
            ("no status", json!({"id": NATIVE, "handoff": pending}), Some((None, Some(handoff("continue"))))),
            ("missing key", json!({"id": NATIVE, "status": "idle", "handoff": {"text": LABEL, "kind": "continue"}}), None),
            ("string handoff", json!({"id": NATIVE, "status": "idle", "handoff": "yes"}), None),
            ("another chat", json!({"id": "chatgpt::other", "status": "idle", "handoff": pending}), None),
            ("no id", json!({"status": "idle", "handoff": pending}), None),
        ] {
            assert_eq!(observation(&value, NATIVE), expected, "{name}");
        }
    }

    #[test]
    fn decide_reserves_the_click_and_a_lost_look_keeps_the_budget() {
        let button = handoff("continue");
        // The click is reserved before it exists.
        let (state, effects) = decide(State::default(), view(Some("idle"), Some(&button)), "s", 1_000);
        assert_eq!(effects, Effects { withdraw: None, act: Some(Action::Click { key: KEY.into() }) });
        let summary = |state: &State| (state.key.clone(), state.attempts, state.episode, state.asked.is_some(), state.due);
        assert_eq!(summary(&state), (Some(KEY.into()), 1, 1, false, 1_000 + RECHECK_SECS));
        // No tab or an error says nothing about the chat: same button, same budget, no effect.
        for status in [None, Some("unknown")] {
            let (kept, effects) = decide(state.clone(), view(status, Some(&button)), "s", 2_000);
            assert_eq!(effects, Effects::default(), "{status:?}");
            assert_eq!(summary(&kept), (Some(KEY.into()), 1, 1, false, 2_000 + IDLE_SECS), "{status:?}");
        }
        let (state, _) = decide(state, view(Some("idle"), Some(&button)), "s", 3_000);
        let (state, _) = decide(state, view(Some("idle"), Some(&button)), "s", 4_000);
        assert_eq!(state.attempts, MAX_ATTEMPTS, "three clicks, each reserved before it is made");
        // The budget is spent: one question, then quiet while it is open and after it is answered.
        let (state, effects) = decide(state, view(Some("idle"), Some(&button)), "s", 5_000);
        assert_eq!(effects.act, asked(KEY, 1, EXHAUSTED));
        assert_eq!(summary(&state), (Some(KEY.into()), MAX_ATTEMPTS, 1, true, 5_000 + ASKED_SECS));
        let (open, effects) = decide(state.clone(), HandoffView { question: true, ..view(Some("idle"), Some(&button)) }, "s", 6_000);
        assert_eq!(effects, Effects::default(), "an open question already covers the handoff");
        let (answered, effects) = decide(state, view(Some("idle"), Some(&button)), "s", 6_000);
        assert_eq!(effects.act, None, "the human already answered this question");
        assert_eq!((open.asked, answered.asked), (Some(question_key("s", KEY, 1, EXHAUSTED)), Some(question_key("s", KEY, 1, EXHAUSTED))));
    }

    #[test]
    fn decide_withdraws_a_question_whose_handoff_is_gone_and_asks_afresh_when_it_returns() {
        let other = handoff("other");
        let (state, effects) = decide(State::default(), view(Some("idle"), Some(&other)), "s", 1_000);
        assert_eq!(effects.act, asked(KEY, 1, UNKNOWN));
        let first = question_key("s", KEY, 1, UNKNOWN);
        assert_eq!(state.asked, Some(first.clone()));
        // The chat moved on by hand: the open question no longer applies and the budget is forgotten.
        let mut gone = None;
        for look in [view(Some("running"), None), view(Some("idle"), None)] {
            let (next, effects) = decide(state.clone(), look, "s", 2_000);
            assert_eq!(effects, Effects { withdraw: Some(first.clone()), act: None });
            assert_eq!((next.asked.clone(), next.key.clone(), next.attempts, next.episode), (None, None, 0, 2));
            gone = Some(next);
        }
        // The same button returning after that is a new episode with a new open question.
        let (state, effects) = decide(gone.unwrap(), view(Some("idle"), Some(&other)), "s", 3_000);
        assert_eq!(effects.act, asked(KEY, 3, UNKNOWN));
        assert_ne!(question_key("s", KEY, 3, UNKNOWN), first, "a withdrawn question is never reopened");
        // Another button replaces the asked one: the old question is withdrawn and the new button clicked in the same look.
        let next = Handoff { key: r#"["m2","Continue"]"#.into(), text: "Continue".into(), kind: "continue".into() };
        let (state, effects) = decide(state, view(Some("idle"), Some(&next)), "s", 4_000);
        assert_eq!(effects.withdraw, Some(question_key("s", KEY, 3, UNKNOWN)));
        assert_eq!(effects.act, Some(Action::Click { key: next.key.clone() }));
        assert_eq!((state.episode, state.attempts, state.asked), (4, 1, None));
    }

    #[test]
    fn settle_asks_only_when_the_page_left_a_dialog_it_does_not_know() {
        let button = handoff("continue");
        let state = State { attempts: 1, key: Some(KEY.into()), episode: 1, due: 7_000, ..State::default() };
        for (name, clicked, expected) in [
            ("no dialog", json!({"clicked": true, "confirmed": null}), None),
            ("confirmed", json!({"clicked": true, "confirmed": true}), None),
            ("unrecognized dialog", json!({"clicked": true, "confirmed": false}), asked(KEY, 1, DIALOG)),
            ("transport lost", json!({"clicked": false, "reason": "missing"}), None),
            ("no receipt", json!({}), None),
        ] {
            let (next, action) = settle(state.clone(), Some(&button), Some(&clicked), "s", 9_000);
            assert_eq!(action, expected, "{name}");
            assert_eq!(next.due, if expected.is_some() { 9_000 + ASKED_SECS } else { 7_000 }, "{name}");
            assert_eq!(next.asked, expected.map(|_| question_key("s", KEY, 1, DIALOG)), "{name}");
        }
        let (_, action) = settle(state.clone(), None, Some(&json!({"clicked": true, "confirmed": false})), "s", 9_000);
        assert_eq!(action, None, "nothing is known about the button any more");
        assert_eq!(release(state, 50), State { attempts: 0, key: Some(KEY.into()), episode: 1, due: 50 + IDLE_SECS, ..State::default() });
        assert_eq!(release(State::default(), 50).attempts, 0, "the budget never goes below zero");
        for (session, key, episode, question) in [("a", KEY, 1, "q"), ("b", KEY, 1, "q"), ("a", KEY, 2, "q"), ("a", "other", 1, "q"), ("a", KEY, 1, "r")] {
            assert_eq!(question_key(session, key, episode, question), question_key(session, key, episode, question));
        }
        assert_eq!(question_key("a", KEY, 1, "q").len(), "handoff:".len() + 64);
    }
}
