//! A turn that ended without a single tool call, in an account whose executor works through an app. On the level Instant the
//! site lets some turns think and some not, and only a turn that thinks calls the app; the text of the message does not
//! decide it (live 24-28.12.2026). A chat that begins without a call stays so in about eight cases of nine, while a new chat
//! of the same minutes calls; a chat that has worked may come back after a short word.
use super::{ChatRecord, NormalizedMessage, declared::claims_end, new_chat, tick::{Effect, apply}};
use crate::adapters::chatgpt::autopilot_loop::Event;
#[cfg(test)]
pub use crate::adapters::chatgpt::autopilot_loop::CALL_NOW;
pub use crate::adapters::chatgpt::autopilot_loop::MAX_IDLE_TURNS;

/// What happens after a finished turn.
#[derive(Debug, PartialEq)]
enum Step {
    /// Its answer is a result: the leader judges it.
    Judge,
    /// The executor is told to call its tool.
    CallNow,
    /// The task goes on in a new chat, which opens with this text.
    Move(String),
}

/// Pure: whether the finished turn called nothing although it should have. `app`: the settings name the app the executor works
/// through. `tools`: whether the turn called anything, when the read knows. `claimed`: the executor called its goal done or blocked.
fn quiet(app: bool, tools: Option<bool>, claimed: bool) -> bool {
    app && tools == Some(false) && !claimed
}

/// Pure: the step after a turn. `first`: it is the first answer of the chat. `again`: the text that opens the next chat when
/// the leader need not be asked for it. `idle_turns`: the turns without a call in a row before this one.
fn step(quiet: bool, first: bool, again: Option<String>, idle_turns: usize) -> Step {
    match again {
        _ if !quiet => Step::Judge,
        Some(text) => Step::Move(text),
        None if !first && idle_turns < MAX_IDLE_TURNS => Step::CallNow,
        None => Step::Judge,
    }
}

/// The run after its executor has finished a turn with `answer`.
pub(super) fn finished(chat: &mut ChatRecord, answer: NormalizedMessage, fingerprint: String, at: u64) -> Vec<Effect> {
    let app = chat.runtime.app;
    let again = new_chat::again(chat);
    let Some(run) = chat.runtime.run.as_mut() else { return vec![] };
    let quiet = quiet(app, answer.tools, claims_end(run));
    let step = step(quiet, run.expected_user.is_none(), again, run.state.idle_turns);
    if step == Step::CallNow {
        return apply(chat, Event::TurnWithoutCall { id: answer.id, at });
    }
    run.state.idle_turns = if app && answer.tools == Some(false) { run.state.idle_turns + 1 } else { 0 };
    if answer.tools == Some(true) {
        run.state.worked = Some(new_chat::kept(&answer.text));
    }
    run.result = answer.text;
    match step {
        Step::Move(text) => new_chat::leave(chat, answer.id, text, at),
        _ => apply(chat, Event::ResultCompleted { id: answer.id, fingerprint, at }),
    }
}

/// Pure: the question to the leader, which begins with what herder saw when the last turns called nothing. The executor's
/// own words («приложение недоступно») read like a reason to ask a person.
pub(super) fn noted(idle_turns: usize, prompt: String) -> String {
    if idle_turns == 0 {
        return prompt;
    }
    format!("herder видел сам: ходов подряд без единого вызова инструмента: {idle_turns}. ChatGPT видит приложение, но не вызывает его; просьбы в этом же чате почти не помогают, а в новом чате вызовы снова идут. Если цель достигнута, это done. Если оставшейся работе нужен инструмент, верни new_chat: назови, что уже сделано и где это лежит, и следующий шаг. continue возвращай, только если инструмент ей не нужен. То, что инструмент не вызван или назван недоступным, не причина для blocked.\n\n{prompt}")
}

#[test]
fn table_only_a_turn_known_to_have_called_nothing_is_quiet() {
    for (name, app, tools, claimed, expected) in [
        ("nothing called", true, Some(false), false, true),
        ("a tool was called", true, Some(true), false, false),
        ("unknown", true, None, false, false),
        ("no app in the settings", false, Some(false), false, false),
        ("the end of the work needs no call", true, Some(false), true, false),
    ] {
        assert_eq!(quiet(app, tools, claimed), expected, "{name}");
    }
}

#[test]
fn table_the_step_after_a_turn() {
    let text = || Some("next".to_owned());
    for (name, quiet, first, again, idle_turns, expected) in [
        ("a turn with calls", false, false, None, 0, Step::Judge),
        ("a first answer with calls in a moved chat", false, true, text(), 0, Step::Judge),
        ("the first answer of the task: it may need no tool", true, true, None, 0, Step::Judge),
        ("the first answer of a chat the task has moved to", true, true, text(), 0, Step::Move("next".into())),
        ("a chat in the middle of its work", true, false, None, 0, Step::CallNow),
        ("the last word", true, false, None, MAX_IDLE_TURNS - 1, Step::CallNow),
        ("the words are spent", true, false, None, MAX_IDLE_TURNS, Step::Judge),
    ] {
        assert_eq!(step(quiet, first, again, idle_turns), expected, "{name}");
    }
}

#[test]
fn the_leader_hears_of_turns_without_a_call_only_when_there_were_any() {
    assert_eq!(noted(0, "вопрос".into()), "вопрос");
    let prompt = noted(3, "вопрос".into());
    assert!(prompt.contains("вызова инструмента: 3.") && prompt.ends_with("\n\nвопрос"), "{prompt}");
}
