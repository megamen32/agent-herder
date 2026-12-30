use super::super::channel::fold;
use super::*;
use serde_json::json;

fn lesson(id: &str) -> Lesson {
    Lesson { key: format!("lessons/{id}"), text: format!("rule {id}"), source: None }
}

fn task(id: &str) -> Task {
    Task { id: id.into(), ..Task::default() }
}

fn finished(with: &[&str], without: &[&str], again: u32, worked_ms: i64) -> Trial {
    let keys = |ids: &[&str]| ids.iter().map(|id| format!("lessons/{id}")).collect();
    Trial { with: keys(with), without: keys(without), again, worked_ms, started_ms: None, finished: Some(true) }
}

#[test]
fn a_project_gets_its_own_lessons_and_the_common_ones() {
    let records = [
        Memory { id: "own".into(), kind: MemoryKind::Lesson, ..Memory::default() },
        Memory { id: "limit".into(), kind: MemoryKind::Fact, ..Memory::default() },
    ];
    let keys = |topic: &str| -> Vec<String> {
        fitting(topic, lessons(topic, &records), &[lesson("all")]).into_iter().map(|lesson| lesson.key).collect()
    };
    assert_eq!(memory_project(COMMON), "common");
    assert_eq!(memory_project("p"), "p");
    assert_eq!(lessons("common", &records)[0].key, "lessons/own");
    assert_eq!(keys("p"), ["p/own", "lessons/all"]);
    assert_eq!(keys(COMMON), ["lessons/all"], "the common topic does not count twice");
}

#[test]
fn half_of_the_items_get_a_lesson_and_lessons_are_drawn_apart() {
    let fitting = [lesson("one"), lesson("two")];
    let mut both = [0; 4];
    for n in 0..1000 {
        let (with, without) = halves("p", &task(&format!("item-{n}")), &fitting);
        assert_eq!(with.len() + without.len(), 2);
        let has = |id: &str| usize::from(with.contains(&format!("lessons/{id}")));
        both[has("one") * 2 + has("two")] += 1;
    }
    assert!(both.iter().all(|count| (200..300).contains(count)), "{both:?}");
    assert_eq!(halves("p", &task("Item-1"), &fitting), halves("p", &task("item-1"), &fitting));
}

#[test]
fn an_item_tries_at_most_five_lessons_and_every_lesson_gets_its_turn() {
    let fitting: Vec<Lesson> = (0..8).map(|n| lesson(&n.to_string())).collect();
    let mut seen = std::collections::BTreeSet::new();
    for n in 0..50 {
        let (with, without) = halves("p", &task(&n.to_string()), &fitting);
        assert_eq!(with.len() + without.len(), 5);
        seen.extend(with);
    }
    assert_eq!(seen.len(), 8);
}

#[test]
fn a_started_item_keeps_its_half_and_a_retired_lesson_is_not_read() {
    let trial = finished(&["old", "one"], &["two"], 0, 0);
    let started = Task { trial: Some(trial), ..task("a") };
    let fitting = [lesson("one"), lesson("two"), lesson("new")];
    assert_eq!(advice("p", &started, &fitting), "\n- rule one");
    assert_eq!(advice("p", &task("a"), &[]), "");
    let given = advice("p", &task("a"), &fitting);
    let kept = begin("p", &task("a"), &fitting, 7).unwrap();
    assert_eq!(given.matches("rule").count(), kept.with.len(), "what is read is what is written down");
}

#[test]
fn a_trial_counts_tries_and_time_in_work() {
    let fitting = [lesson("one")];
    assert_eq!(begin("p", &task("a"), &[], 0), None);
    let start = |trial: Option<Trial>, now| begin("p", &Task { trial, ..task("a") }, &fitting, now);
    let first = start(None, 100).unwrap();
    let raised = end(&first, Try::Raised, 1, 160);
    assert_eq!((raised.again, raised.worked_ms, raised.finished), (2, 60, None));
    let second = start(Some(raised), 1000).unwrap();
    let lost = end(&second, Try::Lost, 0, 9000);
    assert_eq!((lost.again, lost.worked_ms, lost.finished), (2, 60, None), "no answer says nothing");
    let done = end(&start(Some(lost), 10_000).unwrap(), Try::Done, 0, 10_040);
    assert_eq!((done.again, done.worked_ms, done.finished), (2, 100, Some(true)));
    let reopened = start(Some(done), 20_000).unwrap();
    assert_eq!((reopened.again, reopened.finished), (3, None), "the end did not hold");
    assert_eq!(end(&reopened, Try::GaveUp, 0, 20_000).finished, Some(false));
}

#[test]
fn only_a_worker_of_the_hand_out_starts_a_trial() {
    let file = r#"{"type":"task","id":"a","from":"lead","text":"do","size":"S"}"#;
    let lesson = lesson("x");
    for (from, state, starts) in [("herder-hands-1", "active", true), ("herder-hands-1", "open", false), ("lead", "active", false)] {
        let line = || serde_json::from_value(json!({"id":"A","from":from,"state":state})).unwrap();
        let got = taken(&fold(file), "p", line(), std::slice::from_ref(&lesson), 5);
        assert_eq!(got.trial.as_ref().and_then(|trial| trial.started_ms), starts.then_some(5), "{from} {state}");
        // Saying again that it is in work is not another start.
        let held = format!(r#"{{"type":"task","id":"a","from":"lead","text":"do","state":"active","assignee":"{from}"}}"#);
        assert_eq!(taken(&fold(&held), "p", line(), std::slice::from_ref(&lesson), 5).trial, None);
    }
}

#[test]
fn the_comparison_counts_finished_items_of_each_half() {
    let trials = [
        finished(&["one"], &["two"], 0, 60_000),
        finished(&["one"], &[], 2, 180_000),
        Trial { finished: Some(false), ..finished(&["one"], &[], 0, 240_000) },
        Trial { finished: None, ..finished(&["one"], &[], 9, 0) },
        finished(&[], &["gone"], 1, 0),
    ];
    let rows = compare(&[lesson("one"), lesson("two"), lesson("new")], &trials);
    let keys: Vec<_> = rows.iter().map(|row| (row.key.as_str(), row.text.is_some())).collect();
    assert_eq!(keys, [("lessons/gone", false), ("lessons/new", true), ("lessons/one", true), ("lessons/two", true)]);
    assert_eq!(rows[2].with, Half { items: 3, trouble: 2, minutes: 3 });
    assert_eq!(rows[2].without, Half::default());
    assert_eq!(rows[3].without, Half { items: 1, trouble: 0, minutes: 1 });
}

#[test]
fn a_verdict_needs_enough_items_and_a_sure_difference() {
    let half = |items, trouble| Half { items, trouble, minutes: 0 };
    for (with, without, expected) in [
        (half(29, 0), half(29, 29), Verdict::Early),
        (half(100, 20), half(100, 30), Verdict::Early),
        (half(400, 80), half(400, 120), Verdict::Helps),
        (half(400, 120), half(400, 80), Verdict::Harms),
        (half(400, 118), half(400, 120), Verdict::NoDifference),
        (half(400, 0), half(400, 0), Verdict::NoDifference),
        (half(0, 0), half(0, 0), Verdict::Early),
    ] {
        assert_eq!(verdict(with, without), expected, "{with:?} {without:?}");
    }
}
