use super::super::{Channel, decide_task, due_lines, fold};
use super::*;
use serde_json::{Value, json};

/// 2026-12-27T19:00:00Z
const NOW: i64 = 1_798_398_000_000;

fn at(now_ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(now_ms).unwrap().to_rfc3339()
}

/// The file after a call, and what the call decided.
fn after(file: &str, line: Value, now_ms: i64) -> (String, super::super::task::TaskDecision) {
    let at = at(now_ms);
    let mut line: TaskLine = serde_json::from_value(line).unwrap();
    line.goal.at = Some(at.clone());
    let clock = Clock { now_ms, at: &at, new_id: "m" };
    let decided = decide_task(&fold(file), "t", line, &clock).unwrap();
    let written = decided.line.clone().map_or(String::new(), |line| line + "\n");
    let file = format!("{file}{written}");
    let channel = fold(&file);
    assert!(channel.skipped.is_empty(), "{file}");
    assert_eq!(channel.tasks[&task_key(&decided.task.id)], decided.task, "the file says the same as the answer");
    (file, decided)
}

fn made(assignee: Value) -> String {
    let event = json!({"from":"waits","id":"e","text":"44 is up","follow":true,"assignee":assignee});
    after("", event, NOW).0
}

fn letters(channel: &Channel) -> Vec<(Vec<String>, &str)> {
    channel.posts.iter().map(|post| (post.to.clone(), post.text.as_str())).collect()
}

#[test]
fn a_new_event_is_work_that_somebody_else_does() {
    for (assignee, state, worker, standing) in [
        (json!("fixer"), Value::Null, Some("fixer"), GoalState::Active),
        (Value::Null, Value::Null, None, GoalState::Active),
        (Value::Null, json!("open"), None, GoalState::Open),
    ] {
        let event = json!({"from":"waits","id":"e","text":"44 is up","follow":true,"assignee":assignee,"state":state});
        let (_, new) = after("", event, NOW);
        assert_eq!((new.task.assignee.as_deref(), new.task.goal.state), (worker, standing));
        assert_eq!(new.task.followers, ["waits"]);
        assert_eq!(follow_hint(&new.task).is_some(), worker.is_none());
    }
}

#[test]
fn following_changes_nothing_else_and_does_not_look_like_work() {
    let file = made(json!("fixer"));
    let later = NOW + 1000;
    for call in [
        json!({"from":"b","id":"E","follow":true}),
        json!({"from":"b","id":"e","follow":true,"assignee":""}),
        json!({"from":"b","id":"e","follow":true,"text":"other words","assignee":"c","state":"active"}),
        json!({"from":"b","id":"e","follow":true,"text":"other words","state":"open"}),
    ] {
        let (_, joined) = after(&file, call, later);
        let before = &fold(&file).tasks["e"];
        assert_eq!(joined.task, Task { followers: vec!["waits".into(), "b".into()], ..before.clone() });
        assert_eq!(fold(&joined.line.unwrap()).posts.len(), 0, "the worker knows already");
    }
    // Without an id the same words are the same event.
    let (file, first) = after("", json!({"from":"a","id":"","text":"x is up","follow":true}), NOW);
    let (_, second) = after(&file, json!({"from":"b","id":"","text":"x is up","follow":true}), NOW);
    assert_eq!((second.task.id, second.task.followers), (first.task.id, vec!["a".into(), "b".into()]));
}

#[test]
fn a_later_follower_may_name_the_worker_nobody_knew() {
    let file = made(Value::Null);
    let (file, named) = after(&file, json!({"from":"b","id":"e","follow":true,"assignee":"fixer"}), NOW);
    assert_eq!(named.asked.as_deref(), Some("fixer"));
    let channel = fold(&file);
    let (to, text) = letters(&channel).pop().unwrap();
    assert_eq!(to, ["fixer"]);
    assert!(text.contains("Waiting for it: waits, b") && text.contains("doing this now"), "{text}");
}

#[test]
fn the_worker_of_an_ordinary_item_hears_once_that_others_wait() {
    let file = after("", json!({"from":"w","id":"e","text":"mine","state":"active"}), NOW).0;
    let file = after(&file, json!({"from":"a","id":"e","follow":true}), NOW).0;
    let file = after(&file, json!({"from":"b","id":"e","follow":true}), NOW).0;
    let channel = fold(&file);
    let letters = letters(&channel);
    assert_eq!(letters.len(), 1, "{letters:?}");
    assert_eq!(letters[0].0, ["w"]);
    assert!(channel.posts[0].tag.unwrap().can_wait(), "no reason to wake a worker that sleeps");
}

#[test]
fn a_worker_that_follows_its_own_item_still_hears_of_the_first_other() {
    let own = json!({"from":"w","id":"e","text":"mine","state":"active","follow":true});
    let file = after(&after("", own, NOW).0, json!({"from":"a","id":"e","follow":true}), NOW).0;
    assert_eq!(letters(&fold(&file)).pop().unwrap().0, ["w"]);
    let nobody = after(&made(Value::Null), json!({"from":"b","id":"e","follow":true,"assignee":""}), NOW + 1).1;
    assert_eq!(nobody.task.goal.at, Some(at(NOW)), "still nobody named, still silent");
}

#[test]
fn however_many_wait_the_worker_is_told() {
    let ids = (0..200).map(|n| format!("{n:0>128}"));
    let file = ids.fold(made(Value::Null), |file, id| {
        file + &json!({"type":"task","from":id,"id":"e","follow":true}).to_string() + "\n"
    });
    let (file, named) = after(&file, json!({"from":"lead","id":"e","assignee":"fixer"}), NOW);
    assert_eq!(named.asked.as_deref(), Some("fixer"));
    assert!(letters(&fold(&file)).pop().unwrap().1.contains("and 191 more"));
}

#[test]
fn the_letters_stand_before_the_change_they_tell_of() {
    // A write that breaks off then repeats a letter and never loses one.
    let (_, over) = after(&made(json!("fixer")), json!({"from":"fixer","id":"e","state":"done","note":"ok"}), NOW);
    let line = over.line.unwrap();
    let kinds: Vec<bool> = line.lines().map(|line| line.contains(r#""type":"task""#)).collect();
    assert_eq!(kinds, [false, true], "{line}");
}

#[test]
fn only_news_is_told() {
    let file = after(&made(json!("fixer")), json!({"from":"b","id":"e","follow":true}), NOW).0;
    let both = || vec!["waits".to_owned(), "b".to_owned()];
    for (call, told, word) in [
        (json!({"from":"fixer","id":"e","todos":[{"text":"x"}]}), vec![], ""),
        (json!({"from":"fixer","id":"e","state":"active"}), vec![], ""),
        (json!({"from":"fixer","id":"e","note":"half"}), both(), "not over yet"),
        (json!({"from":"fixer","id":"e","state":"blocked","note":"no disk"}), both(), "stuck"),
        (json!({"from":"fixer","id":"e","state":"cancelled"}), both(), "may not have happened"),
        (json!({"from":"fixer","id":"e","state":"done","note":"ok"}), both(), "is over"),
        (json!({"from":"b","id":"e","state":"done","note":"saw it"}), vec!["waits".into()], "is over"),
    ] {
        let (file, decided) = after(&file, call.clone(), NOW);
        assert_eq!(decided.told, told, "{call}");
        if !told.is_empty() {
            let channel = fold(&file);
            let (to, text) = letters(&channel).pop().unwrap();
            assert_eq!(to, told);
            assert!(text.contains(word), "{call}: {text}");
        }
    }
}

#[test]
fn false_news_is_taken_back_but_a_new_event_starts_without_the_old_followers() {
    let closed = after(&made(json!("fixer")), json!({"from":"fixer","id":"e","state":"done","note":"ok"}), NOW).0;
    let (_, again) = after(&closed, json!({"from":"site","id":"e","state":"open","assignee":"fixer","note":"still down"}), NOW);
    assert_eq!(again.told, ["waits"]);
    let anew = json!({"from":"b","id":"e","text":"44 is up","follow":true,"state":"active","assignee":""});
    let (_, anew) = after(&closed, anew, NOW);
    assert_eq!((anew.task.followers, anew.told), (vec!["b".to_owned()], vec![]));
    let (_, late) = after(&closed, json!({"from":"b","id":"e","follow":true}), NOW);
    assert_eq!((late.line, late.task.followers), (None, vec!["waits".to_owned()]));
    let (file, more) = after(&closed, json!({"from":"fixer","id":"e","note":"and faster"}), NOW);
    assert_eq!(more.told, ["waits"]);
    assert!(!letters(&fold(&file)).pop().unwrap().1.contains("not over yet"));
    // Whoever has had enough is not woken when it opens again.
    let (_, gone) = after(&closed, json!({"from":"waits","id":"e","follow":false}), NOW);
    assert!(gone.line.is_some() && gone.task.followers.is_empty() && gone.task.goal.state == GoalState::Done);
}

#[test]
fn a_worker_that_vanished_is_reported_once() {
    let remind = |file: &str, now_ms: i64| {
        let at = at(now_ms);
        let lines = due_lines(&fold(file), "t", &Clock { now_ms, at: &at, new_id: "d" });
        (lines.iter().fold(file.to_owned(), |file, line| format!("{file}{line}\n")), lines.len())
    };
    // Whoever begins to follow does not make the silence shorter.
    let file = after(&made(json!("fixer")), json!({"from":"b","id":"e","follow":true}), NOW + HOLD_MS / 2).0;
    assert_eq!(remind(&file, NOW + HOLD_MS - 1).1, 0);
    let (file, count) = remind(&file, NOW + HOLD_MS);
    assert_eq!(count, 1);
    let channel = fold(&file);
    assert_eq!(letters(&channel).pop().unwrap().0, ["waits", "b", "fixer"]);
    assert_eq!(remind(&file, NOW + 2 * HOLD_MS).1, 0);
    let (file, _) = after(&file, json!({"from":"fixer","id":"e","state":"active"}), NOW + 2 * HOLD_MS);
    assert_eq!(remind(&file, NOW + 3 * HOLD_MS).1, 1, "a new silence");
    let alone = after("", json!({"from":"w","id":"e","text":"mine","state":"active"}), NOW).0;
    assert_eq!(remind(&alone, NOW + HOLD_MS).1, 0, "nobody waits");
}
