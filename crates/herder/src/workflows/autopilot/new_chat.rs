//! A task that goes on in a new chat. ChatGPT may stop giving a chat its tools: from some turn on the executor does not
//! see them, repeated requests change nothing, and a new chat of the same account has them at once. The leader names
//! that with `new_chat`; the run ends without a report, and the new chat starts with the goal and what is done.
use super::{ChatRecord, effect_receipt::NOT_SENT, finish, text_runs, session_edge, tick::{Effect, Intent}};
use crate::adapters::chatgpt::{autopilot_review::{TASK_CONSTRAINTS_RULE, Verdict}, prompt_fit::{QUESTION_UNITS, cost, elide}};
use crate::auth::identity::ConnectionIdentity;
use crate::mcp::{catalog, transport::ApplicationPort};
use crate::workflows::run_view::{create_error_text, session_ref_from_create_content};
use serde_json::Value;

/// New chats in a row for one task. After that the tool is missing for another reason, and a person is asked.
pub const MAX_MOVES: u32 = 2;
pub use crate::adapters::chatgpt::autopilot_loop::MOVED;
pub const NOT_OPENED: &str = "новый чат для продолжения не подтверждён";
const ORIGINAL: &str = "Исходная задача владельца (JSON): ";
const HEAD: &str = "Продолжение задачи в новом чате, перенос ";
/// What the text about the work done takes at most, in units; the goal gets the rest.
const NEXT_UNITS: usize = 4_000;

/// Pure: how many times the task has already moved, from the text of the command that opened this chat.
pub fn moves(opening: Option<&str>) -> u32 {
    opening.and_then(|text| text_runs::task(text).strip_prefix(HEAD))
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|count| count.parse().ok())
        .unwrap_or(0)
}

/// Pure: the first message of the new chat. It fits one message of the page.
pub fn first_message(goal: &str, next: &str, moved: u32) -> String {
    moved_message(None, None, goal, next, moved)
}

/// Read only the dedicated first field of a herder-generated move, never the leader's summary.
pub(super) fn original_task(body: &str) -> Option<String> {
    let mut lines = body.lines();
    lines.next()?.strip_prefix(HEAD)?;
    serde_json::from_str(lines.next()?.strip_prefix(ORIGINAL)?).ok()
}

fn moved_message(opening: Option<&str>, task: Option<&str>, goal: &str, next: &str, moved: u32) -> String {
    let original = task.map_or_else(String::new, |task| {
        format!("{ORIGINAL}{}\n{TASK_CONSTRAINTS_RULE}\n", serde_json::json!(task))
    });
    let budget = QUESTION_UNITS.saturating_sub(cost(&original));
    let next = elide(next, NEXT_UNITS.min(budget / 2));
    let goal = elide(goal, budget.saturating_sub(cost(&next)));
    let body = format!("{HEAD}{moved}.\n{original}\n{goal}\n\nУже сделано и что дальше (только если разрешено задачей):\n{next}");
    format!("/autopilot\n{}", text_runs::followup(opening, &body))
}

/// Pure: the verdict as it counts for this run. When the task has used up its moves, `new_chat` asks the person.
fn allowed(verdict: Verdict, moved: u32) -> Verdict {
    match verdict {
        Verdict::NewChat(next) if moved >= MAX_MOVES => {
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
        text: moved_message(text_runs::opening(start), start.task().as_deref(), goal, next, start.moves + 1),
        fallback: finish::effect(chat, NOT_OPENED).map(Box::new),
    })
}

/// Pure: the leader's verdict as it counts for the run of `chat`, and the new chat it asks for.
pub fn prepared(verdict: Verdict, chat: &ChatRecord) -> (Verdict, Option<Effect>) {
    let verdict = allowed(verdict, chat.active.as_ref().map_or(0, |active| active.start.moves));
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
    Some(Intent { key: format!("{run_key}:finish"), effect, receipt: None, attempts: 0, handed: None })
}

/// Pure: the create request of the new chat. The key makes a repeated request the same creation.
fn request(instance: &str, key: &str, text: &str, model: Option<&str>) -> catalog::Request {
    catalog::Request::Create(catalog::Create::Create {
        parent: None,
        on_complete: Some(catalog::OnComplete::None),
        sender: None,
        settings: None,
        instance_ref: instance.to_owned(),
        project_ref: None,
        model: model.map(str::to_owned),
        reasoning_effort: None,
        service_tier: None,
        prompt: text.to_owned(),
        attachments: None,
        request_key: key.to_owned(),
    })
}

/// What one create call has done.
#[derive(Debug, PartialEq)]
enum Opened {
    /// The chat has its first message.
    Started,
    /// The chat is there and its first message was not sent; it goes into this session.
    Empty(String),
}

/// Pure: the outcome of one create call. Only an answer that names both effects as none has reached nothing. A first
/// message with an unknown outcome is asked about again with the same key, never sent again.
fn outcome(content: Option<&Value>) -> Result<Opened, String> {
    let Some(content) = content else { return Err("new chat not opened: no answer; repeated with the same key".into()) };
    let nothing = |part: &Value| part["effect"] == "none";
    let prompt = &content["prompt"];
    if let Some((session, _)) = session_ref_from_create_content(content) {
        return match prompt["effect"].as_str() {
            Some("none") => Ok(Opened::Empty(session)),
            Some("unknown" | "pending") => Err(format!("first message of the new chat {session} not confirmed; asked again with the same key")),
            _ => Ok(Opened::Started),
        };
    }
    let error = create_error_text(content).unwrap_or_else(|| "no session in the answer".into());
    if nothing(content) || nothing(&content["create"]) && nothing(prompt) {
        return Err(format!("{NOT_SENT}new chat refused ({error}); asked again on the next minute"));
    }
    Err(format!("new chat not confirmed ({error}); repeated with the same key"))
}

/// Pure: a failed first message leaves the key of the creation: a new key would open one more chat.
fn first_message_error(error: &str) -> String {
    format!("first message of the new chat: {}", error.strip_prefix(NOT_SENT).unwrap_or(error))
}

/// Effect: one create call on the account's instance, and the first message when the chat came up without it.
pub async fn create(port: &dyn ApplicationPort, identity: &ConnectionIdentity, instance: &str, key: &str, text: &str, model: Option<&str>) -> Result<(), String> {
    let received = port.call(identity, request(instance, key, text, model)).await;
    match outcome(received.as_ref().and_then(|result| result.structured_content.as_ref()))? {
        Opened::Started => Ok(()),
        Opened::Empty(session) => {
            let sent = session_edge::send(port, identity, &session, &format!("{key}:first"), text, model).await;
            sent.map(|_| ()).map_err(|error| first_message_error(&error))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::attachment::BROWSER_MESSAGE_UNITS;
    use serde_json::json;

    #[test]
    fn autopilot_new_chat_moves_table() {
        let written = moved_message(Some("@run h:/work\ntask"), Some("Only CI may build.\nNo local tests."), "goal", "next", 2);
        assert!(written.starts_with("/autopilot\n@run h:/work\n"));
        let sent = crate::application::text_commands::ask::with_instruction(&written);
        assert_eq!(moves(sent.strip_prefix("/autopilot\n")), 2);
        let body = text_runs::task(sent.strip_prefix("/autopilot\n").unwrap());
        for (text, expected) in [
            (body, Some("Only CI may build.\nNo local tests.")),
            ("an ordinary task", None),
            ("Продолжение задачи в новом чате, перенос 1.\nInvalid field", None),
        ] {
            assert_eq!(original_task(text).as_deref(), expected);
        }
        let moved = first_message("цель", "шаг", 2);
        for (opening, expected) in [(None, 0), (Some("доведи до PR"), 0), (moved.strip_prefix("/autopilot\n"), 2), (Some("Продолжение задачи в новом чате, перенос x"), 0)] {
            assert_eq!(moves(opening), expected, "{opening:?}");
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
        let made = |prompt: Value| Some(json!({"create": {"effect": "confirmed", "session_ref": "session:new"}, "prompt": prompt}));
        let cases = [
            ("no answer", None, Some(false)),
            ("opened", made(json!({"outcome": "confirmed"})), None),
            ("first message going", made(json!({"effect": "pending", "status": "working"})), Some(false)),
            ("first message unknown", made(json!({"code": "outcome_unknown", "effect": "unknown"})), Some(false)),
            ("queued", Some(json!({"_herder_create_task": "t", "state": "queued"})), Some(false)),
            ("unknown", Some(json!({"code": "outcome_unknown", "effect": "unknown"})), Some(false)),
            ("not sent", Some(json!({"code": "create_not_sent", "create": {"effect": "none"}, "prompt": {"effect": "none"}})), Some(true)),
            ("chat made, prompt not sent", Some(json!({"create": {"effect": "unknown"}, "prompt": {"effect": "none"}})), Some(false)),
        ];
        for (name, content, refused) in cases {
            let got = outcome(content.as_ref()).err().map(|error| error.starts_with(NOT_SENT));
            assert_eq!(got, refused, "{name}");
        }
        let empty = outcome(made(json!({"code": "adapter_refused", "effect": "none"})).as_ref());
        assert_eq!(empty, Ok(Opened::Empty("session:new".into())));
    }

    #[test]
    fn autopilot_new_chat_first_message_never_spends_the_creation_key() {
        for (error, expected) in [(format!("{NOT_SENT}adapter_refused"), "first message of the new chat: adapter_refused"), ("busy".into(), "first message of the new chat: busy")] {
            assert_eq!(first_message_error(&error), expected);
        }
    }
}
