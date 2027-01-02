use super::super::channel::fold;
use super::*;
use serde_json::json;

const MIN: i64 = 60_000;

fn at(minute: i64) -> String {
    chrono::DateTime::from_timestamp_millis(minute * MIN).unwrap().to_rfc3339()
}

fn join(id: &str, session: &str) -> String {
    format!("{{\"type\":\"join\",\"from\":\"{id}\",\"session\":\"{session}\"}}\n")
}

fn item(id: &str, assignee: &str, state: &str, more: &str) -> String {
    format!("{{\"type\":\"task\",\"id\":\"{id}\",\"from\":\"lead\",\"text\":\"do {id}\",\"assignee\":\"{assignee}\",\"state\":\"{state}\"{more}}}\n")
}

#[test]
fn table_the_first_free_member_of_the_place() {
    let dots = ["pro100-dot".to_owned(), "maha-dot".to_owned()];
    let taken_room = json!({"page":{"messages":[{"role":"user","timestamp":at(0),"text":"/take"}]}});
    for (case, roadmap, agents, rooms, wanted) in [
        ("both bound, the first is free", join("pro100-dot", "chatgpt:a"), join("maha-dot", "chatgpt:b"), json!({}), [None, None]),
        ("joined without a session wakes nobody", "{\"type\":\"join\",\"from\":\"pro100-dot\"}\n".to_owned(), join("maha-dot", "chatgpt:b"), json!({}), [Some(ASLEEP), None]),
        ("an open item anywhere keeps it busy", join("pro100-dot", "chatgpt:a") + &item("x", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))), join("maha-dot", "chatgpt:b"), json!({}), [None, None]),
        ("one asked for over an hour ago is still its next work", join("pro100-dot", "chatgpt:a") + &item("x", "pro100-dot", "open", &format!(r#","at":"{}""#, at(-31))), join("maha-dot", "chatgpt:b"), json!({}), [None, None]),
        ("one asked for over a day ago and never answered does not", join("pro100-dot", "chatgpt:a") + &item("x", "pro100-dot", "open", &format!(r#","at":"{}""#, at(-1411))), join("maha-dot", "chatgpt:b"), json!({}), [None, None]),
        ("one without a time does not either", join("pro100-dot", "chatgpt:a") + &item("x", "pro100-dot", "open", ""), join("maha-dot", "chatgpt:b"), json!({}), [None, None]),
        ("waiting for another item or a date", join("pro100-dot", "chatgpt:a") + &item("first", "lead", "open", "")
            + &item("x", "pro100-dot", "open", r#","after":["first"]"#), join("maha-dot", "chatgpt:b")
            + &item("y", "maha-dot", "open", r#","due":"2030-01-01""#), json!({}), [None, None]),
        ("so does an active one", join("pro100-dot", "chatgpt:a"), join("maha-dot", "chatgpt:b") + &item("y", "pro100-dot", "active", ""), json!({}), [None, None]),
        ("a closed one does not", join("pro100-dot", "chatgpt:a") + &item("z", "pro100-dot", "done", r#","note":"PR""#), join("maha-dot", "chatgpt:b"), json!({}), [None, None]),
        ("the owner took the room", join("pro100-dot", "chatgpt:a"), join("maha-dot", "chatgpt:b"), json!({"pro100-dot": taken_room}), [Some(TAKEN), None]),
        ("an unreadable room holds nothing", join("pro100-dot", "chatgpt:a"), join("maha-dot", "chatgpt:b"), json!({"pro100-dot": {"code":"source_unavailable"}}), [None, None]),
        ("nobody free", String::new(), item("w", "maha-dot", "open", ""), json!({}), [Some(ASLEEP), Some(ASLEEP)]),
    ] {
        let channels = vec![("roadmap".to_owned(), fold(&roadmap)), ("agents".to_owned(), fold(&agents))];
        let got = seen(&dots, &channels, rooms.as_object().unwrap(), 30 * MIN);
        let why: Vec<_> = got.iter().map(|seen| seen.why).collect();
        assert_eq!(why, wanted, "{case}");
    }
    let channels = vec![("roadmap".to_owned(), fold(&join("pro100-dot", "chatgpt:a"))), ("agents".to_owned(), fold(&join("maha-dot", "chatgpt:b")))];
    let got = seen(&dots, &channels, &Map::new(), 0);
    let bound: Vec<_> = got.iter().map(|seen| (seen.topic.as_deref(), seen.session.as_deref())).collect();
    assert_eq!(bound, [(Some("roadmap"), Some("chatgpt:a")), (Some("agents"), Some("chatgpt:b"))], "the letter goes where it is bound");
    let copied = "{\"type\":\"join\",\"from\":\"pro100-dot\",\"session\":\"chatgpt:a\",\"via\":\"known-elsewhere\"}\n";
    let channels = vec![("plan".to_owned(), fold(copied)), ("roadmap".to_owned(), fold(&join("pro100-dot", "chatgpt:a")))];
    assert_eq!(seen(&dots[..1], &channels, &Map::new(), 0)[0].topic.as_deref(), Some("roadmap"), "not where herder copied it");
}

#[test]
fn the_letter_asks_first_and_says_how_to_answer_right_after() {
    let channel = fold("{\"type\":\"task\",\"id\":\"dot-hand-out\",\"from\":\"lead\",\"text\":\"Fix hand_out.rs startable\\nmore words\"}\n");
    let prompt = format!("dot-hand-out: you do this one item.\n\nFix\n\n{WORK_PART}{LIST_PART}\n\n{ANSWER_PART}\n\nFailed checks:\nbuild");
    let text = letter(&channel.tasks["dot-hand-out"], "plan", "pro100-dot", &prompt, "/srv/p");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Fix hand_out.rs startable", "{text}");
    assert!(lines[3].starts_with(r#"How to answer: when you start, goal_set {"topic":"plan","me":"pro100-dot","id":"dot-hand-out","state":"active"}"#), "{text}");
    for part in ["\"done\"", "\"blocked\"", "PR address", "with the ordinary command from PATH (`cargo test`)", "ALL check runs of the head", "Work in /srv/p on server-100, through GPT Admin (shell:server-100), and follow", "Failed checks:\nbuild"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    for part in [WORK_PART, LIST_PART, ANSWER_PART, "Never compile", "no Rust compiler"] {
        assert!(!text.contains(part), "{part}: {text}");
    }
}

#[test]
fn table_what_the_item_says_about_the_member() {
    let late = "The item a went on to another worker; you need not answer it.".to_owned();
    let back = |note: &str| Step::Back { note: note.into(), late: late.clone() };
    let reply = |minute: i64| format!("{{\"from\":\"pro100-dot\",\"text\":\"on it\",\"replyTo\":1,\"at\":\"{}\"}}\n", at(minute));
    let letter = "{\"from\":\"herder-hands-r\",\"text\":\"Fix\",\"to\":[\"pro100-dot\"]}\n".to_owned();
    for (case, file, letters, now, wanted) in [
        ("just asked", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))), letter.clone(), 9, Step::Wait),
        ("not taken in 30 minutes", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))), letter.clone(), 30, back("pro100-dot did not take it within 30 minutes.")),
        ("a take at 20 minutes keeps the item", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))),
            letter.clone() + &reply(20), 32, Step::Wait),
        ("an answer to the letter counts as taken", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))), letter.clone() + &reply(10), 32, Step::Wait),
        ("then 45 minutes of nothing", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))), letter.clone() + &reply(10), 55, back("pro100-dot took it, then nothing moved for 45 minutes.")),
        ("an answer to another letter still waits before the deadline", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))), letter.clone() + &reply(10).replace("\"replyTo\":1", "\"replyTo\":7"), 29, Step::Wait),
        ("an answer to another letter does not count at the deadline", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))), letter.clone() + &reply(10).replace("\"replyTo\":1", "\"replyTo\":7"), 30, back("pro100-dot did not take it within 30 minutes.")),
        ("active in time", item("a", "pro100-dot", "active", &format!(r#","at":"{}""#, at(5))), letter.clone(), 26, Step::Wait),
        ("halfway", item("a", "pro100-dot", "active", &format!(r#","at":"{}""#, at(5))), letter.clone(), 28,
            Step::Remind { text: "Finish a.\nAnswer done or blocked with what stops you.".into() }),
        ("active, then still", item("a", "pro100-dot", "active", &format!(r#","at":"{}","note":"half""#, at(5))), letter.clone(), 95, back("pro100-dot took it, then nothing moved for 45 minutes. It said: half")),
        ("blocked", item("a", "pro100-dot", "blocked", r#","note":"no access""#), letter.clone(), 1, back("pro100-dot could not do it: no access")),
        ("done with a PR", item("a", "pro100-dot", "done", r#","note":"fixed in https://github.com/o/r/pull/12, green""#), letter.clone(), 1,
            Step::Done { note: "fixed in https://github.com/o/r/pull/12, green".into(), pr: Some("https://github.com/o/r/pull/12".into()) }),
        ("done without one", item("a", "pro100-dot", "done", r#","note":"checked by hand""#), letter.clone(), 1, Step::Done { note: "checked by hand".into(), pr: None }),
        ("given to somebody else", item("a", "owner", "active", ""), letter.clone(), 1, Step::Gone),
        ("gone from the list", String::new(), letter.clone(), 1, Step::Gone),
    ] {
        let channel = fold(&file);
        let given = Given { member: "pro100-dot", given_ms: 0, letter_seq: Some(1), take_ms: TAKE_MS, quiet_ms: QUIET_MS, reminded: false };
        if matches!(wanted, Step::Remind { .. }) {
            assert_eq!(step(channel.tasks.get("a"), &fold(&letters), &Given { reminded: true, ..given }, now * MIN), Step::Wait);
        }
        assert_eq!(step(channel.tasks.get("a"), &fold(&letters), &given, now * MIN), wanted, "{case}");
    }
}

#[test]
fn the_taken_dot_is_reminded_once_and_then_handed_over_at_forty_five() {
    let late = "The item a went on to another worker; you need not answer it.".to_owned();
    let reply = |minute: i64| format!("{{\"from\":\"pro100-dot\",\"text\":\"on it\",\"replyTo\":1,\"at\":\"{}\"}}\n", at(minute));
    let file = item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0)));
    let letters = fold(&("{\"from\":\"herder-hands-r\",\"text\":\"Fix\",\"to\":[\"pro100-dot\"]}\n".to_owned() + &reply(10)));
    let channel = fold(&file);
    let mut reminded = false;
    let mut reminds = 0;
    for (case, now, wanted) in [
        ("22 of silence still waits", 32, Step::Wait),
        ("23 of silence: the one reminder", 33, Step::Remind { text: "Finish a.\nAnswer done or blocked with what stops you.".into() }),
        ("the reminder sent; no second one", 34, Step::Wait),
        ("44 minutes of silence left; still no second one", 54, Step::Wait),
        ("45 of silence: handed over once, reminder or not", 55,
            Step::Back { note: "pro100-dot took it, then nothing moved for 45 minutes.".into(), late: late.clone() }),
    ] {
        let given = Given { member: "pro100-dot", given_ms: 0, letter_seq: Some(1), take_ms: TAKE_MS, quiet_ms: QUIET_MS, reminded };
        let got = step(channel.tasks.get("a"), &letters, &given, now * MIN);
        if matches!(got, Step::Remind { .. }) { reminds += 1; reminded = true; }
        assert_eq!(got, wanted, "{case}");
    }
    assert_eq!(reminds, 1, "exactly one reminder in the whole timeline");
}

#[test]
fn only_a_github_pull_address_is_a_pr() {
    for (text, wanted) in [
        ("PR https://github.com/o/r/pull/3", Some("https://github.com/o/r/pull/3")),
        ("(https://github.com/o/r/pull/3)", Some("https://github.com/o/r/pull/3")),
        ("https://github.com/o/r/issues/3", None),
        ("https://github.com/o/r/pull/", None),
        ("no address", None),
    ] {
        assert_eq!(pr(text).as_deref(), wanted, "{text}");
    }
}

#[test]
fn a_member_holds_six_items_and_the_least_loaded_counts_its_room() {
    let dots = ["pro100-dot".to_owned(), "maha-dot".to_owned()];
    let held = |dot: &str, n: usize| (0..n).map(|i| item(&format!("{dot}-{i}"), dot, "active", "")).collect::<String>();
    let channels = vec![("p".to_owned(), fold(&(join("pro100-dot", "chatgpt:a") + &join("maha-dot", "chatgpt:b")
        + &held("pro100-dot", EACH) + &held("maha-dot", EACH - 4))))];
    let got = seen(&dots, &channels, &Map::new(), 0);
    assert_eq!(got.iter().map(|seen| (seen.why, seen.held)).collect::<Vec<_>>(), [(Some(BUSY), EACH), (None, EACH - 4)]);
    assert_eq!(room(&got), 4);
    assert_eq!(pick(&got).unwrap().id, "maha-dot");
    let channels = vec![("p".to_owned(), fold(&(join("pro100-dot", "chatgpt:a") + &join("maha-dot", "chatgpt:b") + &held("pro100-dot", 1))))];
    assert_eq!(pick(&seen(&dots, &channels, &Map::new(), 0)).unwrap().id, "maha-dot", "the one with less to do");
}

#[test]
fn offer_uses_the_last_wake_of_the_bound_session_even_during_retry() {
    use super::super::mailbox_address::{forward_outcome, Forward};

    let a = join("maha-dot", "chatgpt:a");
    let b = join("pro100-dot", "chatgpt:b");
    let wake = |minute: i64, failed: Option<&str>, unconfirmed: bool| format!("{}\n", json!({
        "type":"wake", "from":"maha-dot", "upTo":0, "atMs":minute * MIN,
        "failed":failed, "unconfirmed":unconfirmed
    }));
    let retry = |minute: i64, session: &str| format!("{}\n", json!({
        "type":"wake_attempt", "from":"maha-dot", "session":session,
        "atMs":minute * MIN, "failed":"node_busy"
    }));
    let busy = wake(5, Some("node_busy"), false);
    let retrying = retry(7, "chatgpt:a");
    let ok = wake(6, None, false);
    let forwarded = forward_outcome(&fold(&a), &Forward {
        target: "other".into(),
        author: "lead".into(),
        text: "A letter already delivered in the source topic".into(),
        tag: None,
        to: vec!["maha-dot".into()],
        nonce: "forward-receipt".into(),
        given_to: Some("maha-dot".into()),
    }, 8 * MIN, &at(8), "forwarded-letter").line.expect("forwarded letter and receipt");
    let rebound = format!("{}\n", json!({
        "type":"join","from":"maha-dot","session":"chatgpt:new","at":at(6)
    }));
    for (case, primary, other, unavailable) in [
        ("no observation", a.clone(), b.clone(), false),
        ("terminal node busy", a.clone() + &busy, b.clone(), true),
        ("retrying node busy", a.clone() + &retrying, b.clone(), true),
        ("retry does not hide a later success", a.clone() + &retrying + &wake(8, None, false), b.clone(), false),
        ("last failure even when not capacity", a.clone() + &wake(6, Some("source_unavailable"), false), b.clone(), true),
        ("later success here", a.clone() + &busy + &ok, b.clone(), false),
        ("later success elsewhere", a.clone() + &busy, b.clone() + &a + &ok, false),
        ("forwarding a receipt is not a later success", a.clone() + &retrying, b.clone() + &a + &forwarded, true),
        ("retry later than success elsewhere", a.clone() + &retrying, b.clone() + &a + &ok, true),
        ("same time conflict fails open", a.clone() + &retrying, b.clone() + &a + &wake(7, None, false), false),
        ("unknown outcome is not a failure", a.clone() + &busy + &wake(6, None, true), b.clone(), false),
        ("previous room", a.clone() + &busy + &rebound, b.clone(), false),
        ("late failure of previous room", a.clone() + &rebound + &retrying, b.clone(), false),
        ("future observation", a.clone() + &retry(31, "chatgpt:a"), b.clone(), false),
    ] {
        let channels = vec![("primary".into(), fold(&primary)), ("other".into(), fold(&other))];
        let got = seen(&["maha-dot".into(), "pro100-dot".into()], &channels, &Map::new(), 30 * MIN);
        assert_eq!(got[0].why.is_some(), unavailable, "{case}");
        assert_eq!(room(&got), if unavailable { EACH } else { 2 * EACH }, "{case}: available slots");
        assert_eq!(pick(&got).unwrap().id, if unavailable { "pro100-dot" } else { "maha-dot" }, "{case}");
        if case == "retrying node busy" {
            assert!(channels[0].1.woken.is_empty() && channels[0].1.refused.is_empty(),
                "a retry is not a settled wake or a refusal of the waiting letters");
        }
    }
}

#[test]
fn the_latest_room_answer_can_send_the_offer_to_the_next_model() {
    let channels = vec![("agent-herder".into(), fold(&join("maha-dot", "chatgpt:a")))];
    let answer = |role: &str, text: &str| json!({"role":role, "text":text});
    for (case, messages, unavailable) in [
        ("five of five", vec![answer("assistant", "All five threads are busy. I'll finish these first.")], true),
        ("no slots", vec![answer("assistant", "All threads are busy")], true),
        ("next answer clears", vec![answer("assistant", "All 5 threads are busy"), answer("assistant", "One thread is free now.")], false),
        ("owner message is not a room answer", vec![answer("assistant", "All threads are busy"), answer("user", "Are you free?")], true),
        ("only an owner message", vec![answer("user", "All threads are busy")], false),
        ("quoted incident is not current status", vec![answer("assistant", "The logs said all threads are busy.")], false),
        ("question", vec![answer("assistant", "All threads are busy?")], false),
        ("Russian report", vec![answer("assistant", "**Все пять потоков заняты.**")], true),
        ("actual room status footer is full", vec![answer("assistant", "Работаю над задачами.\nТРЕДЫ: 6")], true),
        ("latest status footer recovers", vec![answer("assistant", "ТРЕДЫ: 6"), answer("assistant", "Готово.\nТРЕДЫ: 5")], false),
        ("quoted status is not a footer", vec![answer("assistant", "В старой сводке:\n> ТРЕДЫ: 6")], false),
    ] {
        let rooms = json!({"maha-dot":{"page":{"messages":messages}}});
        let got = seen(&["maha-dot".into()], &channels, rooms.as_object().unwrap(), 30 * MIN);
        assert_eq!(pick(&got).is_none(), unavailable, "{case}: no pick goes straight to model fallback");
    }
}
