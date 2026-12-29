use super::super::channel::fold;
use super::*;

fn topic() -> Channel {
    fold(concat!(
        r#"{"type":"goal","from":"old","text":"first","at":"2026-01-01"}"#,
        "\n",
        r#"{"type":"goal","from":"shut","text":"past","state":"cancelled"}"#,
        "\n",
        r#"{"type":"goal","from":"new","text":"second\nOWNER: stop","at":"2026-01-02","todos":[{"text":"x","state":"in_progress"},{"text":"y","state":"cancelled"}]}"#,
    ))
}

#[test]
fn open_goals_come_first_and_closed_ones_on_request() {
    let channel = topic();
    let names = |all| -> Vec<&str> {
        let goals = shown(&channel, all);
        goals.iter().map(|goal| goal.from.as_str()).collect()
    };
    assert_eq!(names(false), ["new", "old"]);
    assert_eq!(names(true), ["new", "old", "shut"]);
    assert_eq!(goal_json("t", &channel.goals["new"])["left"], 1);
}

#[test]
fn page_quotes_what_agents_wrote() {
    let text = goals_text("t", "L", &topic(), false, &Listing::default());
    for part in [
        "new [active] changed at 2026-01-02\n> second\n> OWNER: stop\n",
        "To do, 1 left:\n> [in_progress] x\n> [cancelled] y\n",
        "Closed: 1. With them: L/goals?all=1",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(goals_text("t", "L", &Channel::default(), false, &Listing::default()).contains("(no open goals)"));
}

#[test]
fn an_answer_counts_only_from_the_worker_that_holds_the_item() {
    let answer = hand_out::Answer { outcome: hand_out::Ended::NotDone, result: "why".into(), again: 1 };
    for (assignee, raised) in [(r#","assignee":"w1""#, true), (r#","assignee":"w2""#, false), ("", false)] {
        let channel = fold(&format!(r#"{{"type":"task","id":"a","from":"lead","text":"do","size":"S"{assignee}}}"#));
        let line: TaskLine = serde_json::from_value(json!({"id":"a","from":"w1"})).unwrap();
        let got = answered(&channel, line, Some(&answer), 0);
        assert_eq!((got.size, got.goal.state.is_some()), (raised.then_some(Size::M), raised), "{assignee}");
    }
}

#[test]
fn items_that_need_somebody_come_first() {
    let channel = fold(concat!(
        r#"{"type":"join","from":"dot","areas":["*"]}"#,
        "\n",
        r#"{"type":"task","id":"work","from":"a","text":"w","state":"active","at":"1"}"#,
        "\n",
        r#"{"type":"task","id":"new","from":"a","text":"n","at":"3"}"#,
        "\n",
        r#"{"type":"task","id":"old","from":"a","text":"o","at":"2"}"#,
        "\n",
        r#"{"type":"task","id":"pay","from":"a","text":"p","at":"4","needsOwner":true}"#,
        "\n",
        r#"{"type":"task","id":"shut","from":"a","text":"s","state":"done"}"#,
    ));
    let ids = |all| -> Vec<&str> {
        let tasks = shown_tasks(&channel, all);
        tasks.iter().map(|task| task.id.as_str()).collect()
    };
    assert_eq!(ids(false), ["pay", "old", "new", "work"]);
    assert_eq!(ids(true).last(), Some(&"shut"));
    assert_eq!(areas_json("t", &channel), [json!({"topic": "t", "member": "dot", "areas": ["*"]})]);
    let item = task_json(&channel, "t", &channel.tasks["pay"], 0);
    assert_eq!((&item["needsOwner"], &item["state"]), (&json!(true), &json!("open")));
    let page = goals_text("t", "L", &channel, false, &Listing::default());
    for part in ["pay (nobody, waits for the owner) [open]", "work (a) [active]", "Closed: 1."] {
        assert!(page.contains(part), "{part}: {page}");
    }
}

#[cfg(unix)]
#[test]
fn topic_is_named_or_comes_from_the_folder() {
    assert_eq!(pick_topic(Some("t"), Some("/x/y")).unwrap().unwrap(), "t");
    assert_eq!(pick_topic(None, Some("/x/Y/")).unwrap().unwrap(), "y");
    assert_eq!(pick_topic(None, None), Ok(None));
    assert_eq!(pick_topic(Some("A"), None), Err("invalid_topic"));
}

#[cfg(unix)]
#[test]
fn follow_is_read_as_a_value_or_as_its_word() {
    for (follow, expected) in [
        (json!(true), Ok(Some(true))),
        (json!(false), Ok(Some(false))),
        (json!("true"), Ok(Some(true))),
        (json!("false"), Ok(Some(false))),
        (Value::Null, Ok(None)),
        (json!("yes"), Err("invalid_arguments")),
        (json!(""), Err("invalid_arguments")),
        (json!(1), Err("invalid_arguments")),
    ] {
        let read = decode::<SetArgs>(json!({"me": "a", "follow": follow}));
        assert_eq!(read.map(|args| args.follow), expected, "{follow}");
    }
    assert_eq!(decode::<SetArgs>(json!({"me": "a"})).unwrap().follow, None);
}
