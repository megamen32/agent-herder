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
    let miss = |note: &str| Step::Miss { note: note.into(), late: late.clone() };
    let reply = |minute: i64| format!("{{\"from\":\"pro100-dot\",\"text\":\"on it\",\"replyTo\":1,\"at\":\"{}\"}}\n", at(minute));
    let letter = "{\"from\":\"herder-hands-r\",\"text\":\"Fix\",\"to\":[\"pro100-dot\"]}\n".to_owned();
    for (case, file, letters, now, wanted) in [
        ("just asked", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))), letter.clone(), 9, Step::Wait),
        ("not taken in 30 minutes", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))), letter.clone(), 30,
            miss("pro100-dot did not take it within 30 minutes.")),
        ("a take at 20 minutes keeps the item", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))),
            letter.clone() + &reply(20), 32, Step::Wait),
        ("an answer to the letter counts as taken", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))),
            letter.clone() + &reply(10), 32, Step::Wait),
        ("then 45 minutes of nothing", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))),
            letter.clone() + &reply(10), 55, back("pro100-dot took it, then nothing moved for 45 minutes.")),
        ("an answer to another letter still waits before the deadline", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))),
            letter.clone() + &reply(10).replace("\"replyTo\":1", "\"replyTo\":7"), 29, Step::Wait),
        ("an answer to another letter does not count at the deadline", item("a", "pro100-dot", "open", &format!(r#","at":"{}""#, at(0))),
            letter.clone() + &reply(10).replace("\"replyTo\":1", "\"replyTo\":7"), 30,
            miss("pro100-dot did not take it within 30 minutes.")),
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
fn an_offer_only_moves_the_current_holders_item_or_repeats_its_transfer() {
    for (holder, state, allowed) in [
        ("herder-hands-r", "active", true),
        ("herder-hands-other", "active", false),
        ("pro100-dot", "open", true),
        ("pro100-dot", "active", false),
        ("pro100-dot", "done", false),
    ] {
        let channel = fold(&item("a", holder, state, ""));
        assert_eq!(can_offer(channel.tasks.get("a"), "herder-hands-r", "pro100-dot"), allowed);
    }
    assert!(!can_offer(None, "herder-hands-r", "pro100-dot"));
}

#[test]
fn only_the_members_answer_or_work_on_the_item_confirms_acceptance() {
    let given = Given { member: "pro100-dot", given_ms: 0, letter_seq: Some(1), take_ms: TAKE_MS, quiet_ms: QUIET_MS, reminded: false };
    let reply = json!({"from":"pro100-dot", "text":"on it", "replyTo":1, "at":at(1)}).to_string();
    let read = r#"{"type":"read","from":"pro100-dot","upTo":1}"#;
    let unrelated = json!({"from":"pro100-dot", "text":"on another item", "replyTo":2, "at":at(1)}).to_string();
    for (worker, state, post, want) in [
        ("pro100-dot", "open", read, false),
        ("pro100-dot", "open", &unrelated, false),
        ("pro100-dot", "active", "", true),
        ("pro100-dot", "open", &reply, true),
        ("other", "active", &reply, false),
    ] {
        let channel = fold(&item("a", worker, state, ""));
        assert_eq!(accepted(channel.tasks.get("a"), &fold(post), &given), want);
    }
}

#[test]
fn three_distinct_misses_limit_only_that_member_until_it_takes_a_probe() {
    use crate::application::coordination::hand_out_member_health::notices;

    let dots = ["pro100-dot".to_owned(), "maha-dot".to_owned()];
    let offer = json!({"from":"herder-hands-r","to":["pro100-dot"],"tag":"important","text":"Take this item"}).to_string();
    let receipt = |seq: u64, minute: i64, kind: &str| json!({
        "from":"herder-hands-r","tag":"log","text":"Offer result",
        "replyTo":seq,"nonce":format!("dot-{kind}-{seq}"),"at":at(minute)
    }).to_string();
    let mut roadmap = vec![offer.clone(), receipt(1, 1, "miss"), receipt(1, 1, "miss"),
        offer.clone(), receipt(4, 3, "miss")];
    // Deleting unrelated mail leaves a gap in the sequence numbers.
    let mut project = vec![
        json!({"id":"unrelated","from":"lead","text":"Earlier mail"}).to_string(),
        offer.clone(),
        receipt(2, 2, "miss"),
        json!({"type":"delete","id":"unrelated","from":"lead"}).to_string(),
    ];
    let channels = |roadmap: &[String], project: &[String], held: &str| vec![
        ("roadmap".into(), fold(&(join("pro100-dot", "chatgpt:a") + &roadmap.join("\n")))),
        ("project".into(), fold(&(join("maha-dot", "chatgpt:b") + held + &project.join("\n")))),
    ];
    let before = channels(&roadmap[..4], &project, "");
    assert_eq!(seen(&dots, &before, &Map::new(), 4 * MIN)[0].limit, EACH);
    assert!(notices(&dots, &before).is_empty());

    let limited = channels(&roadmap, &project, "");
    let people = seen(&dots, &limited, &Map::new(), 4 * MIN);
    assert_eq!((people[0].limit, people[1].limit, room(&people)), (1, EACH, 1 + EACH));
    let held = item("probe", "pro100-dot", "active", "");
    let busy = channels(&roadmap, &project, &held);
    let people = seen(&dots, &busy, &Map::new(), 4 * MIN);
    assert_eq!((people[0].why, room(&people)), (Some(BUSY), EACH));
    assert_eq!(pick(&people).unwrap().id, "maha-dot");

    let letters = notices(&dots, &limited);
    let [letter] = letters.as_slice() else { panic!("expected exactly one coordinator notice") };
    assert_eq!((letter.topic.as_str(), letter.to.as_slice()), ("roadmap", &["coordinator".to_owned()][..]));
    assert_eq!(notices(&dots, &busy)[0].nonce, letter.nonce);
    roadmap.push(json!({"from":letter.me,"text":letter.text,"nonce":letter.nonce}).to_string());
    assert!(notices(&dots, &channels(&roadmap, &project, "")).is_empty());

    project.extend([offer, receipt(4, 5, "taken")]);
    let recovered = channels(&roadmap, &project, &held);
    let people = seen(&dots, &recovered, &Map::new(), 5 * MIN);
    assert_eq!((people[0].limit, people[0].why, room(&people)), (EACH, None, 2 * EACH - 1));
    assert!(notices(&dots, &recovered).is_empty());
}
