use super::super::{Channel, Clock, GoalLine, GoalState, Size, Task, TaskLine, decide_task, fold};
use super::super::task::TaskDecision;
use super::*;

const CLOCK: Clock<'static> = Clock { now_ms: 5, at: "t5", new_id: "m-1" };

fn line(from: &str, id: &str) -> TaskLine {
    TaskLine { id: id.into(), goal: GoalLine { from: from.into(), ..GoalLine::default() }, ..TaskLine::default() }
}

fn asks(from: &str) -> TaskLine {
    let question = OwnerAsk { text: "Удалить старую сборку?".into(), options: vec!["Да".into(), "Нет".into()], by: String::new() };
    TaskLine { question: Some(question), ..line(from, "x") }
}

fn said(answer: &str, question: Option<&str>) -> Option<Choice> {
    Some(Choice { answer: answer.into(), question: question.map(Into::into) })
}

/// The file after a change, as the store would write it.
fn after(content: &str, line: TaskLine) -> (String, TaskDecision) {
    let decision = decide_task(&fold(content), "vpn", line, &CLOCK).unwrap();
    let written = decision.line.clone().map_or(String::new(), |line| line + "\n");
    (format!("{content}{written}"), decision)
}

fn item(content: &str) -> Task {
    fold(content).tasks["x"].clone()
}

fn letters(channel: &Channel) -> Vec<(Vec<String>, String)> {
    channel.posts.iter().map(|post| (post.to.clone(), post.text.clone())).collect()
}

const HELD: &str = concat!(r#"{"type":"task","id":"x","from":"lead","text":"build","state":"active","assignee":"worker"}"#, "\n");

#[test]
fn a_question_goes_to_the_coordinator_once_and_the_answer_wakes_whoever_asked() {
    let (file, asked) = after(HELD, asks("worker"));
    assert!(asked.task.needs_owner);
    assert_eq!(item(&file).question.unwrap().by, "worker", "the file alone keeps who asked");
    let sent = letters(&fold(&file));
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, ["coordinator@agent-herder"], "this project has no coordinator");
    assert!(sent[0].1.contains("Удалить старую сборку?") && sent[0].1.contains("Да | Нет"), "{}", sent[0].1);
    let (same, _) = after(&file, asks("worker"));
    assert_eq!(letters(&fold(&same)).len(), 1, "asked again, told once");

    let (file, answered) = after(&file, TaskLine { choice: said("Да", None), ..line("owner", "x") });
    let now = item(&file);
    assert_eq!(now, answered.task);
    assert_eq!((now.needs_owner, &now.question, now.goal.state), (false, &None, GoalState::Active));
    assert_eq!(now.assignee.as_deref(), Some("worker"), "the item stays with its worker");
    assert!(now.goal.note.unwrap().contains("Да"));
    let sent = letters(&fold(&file));
    assert_eq!(sent[1].0, ["worker"]);
    assert!(sent[1].1.contains("Удалить старую сборку?") && sent[1].1.contains("Да"), "{}", sent[1].1);

    let (twice, _) = after(&file, TaskLine { choice: said("Нет", None), ..line("owner", "x") });
    assert_eq!(twice, file, "a second answer changes nothing");
}

#[test]
fn an_item_marked_without_a_question_is_the_coordinators_to_sort_out() {
    let live = concat!(r#"{"type":"address","from":"boss","name":"coordinator","kind":"role","holder":"boss","untilMs":99}"#, "\n");
    let (file, _) = after(&format!("{live}{HELD}"), TaskLine { needs_owner: Some(true), ..line("worker", "x") });
    let sent = letters(&fold(&file));
    assert_eq!(sent[0].0, ["coordinator"]);
    assert!(sent[0].1.contains("no question"), "{}", sent[0].1);
    // The coordinator settles it with its own words, and the worker is woken.
    let mut settled = TaskLine { needs_owner: Some(false), ..line("boss", "x") };
    settled.goal.note = Some("remove that build".into());
    let sent = letters(&fold(&after(&file, settled).0));
    assert_eq!(sent[1].0, ["lead", "worker"]);
    assert!(sent[1].1.contains("remove that build"));
}

#[test]
fn a_stuck_item_moves_on_with_the_answer() {
    for (size, assignee) in [(None, Some("worker")), (Some(Size::M), None)] {
        let stuck = TaskLine { size, goal: GoalLine { state: Some(GoalState::Blocked), ..asks("worker").goal }, ..asks("worker") };
        let (file, _) = after(HELD, stuck);
        let (_, answered) = after(&file, TaskLine { choice: said("Нет", None), ..line("owner", "x") });
        assert_eq!(answered.task.goal.state, GoalState::Open);
        assert_eq!(answered.task.assignee.as_deref(), assignee, "{size:?}: a sized item is handed out again");
    }
}

#[test]
fn a_question_needs_words_and_short_options() {
    let check = |text: &str, options: &[&str]| {
        check_ask(&OwnerAsk { text: text.into(), options: options.iter().map(|o| o.to_string()).collect(), by: String::new() })
    };
    assert_eq!(check("Удалить?", &["Да", "Нет"]), Ok(()));
    assert_eq!(check("Какой адрес?", &[]), Ok(()), "a free answer needs no options");
    for (text, options) in [(" ", vec!["Да"]), ("Удалить?", vec![""]), ("Удалить?", vec!["Да"; MAX_OPTIONS + 1])] {
        assert_eq!(check(text, &options), Err("invalid_question"));
    }
}

#[test]
fn an_answer_has_the_limit_of_any_other_text() {
    let (file, _) = after(HELD, asks("worker"));
    let long = "я".repeat(super::super::MAX_TEXT_BYTES);
    let line = TaskLine { choice: said(&long, None), ..line("owner", "x") };
    assert!(decide_task(&fold(&file), "vpn", line, &CLOCK).is_err());
}

#[test]
fn an_answer_to_an_older_question_changes_nothing() {
    let (file, _) = after(HELD, asks("worker"));
    let answer = |question| after(&file, TaskLine { choice: said("Да", Some(question)), ..line("owner", "x") });
    assert_eq!(answer("Прежний вопрос?").0, file);
    assert!(!answer("Удалить старую сборку?").1.task.needs_owner);
}

#[test]
fn following_an_item_does_not_swallow_its_question_or_answer() {
    let (file, asked) = after(HELD, TaskLine { follow: Some(true), ..asks("lead") });
    assert!(asked.task.question.is_some());
    assert_eq!(asked.task.followers, ["lead"]);
    let answer = TaskLine { choice: said("Да", None), follow: Some(true), ..line("boss", "x") };
    assert!(!after(&file, answer).1.task.needs_owner);
}

#[test]
fn only_a_mark_without_a_question_gets_the_hint() {
    let task = |needs_owner, question| Task { needs_owner, question, ..Task::default() };
    let ask = || asks("a").question;
    for (task, hinted) in [(task(false, None), false), (task(true, ask()), false), (task(true, None), true)] {
        assert_eq!(owner_hint(&task).is_some(), hinted);
    }
}

#[test]
fn options_may_be_null() {
    let ask: OwnerAsk = serde_json::from_str(r#"{"text":"Какой адрес?","options":null}"#).unwrap();
    assert_eq!(ask.options, Vec::<String>::new());
}

#[test]
fn the_owner_can_change_an_answer_and_whoever_asked_hears_of_it() {
    const Q: &str = "Удалить старую сборку?";
    let choose = |file: &str, answer, question| after(file, TaskLine { choice: said(answer, question), ..line("owner", "x") });
    let hands = HELD.replace(r#""assignee":"worker""#, r#""assignee":"herder-hands-1""#);
    for (held, worker) in [(HELD, "worker"), (hands.as_str(), "herder-hands-1")] {
        let (file, _) = choose(&after(held, asks("lead")).0, "Да", Some(Q));
        let known = item(&file).answered.unwrap();
        assert_eq!((known.answer.as_str(), known.ask.options.len(), known.ask.by.as_str()), ("Да", 2, "lead"));
        assert_eq!(choose(&file, "Да", Some(Q)).0, file, "the same answer again changes nothing");
        assert_eq!(choose(&file, "Нет", Some("Другой вопрос?")).0, file, "an old window does not answer another question");

        let (file, _) = choose(&file, "Нет", Some(Q));
        let now = item(&file);
        assert_eq!((now.answered.unwrap().answer.as_str(), now.assignee.as_deref(), now.goal.state), ("Нет", Some(worker), GoalState::Active));
        let sent = letters(&fold(&file)).pop().unwrap();
        assert_eq!(sent.0, ["lead", worker]);
        assert!(sent.1.contains("It was: Да\nNow it is: Нет"), "{}", sent.1);
    }
}

#[test]
fn an_answer_is_known_until_the_item_closes_or_asks_again() {
    let (file, _) = after(&after(HELD, asks("worker")).0, TaskLine { choice: said("Да", None), ..line("owner", "x") });
    let with = |change: TaskLine| item(&after(&file, change).0).answered;
    let goal = |state, note: &str| TaskLine { goal: GoalLine { state, note: Some(note.into()), ..line("worker", "x").goal }, ..line("worker", "x") };
    assert_eq!(with(goal(None, "half done")).unwrap().answer, "Да");
    assert_eq!(with(goal(Some(GoalState::Cancelled), "not needed")), None);
    assert_eq!(with(asks("worker")), None);
}
