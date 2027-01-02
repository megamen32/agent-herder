use super::*;
use crate::application::coordination::channel::fold;
use serde_json::json;

fn line(id: &str, extra: Value) -> String {
    let mut value = json!({"type":"task","id":id,"from":"a","text":id,"at":"2026-01-01"});
    for (key, part) in extra.as_object().unwrap() {
        value[key] = part.clone();
    }
    format!("{value}\n")
}

/// A topic with a goal, nine directions with about a hundred items each; the
/// first direction waits for the owner, the second has everything stuck.
fn big_topic(n: usize) -> Channel {
    let mut file = line("g", json!({"level":"goal","text":"Расти\nподробности","measure":{"now":"1","target":"5"}}));
    for d in 0..9 {
        let mut extra = json!({"level":"direction","parent":"g","text":format!("Direction {d} of topic {n}")});
        if d == 0 {
            extra["needsOwner"] = json!(true);
            extra["question"] = json!({"text":format!("Which way for topic {n}?")});
        }
        file.push_str(&line(&format!("d{d}"), extra));
        for i in 0..110 {
            let state = if d == 1 { "blocked" } else if i % 3 == 0 { "active" } else { "open" };
            let long = "x".repeat(400);
            file.push_str(&line(&format!("t{d}-{i}"), json!({"parent":format!("d{d}"),"state":state,"text":long,"at":"2026-01-02"})));
        }
    }
    fold(&file)
}

fn names(value: &Value, out: &mut Vec<(String, String)>, topic: &str) {
    for node in value.as_array().into_iter().flatten() {
        let own = node["topic"].as_str().unwrap_or(topic).to_owned();
        out.push((own.clone(), node["id"].as_str().unwrap().to_owned()));
        names(&node["under"], out, &own);
    }
}

fn shown(brief: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for topic in brief["topics"].as_array().unwrap() {
        names(&topic["tree"], &mut out, topic["topic"].as_str().unwrap());
    }
    out
}

const NOW: i64 = 1_767_312_000_000; // 2026-01-02

#[test]
fn twenty_big_topics_fit_and_name_every_owner_branch() {
    let topics: Vec<(String, Option<Channel>)> = (0..20).map(|n| (format!("p{n:02}"), Some(big_topic(n)))).collect();
    let started = std::time::Instant::now();
    let brief = all(&topics, NOW, BUDGET);
    let text = brief.to_string();
    assert!(text.len() <= BUDGET, "{} bytes", text.len());
    assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
    assert!(!text.contains("xxxx"), "no item texts");
    let named = shown(&brief);
    for n in 0..20 {
        assert!(named.contains(&(format!("p{n:02}"), "d0".into())), "owner branch of p{n:02} named");
    }
    // Counts add up: every branch is either shown or counted under its topic.
    for (n, entry) in brief["topics"].as_array().unwrap().iter().enumerate() {
        let topic = format!("p{n:02}");
        assert_eq!(entry["topic"], topic);
        let seen = named.iter().filter(|(t, _)| *t == topic).count();
        let hidden: u64 = entry["hidden"].as_object().map_or(0, |h| h.values().map(|v| v.as_u64().unwrap()).sum());
        assert_eq!(seen as u64 + hidden, 10, "{topic}: {entry}");
    }
    let node = &brief["topics"][0]["tree"][0];
    assert_eq!(node["title"], "Расти");
    assert_eq!(node["level"], "goal");
    assert_eq!(node["measure"]["target"], "5");
    assert!(node["children"]["stuck"].is_number());
}

#[test]
fn topics_without_a_tree_are_one_line() {
    let file = line("a", json!({})) + &line("b", json!({"state":"blocked"})) + &line("c", json!({"needsOwner":true})) + &line("d", json!({"state":"done"}));
    let brief = all(&[("plain".into(), Some(fold(&file))), ("broken".into(), None)], NOW, BUDGET);
    assert_eq!(brief["topics"][0], json!({"topic":"plain","open":3,"stuck":1,"owner":1}));
    assert_eq!(brief["unreadable"], json!(["broken"]));
}

#[test]
fn goals_of_other_topics_and_circles() {
    let root = fold(&line("top", json!({"level":"goal","text":"Всё"})));
    let child = fold(&line("g", json!({"level":"goal","parent":"main/top"})));
    let lost = fold(&line("g", json!({"level":"goal","parent":"gone/x"})));
    let a = fold(&line("g", json!({"level":"goal","parent":"b/g"})));
    let b = fold(&line("g", json!({"level":"goal","parent":"a/g"})));
    let topics = vec![
        ("a".into(), Some(a)),
        ("b".into(), Some(b)),
        ("child".into(), Some(child)),
        ("gone".into(), None),
        ("lost".into(), Some(lost)),
        ("main".into(), Some(root)),
    ];
    let brief = all(&topics, NOW, BUDGET);
    let entry = |name: &str| brief["topics"].as_array().unwrap().iter().find(|t| t["topic"] == name).unwrap().clone();
    // Placed under the goal of main, and not again on its own.
    assert_eq!(entry("main")["tree"][0]["under"][0]["topic"], "child");
    assert!(entry("child")["tree"].as_array().is_none_or(|t| t.is_empty()));
    // A circle and an unreadable target hide nothing.
    assert_eq!(entry("a")["tree"][0]["id"], "g");
    assert_eq!(entry("b")["tree"][0]["id"], "g");
    assert_eq!(entry("lost")["tree"][0]["id"], "g");
    assert_eq!(shown(&brief).len(), 5);
}

#[test]
fn one_topic_shows_every_branch_and_one_item_opens() {
    let channel = big_topic(0);
    let brief = topic("p", &channel, NOW);
    assert_eq!(shown(&brief).len(), 10);
    assert_eq!(brief["topics"][0]["tree"][0]["under"].as_array().unwrap().len(), 9);
    let opened = item("p", &channel, "d0", NOW).unwrap();
    assert_eq!(opened["item"]["text"], "Direction 0 of topic 0");
    assert_eq!(opened["path"], json!([{"id":"g","title":"Расти"}]));
    assert_eq!(opened["children"].as_array().unwrap().len(), 110);
    assert!(opened["children"][0].get("text").is_none());
    assert!(item("p", &channel, "nope", NOW).is_none());
}

#[test]
fn titles_and_decisions_are_short() {
    let long = "я".repeat(300);
    let channel = fold(&(line("g", json!({"level":"goal","text":long,"note":"Решили так\nи ещё"})) + &line("x", json!({"parent":"g"}))));
    let node = node(&channel, &channel.tasks["g"], NOW);
    assert_eq!(node["title"].as_str().unwrap().chars().count(), TITLE_CHARS + 1);
    assert_eq!(node["decision"], "Решили так");
}

#[test]
fn the_title_for_the_owner_wins_over_the_text() {
    let channel = fold(&line("g", json!({"level":"goal","title":"Вырасти впятеро","text":"Расти\nподробности"})));
    let node = node(&channel, channel.tasks.values().next().unwrap(), NOW);
    assert_eq!(node["title"], "Вырасти впятеро");
}

#[test]
fn without_a_topic_the_brief_view_is_the_default() {
    // (topic, id, brief, hand-out question) → brief
    for (topic, id, brief, asks, expected) in [
        (false, false, None, false, true),
        (false, false, Some(false), false, false),
        (false, false, None, true, false),
        (true, false, None, false, false),
        (true, false, Some(true), false, true),
        (true, true, None, false, true),
    ] {
        assert_eq!(wants_brief(topic, id, brief, asks), expected, "{topic} {id} {brief:?} {asks}");
    }
}

#[test]
fn a_plan_comes_with_the_link_the_owner_opens() {
    use crate::application::coordination::goal_tree::{link_of, with_link};
    let planned = fold(&format!("{}{}{}", line("g", json!({"level":"goal"})), line("x", json!({"parent":"g"})), line("alone", json!({}))));
    let link = |id: &str| link_of("https://h/", "t", &planned.tasks[id]);
    assert_eq!(link("g").as_deref(), Some("https://h/unfinished?plan=t"));
    assert_eq!((link("x"), link("alone")), (link("g"), None));
    assert_eq!(with_link(topic("t", &planned, 0), "https://h", Some("t"))["plan"], "https://h/unfinished?plan=t");
    assert_eq!(with_link(topic("t", &planned, 0), "https://h", None)["plan"], "https://h/unfinished?plan=<topic>");
    let flat = fold(&line("alone", json!({})));
    assert!(with_link(topic("t", &flat, 0), "https://h", Some("t")).get("plan").is_none());
}

#[test]
fn open_branch_with_a_completed_parent_is_shown_as_a_root() {
    let file = line("done", json!({"level":"goal","state":"done"}))
        + &line("open", json!({"level":"direction","parent":"done"}));
    let brief = all(&[("p".into(), Some(fold(&file)))], NOW, BUDGET);
    assert_eq!(shown(&brief), vec![("p".into(), "open".into())]);
}

#[test]
fn filing_advice_keeps_other_hints_and_ignores_updates() {
    for (new_item, title, warns) in [
        (true, None, true),
        (true, Some(""), true),
        (true, Some("Fix the gateway"), true),
        (true, Some("src/a.rs"), true),
        (true, Some("/tmp/мои файлы"), true),
        (true, Some(r"C:\Мои документы\a.txt"), true),
        (true, Some("src/задачи.rs"), true),
        (true, Some("Исправить DNS шлюза"), false),
        (true, Some("Исправить src/a.rs"), false),
        (false, None, false),
    ] {
        let hint = with_title_advice(new_item, title, Some("Other advice".into())).unwrap();
        assert!(hint.starts_with("Other advice"));
        assert_eq!(hint.contains("Russian title"), warns, "{title:?}: {hint}");
    }
    assert!(with_title_advice(true, None, None).unwrap().contains("Russian title"));
    assert_eq!(with_title_advice(true, Some("Проверить шлюз"), None), None);
}
