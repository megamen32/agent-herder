//! A task that goes on in a new chat. ChatGPT may stop giving a chat its tools, or see them and call nothing: repeated
//! requests change little, and a new chat of the same account works. The leader names that with `new_chat`, or herder has
//! seen it itself (`idle_turn`); the run ends without a report, and the new chat starts with the goal and what is done.
use super::{ChatRecord, Start, declared::claims_end, effect_receipt::NOT_SENT, finish, session_edge, tick::{Effect, Intent, Run, apply}};
use crate::adapters::chatgpt::{
    Role,
    autopilot_loop::{Event, MAX_IDLE_TURNS, review_event},
    autopilot_review::Verdict,
    prompt_fit::{QUESTION_UNITS, elide, units},
};
use crate::auth::identity::ConnectionIdentity;
use crate::domain::attachment::BROWSER_MESSAGE_UNITS;
use crate::mcp::{catalog, transport::ApplicationPort};
use crate::workflows::run_view::{create_error_text, session_ref_from_create_content};
use serde_json::Value;

/// New chats in a row for one task when no read says whether they called a tool. After that the tool is missing for another
/// reason, and a person is asked.
pub const MAX_MOVES: u32 = 2;
/// New chats in a row that herder saw call nothing. With `wait_s` between them they span most of a day: on 26.12.2026 nearly
/// every chat was quiet for five hours, on 28.12 one of eight.
const MAX_QUIET_CHATS: u32 = 24;
/// New chats of one task in all, also when they work: a task that ends in none of them needs a person.
const MAX_CHATS: u32 = 40;
/// Quiet chats in a row the task leaves without a new question: the leader has just said that the work needs the tool.
const UNASKED_MOVES: u32 = 3;
/// Minutes before the new chat number N in a row (from 0); every later one waits an hour.
const WAITS_MIN: [u64; 8] = [0, 0, 0, 2, 5, 10, 20, 30];
pub use crate::adapters::chatgpt::autopilot_loop::MOVED;
pub const NOT_OPENED: &str = "новый чат для продолжения не подтверждён";
const HEAD: &str = "Продолжение задачи в новом чате, перенос ";
const IN_ALL: &str = ", всего ";
/// What the text about the work done takes at most, in units; the goal gets the rest.
const NEXT_UNITS: usize = 4_000;
/// What the last report of a chat that worked takes beside them.
const WORKED_UNITS: usize = 3_000;

/// How far a task has moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Moves {
    /// New chats in a row since the last one that called a tool.
    pub row: u32,
    /// New chats in all.
    pub total: u32,
}

impl Moves {
    /// Pure: the count of the next chat. A chat that has called a tool starts the row anew.
    fn next(self, worked: bool) -> Self {
        Self { row: if worked { 1 } else { self.row + 1 }, total: self.total + 1 }
    }
}

/// Pure: the count in the text of the command that opened a chat; None when no move opened it.
fn moves_of(opening: &str) -> Option<Moves> {
    let number = |text: &str| text.split(|c: char| !c.is_ascii_digit()).next().and_then(|digits| digits.parse().ok());
    let line = opening.strip_prefix(HEAD)?.lines().next()?;
    let row = number(line)?;
    Some(Moves { row, total: line.split_once(IN_ALL).and_then(|(_, total)| number(total)).unwrap_or(row) })
}

/// Pure: how many times in a row the task has already moved, from the text of the command that opened this chat.
pub fn moves(opening: Option<&str>) -> u32 {
    opening.and_then(moves_of).map_or(0, |moves| moves.row)
}

/// Pure: seconds before the new chat number `row` in a row is opened.
fn wait_s(row: u32) -> u64 {
    usize::try_from(row).ok().and_then(|row| WAITS_MIN.get(row)).copied().unwrap_or(60) * 60
}

/// Pure: the message that opens a chat. It fits one message of the page.
fn opening(moves: Moves, body: &str) -> String {
    let text = |body: &str| format!("/autopilot\n{HEAD}{}{IN_ALL}{}.\n\n{body}", moves.row, moves.total);
    let whole = text(body);
    if units(&whole) <= BROWSER_MESSAGE_UNITS { whole } else { text(&elide(body, BROWSER_MESSAGE_UNITS - 200)) }
}

fn with_next(goal: &str, next: &str) -> String {
    format!("{goal}\n\nУже сделано и что дальше:\n{}", elide(next, NEXT_UNITS))
}

/// Pure: the first message of the new chat. `worked` is the last report of the old chat about a turn with calls.
pub fn first_message(goal: &str, next: &str, worked: Option<&str>, moves: Moves) -> String {
    let body = with_next(&elide(goal, QUESTION_UNITS - NEXT_UNITS), next);
    let report = worked.map(|report| format!("\n\nПоследний отчёт прошлого чата о сделанном:\n{report}")).unwrap_or_default();
    opening(moves, &format!("{body}{report}"))
}

/// Pure: what is kept of a report for the next chat.
pub fn kept(report: &str) -> String {
    elide(report, WORKED_UNITS)
}

/// What the run knows of its chat when it may leave it.
#[derive(Clone, Copy, Debug)]
struct Standing {
    moves: Moves,
    /// The chat has called a tool.
    worked: bool,
    /// Turns without a call in a row, the last one included.
    idle_turns: usize,
    /// The task is text alone: files of the old chat do not go into a new one.
    portable: bool,
}

/// Pure: the count of the chat of this start.
fn moves_so_far(start: &Start) -> Moves {
    let total = start.preceding.first().and_then(|message| moves_of(&message.text)).map_or(0, |moves| moves.total);
    Moves { row: start.moves, total: total.max(start.moves) }
}

fn standing(start: &Start, run: &Run) -> Standing {
    Standing {
        moves: moves_so_far(start),
        worked: run.state.worked.is_some(),
        idle_turns: run.state.idle_turns,
        portable: start.preceding.iter().all(|message| message.role != Role::User || message.attachments.is_empty()),
    }
}

/// Pure: the verdict as it counts for a chat that calls nothing. One more correction there is a turn lost: once the short
/// words are spent, the correction opens a new chat instead.
fn meant(verdict: Verdict, chat: Standing) -> Verdict {
    match verdict {
        Verdict::NewChat(_) if !chat.portable => {
            Verdict::Blocked("новый чат не может безопасно перенести вложения".into())
        }
        Verdict::Continue(next) if chat.portable && chat.idle_turns > MAX_IDLE_TURNS => Verdict::NewChat(next),
        verdict => verdict,
    }
}

/// Pure: the verdict as it counts for this run. When the task has used up its moves, `new_chat` asks the person.
fn allowed(verdict: Verdict, chat: Standing) -> Verdict {
    let limit = if chat.idle_turns > 0 { MAX_QUIET_CHATS } else { MAX_MOVES };
    let spent = chat.moves.total >= MAX_CHATS || !chat.worked && chat.moves.row >= limit;
    match verdict {
        Verdict::NewChat(next) if spent => {
            Verdict::Blocked(format!("исполнитель не видит или не вызывает нужный инструмент и после {} новых чатов. Последнее: {next}", chat.moves.total))
        }
        verdict => verdict,
    }
}

/// Pure: the task in the words that opened this chat, when they did and carry no file.
fn own_words(start: &Start) -> Option<&str> {
    match start.preceding.as_slice() {
        [task] if task.id == start.command_id && task.attachments.is_empty() => Some(&task.text),
        _ => None,
    }
}

/// Pure: the body of the message a move opened this chat with.
fn moved_body(words: &str) -> Option<&str> {
    moves_of(words)?;
    words.split_once("\n\n").map(|(_, body)| body)
}

/// Pure: the message that opens the next chat after the leader's `new_chat`. While this chat has done nothing at all, the
/// task goes on in its own words: a goal retold in every chat would lose a little each time.
fn next_opening(start: &Start, run: &Run, next: &str) -> Option<String> {
    let chat = standing(start, run);
    let moves = chat.moves.next(chat.worked);
    let untouched = !chat.worked && run.human.is_empty() && chat.idle_turns > run.state.corrections.len();
    if let Some(words) = own_words(start).filter(|_| untouched) {
        return Some(opening(moves, &moved_body(words).map_or_else(|| with_next(words, next), str::to_owned)));
    }
    Some(first_message(run.goal.as_deref()?, next, run.state.worked.as_deref(), moves))
}

/// Pure: the message that opens the next chat when the first answer of this one called nothing and the leader need not be
/// asked again: a move opened the chat, so the work is known to need its tool. After a few such chats the leader is asked.
pub(super) fn again(chat: &ChatRecord) -> Option<String> {
    let start = &chat.active.as_ref()?.start;
    let first = chat.runtime.run.as_ref()?.expected_user.is_none();
    let body = own_words(start).and_then(moved_body)?;
    let moves = moves_so_far(start);
    (first && (1..=UNASKED_MOVES).contains(&moves.row) && moves.total < MAX_CHATS).then(|| opening(moves.next(false), body))
}

/// Pure: the new chat with this first message, read from the record before its run is cleared.
fn open(chat: &ChatRecord, text: &str) -> Option<Effect> {
    let start = &chat.active.as_ref()?.start;
    Some(Effect::OpenChat { run_key: start.manual_key.clone(), text: text.to_owned(), fallback: finish::effect(chat, NOT_OPENED).map(Box::new) })
}

/// Pure: the effects of a step with the new chat after the stop of the old run. A step that did not end the run (a wait,
/// a late verdict) opens nothing.
fn followed(effects: Vec<Effect>, open: Option<Effect>) -> Vec<Effect> {
    let moved = effects.iter().any(|effect| matches!(effect, Effect::StopRun { reason, .. } if reason == MOVED));
    effects.into_iter().chain(open.filter(|_| moved)).collect()
}

/// The task leaves the chat after the answer `id`, at once or after the wait of its next chat.
pub(super) fn leave(chat: &mut ChatRecord, id: String, text: String, at: u64) -> Vec<Effect> {
    let open = open(chat, &text);
    let row = text.strip_prefix("/autopilot\n").and_then(moves_of).map_or(0, |moves| moves.row);
    followed(apply(chat, Event::MoveChat { id, text, wait_s: wait_s(row), at }), open)
}

/// The run after the leader's verdict about the result `result_id`.
pub(super) fn judged(chat: &mut ChatRecord, result_id: String, verdict: Verdict, at: u64) -> Vec<Effect> {
    let (Some(active), Some(run)) = (chat.active.as_ref(), chat.runtime.run.as_ref()) else { return vec![] };
    let known = standing(&active.start, run);
    let verdict = allowed(meant(verdict, known), known);
    if let Verdict::NewChat(next) = &verdict
        && let Some(text) = next_opening(&active.start, run, next)
    {
        return leave(chat, result_id, text, at);
    }
    let event = review_event(result_id, verdict, run.human.len(), claims_end(run), at);
    apply(chat, event)
}

/// A minute of a run that waits for no turn: a wait may be over, and the wait for a new chat ends in that chat.
pub(super) fn ticked(chat: &mut ChatRecord, at: u64) -> Vec<Effect> {
    let resume = chat.runtime.run.as_ref().and_then(|run| run.state.resume.as_ref());
    let open = resume.filter(|resume| resume.new_chat).and_then(|resume| open(chat, &resume.text));
    followed(apply(chat, Event::Tick { at }), open)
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
    use serde_json::json;

    fn count(row: u32, total: u32) -> Moves {
        Moves { row, total }
    }

    #[test]
    fn autopilot_new_chat_moves_table() {
        let moved = first_message("цель", "шаг", None, count(2, 7));
        for (opening, expected) in [(None, 0), (Some("доведи до PR"), 0), (moved.strip_prefix("/autopilot\n"), 2), (Some("Продолжение задачи в новом чате, перенос x"), 0)] {
            assert_eq!(moves(opening), expected, "{opening:?}");
        }
        for (text, expected) in [
            (moved.strip_prefix("/autopilot\n").unwrap(), Some(count(2, 7))),
            ("Продолжение задачи в новом чате, перенос 1.\n\nцель, всего 9 шагов", Some(count(1, 1))),
            ("доведи до PR", None),
        ] {
            assert_eq!(moves_of(text), expected, "{text}");
        }
        assert_eq!([count(2, 7).next(false), count(2, 7).next(true)], [count(3, 8), count(1, 8)], "a chat that worked starts the row anew");
    }

    #[test]
    fn autopilot_new_chat_first_message_fits_the_page() {
        let long = "я".repeat(30_000);
        for text in [first_message(&long, &long, Some(&kept(&long)), count(1, 1)), opening(count(1, 1), &long)] {
            assert!(units(&text) <= BROWSER_MESSAGE_UNITS);
        }
        let whole = "строка\n".repeat(3_000);
        assert!(opening(count(1, 1), &whole).ends_with(&whole), "a task that fits is not cut");
    }

    #[test]
    fn autopilot_new_chat_waits_grow_to_an_hour_and_span_most_of_a_day() {
        assert_eq!([1, 2, 3, 4, 7, 8, 24].map(|row| wait_s(row) / 60), [0, 0, 2, 5, 30, 60, 60]);
        let hours = (1..=MAX_QUIET_CHATS).map(wait_s).sum::<u64>() / 3600;
        assert!((12..24).contains(&hours), "{hours}");
    }

    #[test]
    fn autopilot_new_chat_verdict_table() {
        let next = || "шаг".to_owned();
        let chat = |row, total, worked, idle_turns| Standing { moves: count(row, total), worked, idle_turns, portable: true };
        let spent = MAX_IDLE_TURNS + 1;
        for (name, verdict, chat, expected) in [
            ("the leader's word stands while the short words are not spent", Verdict::Continue(next()), chat(0, 0, true, 1), "continue"),
            ("one more correction to a chat that calls nothing", Verdict::Continue(next()), chat(0, 0, true, spent), "new_chat"),
            ("the files of the task stay behind", Verdict::Continue(next()), Standing { portable: false, ..chat(0, 0, true, spent) }, "continue"),
            ("a leader new_chat with files is blocked", Verdict::NewChat(next()), Standing { portable: false, ..chat(0, 0, true, 0) }, "blocked"),
            ("the task is done", Verdict::Done, chat(0, 0, true, spent), "done"),
            ("a person is needed", Verdict::Blocked(next()), chat(0, 0, true, spent), "blocked"),
            ("nobody knows whether the chats call", Verdict::NewChat(next()), chat(MAX_MOVES, MAX_MOVES, false, 0), "blocked"),
            ("the chats are seen to call nothing", Verdict::NewChat(next()), chat(MAX_MOVES, MAX_MOVES, false, 1), "new_chat"),
            ("the last quiet chat", Verdict::NewChat(next()), chat(MAX_QUIET_CHATS, MAX_QUIET_CHATS, false, 1), "blocked"),
            ("a chat that worked starts the row anew", Verdict::NewChat(next()), chat(MAX_MOVES, 9, true, 0), "new_chat"),
            ("the last chat of a task", Verdict::NewChat(next()), chat(1, MAX_CHATS, true, 0), "blocked"),
        ] {
            let got = match allowed(meant(verdict, chat), chat) {
                Verdict::Continue(_) => "continue",
                Verdict::NewChat(_) => "new_chat",
                Verdict::Blocked(_) => "blocked",
                Verdict::Done => "done",
                _ => "other",
            };
            assert_eq!(got, expected, "{name}");
        }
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
