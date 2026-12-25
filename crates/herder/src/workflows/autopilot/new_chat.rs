//! A task that goes on in a new chat. ChatGPT may stop giving a chat its tools: from some turn on the executor does not
//! see them, repeated requests change nothing, and a new chat of the same account has them at once. The leader names
//! that with `new_chat`; the run ends without a report, and the new chat starts with the goal and what is done.
use super::{ChatRecord, effect_receipt::NOT_SENT, finish, tick::{Effect, Intent}};
use crate::adapters::chatgpt::{autopilot_review::Verdict, prompt_fit::{QUESTION_UNITS, elide}};
use crate::auth::identity::ConnectionIdentity;
use crate::mcp::{catalog, transport::ApplicationPort};
use crate::workflows::run_view::{create_error_text, session_ref_from_create_content};
use serde_json::Value;

/// New chats in a row for one task. After that the tool is missing for another reason, and a person is asked.
pub const MAX_MOVES: u32 = 2;
pub use crate::adapters::chatgpt::autopilot_loop::MOVED;
pub const NOT_OPENED: &str = "новый чат для продолжения не открылся";
const HEAD: &str = "Продолжение задачи в новом чате, перенос ";
/// What the text about the work done takes at most, in units; the goal gets the rest.
const NEXT_UNITS: usize = 4_000;

/// Pure: how many times the task has already moved, from the first line herder writes into a new chat.
fn moves(hint: Option<&str>) -> u32 {
    hint.and_then(|hint| hint.trim_start().strip_prefix(HEAD))
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|count| count.parse().ok())
        .unwrap_or(0)
}

/// Pure: the first message of the new chat. It fits one message of the page.
pub fn first_message(goal: &str, next: &str, moved: u32) -> String {
    let next = elide(next, NEXT_UNITS);
    let goal = elide(goal, QUESTION_UNITS - NEXT_UNITS);
    format!("/autopilot\n{HEAD}{moved}.\n\n{goal}\n\nУже сделано и что дальше:\n{next}")
}

/// Pure: the verdict as it counts for this run. When the task has used up its moves, `new_chat` asks the person.
fn allowed(verdict: Verdict, hint: Option<&str>) -> Verdict {
    match verdict {
        Verdict::NewChat(next) if moves(hint) >= MAX_MOVES => {
            Verdict::Blocked(format!("исполнитель не видит нужный инструмент и после {MAX_MOVES} новых чатов. Последнее: {next}"))
        }
        verdict => verdict,
    }
}

/// Pure: the new chat a `new_chat` verdict asks for, read from the record before its run is cleared.
fn effect(verdict: &Verdict, chat: &ChatRecord) -> Option<Effect> {
    let Verdict::NewChat(next) = verdict else { return None };
    let start = &chat.active.as_ref()?.start;
    let goal = chat.runtime.run.as_ref()?.goal.as_deref()?;
    Some(Effect::OpenChat {
        run_key: start.manual_key.clone(),
        text: first_message(goal, next, moves(start.hint.as_deref()) + 1),
        fallback: finish::effect(chat, NOT_OPENED).map(Box::new),
    })
}

/// Pure: the leader's verdict as it counts for the run of `chat`, and the new chat it asks for.
pub fn prepared(verdict: Verdict, chat: &ChatRecord) -> (Verdict, Option<Effect>) {
    let hint = chat.active.as_ref().and_then(|active| active.start.hint.as_deref());
    let verdict = allowed(verdict, hint);
    let open = effect(&verdict, chat);
    (verdict, open)
}

/// Pure: the effects of the review with the new chat after the stop of the old run. A verdict that did not end the
/// run (a late one) opens nothing.
pub fn followed(effects: Vec<Effect>, open: Option<Effect>) -> Vec<Effect> {
    let moved = effects.iter().any(|effect| matches!(effect, Effect::StopRun { reason, .. } if reason == MOVED));
    effects.into_iter().chain(open.filter(|_| moved)).collect()
}

/// Pure: the report that takes the place of a new chat that never opened. None for any other callback.
pub fn report(intent: &Intent) -> Option<Intent> {
    let Effect::OpenChat { run_key, fallback, .. } = &intent.effect else { return None };
    let effect = fallback.as_deref()?.clone();
    Some(Intent { key: format!("{run_key}:finish"), effect, receipt: None, attempts: 0 })
}

/// Pure: the create request of the new chat. The key makes a repeated request the same creation.
fn request(instance: &str, key: &str, text: &str) -> catalog::Request {
    catalog::Request::Create(catalog::Create::Create {
        on_complete: Some(catalog::OnComplete::None),
        sender: None,
        settings: None,
        instance_ref: instance.to_owned(),
        project_ref: None,
        model: None,
        reasoning_effort: None,
        service_tier: None,
        prompt: text.to_owned(),
        attachments: None,
        request_key: key.to_owned(),
    })
}

/// Pure: the outcome of one create call. Only an answer that names both effects as none has reached nothing.
fn outcome(content: Option<&Value>) -> Result<(), String> {
    let Some(content) = content else { return Err("new chat not opened: no answer; repeated with the same key".into()) };
    if session_ref_from_create_content(content).is_some() {
        return Ok(());
    }
    let error = create_error_text(content).unwrap_or_else(|| "no session in the answer".into());
    let nothing = |part: &Value| part["effect"] == "none";
    if nothing(content) || nothing(&content["create"]) && nothing(&content["prompt"]) {
        return Err(format!("{NOT_SENT}new chat refused ({error}); asked again on the next minute"));
    }
    Err(format!("new chat not confirmed ({error}); repeated with the same key"))
}

/// Effect: one create call on the account's instance.
pub async fn create(port: &dyn ApplicationPort, identity: &ConnectionIdentity, instance: &str, key: &str, text: &str) -> Result<(), String> {
    let received = port.call(identity, request(instance, key, text)).await;
    outcome(received.as_ref().and_then(|result| result.structured_content.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::attachment::BROWSER_MESSAGE_UNITS;
    use serde_json::json;

    #[test]
    fn autopilot_new_chat_moves_table() {
        let moved = first_message("цель", "шаг", 2);
        for (hint, expected) in [(None, 0), (Some("доведи до PR"), 0), (moved.strip_prefix("/autopilot\n"), 2), (Some("Продолжение задачи в новом чате, перенос x"), 0)] {
            assert_eq!(moves(hint), expected, "{hint:?}");
        }
    }

    #[test]
    fn autopilot_new_chat_first_message_fits_the_page() {
        let long = "я".repeat(30_000);
        let text = first_message(&long, &long, 1);
        assert!(text.encode_utf16().count() <= BROWSER_MESSAGE_UNITS);
    }

    #[test]
    fn autopilot_new_chat_outcome_table() {
        let cases = [
            ("no answer", None, Some(false)),
            ("opened", Some(json!({"create": {"effect": "confirmed", "session_ref": "session:new"}})), None),
            ("queued", Some(json!({"_herder_create_task": "t", "state": "queued"})), Some(false)),
            ("unknown", Some(json!({"code": "outcome_unknown", "effect": "unknown"})), Some(false)),
            ("not sent", Some(json!({"code": "create_not_sent", "create": {"effect": "none"}, "prompt": {"effect": "none"}})), Some(true)),
            ("chat made, prompt not sent", Some(json!({"create": {"effect": "unknown"}, "prompt": {"effect": "none"}})), Some(false)),
        ];
        for (name, content, refused) in cases {
            let got = outcome(content.as_ref()).err().map(|error| error.starts_with(NOT_SENT));
            assert_eq!(got, refused, "{name}");
        }
    }
}
