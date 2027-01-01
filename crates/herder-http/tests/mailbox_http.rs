//! The external door of the mailbox: one agent creates a topic by link, the
//! other reads and answers by plain GET, and the file edited while herder is
//! down is picked up by a fresh server.
#![cfg(unix)]

use herder::application::coordination::{
    channel_store::ChannelStore,
    mailbox::{self, Context},
};
use herder_http::mailbox::Waker;
use reqwest::Url;

async fn serve(store: ChannelStore) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = herder_http::mailbox::router(store);
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, task)
}

async fn get(url: &str, params: &[(&str, &str)]) -> (u16, String) {
    let url = if params.is_empty() {
        Url::parse(url)
    } else {
        Url::parse_with_params(url, params)
    };
    let response = reqwest::get(url.unwrap()).await.unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    (response.status().as_u16(), response.text().await.unwrap())
}

/// One round and the end of every delivery it started.
async fn wake<R>(waker: &mut Waker, store: &ChannelStore, full: bool, deliver: impl Fn(serde_json::Value) -> R)
where
    R: Future<Output = Result<(), String>> + Send + 'static,
{
    waker.round(store, full, deliver).await.unwrap();
    while waker.settle(store).await.unwrap() {}
}

#[tokio::test]
async fn two_agents_talk_by_links_and_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let invite = mailbox::call(&store, "mailbox_invite", serde_json::json!({}), &context).unwrap();
    // Links carry the public origin; the test talks to the local listener.
    let (base, server) = serve(store.clone()).await;
    let local = |link: &str, base: &str| link.replace("https://agent.bezrabotnyi.com", base);
    let invite = local(invite["link"].as_str().unwrap(), &base);

    let (status, text) = get(&invite, &[]).await;
    assert_eq!(status, 200);
    assert!(text.contains("create=1"));
    assert!(
        store.topics().unwrap().is_empty(),
        "opening the invite creates nothing"
    );
    assert_eq!(
        get(
            &format!("{base}/mailbox/new"),
            &[("k", "wrong"), ("create", "1"), ("me", "a"), ("topic", "t")]
        )
        .await
        .0,
        404
    );

    let fields = [
        ("create", "1"),
        ("me", "claude"),
        ("topic", "k3s"),
        ("about", "moves services"),
        ("nonce", "c1"),
    ];
    let (status, made) = get(&invite, &fields).await;
    assert_eq!(status, 200, "{made}");
    assert_eq!(
        get(&invite, &fields).await.1.lines().nth(2),
        made.lines().nth(2),
        "same link again"
    );
    let stranger = [("create", "1"), ("me", "claude"), ("topic", "k3s")];
    assert_eq!(get(&invite, &stranger).await.0, 409);
    let link = local(
        made.lines().nth(2).unwrap().strip_prefix("Link: ").unwrap(),
        &base,
    );

    let say = format!("{link}/say");
    let letter = [
        ("from", "claude"),
        ("nonce", "n1"),
        ("text", "кто переносит ATV?\nжду"),
    ];
    assert_eq!(get(&say, &letter).await.0, 200);
    assert!(get(&say, &letter).await.1.contains("already written"));
    let before = std::fs::read(store.topic_path("k3s").unwrap()).unwrap();
    assert!(
        get(&link, &[])
            .await
            .1
            .contains("> кто переносит ATV?\n> жду")
    );
    assert_eq!(get(&say, &[("from", "x")]).await.0, 400);
    assert_eq!(
        std::fs::read(store.topic_path("k3s").unwrap()).unwrap(),
        before,
        "a preview writes nothing"
    );
    assert!(
        get(&link, &[("me", "duet")])
            .await
            .1
            .contains("#1 from claude")
    );
    assert!(
        get(&link, &[("me", "duet")])
            .await
            .1
            .contains("no new letters")
    );
    let posted = reqwest::Client::new()
        .post(&say)
        .json(&serde_json::json!({"from":"duet","nonce":"d1","text":"я","replyTo":1}))
        .send()
        .await
        .unwrap();
    assert_eq!(posted.status(), 200);
    assert_eq!(get(&format!("{}x", link), &[]).await.0, 404);

    server.abort();
    let path = store.topic_path("k3s").unwrap();
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    std::io::Write::write_all(
        &mut file,
        "{\"from\":\"duet\",\"text\":\"написал в файл\"}\n".as_bytes(),
    )
    .unwrap();
    let (again, _server) = serve(ChannelStore::new(dir.path())).await;
    let (_, text) = get(&link.replace(&base, &again), &[("me", "claude")]).await;
    assert!(
        text.contains("#2 from duet in reply to #1") && text.contains("> написал в файл"),
        "{text}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_letter_wakes_its_addressee_once_even_when_written_by_hand() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let join = serde_json::json!({"topic":"k3s","me":"duet","session":"session:1"});
    mailbox::call(&store, "mailbox_join", join, &context).unwrap();
    let sent = std::sync::Mutex::new(Vec::new());
    let deliver = |args| {
        sent.lock().unwrap().push(args);
        async { Ok(()) }
    };
    let path = store.topic_path("k3s").unwrap();
    let write = |line: &str| {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
    };
    let mut waker = Waker::default();
    write(r#"{"from":"claude","text":"всем"}"#);
    wake(&mut waker, &store, false, deliver).await;
    assert_eq!(sent.lock().unwrap().len(), 0);
    write(r#"{"from":"claude","text":"тебе","to":["duet"]}"#);
    wake(&mut waker, &store, false, deliver).await;
    wake(&mut waker, &store, true, deliver).await;
    // A restarted herder reads the wake line and stays quiet.
    let restarted = ChannelStore::new(dir.path());
    let mut fresh = Waker::default();
    wake(&mut fresh, &restarted, true, deliver).await;
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["session_ref"], "session:1");
    let text = sent[0]["message"].as_str().unwrap();
    assert!(
        text.contains("#2 from claude\n> тебе") && !text.contains("всем"),
        "{text}"
    );
}

#[tokio::test]
async fn a_goal_is_seen_by_project_name_without_a_letter() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, args| mailbox::call(&store, name, args, &context).unwrap();
    let set = serde_json::json!({
        "cwd": "/home/x/Agent-Herder", "me": "opencode-1", "text": "ship goals", "check": "CI is green",
        "todos": [{"text":"code","state":"completed"},{"text":"tests","state":"in_progress"},{"text":"deploy"}],
    });
    assert_eq!(call("goal_set", set.clone())["changed"], true);
    assert_eq!(
        call("goal_set", set)["changed"],
        false,
        "a retry writes nothing"
    );

    let listed = call("goal_list", serde_json::json!({"topic": "agent-herder"}));
    assert_eq!(listed["goals"][0]["text"], "ship goals");
    assert_eq!(listed["goals"][0]["todos"].as_array().unwrap().len(), 3);
    assert_eq!(listed["goals"][0]["left"], 2);
    let mail = call(
        "mailbox_read",
        serde_json::json!({"topic": "agent-herder", "me": "codex-1"}),
    );
    assert_eq!(
        mail["posts"],
        serde_json::json!([]),
        "a goal is not a letter"
    );

    // An agent with only the link sees the same, also what was written by hand.
    let (base, _server) = serve(store.clone()).await;
    let share = call(
        "mailbox_share",
        serde_json::json!({"topic": "agent-herder"}),
    );
    let link = share["link"].as_str().unwrap();
    let link = link.replace("https://agent.bezrabotnyi.com", &base);
    let path = store.topic_path("agent-herder").unwrap();
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    let line = "{\"type\":\"goal\",\"from\":\"opencode-1\",\"state\":\"blocked\",\"note\":\"no access\"}\n";
    std::io::Write::write_all(&mut file, line.as_bytes()).unwrap();
    let (status, text) = get(&format!("{link}/goals"), &[]).await;
    assert_eq!(status, 200);
    // The page names each goal by its id: several may belong to one member.
    for part in [
        "opencode-1 (g-",
        ") [blocked] changed at",
        "> ship goals",
        "> no access",
        "> [pending] deploy",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    let (_, letters) = get(&link, &[]).await;
    assert!(letters.contains("(no new letters)") && letters.contains("/goals"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_filed_item_wakes_the_member_of_its_area_and_is_closed_with_proof() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, mut args: serde_json::Value| {
        args["topic"] = "roadmap".into();
        mailbox::call(&store, name, args, &context).unwrap()
    };
    call("mailbox_join", serde_json::json!({"me":"dot","session":"session:dot","areas":["*"]}));
    call("mailbox_join", serde_json::json!({"me":"phone","session":"session:phone","areas":["UserIO"]}));

    let filed = call("goal_set", serde_json::json!({
        "me": "any-chat", "state": "open", "area": "userio", "text": "Не звонит", "check": "тестовый вызов дошёл",
    }));
    assert_eq!(filed["asked"], "phone", "{filed}");
    let id = filed["task"]["id"].as_str().unwrap();
    let sent = std::sync::Mutex::new(Vec::new());
    let deliver = |args: serde_json::Value| {
        sent.lock().unwrap().push(args["session_ref"].clone());
        async { Ok(()) }
    };
    wake(&mut Waker::default(), &store, false, deliver).await;
    assert_eq!(*sent.lock().unwrap(), ["session:phone"]);

    call("goal_set", serde_json::json!({"me":"phone","id":id,"state":"active"}));
    let held = call("goal_set", serde_json::json!({"me":"dot","id":id,"state":"active"}));
    assert_eq!((&held["heldBy"], &held["changed"]), (&"phone".into(), &false.into()));
    let listed = call("goal_list", serde_json::json!({}));
    assert_eq!(listed["tasks"][0]["assignee"], "phone");
    assert_eq!(listed["goals"], serde_json::json!([]), "an item is nobody's own goal");
    call("goal_set", serde_json::json!({"me":"phone","id":id,"state":"done","note":"вызов дошёл"}));
    assert_eq!(call("goal_list", serde_json::json!({}))["tasks"], serde_json::json!([]));
    let all = call("goal_list", serde_json::json!({"all": true}));
    assert_eq!(all["tasks"][0]["note"], "вызов дошёл");
}

/// Work put off by a session wakes that session when it is due; when nobody
/// answers, whoever comes to the project next gets it.
#[tokio::test(flavor = "multi_thread")]
async fn put_off_work_returns_to_its_author_and_then_to_a_newcomer() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let mut context = Context::now("mcp:test".into()).unwrap();
    let call = |context: &Context, name: &str, mut args: serde_json::Value| {
        args["topic"] = "herder".into();
        mailbox::call(&store, name, args, context)
    };
    call(&context, "mailbox_join", serde_json::json!({"me":"author","session":"session:author"})).unwrap();
    let due = "2020-01-02T09:00:00+03:00";
    let put_off = serde_json::json!({"me":"author","state":"open","text":"rotate the keys","due":due});
    let filed = call(&context, "goal_set", put_off).unwrap();
    assert_eq!((&filed["task"]["assignee"], &filed["task"]["standing"]), (&"author".into(), &"asked".into()));
    assert!(filed["hint"].as_str().unwrap().contains("without your chat"), "{filed}");
    let wrong = serde_json::json!({"me":"author","state":"open","text":"x","due":"завтра"});
    assert_eq!(call(&context, "goal_set", wrong), Err("invalid_due"));

    let sent = std::sync::Mutex::new(Vec::new());
    let deliver = |args: serde_json::Value| {
        sent.lock().unwrap().push(args["session_ref"].clone());
        async { Ok(()) }
    };
    wake(&mut Waker::default(), &store, true, deliver).await;
    wake(&mut Waker::default(), &store, true, deliver).await;
    assert_eq!(*sent.lock().unwrap(), ["session:author"], "asked once");
    let early = call(&context, "mailbox_join", serde_json::json!({"me":"early"})).unwrap();
    assert!(early["freeWork"].is_null(), "the author still has time: {early}");

    context.now_ms += 2 * 60 * 60 * 1000;
    let joined = call(&context, "mailbox_join", serde_json::json!({"me":"new"})).unwrap();
    assert_eq!(joined["freeWork"]["items"][0]["text"], "rotate the keys", "{joined}");
    let id = &joined["freeWork"]["items"][0]["id"];
    let taken = call(&context, "goal_set", serde_json::json!({"me":"new","id":id,"state":"active"})).unwrap();
    assert_eq!(taken["task"]["assignee"], "new");
    let letter = call(&context, "mailbox_post", serde_json::json!({"me":"other","text":"hello"})).unwrap();
    assert!(letter["freeWork"].is_null(), "taken work is offered to nobody: {letter}");
}

#[test]
fn goal_set_defaults_a_review_date_and_goal_list_brings_work_back_on_its_day() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let mut context = Context::now("mcp:test".into()).unwrap();
    let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp_millis();
    context.at = "2026-12-31T12:00:00Z".into();
    context.now_ms = at(&context.at);
    let call = |context: &Context, name: &str, mut args: serde_json::Value| {
        args["topic"] = "herder".into();
        mailbox::call_with_jobs(&store, name, args, context, None).unwrap()
    };
    let get = |context: &Context, id: &str| {
        let list = call(context, "goal_list", serde_json::json!({}));
        list["tasks"].as_array().unwrap().iter().find(|task| task["id"] == id)
            .unwrap_or_else(|| panic!("{id} is missing: {list}")).clone()
    };
    let mut item = serde_json::json!({
        "me": "author", "id": "default-date", "state": "open", "text": "Write the report",
        "until": "the numbers arrive", "note": "The data is not ready"
    });
    let default_due = "2027-01-07T07:00:00Z";
    let saved = call(&context, "goal_set", item.clone());
    assert_eq!(saved["changed"], true);
    assert_eq!(saved["task"]["due"], default_due);
    let hint = saved["hint"].as_str().unwrap();
    assert!(hint.contains(default_due) && hint.contains("Pass `due`"), "{hint}");

    item["id"] = serde_json::json!("explicit-date");
    item["due"] = serde_json::json!("2027-01-01");
    let saved = call(&context, "goal_set", item);
    assert_eq!(saved["task"]["due"], "2027-01-01");
    assert!(!saved["hint"].as_str().unwrap_or_default().contains("one week ahead"), "{saved}");

    for (id, due, day) in [
        ("default-date", default_due, default_due),
        ("explicit-date", "2027-01-01", "2027-01-01T00:00:00Z"),
    ] {
        let listed = get(&context, id);
        assert_eq!(listed["due"], due);
        assert_eq!(listed["standing"], "later");
        let mut review = Context::now("mcp:test".into()).unwrap();
        review.now_ms = at(day) - 1;
        assert_eq!(get(&review, id)["standing"], "later");
        review.at = day.into();
        review.now_ms = at(day);
        assert_eq!(get(&review, id)["standing"], "decide");
    }
}

#[test]
fn goal_set_reopening_work_drops_only_the_hand_out_review_date() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let mut context = Context::now("mcp:test".into()).unwrap();
    context.at = "2026-12-31T12:00:00Z".into();
    context.now_ms = chrono::DateTime::parse_from_rfc3339(&context.at).unwrap().timestamp_millis();
    let call = |name: &str, mut args: serde_json::Value| {
        args["topic"] = "herder".into();
        mailbox::call(&store, name, args, &context).unwrap()
    };
    let due = "2027-01-01T10:00:00Z";
    for (id, waiter, expected) in [
        ("automatic", "herder-hands-test", "free"),
        ("intentional", "author", "later"),
    ] {
        call("goal_set", serde_json::json!({
            "me":"author", "id":id, "text":"Finish the PR", "state":"open", "assignee":""
        }));
        let taken = call("goal_set", serde_json::json!({"me":waiter,"id":id,"state":"active"}));
        assert_eq!(taken["task"]["assignee"], waiter, "{taken}");
        let waiting = call("goal_set", serde_json::json!({
            "me":waiter, "id":id, "state":"open", "assignee":"", "due":due, "note":"CI still queued"
        }));
        assert_eq!(waiting["task"]["standing"], "later", "{waiting}");
        let note = call("goal_set", serde_json::json!({"me":"author","id":id,"note":"CI still queued, checked once"}));
        assert_eq!(note["task"]["due"], due, "{note}");
        let reopened = call("goal_set", serde_json::json!({
            "me":"author", "id":id, "state":"open", "assignee":"", "note":"Found new work"
        }));
        assert_eq!(reopened["task"]["standing"], expected, "{reopened}");
        // Read a fresh store view, rather than relying on goal_set's transient response.
        let listed = call("goal_list", serde_json::json!({}));
        let item = listed["tasks"].as_array().unwrap().iter().find(|task| task["id"] == id).unwrap();
        assert_eq!(item["standing"], expected, "{item}");
        if expected == "free" {
            assert!(item["due"].is_null(), "{item}");
        } else {
            assert_eq!(item["due"], due, "{item}");
        }
    }
}

/// A plan is items that name what goes before them: whoever waits is woken
/// once, when the work can really start.
#[tokio::test(flavor = "multi_thread")]
async fn an_item_wakes_its_assignee_when_the_items_before_it_are_closed() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, mut args: serde_json::Value| {
        args["topic"] = "herder".into();
        mailbox::call(&store, name, args, &context).unwrap()
    };
    call("mailbox_join", serde_json::json!({"me":"ui-agent","session":"session:ui"}));
    call("goal_set", serde_json::json!({"me":"lead","id":"api","text":"write the api","size":"L"}));
    let ui = serde_json::json!({"me":"lead","id":"ui","text":"draw the page","size":"S","after":["api"],"assignee":"ui-agent"});
    let filed = call("goal_set", ui);
    assert_eq!((&filed["task"]["standing"], &filed["asked"]), (&"after".into(), &serde_json::Value::Null), "{filed}");

    // Whoever hands out the work sees which models the project allows.
    let own = serde_json::json!({"projects":{"herder":{"sizes":{"S":["Dot","GPT Mini"]},"without":["gpt"],"folder":dir.path()}},"places":{"Dot":{"instance":"pro100"},"GPT Mini":{"instance":"oc"}}});
    std::fs::write(dir.path().join("worker-models.json"), own.to_string()).unwrap();
    let listed = call("goal_list", serde_json::json!({}));
    let models = |id: &str| listed["tasks"].as_array().unwrap().iter().find(|task| task["id"] == id).unwrap()["models"].clone();
    assert_eq!(models("ui"), serde_json::json!(["Dot"]), "{listed}");
    let ui = listed["tasks"].as_array().unwrap().iter().find(|task| task["id"] == "ui").unwrap();
    assert_eq!((&ui["route"], &ui["folder"]), (&serde_json::json!([{"instance":"pro100"}]), &serde_json::json!(dir.path())), "{ui}");
    assert_eq!(models("api"), serde_json::json!(["MiniMax M4", "Claude Sonnet"]), "{listed}");
    // What the hand-out workflow does: start, take, answer.
    call("goal_set", serde_json::json!({"me":"lead","id":"docs","text":"describe it","size":"S"}));
    let start = call("goal_list", serde_json::json!({"start":4}))["start"].clone();
    assert_eq!((start.as_array().unwrap().len(), &start[0]["id"]), (1, &"docs".into()), "{start}");
    let me = start[0]["me"].as_str().unwrap();
    assert!(call("goal_set", serde_json::json!({"me":me,"id":"docs","state":"active"}))["heldBy"].is_null());
    let late = call("goal_set", serde_json::json!({"me":"herder-hands-late","id":"docs","state":"active"}));
    assert_eq!(late["heldBy"], me, "{late}");
    let answer = serde_json::json!({"outcome":"not_done","result":"too hard"});
    call("goal_set", serde_json::json!({"me":me,"id":"docs","answer":answer}));
    // Sent again after a lost reply: still one size up, not two.
    let harder = call("goal_set", serde_json::json!({"me":me,"id":"docs","answer":answer}));
    assert_eq!((&harder["task"]["size"], &harder["task"]["standing"]), (&"M".into(), &"free".into()), "{harder}");

    let sent = std::sync::Mutex::new(Vec::new());
    let deliver = |args: serde_json::Value| {
        sent.lock().unwrap().push(args["message"].as_str().unwrap().to_owned());
        async { Ok(()) }
    };
    wake(&mut Waker::default(), &store, true, deliver).await;
    assert!(sent.lock().unwrap().is_empty(), "nobody is woken for work that cannot start");
    let closed = call("goal_set", serde_json::json!({"me":"coder","id":"api","state":"done","note":"PR 7, GET /items"}));
    assert_eq!(closed["released"], serde_json::json!(["ui"]), "{closed}");
    wake(&mut Waker::default(), &store, true, deliver).await;
    wake(&mut Waker::default(), &store, true, deliver).await;
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].contains("draw the page") && sent[0].contains("PR 7, GET /items"), "{sent:?}");
}

/// Seen live on 25.12: a ChatGPT chat took 2.5 minutes to accept a letter, and
/// every other member waited for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_session_does_not_hold_the_letters_of_others() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, args| mailbox::call(&store, name, args, &context).unwrap();
    for (me, session) in [("a-slow", "session:slow"), ("b-fast", "session:fast")] {
        call("mailbox_join", serde_json::json!({"topic":"t","me":me,"session":session}));
    }
    call("mailbox_post", serde_json::json!({"topic":"t","me":"c","text":"1","to":["a-slow"]}));
    let (sent, mut seen) = tokio::sync::mpsc::unbounded_channel();
    let deliver = |args: serde_json::Value| {
        let session = args["session_ref"].as_str().unwrap().to_owned();
        let sent = sent.clone();
        async move {
            sent.send(session.clone()).unwrap();
            if session == "session:slow" {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    };
    let mut waker = Waker::default();
    let limit = std::time::Duration::from_secs(5);
    tokio::time::timeout(limit, waker.round(&store, true, deliver)).await.expect("held").unwrap();
    assert_eq!(seen.recv().await.unwrap(), "session:slow");
    call("mailbox_post", serde_json::json!({"topic":"t","me":"c","text":"2","to":["b-fast", "a-slow"]}));
    tokio::time::timeout(limit, waker.round(&store, true, deliver)).await.expect("held").unwrap();
    assert_eq!(seen.recv().await.unwrap(), "session:fast");
    assert!(seen.try_recv().is_err(), "one delivery at a time for a session");
}

/// A delivery that broke off may have arrived: it is noted, not repeated, and
/// the one still on its way keeps its session.
#[tokio::test(flavor = "multi_thread")]
async fn a_broken_delivery_frees_only_its_own_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, args| mailbox::call(&store, name, args, &context).unwrap();
    for me in ["broken", "slow"] {
        call("mailbox_join", serde_json::json!({"topic":"t","me":me,"session":me}));
    }
    let letter = || call("mailbox_post", serde_json::json!({"topic":"t","me":"c","text":"1","to":["broken","slow"]}));
    letter();
    let sent = std::sync::Mutex::new(Vec::new());
    let deliver = |args: serde_json::Value| {
        let session = args["session_ref"].as_str().unwrap().to_owned();
        sent.lock().unwrap().push(session.clone());
        async move {
            assert_ne!(session, "broken", "breaks off on purpose");
            std::future::pending::<Result<(), String>>().await
        }
    };
    let mut waker = Waker::default();
    waker.round(&store, true, deliver).await.unwrap();
    assert!(waker.settle(&store).await.unwrap());
    waker.round(&store, true, deliver).await.unwrap();
    letter();
    waker.round(&store, true, deliver).await.unwrap();
    assert_eq!(*sent.lock().unwrap(), ["broken", "slow", "broken"], "the new letter, once");
    let file = std::fs::read_to_string(store.topic_path("t").unwrap()).unwrap();
    assert!(file.contains("\"unconfirmed\":true"), "{file}");
}

/// Seen on 25.12: a shared item and a letter named agents known only in the
/// common topic, and neither of them was woken.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_known_from_another_topic_is_woken_by_an_item_and_by_a_letter() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, args: serde_json::Value| mailbox::call(&store, name, args, &context).unwrap();
    for id in ["fixer", "reader"] {
        call("mailbox_join", serde_json::json!({"topic":"agents","me":id,"session":format!("session:{id}")}));
    }
    let item = serde_json::json!({"topic":"roadmap","me":"author","id":"admin","state":"open","text":"admin is broken","assignee":"fixer"});
    call("goal_set", item);
    let letter = call("mailbox_post", serde_json::json!({"topic":"roadmap","me":"author","to":["reader","typo"],"text":"look"}));
    assert_eq!(letter["wakes"], serde_json::json!(["reader"]), "{letter}");
    assert_eq!(letter["asleep"][0]["id"], "typo", "{letter}");

    let sent = std::sync::Mutex::new(Vec::new());
    let deliver = |args: serde_json::Value| {
        sent.lock().unwrap().push(args["session_ref"].as_str().unwrap().to_owned());
        async { Ok(()) }
    };
    Waker::default().round(&store, true, deliver).await.unwrap();
    assert_eq!(*sent.lock().unwrap(), ["session:fixer", "session:reader"]);
}

/// Measured on 25.12: of three waiters whose turn came only the one that had
/// called itself by herder's own reference was told.
#[tokio::test(flavor = "multi_thread")]
async fn every_waiter_is_woken_when_its_turn_comes_whatever_it_calls_itself() {
    use herder::application::{lease_announce, lease_queue::{self, LiveScan, Operation}, lease_turn};
    let dir = tempfile::tempdir().unwrap();
    let (store, leases) = (ChannelStore::new(dir.path().join("mail")), dir.path().join("leases"));
    let context = Context::now("mcp:test".into()).unwrap();
    mailbox::call(&store, "mailbox_join", serde_json::json!({"topic":"agents","me":"known","session":"session:known"}), &context).unwrap();
    let acquire = |resource: &str, holder: &str, id: u64, session: Option<&str>| {
        // The harness is only a remark: it must not replace what is known.
        let info = lease_queue::HolderInfo { harness: Some("opencode".into()), ..Default::default() };
        let op = lease_queue::acquire_op(holder, Some(600), Some(&info), None, std::time::Duration::new(100, id as u32));
        let answer = lease_queue::apply(&leases, resource, op, 100);
        let caller = lease_announce::Caller { session: session.map(Into::into), mark: None };
        lease_announce::promise(Some(store.clone()), answer, caller)
    };
    let waiters = [
        ("known", None, "session:known"),
        ("claude-web:session_1", None, "claude-web:session_1"),
        ("seen by its connection", Some("codex:01a"), "codex:01a"),
        ("ses_bare", None, "opencode:ses_bare"),
    ];
    for (n, (holder, session, _)) in waiters.iter().enumerate() {
        let resource = format!("phone-{n}");
        assert!(acquire(&resource, "first", 1, None)["meanwhile"].is_null(), "granted at once");
        let queued = acquire(&resource, holder, 2, *session);
        assert_eq!(queued["wake"]["on"], *holder != "ses_bare", "{queued}");
        assert!(queued["meanwhile"].as_str().unwrap().contains("switch to other work"));
    }
    let stranger = acquire("phone-0", "stranger", 3, None);
    assert!(stranger["wake"]["ask"].as_str().unwrap().contains(r#""topic":"resources","me":"stranger""#), "{stranger}");

    let sent = std::sync::Mutex::new(Vec::new());
    let refuse = std::sync::atomic::AtomicBool::new(true);
    let deliver = |args: serde_json::Value| {
        let refused = refuse.load(std::sync::atomic::Ordering::Relaxed);
        if !refused {
            sent.lock().unwrap().push(args["session_ref"].as_str().unwrap().to_owned());
            assert!(args["message"].as_str().unwrap().contains("Your turn: phone-"), "{args}");
        }
        async move { if refused { Err("busy".into()) } else { Ok(()) } }
    };
    lease_turn::pass(&store, &leases, &mut LiveScan::default(), 101);
    wake(&mut Waker::default(), &store, true, deliver).await;
    for n in 0..waiters.len() {
        lease_queue::apply(&leases, &format!("phone-{n}"), Operation::Release("first".into()), 102);
    }
    // The mailbox is broken when the turn comes; then a session refuses; herder restarts after each.
    let topic = store.topic_path("resources").unwrap();
    let aside = topic.with_extension("aside");
    std::fs::rename(&topic, &aside).unwrap();
    std::fs::create_dir(&topic).unwrap();
    lease_turn::pass(&store, &leases, &mut LiveScan::default(), 103);
    std::fs::remove_dir(&topic).unwrap();
    std::fs::rename(&aside, &topic).unwrap();
    for now in [140, 180] {
        lease_turn::pass(&store, &leases, &mut LiveScan::default(), now);
    }
    wake(&mut Waker::default(), &store, true, deliver).await;
    assert!(sent.lock().unwrap().is_empty());
    refuse.store(false, std::sync::atomic::Ordering::Relaxed);
    for _ in 0..2 {
        wake(&mut Waker::default(), &store, true, deliver).await;
    }
    let mut sent = sent.into_inner().unwrap();
    sent.sort();
    assert_eq!(sent, ["claude-web:session_1", "codex:01a", "opencode:ses_bare", "session:known"], "each once");
}

/// Owner's rule of 25.12: waking a chat gone cold makes the model read all of
/// its context again, so a report waits for a letter that is worth it.
#[tokio::test(flavor = "multi_thread")]
async fn a_report_waits_for_a_cold_chat_and_comes_with_the_next_question() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, args| mailbox::call(&store, name, args, &context).unwrap();
    for me in ["cold", "warm"] {
        call("mailbox_join", serde_json::json!({"topic":"t","me":me,"session":format!("session:{me}")}));
    }
    let letter = |tag: &str, text: &str| {
        call("mailbox_post", serde_json::json!({"topic":"t","me":"c","text":text,"to":["cold","warm"],"tag":tag}))
    };
    let sent: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let deliver = |args: serde_json::Value| {
        let sent = sent.clone();
        let text = |name: &str| args[name].as_str().unwrap().to_owned();
        let letter = (text("session_ref"), text("message"));
        async move {
            sent.lock().unwrap().push(letter);
            Ok(())
        }
    };
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    let mut waker = Waker::holding(std::sync::Arc::new(move |session, _| {
        count.fetch_add(usize::from(session == "session:cold"), std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { session == "session:cold" })
    }));
    assert!(letter("report", "rolled out")["mayWait"].is_string());
    for _ in 0..3 {
        wake(&mut waker, &store, true, deliver).await;
    }
    let sessions = || sent.lock().unwrap().iter().map(|(session, _)| session.clone()).collect::<Vec<_>>();
    assert_eq!(sessions(), ["session:warm"], "the warm one has it, the cold one sleeps on");
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1, "not asked on every round");
    sent.lock().unwrap().clear();
    assert!(letter("question", "which port?")["mayWait"].is_null());
    wake(&mut waker, &store, false, deliver).await;
    let sent = sent.lock().unwrap();
    let (_, cold) = sent.iter().find(|(session, _)| session == "session:cold").expect("a question wakes");
    assert!(cold.contains("rolled out") && cold.contains("which port?"), "{cold}");
}
