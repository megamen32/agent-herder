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

#[test]
fn goal_list_shares_the_reason_after_reading_the_topic_log() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let path = store.topic_path("why").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, concat!(
        r#"{"type":"task","id":"prepare","from":"owner","text":"Подготовить стенд","title":"Подготовка стенда","due":"2031-02-01","state":"open"}"#, "\n",
        r#"{"type":"task","id":"run","from":"lead","text":"Проверить стенд","after":["prepare"]}"#, "\n",
    )).unwrap();
    let read = |args| call(&store, "goal_list", args, &ctx("why")).unwrap();
    let listed = read(json!({"topic":"why","brief":false}));
    let rows = listed["tasks"].as_array().unwrap();
    let why = |id: &str| rows.iter().find(|row| row["id"] == id).unwrap()["why"].clone();
    assert_eq!(why("prepare")["kind"], "due");
    assert_eq!(why("prepare")["name"], "вы");
    assert_eq!(why("run")["kind"], "dependency");
    assert_eq!(why("run")["name"], "Подготовка стенда");
    assert_eq!(why("run")["aboutWhen"]["kind"], "unknown");
    let detail = read(json!({"topic":"why","id":"run","brief":false}));
    assert_eq!(detail["item"]["why"], why("run"));
}

#[test]
fn goal_list_brief_keeps_the_same_wait_reason_in_each_topic() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    for (topic, body) in [
        ("owner-wait", concat!(
            r#"{"type":"task","id":"g","from":"owner","level":"goal","text":"Цель","needsOwner":true}"#, "\n",
            r#"{"type":"task","id":"x","from":"lead","parent":"g","text":"Работа"}"#, "\n",
        )),
        ("date-wait", concat!(
            r#"{"type":"task","id":"g","from":"owner","level":"goal","text":"Цель","state":"open","due":"2031-02-01"}"#, "\n",
            r#"{"type":"task","id":"x","from":"lead","parent":"g","text":"Работа"}"#, "\n",
        )),
    ] {
        let path = store.topic_path(topic).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    let read = |args| call(&store, "goal_list", args, &ctx("brief-why")).unwrap();
    let all = read(json!({"brief":true}));
    for (topic, kind) in [("owner-wait", "owner"), ("date-wait", "due")] {
        let full = read(json!({"topic":topic,"id":"g"}));
        let expected = &full["item"]["why"];
        assert_eq!(expected["kind"], kind);
        let one = read(json!({"topic":topic,"brief":true}));
        assert_eq!(&one["topics"][0]["tree"][0]["why"], expected);
        let entry = all["topics"].as_array().unwrap().iter()
            .find(|row| row["topic"] == topic).unwrap();
        assert_eq!(&entry["tree"][0]["why"], expected);
    }
}

#[test]
fn goal_list_reserves_project_places_after_a_known_account_reset() {
    const MIN: i64 = 60_000;
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let path = store.topic_path("reset").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, concat!(
        r#"{"type":"task","id":"a","from":"lead","text":"А","size":"S","gain":"owner"}"#, "\n",
        r#"{"type":"task","id":"b","from":"lead","text":"Б","size":"S"}"#, "\n",
        r#"{"type":"task","id":"c","from":"lead","text":"В","size":"M"}"#, "\n",
    )).unwrap();
    let save = |name, value: serde_json::Value| {
        std::fs::write(dir.path().join(name), value.to_string()).unwrap();
    };
    save("worker-models.json", json!({
        "byMark":false, "projects":{"reset":{"folder":dir.path(),"parallel":1}},
        "sizes":{"S":["held"],"M":["ready"]},
        "places":{"held":{"instance":"local","model":"held"},"ready":{"instance":"local","model":"ready"}}
    }));
    let now = 3 * MIN;
    save("worker-limits.json", json!({"limits":{
        "held":{"accounts":{"held-account":{"session":{"seenAt":now/1000,"used":95,"resetAt":(now+10*MIN)/1000}}}},
        "ready":{"accounts":{"ready-account":{}}}
    }}));
    save("model-results-durations.json", json!({"S":60*MIN,"M":5*MIN}));
    let mut context = ctx("after-reset");
    context.now_ms = now;
    let response = call(&store, "goal_list", json!({"topic":"reset","brief":false}), &context).unwrap();
    let rows = response["tasks"].as_array().unwrap();
    let why = |id: &str| &rows.iter().find(|row| row["id"] == id).unwrap()["why"];
    assert_eq!(why("c")["aboutWhen"]["kind"], "next_minute");
    assert_eq!(why("a")["kind"], "short_window");
    assert_eq!(why("a")["aboutWhen"]["ms"], now + 11 * MIN);
    assert_eq!(why("b")["kind"], "short_window");
    assert_eq!(why("b")["aboutWhen"]["ms"], now + 71 * MIN);
}

#[test]
fn goal_list_uses_saved_ladder_results_to_explain_an_available_route() {
    use crate::application::{automation_jobs::JobRegistry, coordination::mailbox::call_with_jobs};
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let path = store.topic_path("ladder").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, concat!(
        r#"{"type":"task","id":"old","from":"lead","text":"Готово","state":"done","size":"M","at":"1970-01-01T00:00:01Z"}"#, "\n",
        r#"{"type":"task","id":"next","from":"lead","text":"Новое дело","size":"M"}"#, "\n",
    )).unwrap();
    let save = |name, value: serde_json::Value| {
        std::fs::write(dir.path().join(name), value.to_string()).unwrap();
    };
    save("worker-models.json", json!({
        "byMark":false, "projects":{"ladder":{"folder":dir.path()}}, "sizes":{"M":["low"]},
        "places":{
            "low":{"instance":"local","model":"p/task-low"},
            "medium":{"instance":"local","model":"p/task-medium"},
            "max":{"instance":"local","model":"p/task-max"}
        },
        "ladder":{"measure":true,"models":[["low","medium","max"]]}
    }));
    let stopped = json!({"accounts":{"one":{"session":{"seenAt":1,"used":95,"resetAt":600}}}});
    save("worker-limits.json", json!({"limits":{"p/task-low":stopped,"p/task-max":stopped}}));
    let jobs = JobRegistry::open(dir.path().join("jobs.json")).unwrap();
    let context = ctx("ladder-result");
    let list_why = || {
        let response = call_with_jobs(
            &store, "goal_list", json!({"topic":"ladder","id":"next","brief":false}), &context, Some(&jobs),
        ).unwrap();
        response["item"]["why"].clone()
    };
    assert_eq!(list_why()["kind"], "short_window");
    save("model-results.json", json!({"reading":3,"runs":{"done-run":[{
        "run":"done-run","topic":"ladder","item":"old","model":"p/task-medium","at_ms":2000,
        "answered_ms":3000,"session":"fixture","said":"done","end":"done"
    }]}}));
    let why = list_why();
    assert_eq!(why["kind"], "queue");
    assert_eq!(why["aboutWhen"]["kind"], "next_minute");
}
