use super::super::{Channel, Waits, due_wakes, fold};
use super::*;

const MINUTE: i64 = 60_000;
/// 29.12 09:16 UTC, when the first of seven letters came to one author.
const T0: i64 = 1_798_535_760_000;
const JOIN: &str = r#"{"type":"join","from":"b","session":"s-1"}"#;

fn at(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// A letter herder wrote about `item` to `b`, `minutes` after the first.
fn item(item: &str, open: bool, minutes: i64) -> String {
    let about = serde_json::json!({"item": item, "open": open});
    let post = serde_json::json!({"from": "a", "text": format!("Shared list \"t\", item {item}"), "to": ["b"],
        "tag": "important", "about": about, "at": at(T0 + minutes * MINUTE)});
    post.to_string()
}

fn letter(tag: &str, minutes: i64) -> String {
    serde_json::json!({"from": "c", "text": tag, "to": ["b"], "tag": tag, "at": at(T0 + minutes * MINUTE)}).to_string()
}

fn task(id: &str, state: &str) -> String {
    serde_json::json!({"type": "task", "from": "hands", "id": id, "text": id, "state": state, "assignee": "hands"}).to_string()
}

/// A hand-out offer to `b` for `item`, written `minutes` after the first.
fn offer(item: &str, minutes: i64) -> String {
    let text = format!(
        "Do {item}.\n\nHow to answer: when you start, goal_set {{\"topic\":\"t\",\"me\":\"b\",\"id\":\"{item}\",\"state\":\"active\"}}. When you end, the same with \"state\":\"done\".\n\n{item}: you do this one item of the shared list \"t\"."
    );
    serde_json::json!({"from": "herder-hands-job-1", "text": text, "to": ["b"], "tag": "important", "at": at(T0 + minutes * MINUTE)}).to_string()
}

/// The hand-out's note that `item` went on to another worker.
fn went_on(item: &str, minutes: i64) -> String {
    let text = format!("The item {item} went on to another worker; you need not answer it.");
    serde_json::json!({"from": "herder-hands-job-1", "text": text, "to": ["b"], "tag": "log", "at": at(T0 + minutes * MINUTE)}).to_string()
}

fn channel(lines: &[String]) -> Channel {
    let file = std::iter::once(JOIN.to_owned()).chain(lines.iter().cloned()).collect::<Vec<_>>().join("\n");
    let channel = fold(&file);
    assert!(channel.skipped.is_empty(), "{:?}", channel.skipped);
    channel
}

/// What the waker sees: the letters of the one wake, and how long they wait.
fn wake(lines: &[String]) -> Option<(Vec<u64>, Option<Waits>)> {
    let wakes = due_wakes(&channel(lines), T0 + 30 * MINUTE);
    wakes.into_iter().next().map(|wake| (wake.letters.iter().map(|post| post.seq).collect(), wake.waits))
}

fn gathered(since: i64, first: i64) -> Option<Waits> {
    Some(Waits { since_ms: T0 + since * MINUTE, news: true, gathered_ms: Some(T0 + first * MINUTE) })
}

/// The owner, 29.12: herder's letters about items wait ten minutes for each
/// other and then wake once; a question, a breakage and an answer still wake
/// at once and take the waiting ones along.
#[test]
fn letters_about_items_are_gathered_into_one_wake() {
    let seven: Vec<String> = (0..7).map(|n| item(&format!("i{n}"), false, n * 5)).collect();
    let with = |extra: String| seven.iter().cloned().chain([extra]).collect::<Vec<_>>();
    let question = letter("question", 31);
    let important = letter("important", 31);
    let report = letter("report", 31);
    // (lines, letters in the wake, how they wait)
    let table: Vec<(Vec<String>, Option<(Vec<u64>, Option<Waits>)>)> = vec![
        (seven.clone(), Some(((1..=7).collect(), gathered(0, 0)))),
        (with(question), Some(((1..=8).collect(), None))),
        (with(important), Some(((1..=8).collect(), None))),
        (with(report), Some(((1..=8).collect(), gathered(0, 0)))),
        // The same item three times: once, in its last state.
        (vec![item("x", true, 0), item("x", true, 3), item("x", false, 6)], Some((vec![3], gathered(6, 6)))),
        // It came back to `b`, and the hand-out runs it again: nothing to say.
        (vec![item("x", true, 0), task("x", "active")], None),
        (vec![item("x", true, 0), task("x", "active"), item("y", false, 2)], Some((vec![2], gathered(2, 2)))),
        // Still open: the letter stays.
        (vec![item("x", true, 0), task("x", "open")], Some((vec![1], gathered(0, 0)))),
        // That it is over goes even when it runs again.
        (vec![item("x", false, 0), task("x", "active")], Some((vec![1], gathered(0, 0)))),
        (vec![letter("report", 0), item("x", false, 4)], Some((vec![1, 2], gathered(0, 4)))),
    ];
    for (lines, expected) in table {
        assert_eq!(wake(&lines), expected, "{lines:#?}");
    }
}

/// The owner, 31.12: a bundle held an offer together with the letter that
/// took the item back and gave it to another worker. An offer whose item
/// already went on is left out, together with the note that says so; a note
/// alone still tells the reader the item went on.
#[test]
fn an_offer_that_went_on_is_left_out_with_its_note() {
    let cases: Vec<(Vec<String>, Option<Vec<u64>>)> = vec![
        (vec![offer("x", 0), went_on("x", 1)], None),
        (vec![offer("x", 0), went_on("x", 1), letter("important", 2)], Some(vec![3])),
        (vec![offer("x", 0)], Some(vec![1])),
        (vec![went_on("x", 0)], Some(vec![1])),
        // A task in the delivery topic with the same id does not withdraw an offer.
        (
            vec![offer("x", 0).replace(r#"\"topic\":\"t\""#, r#"\"topic\":\"plan\""#), task("x", "active")],
            Some(vec![1]),
        ),
        // Item news and actionable offers are independent in either order.
        (vec![item("x", false, 0), offer("x", 1)], Some(vec![1, 2])),
        (vec![offer("x", 0), item("x", false, 1)], Some(vec![1, 2])),
        // Another hand-out can use the same item id for a different topic.
        (vec![offer("x", 0), went_on("x", 1).replace("herder-hands-job-1", "herder-hands-job-2")], Some(vec![1, 2])),
        (vec![offer("x", 0), went_on("y", 1)], Some(vec![1, 2])),
        // A later offer after the note is not the one that went on.
        (vec![went_on("x", 0), offer("x", 1)], Some(vec![1, 2])),
        // The taken-back offer and note are gone; the newer offer is live.
        (vec![offer("x", 0), went_on("x", 1), offer("x", 2), offer("y", 3)], Some(vec![3, 4])),
        // A note to a different worker must not cancel our offer.
        (vec![offer("x", 0), went_on("x", 1).replace(r#""to":["b"]"#, r#""to":["c"]"#)], Some(vec![1])),
        // A second unmatched note remains visible.
        (vec![offer("x", 0), went_on("x", 1), went_on("x", 2), letter("important", 3)], Some(vec![3, 4])),
    ];
    for (lines, wanted) in cases {
        let got = wake(&lines).map(|(seqs, _)| seqs);
        assert_eq!(got, wanted, "{lines:#?}");
    }
}

#[test]
fn a_question_about_an_item_is_no_item_news() {
    let mut post: serde_json::Value = serde_json::from_str(&item("x", false, 0)).unwrap();
    post["tag"] = "question".into();
    assert_eq!(wake(&[post.to_string()]), Some((vec![1], None)));
}

#[test]
fn the_newest_letter_of_an_item_is_kept_and_the_order_stays() {
    let channel = channel(&[item("x", false, 0), item("y", false, 1), item("x", false, 2), letter("report", 3)]);
    let letters: Vec<&Post> = channel.posts.iter().collect();
    let seqs: Vec<u64> = carried(&channel, letters).iter().map(|post| post.seq).collect();
    assert_eq!(seqs, [2, 3, 4]);
}

#[test]
fn carried_leaves_out_an_offer_and_its_note_when_the_item_went_elsewhere() {
    let channel = channel(&[
        offer("x", 0),
        offer("y", 1),
        went_on("y", 2),
        letter("important", 3),
        went_on("x", 4),
    ]);
    let letters = channel.posts.iter().collect();
    let seqs: Vec<u64> = carried(&channel, letters).iter().map(|post| post.seq).collect();
    assert_eq!(seqs, [4]);
}
