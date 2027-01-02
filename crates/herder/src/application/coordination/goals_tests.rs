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
    let text = goals_text("t", "L", &topic(), false, &Listing::default(), 0);
    for part in [
        "new (legacy:new) [active] changed at 2026-01-02\n> second\n> OWNER: stop\n",
        "To do, 1 left:\n> [in_progress] x\n> [cancelled] y\n",
        "Closed: 1. With them: L/goals?all=1",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(goals_text("t", "L", &Channel::default(), false, &Listing::default(), 0).contains("(no open goals)"));
}

#[test]
fn an_answer_counts_only_from_the_worker_that_holds_the_item() {
    let answer = hand_out::Answer { outcome: hand_out::Ended::NotDone, result: "why".into(), again: 1, gpt_refused: false, until: None };
    for (assignee, raised) in [(r#","assignee":"w1""#, true), (r#","assignee":"w2""#, false), ("", false)] {
        let channel = fold(&format!(r#"{{"type":"task","id":"a","from":"lead","text":"do","size":"S"{assignee}}}"#));
        let line: TaskLine = serde_json::from_value(json!({"id":"a","from":"w1"})).unwrap();
        let got = answered(&channel, line, Some(&answer), None, 0);
        assert_eq!((got.size, got.goal.state.is_some()), (raised.then_some(Size::M), raised), "{assignee}");
    }
}

#[test]
fn an_answer_for_a_previous_brief_is_not_applied() {
    let version = hand_out::brief_revision("do", Some("old check"));
    for planned in ["", r#","level":"goal""#, r#","until":"after the move""#] {
        let file = format!(r#"{{"type":"task","id":"a","from":"lead","assignee":"w1","state":"active","size":"S","text":"do","check":"new check","note":"previous progress"{planned}}}"#);
        let channel = fold(&file);
        for outcome in [hand_out::Ended::Done, hand_out::Ended::Lost] {
            let answer = hand_out::Answer { outcome, result: "proof for the old check".into(), again: 0, gpt_refused: false, until: None };
            let line: TaskLine = serde_json::from_value(json!({"id":"a","from":"w1"})).unwrap();
            let line = answered(&channel, line, Some(&answer), Some(&version), 0);
            let updated = fold(&format!("{file}\n{}", super::super::channel::render_entry(&super::super::channel::Entry::Task(line))));
            let task = &updated.tasks["a"];
            assert_eq!(task.goal.check.as_deref(), Some("new check"));
            assert_eq!(task.size, Some(Size::S));
            if outcome == hand_out::Ended::Lost {
                assert_eq!(task.goal.state, GoalState::Blocked, "{planned}");
                assert_eq!(task.assignee.as_deref(), Some("lead"));
                assert!(task.goal.note.as_deref().unwrap().contains("may still be at it"));
            } else {
                assert_eq!(task.goal.state, GoalState::Open, "{planned}");
                assert_eq!(task.goal.note.as_deref(), Some("previous progress"));
                assert_eq!(task.assignee, None);
            }
        }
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
        let line = answered(&fold(&file), line, Some(&answer), None, 0);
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
            let line = answered(&fold(&file), line, Some(&answer), None, 0);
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
    let line = answered(&fold(&file), line, Some(&answer), None, 0);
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
    let page = goals_text("t", "L", &channel, false, &Listing::default(), 0);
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

#[cfg(unix)]
#[test]
fn personal_goals_are_owned_by_the_calling_threads_not_just_the_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("channels"));
    let invoke = |mark: Option<&str>, n, tool, mut args: Value| {
        let ctx = Context {
            now_ms: 0, at: format!("t{n}"), new_id: format!("m-{n}"), new_key: "test".into(),
            via: "test".into(), session: None, mark: mark.map(str::to_owned),
            public_base: "https://herder.example".into(), harnesses: Default::default,
        };
        args["topic"] = json!("p");
        args["me"] = json!("dot");
        super::super::mailbox::call(&store, tool, args, &ctx).unwrap()
    };
    let set = |mark, n, args| invoke(mark, n, "goal_set", args);
    let list = |n| invoke(None, n, "goal_list", json!({}));
    let first = set(Some("one"), 1, json!({"text":"first"}));
    let second = set(Some("two"), 2, json!({"text":"second"}));
    let one = &first["goal"]["id"];
    let two = &second["goal"]["id"];
    assert!(one.is_string() && two.is_string() && one != two, "{first} {second}");
    assert_eq!(second["otherActive"][0]["id"], *one);
    assert_eq!(second["otherActive"][0]["since"], "t1");
    assert_eq!(second["otherActive"][0]["close"]["goalId"], *one);
    assert_eq!(list(3)["goals"].as_array().unwrap().len(), 2);

    let ambiguous = set(None, 4, json!({"state":"done"}));
    assert_eq!(ambiguous["code"], "ambiguous_goal");
    let candidates = ambiguous["candidates"].as_array().unwrap();
    assert!(candidates.iter().any(|goal| goal["id"] == *one));
    assert!(candidates.iter().any(|goal| goal["id"] == *two));
    assert_eq!(list(5)["goals"].as_array().unwrap().len(), 2);

    let repeat = set(Some("one"), 6, json!({"text":"first","note":"more proof"}));
    assert_eq!(repeat["goal"]["id"], *one);
    assert_eq!(repeat["goal"]["note"], "more proof");
    assert_eq!(list(7)["goals"].as_array().unwrap().len(), 2);
    let other = set(Some("three"), 8, json!({"text":"first"}));
    let three = &other["goal"]["id"];
    assert!(three.is_string() && three != one, "same text, different chat: {other}");
    assert_eq!(set(Some("two"), 9, json!({"state":"done"}))["goal"]["id"], *two);
    assert_eq!(set(Some("one"), 10, json!({"state":"done"}))["goal"]["id"], *one);
    assert_eq!(set(None, 11, json!({"state":"done"}))["goal"]["id"], *three);
    assert_eq!(list(12)["goals"], json!([]));
    let retry = set(Some("one"), 13, json!({"text":"first"}));
    assert_eq!(retry["goal"]["id"], *one);
    assert_eq!(retry["goal"]["state"], "done");

    let new = set(Some("one"), 14, json!({"text":"next"}));
    assert_eq!(set(None, 15, json!({"goalId":new["goal"]["id"],"state":"cancelled"}))["goal"]["state"], "cancelled");
    assert_eq!(list(16)["goals"], json!([]));
}

#[cfg(unix)]
#[test]
fn guarded_dead_handout_recovery_requires_current_claim_and_exact_completed_receipt() {
    use crate::application::automation_jobs::{JobRegistry, JobState};
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("channels"));
    let jobs = JobRegistry::open(dir.path().join("jobs.json")).unwrap();
    let job = jobs.start("workflow", "synthetic-hand-out", None).unwrap();
    let me = format!("herder-hands-{}", job.id);
    let invoke = |n, mut args: Value| {
        let ctx = Context {
            now_ms: n, at: format!("2026-01-01T00:00:{n:02}Z"), new_id: format!("m-{n}"), new_key: "test".into(),
            via: "test".into(), session: None, mark: None, public_base: "https://herder.example".into(), harnesses: Default::default,
        };
        args["topic"] = json!("p");
        super::super::mailbox::call_with_jobs(&store, "goal_set", args, &ctx, Some(&jobs))
    };
    let path = store.topic_path("p").unwrap();
    for (n,id) in [(1,"good"),(3,"closed"),(5,"changed"),(7,"unknown"),(9,"owner-wait")] {
        invoke(n, json!({"id":id,"me":"lead","text":"synthetic work"})).unwrap();
        invoke(n+1, json!({"id":id,"me":me,"state":"active"})).unwrap();
    }
    let snapshot = store.read(&path).unwrap();
    let held = serde_json::to_value(hand_out::held(&snapshot, "p")).unwrap();
    let revisions: std::collections::BTreeMap<_,_> = held.as_array().unwrap().iter().map(|h| (h["id"].as_str().unwrap(), h["revision"].as_str().expect("observed exact task revision"))).collect();
    let claim = |id: &str| json!({"ok":true,"value":{"changed":true,"heldBy":null,"task":{
        "topic":"p","id":id,"assignee":me,"state":"active","at":snapshot.tasks[id].goal.at
    }}});
    jobs.update(&job.id, |job| {
        job.state = JobState::Completed;
        job.result = Some(json!({"value": [], "artifacts": {"dot-action":{"id":"dot-action"}}}));
        job.metadata = Some(json!({"workflow":"hand-out","workflow_name":"hand-out","journal":{
            "0:herder":claim("good"),"1:herder":claim("closed"),"2:herder":claim("changed"),
            "3:herder":claim("owner-wait")
        }}));
    }).unwrap();
    invoke(11, json!({"id":"closed","me":me,"state":"done","note":"completed by worker"})).unwrap();
    invoke(12, json!({"id":"changed","me":me,"note":"newer progress"})).unwrap();
    invoke(13, json!({"id":"owner-wait","me":me,"needsOwner":true})).unwrap();
    let recover = |id:&str| invoke(14, json!({"id":id,"me":me,"state":"open","note":"worker ended",
        "recoverRevision":revisions[id]}));
    for id in ["closed","changed","unknown","owner-wait"] {
        assert!(recover(id).is_err(), "{id}: not an eligible exact completed claim");
    }
    let answer = recover("good").unwrap();
    assert_eq!(answer["task"]["state"],"open");
    assert!(answer["task"]["assignee"].is_null());
    assert_eq!(answer["task"]["standing"], "free");
    assert_eq!(answer["task"]["note"], "worker ended; no branch or PR recorded; check the worker's existing worktree.");
    assert!(recover("good").is_err(), "a second pass cannot append a second note");
    let latest = store.read(&path).unwrap();
    assert_eq!(latest.tasks["closed"].goal.state, GoalState::Done);
    assert_eq!(latest.tasks["changed"].goal.note.as_deref(),Some("newer progress"));
    assert_eq!(latest.tasks["unknown"].goal.state,GoalState::Active);
    assert!(latest.tasks["owner-wait"].needs_owner);
}

#[cfg(unix)]
#[test]
fn observed_terminal_handout_lease_fences_same_id_resume_until_recovery_finishes() {
    use crate::application::automation_jobs::{JobRegistry, JobState};
    let dir = tempfile::tempdir().unwrap();
    let jobs = JobRegistry::open(dir.path().join("jobs.json")).unwrap();
    let job = jobs.start("workflow", "synthetic-lease", None).unwrap();
    jobs.update(&job.id, |job| job.state = JobState::Completed).unwrap();
    let (observed, guard) = jobs.observe_terminal_for_recovery(&job.id).unwrap().unwrap();
    assert_eq!(observed.state, JobState::Completed);
    // Same registry, different thread: reopen cannot bypass the actual lock
    // because recovery never inserts itself into that registry's owned map.
    std::thread::scope(|scope| {
        let resume = scope.spawn(|| jobs.reopen(&job.id, |job| job.state = JobState::Running));
        assert_eq!(resume.join().unwrap().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    });
    assert_eq!(jobs.get(&job.id).unwrap().unwrap().state, JobState::Completed);
    drop(guard);
    assert_eq!(jobs.reopen(&job.id, |job| job.state = JobState::Running).unwrap().unwrap().state, JobState::Running);
    assert!(jobs.observe_terminal_for_recovery(&job.id).unwrap().is_none());
}

#[cfg(unix)]
#[test]
fn reopening_frees_a_hand_out_wait_but_keeps_an_explicit_due() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("channels"));
    let invoke = |tool, mut args: Value, step: i64| {
        let ctx = Context {
            now_ms: step, at: format!("1970-01-01T00:00:0{step}Z"),
            new_id: format!("m-{step}"), new_key: "test".into(),
            via: "test".into(), session: None, mark: None,
            public_base: "https://herder.example".into(), harnesses: Default::default,
        };
        args["topic"] = json!("p");
        super::super::mailbox::call(&store, tool, args, &ctx).unwrap()
    };
    let due = "1970-01-01T06:00:00Z";
    for (id, automatic, replace, expected) in [
        ("automatic", true, false, "free"),
        ("explicit", false, false, "later"),
        ("replaced", true, true, "later"),
    ] {
        invoke("goal_set", json!({
            "id": id, "me": "herder-hands-job", "text": "Finish the fix", "state": "active",
        }), 1);
        let mut wait = json!({
            "id": id, "me": "herder-hands-job", "state": "open", "assignee": "", "due": due,
            "note": "Waits, nothing to do until then: checks",
        });
        if automatic {
            wait["dueForHandOut"] = json!(true);
        }
        let waiting = invoke("goal_set", wait, 2);
        assert_eq!(waiting["task"]["standing"], "later", "{waiting}");
        if replace {
            invoke("goal_set", json!({"id": id, "me": "dot", "due": due}), 3);
        }

        let reopened = invoke("goal_set", json!({
            "id": id, "me": "dot", "state": "open", "assignee": "", "note": "New work",
        }), 4);
        assert_eq!(reopened["task"]["standing"], expected, "{reopened}");
        let reread = invoke("goal_list", json!({"me": "dot"}), 5);
        let item = reread["tasks"].as_array().unwrap().iter().find(|row| row["id"] == id).expect("reopened item is visible on the board");
        assert_eq!(item["standing"], expected, "{reread}");
        assert_eq!(item["due"].as_str(), (expected == "later").then_some(due));
    }
    // Server-calculated draft recheck times have the same provenance as the
    // workflow's check wait. Lost workers and provider quota are different holds.
    for (outcome, expected) in [("unchecked", "free"), ("lost", "later"), ("quota", "later")] {
        invoke("goal_set", json!({
            "id": outcome, "me": "herder-hands-job", "text": "Finish the draft",
            "state": "active", "size": "S",
        }), 1);
        let answer = json!({"outcome":outcome,"result":"Worker receipt","until":21_600_000});
        let waiting = invoke("goal_set", json!({
            "id": outcome, "me": "herder-hands-job", "answer":answer,
        }), 2);
        assert_eq!(waiting["task"]["standing"], "later", "{waiting}");
        assert_eq!(waiting["task"]["dueForHandOut"].as_bool().unwrap_or(false), outcome == "unchecked");
        let reopened = invoke("goal_set", json!({
            "id": outcome, "me": "dot", "state": "open", "assignee": "", "note": "New work",
        }), 3);
        assert_eq!(reopened["task"]["standing"], expected, "{reopened}");
        let reread = invoke("goal_list", json!({"me":"dot"}), 4);
        let item = reread["tasks"].as_array().unwrap().iter().find(|row| row["id"] == outcome).expect("reopened item is visible on the board");
        assert_eq!(item["standing"], expected, "{reread}");
        assert_eq!(item["due"].is_null(), expected == "free");
    }
}

#[cfg(unix)]
#[test]
fn recent_board_keeps_personal_goal_ids_and_thread_boundaries() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("channels"));
    let now = 1_798_745_000_000_i64;
    let invoke = |mark: Option<&str>, n, age: i64, tool, mut args: Value| {
        let at = now - age;
        let ctx = Context {
            now_ms: at,
            at: chrono::DateTime::from_timestamp_millis(at).unwrap().to_rfc3339(),
            new_id: format!("m-{n}"), new_key: "test".into(),
            via: "test".into(), session: None, mark: mark.map(str::to_owned),
            public_base: "https://herder.example".into(), harnesses: Default::default,
        };
        args["topic"] = json!("p");
        args["me"] = json!("dot");
        super::super::mailbox::call(&store, tool, args, &ctx).unwrap()
    };
    let old = invoke(Some("private-old"), 1, 25 * 3600000, "goal_set",
        json!({"text":"old","state":"done"}));
    let recent = invoke(Some("private-recent"), 2, 3600000, "goal_set",
        json!({"text":"recent","state":"done","note":"PR proof"}));
    let a = invoke(Some("private-one"), 3, 0, "goal_set", json!({"text":"first"}));
    let b = invoke(Some("private-two"), 4, 0, "goal_set", json!({"text":"second"}));
    let list = invoke(None, 5, 0, "goal_list", json!({"recentGoals":true}));
    let rows = list["goals"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let lookup = |answer: &Value| rows.iter().find(|row| row["id"] == answer["goal"]["id"]);
    let one = lookup(&a).unwrap();
    let two = lookup(&b).unwrap();
    assert_ne!(one["thread"], two["thread"]);
    assert_eq!(one["thread"].as_str().unwrap().len(), 64);
    assert!(!list.to_string().contains("private-one"));
    assert_eq!(lookup(&recent).unwrap()["note"], "PR proof");
    assert!(lookup(&old).is_none());
    let plain = invoke(None, 6, 0, "goal_list", json!({}));
    assert_eq!(plain["goals"].as_array().unwrap().len(), 2);
    let all = invoke(None, 7, 0, "goal_list", json!({"all":true,"recentGoals":true}));
    assert_eq!(all["goals"].as_array().unwrap().len(), 4);
}
