use super::super::goal::GoalLine;
use super::super::task::{Clock, TaskLine};
use super::super::{decide_task, fold, offers};
use super::*;

fn item(id: &str, more: &str) -> String {
    format!("{{\"type\":\"task\",\"id\":\"{id}\",\"from\":\"lead\",\"text\":\"do {id}\"{more}}}\n")
}

/// api and ui come after schema, release after both; docs stands alone.
fn plan() -> String {
    [
        item("docs", r#","size":"S""#),
        item("schema", r#","size":"M""#),
        item("api", r#","after":["Schema"],"size":"L""#),
        item("ui", r#","after":["schema"],"size":"S""#),
        item("release", r#","after":["api","ui"],"size":"S""#),
    ]
    .concat()
}

fn close(file: &str, id: &str, state: GoalState, by: &str) -> (String, Vec<String>) {
    let line = TaskLine {
        id: id.into(),
        goal: GoalLine {
            from: by.into(),
            state: Some(state),
            note: Some(format!("result of {id}")),
            ..GoalLine::default()
        },
        ..TaskLine::default()
    };
    let clock = Clock { now_ms: 5, at: "t5", new_id: "m" };
    let decided = decide_task(&fold(file), "t", line, &clock).unwrap();
    (format!("{file}{}\n", decided.line.unwrap()), decided.released)
}

fn offered(file: &str) -> Vec<String> {
    let channel = fold(file);
    assert!(channel.skipped.is_empty(), "{file}");
    offers(&channel, "me", 0).iter().map(|task| task.id.clone()).collect()
}

#[test]
fn only_work_that_can_start_is_offered_and_the_longest_chain_goes_first() {
    let file = plan();
    assert_eq!(offered(&file), ["schema", "docs"]);
    let chains = chains(&fold(&file));
    let of = |id: &str| chains[id];
    assert_eq!((of("schema"), of("api"), of("ui"), of("release"), of("docs")), (7, 5, 2, 1, 1));
}

#[test]
fn what_the_owner_notices_goes_first_and_tidying_last() {
    let items = [
        item("split", r#","gain":"tidy","due":"1970-01-01""#),
        item("plain", ""),
        item("button", r#","gain":"owner""#),
        item("api", r#","gain":"tidy""#),
        item("page", r#","gain":"owner","after":["API"]"#),
    ]
    .concat();
    // The page needs the api, so the api is worth as much; an overdue split still waits.
    assert_eq!(offered(&items), ["api", "button", "plain", "split"]);
    let long: String = (0..2000).map(|n| item(&format!("n{n}"), &format!(r#","after":["n{}"]"#, n + 1))).collect();
    assert_eq!(gains(&fold(&(long + &item("n2000", r#","gain":"tidy""#))))["n2000"], Gain::Upkeep, "a long chain, in one pass");
    let line = |gain| TaskLine { id: "split".into(), gain, goal: GoalLine { from: "me".into(), note: Some("n".into()), ..GoalLine::default() }, ..TaskLine::default() };
    let clock = Clock { now_ms: 5, at: "t5", new_id: "m" };
    let after = |gain| decide_task(&fold(&items), "t", line(gain), &clock).unwrap().task.gain;
    assert_eq!((after(None), after(Some(Gain::Owner))), (Some(Gain::Tidy), Some(Gain::Owner)));
}

#[test]
fn closing_an_item_releases_what_waited_only_for_it() {
    let (file, released) = close(&plan(), "schema", GoalState::Done, "me");
    assert_eq!(released, ["api", "ui"]);
    assert_eq!(offered(&file), ["api", "ui", "docs"]);
    let (file, released) = close(&file, "ui", GoalState::Done, "me");
    assert_eq!(released, Vec::<String>::new());
    let (file, released) = close(&file, "api", GoalState::Cancelled, "me");
    assert_eq!(released, ["release"], "a cancelled item holds nobody");
    assert_eq!(offered(&file), ["docs", "release"]);
}

#[test]
fn whoever_waits_gets_one_letter_with_the_results_when_the_work_can_start() {
    let team = "{\"type\":\"join\",\"from\":\"dot\",\"areas\":[\"*\"]}\n";
    let filed = |file: &str, id: &str, after: Option<&str>| {
        let line = TaskLine {
            id: id.into(),
            after: after.map(|id| vec![id.into()]),
            goal: GoalLine { from: "lead".into(), text: Some(format!("do {id}")), ..GoalLine::default() },
            ..TaskLine::default()
        };
        let clock = Clock { now_ms: 5, at: "t5", new_id: id };
        let decided = decide_task(&fold(file), "t", line, &clock).unwrap();
        (format!("{file}{}\n", decided.line.unwrap()), decided.asked)
    };
    let (file, asked) = filed(team, "first", None);
    assert_eq!(asked.as_deref(), Some("dot"));
    let (file, asked) = filed(&file, "second", Some("first"));
    assert_eq!(asked, None, "nobody is woken for work that cannot start");
    let (file, _) = filed(&file, "third", Some("first"));
    let count = |file: &str| fold(file).posts.len();
    let before = count(&file);
    let (file, _) = close(&file, "first", GoalState::Done, "helper");
    let channel = fold(&file);
    assert!(channel.skipped.is_empty(), "{file}");
    let letters: Vec<_> = channel.posts[before..].iter().filter(|post| post.to == ["dot"]).collect();
    assert_eq!(letters.len(), 2, "one for each released item");
    assert!(letters[0].text.contains("do second") && letters[0].text.contains("first (done): result of first"));
    let ids: BTreeSet<_> = channel.posts.iter().map(|post| &post.id).collect();
    assert_eq!(ids.len(), channel.posts.len());

    let (alone, _) = filed(&filed(team, "a", None).0, "b", Some("a"));
    let before = count(&alone);
    let (alone, released) = close(&alone, "a", GoalState::Done, "dot");
    let own = fold(&alone).posts[before..].iter().filter(|post| post.to == ["dot"]).count();
    assert_eq!((released, own), (vec!["b".to_owned()], 0), "the answer tells the one who closed it");
}

#[test]
fn a_mistake_in_the_plan_stops_nothing_and_is_told() {
    let file = [
        item("a", r#","after":["b"]"#),
        item("b", r#","after":["a"]"#),
        item("self", r#","after":["self"]"#),
        item("typo", r#","after":["nothing"]"#),
        item("c", r#","after":["a"]"#),
    ]
    .concat();
    assert_eq!(offered(&file), ["a", "b", "self", "typo"]);
    let channel = fold(&file);
    let hint = |id: &str| plan_hint(&channel, &channel.tasks[id]).unwrap_or_default();
    assert!(hint("a").starts_with("b: waits for this item"));
    assert!(hint("self").starts_with("self: waits for this item"));
    assert!(hint("typo").starts_with("nothing: no such item"));
    assert_eq!(hint("c"), "");
}

#[test]
fn taken_or_reopened_work_keeps_its_state() {
    let taken = format!("{}{}", plan(), r#"{"type":"task","id":"api","from":"me","state":"active"}"#);
    let channel = fold(&taken);
    assert_eq!(standing(&channel, &channel.tasks["api"], 0), Standing::Held, "taking it early is allowed");
    let freed = format!("{}{}", plan(), r#"{"type":"task","id":"api","from":"me","after":[]}"#);
    assert!(offered(&freed).contains(&"api".into()));
}

/// `ui` belongs to dot and waits for `api`, both filed at 08:00.
fn waiting() -> String {
    let at = r#","at":"2026-12-25T08:00:00Z""#;
    [item("api", at), item("ui", &format!(r#","after":["api"],"assignee":"dot"{at}"#))].concat()
}

#[test]
fn an_edit_that_frees_an_item_wakes_its_assignee() {
    let edit = |by: &str, after: Vec<String>| {
        let line = TaskLine {
            id: "ui".into(),
            after: Some(after),
            goal: GoalLine { from: by.into(), ..GoalLine::default() },
            ..TaskLine::default()
        };
        decide_task(&fold(&waiting()), "t", line, &Clock { now_ms: 5, at: "t5", new_id: "m" }).unwrap().asked
    };
    assert_eq!(edit("lead", vec![]).as_deref(), Some("dot"));
    assert_eq!(edit("lead", vec!["api".into(), "typo".into()]), None, "it still waits");
    assert_eq!(edit("dot", vec![]), None, "no letter to oneself");
}

#[test]
fn the_time_to_answer_starts_when_the_work_can_start() {
    let closed = r#"{"type":"task","id":"api","from":"me","state":"done","note":"n","at":"2026-12-25T12:00:00Z"}"#;
    let channel = fold(&format!("{}{closed}\n", waiting()));
    let at = |time: &str| standing(&channel, &channel.tasks["ui"], super::super::deferred::parse_due(time).unwrap());
    assert_eq!(at("2026-12-25T12:59:00Z"), Standing::Asked);
    assert_eq!(at("2026-12-25T13:00:00Z"), Standing::Free);
}

/// The author plans once: a step that others build on does not wake them, the
/// last one does.
#[test]
fn only_the_end_of_a_chain_asks_the_author_to_check() {
    let file = item("schema", "") + &item("api", r#","after":["schema"]"#);
    let letters = |file: &str| file.matches("closed the item").count();
    let (file, _) = close(&file, "schema", GoalState::Done, "worker");
    assert_eq!(letters(&file), 0, "{file}");
    let (file, _) = close(&file, "api", GoalState::Done, "worker");
    assert_eq!(letters(&file), 1, "{file}");
}
