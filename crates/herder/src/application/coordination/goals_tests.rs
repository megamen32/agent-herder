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
    let answer = hand_out::Answer { outcome: hand_out::Ended::NotDone, result: "why".into(), again: 1, gpt_refused: false, until: None };
    for (assignee, raised) in [(r#","assignee":"w1""#, true), (r#","assignee":"w2""#, false), ("", false)] {
        let channel = fold(&format!(r#"{{"type":"task","id":"a","from":"lead","text":"do","size":"S"{assignee}}}"#));
        let line: TaskLine = serde_json::from_value(json!({"id":"a","from":"w1"})).unwrap();
        let got = answered(&channel, line, Some(&answer), 0);
        assert_eq!((got.size, got.goal.state.is_some()), (raised.then_some(Size::M), raised), "{assignee}");
    }
}

/// Through a reread of the file: nobody holds the item, it starts after the reset, and a GPT refusal is kept.
#[test]
fn a_quota_answer_frees_the_item_until_the_reset_unless_somebody_else_has_it() {
    let until = 1_798_941_982_000;
    let answer = hand_out::Answer { outcome: hand_out::Ended::Quota, result: "glm".into(), again: 0, gpt_refused: true, until: Some(until) };
    for (holder, freed) in [("herder-hands-r0", true), ("dot", false)] {
        let file = format!(r#"{{"type":"task","id":"a","from":"lead","text":"do","size":"S","state":"active","assignee":"{holder}","at":"1970-01-01T00:00:00Z"}}"#) + "\n";
        let line: TaskLine = serde_json::from_value(json!({"id": "a", "from": "herder-hands-r0"})).unwrap();
        let line = answered(&fold(&file), line, Some(&answer), 0);
        assert_eq!((line.goal.state.is_some(), line.due.is_some(), line.assignee.is_some()), (freed, freed, freed));
        if !freed { continue }
        let channel = fold(&(file + &super::super::channel::render_entry(&super::super::channel::Entry::Task(line)) + "\n"));
        let task = &channel.tasks["a"];
        assert_eq!((task.assignee.as_deref(), task.without_gpt), (None, true));
        let standing = |now| super::super::channel::standing(&channel, task, now);
        assert_eq!(standing(until - 1), super::super::channel::Standing::Later);
        assert_ne!(standing(until + 1), super::super::channel::Standing::Later);
    }
}

#[test]
fn a_gpt_refusal_is_kept_on_planned_items_too() {
    for planned in [r#""level":"goal""#, r#""until":"after the move""#] {
        for (refused, holder, kept) in [(true, "herder-hands-r0", true), (false, "herder-hands-r0", false), (true, "dot", false)] {
            let file = format!(r#"{{"type":"task","id":"a","from":"lead","text":"do","state":"active","assignee":"{holder}",{planned}}}"#) + "\n";
            let answer = hand_out::Answer { outcome: hand_out::Ended::Done, result: "why".into(), again: 0, gpt_refused: refused, until: None };
            let line: TaskLine = serde_json::from_value(json!({"id": "a", "from": "herder-hands-r0"})).unwrap();
            let line = answered(&fold(&file), line, Some(&answer), 0);
            let channel = fold(&(file + &super::super::channel::render_entry(&super::super::channel::Entry::Task(line)) + "\n"));
            assert_eq!(channel.tasks["a"].without_gpt, kept, "{planned} {refused} {holder}");
        }
    }
}

/// OpenAI warned the owner after 24 `cyber_policy` refusals: an item GPT refused never goes to GPT again.
#[test]
fn a_cyber_policy_refusal_keeps_the_item_away_from_every_gpt_account_after_a_reread() {
    let models: WorkerModels = serde_json::from_value(json!({
        "sizes": {"S": ["Dot", "Luna pro100", "Luna maha", "GLM"]},
        "projects": {"p": {"folder": "/srv/p"}},
        "accountPlaces": {"gpt/pro100": ["oc/openai", "pro100-dot"], "gpt/maha": ["codex-maha"], "zai/main": ["oc/zai"]},
        "places": {"Dot": {"members": ["pro100-dot"]}, "Luna pro100": {"instance": "oc", "model": "openai/luna"},
            "Luna maha": {"instance": "codex-maha", "model": "luna"}, "GLM": {"instance": "oc", "model": "zai/glm"}}
    })).unwrap();
    let file = r#"{"type":"task","id":"a","from":"lead","text":"do a","size":"S","state":"active","assignee":"herder-hands-r0","at":"1970-01-01T00:00:00Z"}"#.to_owned() + "\n";
    let folder = |_: &WorkerModels, _: &str, _: &Task| Some("/srv/p".to_owned());
    let starts = |file: &str| hand_out::startable(folder, &fold(file), "p", &models, 5, 0, "r1", &[], &mut hand_out::Slots::default());
    let free = file.replace(r#","state":"active","assignee":"herder-hands-r0""#, "");
    let before = &starts(&free)[0];
    assert_eq!(json!(before.away), json!([{"instance": "oc", "model": "zai/glm"}]), "the places to move to at once");
    let answer = hand_out::Answer { outcome: hand_out::Ended::Refused, result: "cyber_policy".into(), again: 0, gpt_refused: true, until: None };
    let line: TaskLine = serde_json::from_value(json!({"id": "a", "from": "herder-hands-r0"})).unwrap();
    let line = answered(&fold(&file), line, Some(&answer), 0);
    let reread = file + &super::super::channel::render_entry(&super::super::channel::Entry::Task(line)) + "\n";
    let after = starts(&reread);
    assert_eq!(after.len(), 1, "the item is free again: {reread}");
    assert_eq!(json!(after[0].route), json!([{"instance": "oc", "model": "zai/glm"}]), "no GPT account and no Dot");
    let none: WorkerModels = serde_json::from_value(json!({"sizes": {"S": ["Luna pro100", "Luna maha"]}, "projects": models.projects,
        "accountPlaces": models.account_places, "places": models.places})).unwrap();
    let waits = hand_out::startable(folder, &fold(&reread), "p", &none, 5, 0, "r1", &[], &mut hand_out::Slots::default());
    assert!(waits.is_empty(), "with no other model the item waits: {waits:?}");
}

#[test]
fn another_account_of_gpt_is_still_a_gpt_place_for_the_away_route() {
    let models: WorkerModels = serde_json::from_value(json!({
        "accounts": {"project": {"openai": "account"}},
        "sizes": {"S": ["Haiku", "Luna", "GLM"]},
        "projects": {"p": {"folder": "/srv/p", "onlyAccounts": ["claude/one"], "exceptAccounts": ["gpt/account"]}},
        "accountPlaces": {"gpt/account": ["oc/openai"], "zai/main": ["oc/zai"], "claude/two": ["cc"]},
        "places": {"Haiku": {"instance": "cc", "model": "haiku"}, "Luna": {"instance": "oc", "model": "openai/luna"},
            "GLM": {"instance": "oc", "model": "zai/glm"}}
    })).unwrap();
    let file = r#"{"type":"task","id":"a","from":"lead","text":"do a","size":"S"}
"#;
    let folder = |_: &WorkerModels, _: &str, _: &Task| Some("/srv/p".to_owned());
    let starts = hand_out::startable(folder, &fold(file), "p", &models, 5, 0, "r1", &[], &mut hand_out::Slots::default());
    assert_eq!(starts[0].route.len(), 2, "the project does not take the account of Haiku: {:?}", starts[0].route);
    assert_eq!(starts[0].route[0].model.as_deref(), Some("openai/project/luna"));
    assert_eq!(json!(starts[0].away), json!([{"instance": "oc", "model": "zai/glm"}]));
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
        let read = refusal::arguments::<SetArgs>(json!({"me": "a", "follow": follow}))
            .map(|args| args.follow)
            .map_err(|refusal| refusal.code);
        assert_eq!(read, expected, "{follow}");
    }
    assert_eq!(refusal::arguments::<SetArgs>(json!({"me": "a"})).unwrap().follow, None);
}

#[test]
fn same_dot_threads_can_finish_independently_and_recent_goals_are_separate_from_items() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let now_ms = 1_798_722_000_000;
    let ctx = Context {
        now_ms,
        at: crate::application::coordination::timestamp(now_ms),
        new_id: "fixture".into(),
        new_key: "fixture-key".into(),
        via: "test".into(),
        session: None,
        mark: None,
        public_base: "https://example.test".into(),
        harnesses: Listing::default,
    };
    let send = |mark: &str, data: Value| {
        let ctx = Context { mark: Some(mark.into()), ..ctx.clone() };
        let mut args = json!({"topic":"t","me":"pro100-dot"});
        args.as_object_mut().unwrap().extend(data.as_object().unwrap().clone());
        super::super::mailbox::call(&store, "goal_set", args, &ctx).unwrap()
    };
    send("first", json!({"text":"first goal","session":"chatgpt:first"}));
    send("second", json!({"text":"second goal","session":"chatgpt:first"}));
    let active = call(&store, "goal_list", json!({"brief":false}), &ctx, None).unwrap();
    assert_eq!(active["goals"].as_array().unwrap().len(), 2);
    send("first", json!({"state":"done","note":"verified"}));
    send("first", json!({"text":"next goal"}));
    send("first", json!({"id":"item","text":"shared","state":"done","note":"verified"}));
    let list = |ctx: &Context| call(&store, "goal_list", json!({"brief":false,"recentGoals":true}), ctx, None).unwrap();
    let board = list(&ctx);
    assert_eq!(board["tasks"], json!([]));
    let goals = board["goals"].as_array().unwrap();
    assert_eq!(goals.len(), 3, "{board}");
    let find = |text| goals.iter().find(|g| g["text"] == text).unwrap();
    assert_eq!(find("first goal")["state"], "done");
    assert_eq!(find("first goal")["note"], "verified");
    assert_eq!(find("next goal")["session"], "chatgpt:first");
    assert_ne!(find("next goal")["thread"], find("second goal")["thread"]);
    assert_eq!(find("second goal")["state"], "active");
    let later = Context { now_ms: ctx.now_ms + 86_400_001, ..ctx };
    assert_eq!(list(&later)["goals"].as_array().unwrap().len(), 2);
}
