use super::*;

#[test]
fn planner_workflow_with_fake_model() {
    use crate::application::coordination::{timestamp, channel::tree::QUIET_MS};
    for outcome in ["done", "not_done", "lost"] {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let settings = json!({"sizes":{"L":["large"],"S":["small"]},"places":{"large":{"instance":"oc"},"small":{"instance":"oc"}},"projects":{"t":{"folder":dir.path()}}});
        std::fs::write(dir.path().join("worker-models.json"), settings.to_string()).unwrap();
        let invoke = |ms: i64, name: &str, mut args: serde_json::Value| {
            args["topic"] = json!("t");
            let mut context = ctx(&format!("run-{ms}"));
            context.at = timestamp(ms);
            context.now_ms = ms;
            call(&store, name, args, &context).unwrap()
        };
        let starts = |ms| invoke(ms, "goal_list", json!({"start": 4}))["start"].clone();
        invoke(1,"goal_set",json!({"id":"d","me":"lead","level":"direction","size":"S","text":"Reach"}));
        invoke(2,"goal_set",json!({"id":"last","me":"lead","parent":"d","text":"Previous"}));
        invoke(3,"goal_set",json!({"id":"last","me":"lead","state":"done","note":"verified"}));
        let batch = starts(4);
        assert_eq!(batch.as_array().unwrap().len(), 1);
        assert_eq!(batch[0]["planner"], true);
        let me = &batch[0]["me"];
        invoke(5,"goal_set",json!({"id":"d","me":me,"state":"active"}));
        assert_eq!(starts(6), json!([]));
        if outcome == "done" {
            invoke(7,"goal_set",json!({"id":"next","me":me,"text":"Next","size":"S","parent":"d","check":"observed","gain":"owner"}));
        }
        invoke(8,"goal_set",json!({"id":"d","me":me,"answer":{"outcome":outcome,"result":"decision"}}));
        let state = store.read(&store.topic_path("t").unwrap()).unwrap();
        let branch = &state.tasks["d"];
        assert_eq!(branch.goal.note.as_deref(), Some("decision"));
        assert!(branch.assignee.is_none());
        assert_eq!(serde_json::json!(branch.size), "S");
        if outcome == "done" {
            let next = starts(9);
            assert_eq!(next.as_array().unwrap().len(), 1);
            assert_eq!(next[0]["id"], "next");
            invoke(10,"goal_set",json!({"id":"next","me":next[0]["me"],"state":"active"}));
            assert_eq!(starts(11), json!([]));
        } else {
            assert_eq!(starts(7 + QUIET_MS), json!([]));
            assert_eq!(starts(8 + QUIET_MS)[0]["id"], "d");
        }
    }
}

#[test]
fn file_tree_and_update_one_reading() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let set = |id: &str, mut args: serde_json::Value| {
        args["topic"] = json!("t");
        args["me"] = json!("a");
        args["id"] = json!(id);
        call(&store, "goal_set", args, &ctx(id)).unwrap()
    };
    set("g", json!({"text":"Grow","level":"goal","lead":"coordinator@t","measure":{"now":"1","target":"5"}}));
    set("d", json!({"text":"Reach","level":"direction","parent":"g"}));
    set("t", json!({"text":"Do","parent":"d"}));
    set("s", json!({"text":"Try","parent":"t"}));
    set("g", json!({"measure":{"now":"2"}}));
    let list = call(&store,"goal_list",json!({"topic":"t"}), &ctx("read")).unwrap();
    let item = |id: &str| list["tasks"].as_array().unwrap().iter().find(|v| v["id"] == id).unwrap();
    assert_eq!(item("g")["measure"], json!({"now":"2","target":"5"}));
    assert_eq!(item("s")["path"],json!(["g","d","t"]));
    assert_eq!(item("t")["children"]["open"],1);
    assert_eq!(item("g")["need"],"moving");
    assert!(set("other",json!({"text":"other"}))["hint"].as_str().unwrap().contains("Reach"));
    assert!(set("g", json!({"state":"cancelled"}))["hint"].as_str().unwrap().contains("open"));
}

#[test]
fn brief_and_one_item_through_goal_list() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let set = |id: &str, mut args: serde_json::Value| {
        args["topic"] = json!("t");
        args["me"] = json!("a");
        args["id"] = json!(id);
        call(&store, "goal_set", args, &ctx(id)).unwrap()
    };
    set("g", json!({"text":"Grow","level":"goal"}));
    set("d", json!({"text":"Reach\nlong text","level":"direction","parent":"g"}));
    set("x", json!({"text":"Do","parent":"d"}));
    let top = set("u", json!({"text":"Up","level":"goal","parent":"other/top"}));
    assert!(top["hint"].as_null().is_some() || !top["hint"].as_str().unwrap().contains("no such item"));
    let list = |args| call(&store, "goal_list", args, &ctx("read")).unwrap();
    let old = list(json!({"topic":"t"}));
    assert!(old["tasks"].as_array().unwrap().len() == 4 && old.get("harnesses").is_some());
    let brief = list(json!({"brief":true}));
    assert!(brief.get("tasks").is_none() && brief.get("harnesses").is_none());
    let roots = brief["topics"][0]["tree"].as_array().unwrap();
    let g = roots.iter().find(|n| n["id"] == "g").unwrap();
    assert_eq!(g["under"][0]["title"], "Reach");
    assert!(roots.iter().any(|n| n["id"] == "u"));
    let one = list(json!({"topic":"t","id":"d"}));
    assert_eq!(one["item"]["text"], "Reach\nlong text");
    assert_eq!(one["children"][0]["id"], "x");
    assert_eq!(call(&store, "goal_list", json!({"id":"d"}), &ctx("r")).unwrap_err(), "topic_or_cwd_required");
}

#[test]
fn a_newcomer_gets_the_goal_and_its_direction_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let run = |name: &str, mut args: serde_json::Value| {
        args["topic"] = json!("t");
        call(&store, name, args, &ctx(name)).unwrap()
    };
    let join = |me: &str| run("mailbox_join", json!({"me": me, "session": format!("codex:{me}")}));
    assert!(join("early")["tree"].is_null(), "no tree yet");
    run("goal_set", json!({"id":"g","me":"o","text":"Grow","level":"goal"}));
    run("goal_set", json!({"id":"d","me":"o","text":"Faster","level":"direction","parent":"g"}));
    let first = join("b");
    let lines = first["tree"].as_str().expect("two lines");
    assert_eq!(lines.lines().count(), 2, "{lines}");
    assert!(lines.contains("g: Grow") && lines.contains("d"), "{lines}");
    assert!(join("b")["tree"].is_null(), "only once");
    assert!(run("goal_list", json!({"me":"b"}))["tree"].is_null(), "told at the join already");
    assert!(run("goal_list", json!({"me":"c"}))["tree"].is_string(), "first goal_list of another agent");
    assert!(run("goal_list", json!({"me":"c"}))["tree"].is_null());
    assert!(run("goal_list", json!({}))["tree"].is_null(), "nobody named, nobody told");
}

#[test]
fn goal_list_without_a_topic_answers_under_20_kb_and_everything_on_demand() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let long = "x".repeat(400);
    for t in 0..12 {
        let topic = format!("topic-{t}");
        for i in 0..150 {
            let args = json!({"topic":topic,"me":"a","id":format!("i{i}"),"text":format!("{long} {i}"),"state":"open"});
            call(&store, "goal_set", args, &ctx(&format!("{t}-{i}"))).unwrap();
        }
    }
    let brief = call(&store, "goal_list", json!({}), &ctx("read")).unwrap().to_string();
    assert!(brief.len() < 20 * 1024, "{} bytes", brief.len());
    let all = call(&store, "goal_list", json!({"brief": false}), &ctx("read")).unwrap();
    assert_eq!(all["tasks"].as_array().unwrap().len(), 12 * 150);
    let one = call(&store, "goal_list", json!({"topic":"topic-3"}), &ctx("read")).unwrap();
    assert_eq!(one["tasks"].as_array().unwrap().len(), 150);
}

#[test]
fn blocked_items_have_one_named_handler_through_mailbox_and_goal_list() {
    use crate::application::coordination::{mailbox_wake::{self, Scan}, timestamp};
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let run = |ms, tool, mut args: serde_json::Value| {
        args["topic"] = json!("t");
        let mut context = ctx(&format!("call-{ms}"));
        context.at = timestamp(ms);
        context.now_ms = ms;
        call(&store, tool, args, &context).unwrap()
    };
    let join = |ms, me| {
        run(ms, "mailbox_join", json!({"me":me,"session":format!("codex:{me}")}));
    };
    join(1, "reader");
    join(2, "gone");
    join(3, "direction-lead");
    run(4, "goal_set", json!({"me":"workflow","id":"direction","level":"direction","lead":"direction-lead","text":"Repair diagnostics"}));
    for (ms, id, parent, follower) in [
        (5, "with-reader", None, "reader"),
        (7, "with-direction", Some("direction"), "gone"),
        (9, "without-direction", None, "gone"),
    ] {
        run(ms, "goal_set", json!({"me":"workflow","id":id,"text":"Repair nightly check","parent":parent,"state":"blocked","assignee":"workflow"}));
        run(ms+1, "goal_set", json!({"me":follower,"id":id,"follow":true}));
    }
    let path = store.topic_path("t").unwrap();
    let mut scan = Scan::default();
    let mut scan_at = |ms| scan.due(&store, ms, true).unwrap();
    let wakes = scan_at(12);
    let wake = wakes.iter().find(|wake| wake.wake.member == "gone").expect("the bound follower gets the first attempt");
    mailbox_wake::record(&store, wake, &[], Some("session_not_found"), 13).unwrap();
    scan_at(14);
    run(15, "goal_set", json!({"me":"workflow","id":"with-direction","note":"Still no result"}));
    scan_at(16);
    let channel = store.read(&path).unwrap();
    let targets = |id| channel.posts.iter().filter(|post| post.about.as_ref().is_some_and(|about| about.item == id))
        .flat_map(|post| post.to.clone()).collect::<Vec<_>>();
    assert_eq!(targets("with-reader"), ["reader"]);
    assert_eq!(targets("with-direction"), ["gone", "direction-lead"]);
    assert_eq!(targets("without-direction"), ["gone", "coordinator"]);
    assert!(channel.refused.contains_key("gone"));
    assert!(channel.posts.iter().all(|post| post.to != ["workflow"]));
    for (id, kind, name) in [
        ("with-reader", "follower", "reader"),
        ("with-direction", "planner", "direction-lead"),
        ("without-direction", "coordinator", "coordinator"),
    ] {
        let detail = run(17, "goal_list", json!({"id":id}));
        assert_eq!(detail["item"]["blockedHandler"]["kind"], kind);
        assert_eq!(detail["item"]["blockedHandler"]["name"], name);
    }
    let listed = run(18, "goal_list", json!({}));
    assert_eq!(listed["tasks"].as_array().unwrap().iter().filter(|item| item["blockedHandler"].is_object()).count(), 3);
}

#[test]
fn only_owner_puts_off_a_wish_in_hand_out() {
    use crate::application::coordination::timestamp;
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let settings = json!({
        "sizes":{"S":["small"]}, "places":{"small":{"instance":"oc"}},
        "projects":{"t":{"folder":dir.path()}}
    });
    std::fs::write(dir.path().join("worker-models.json"), settings.to_string()).unwrap();
    let run = |ms: i64, mut args: serde_json::Value| {
        let name = if args.get("me").is_some() { "goal_set" } else { "goal_list" };
        args["topic"] = json!("t");
        let mut context = ctx(&format!("date-{ms}"));
        context.at = timestamp(ms);
        context.now_ms = ms;
        call(&store, name, args, &context).unwrap()
    };
    let agent = run(1, json!({
        "id":"agent-date","me":"agent","text":"Owner’s first wish","gain":"owner","size":"S",
        "state":"open","due":"1970-01-08","remind":true,"until":"when convenient"
    }));
    assert_eq!(agent["task"]["due"], "1970-01-08");
    assert_eq!(agent["task"]["dueBy"], "agent_advisory");
    assert_eq!(agent["task"]["standing"], "free");
    assert_ne!(agent["task"]["remind"], true);
    assert!(agent["hint"].as_str().unwrap().contains("отложил агент"));
    let owner = run(2, json!({
        "id":"owner-date","me":"agent","text":"Owner’s other wish","gain":"owner","size":"S",
        "state":"open","due":"1970-01-08","ownerDue":"«Начинайте 8 января»"
    }));
    assert_eq!(owner["task"]["due"], "1970-01-08");
    assert_eq!(owner["task"]["dueBy"], "owner");
    assert_eq!(owner["task"]["standing"], "later");
    let batch = run(3, json!({"start":4}))["start"].clone();
    assert_eq!(batch.as_array().unwrap().len(), 1);
    assert_eq!(batch[0]["id"], "agent-date");
    assert_eq!(run(4, json!({"me":batch[0]["me"], "id":"agent-date","state":"active"}))["task"]["state"], "active");
    let ci = run(5, json!({
        "id":"agent-date","me":batch[0]["me"],"state":"open","assignee":"",
        "due":"1970-01-09","note":"GitHub compiles its draft PR"
    }));
    assert_eq!(ci["task"]["dueBy"], "hand_out");
    assert_eq!(ci["task"]["standing"], "later");
    assert!(ci["task"]["until"].is_null());
    assert_eq!(run(6, json!({"start":4}))["start"], json!([]));
}

#[test]
fn only_owner_puts_off_closing_a_plan_names_uncovered_points() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let set = |mut args: serde_json::Value, nonce: &str| {
        args["topic"] = json!("t");
        args["me"] = json!("lead");
        call(&store, "goal_set", args, &ctx(nonce)).unwrap()
    };
    set(json!({"id":"plan","level":"direction","text":"ExManager specification","planPoints":[
        {"text":"Covered point","item":"child"},
        {"text":"Skipped point","notDoneBecause":"Replaced by a built-in feature"},
        {"text":"Event inventory"},
        {"text":"Event handoff","item":"missing"}
    ]}), "plan");
    set(json!({"id":"child","parent":"plan","text":"Implementation","state":"done","note":"verified"}), "child");
    let closed = set(json!({"id":"plan","state":"done","note":"Outcome verified"}), "close");
    assert_eq!(closed["task"]["state"], "done");
    let hint = closed["hint"].as_str().unwrap();
    assert!(hint.contains("Event inventory") && hint.contains("Event handoff"), "{hint}");
    assert!(!hint.contains("Covered point") && !hint.contains("Skipped point"), "{hint}");
}

#[test]
fn goal_list_opt_in_questions_shows_only_current_unanswered_first_lines() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let path = store.topic_path("t").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let letters = [
        json!({"from":"alice","to":["bob"],"tag":"question","text":"Can you check?\nprivate continuation","at":"2026-01-02T00:00:00Z"}),
        json!({"from":"bob","to":["alice"],"tag":"question","text":"Already answered","at":"2026-01-01T00:00:00Z"}),
        json!({"from":"alice","replyTo":2,"text":"Yes"}),
        json!({"from":"eve","to":["alice"],"tag":"question","text":"Expired","expiresAtMs":1}),
        json!({"from":"bob","to":["alice"],"tag":"report","text":"Not a question"}),
    ];
    std::fs::write(&path, letters.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
    let mut context = ctx("read");
    context.now_ms = 2;
    let read = |input| call(&store,"goal_list",input,&context).unwrap();
    let plain = read(json!({"brief":false}));
    assert!(plain.get("waitQuestions").is_none());
    assert!(plain.get("waitQuestionsComplete").is_none());
    let page = read(json!({"brief":false,"waitQuestions":true}));
    assert_eq!(page["waitQuestions"], json!([{"topic":"t","seq":1,"from":"alice","to":["bob"],"at":"2026-01-02T00:00:00Z","question":"Can you check?"}]));
    assert!(!page["waitQuestions"].to_string().contains("private continuation"));
    std::fs::OpenOptions::new().append(true).open(path).unwrap().write_all(b"\n{\"from\":\"bob\",\"replyTo\":1,\"text\":\"Checked\"}\n").unwrap();
    assert_eq!(read(json!({"brief":false,"waitQuestions":true}))["waitQuestions"], json!([]));
}

#[test]
fn goal_list_questions_keep_each_unanswered_member_and_report_truncation() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let path = store.topic_path("t").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::fs::File::create(path).unwrap();
    writeln!(file,"{}",json!({"from":"alice","to":["bob","charlie"],"tag":"question","text":"Check this"})).unwrap();
    writeln!(file,"{}",json!({"from":"bob","replyTo":1,"text":"Done"})).unwrap();
    writeln!(file,"{}",json!({"from":"unrelated","replyTo":1,"text":"Not my question"})).unwrap();
    let read = || call(&store,"goal_list",json!({"brief":false,"waitQuestions":true}),&ctx("read")).unwrap();
    let page = read();
    assert_eq!(page["waitQuestionsComplete"],true);
    assert_eq!(page["waitQuestions"][0]["to"],json!(["charlie"]));
    for i in 0..200 {
        writeln!(file,"{}",json!({"from":"alice","to":["bob"],"tag":"question","text":format!("Another {i}")})).unwrap();
    }
    let truncated = read();
    assert_eq!(truncated["waitQuestionsComplete"],false);
    assert_eq!(truncated["waitQuestions"].as_array().unwrap().len(),200);
}

#[test]
fn goal_list_watch_default_keeps_late_take_and_hands_back_at_thirty_minutes() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let task_path = store.topic_path("watch-plan").unwrap();
    let mail_path = store.topic_path("watch-mail").unwrap();
    std::fs::create_dir_all(task_path.parent().unwrap()).unwrap();
    std::fs::write(&task_path, concat!(
        r#"{"type":"task","id":"a","from":"lead","text":"Work","assignee":"pro100-dot","state":"open","at":"1970-01-01T00:00:00Z"}"#, "\n",
    )).unwrap();
    let letter = concat!(
        r#"{"from":"herder-hands-r","to":["pro100-dot"],"text":"Work","at":"1970-01-01T00:00:00Z"}"#, "\n",
    );
    let unrelated = concat!(
        r#"{"from":"pro100-dot","replyTo":7,"text":"Another item","at":"1970-01-01T00:20:00Z"}"#, "\n",
    );
    std::fs::write(&mail_path, format!("{letter}{unrelated}")).unwrap();
    let watch = |minute: i64| {
        let mut context = ctx("member-window");
        context.now_ms = minute * 60_000;
        call(&store, "goal_list", json!({"watch":{
            "topic":"watch-plan","id":"a","member":"pro100-dot","givenMs":0,
            "letterTopic":"watch-mail","letterSeq":1
        }}), &context).unwrap()["watch"].clone()
    };
    assert_eq!(watch(20)["step"], "wait");
    assert_eq!(watch(29)["step"], "wait");
    assert_eq!(watch(30)["step"], "back");
    assert_eq!(watch(30)["note"], "pro100-dot did not take it within 30 minutes.");
    let accepted = concat!(
        r#"{"from":"pro100-dot","replyTo":1,"text":"On it","at":"1970-01-01T00:20:00Z"}"#, "\n",
    );
    std::fs::write(&mail_path, format!("{letter}{unrelated}{accepted}")).unwrap();
    assert_eq!(watch(32)["step"], "wait", "a valid take at twenty minutes survives the original thirty-minute deadline");
}
