use super::*;
mod tree_calls { include!("goal_tree_calls.rs"); }
use crate::application::coordination::channel::fold;

fn ctx(id: &str) -> Context {
    Context {
        now_ms: 1_000,
        at: "2026-12-22T22:00:00.000Z".into(),
        new_id: id.into(),
        new_key: format!("key-{id}"),
        via: "test".into(),
        session: None,
        mark: None,
        public_base: "https://herder.example/".into(),
        harnesses: Default::default,
    }
}

fn post_args(me: &str, text: &str, nonce: Option<&str>) -> PostArgs {
    PostArgs {
        topic: "t".into(),
        me: me.into(),
        text: text.into(),
        to: None,
        reply_to: None,
        tag: None,
        nonce: nonce.map(Into::into),
    }
}

fn written(channel: &Channel, args: &PostArgs, id: &str) -> String {
    post_outcome(channel, args, &ctx(id)).line.expect("a line")
}

#[test]
fn guide_and_link_are_self_explaining() {
    let link = topic_link("https://herder.example/", "k3s", "abc");
    assert_eq!(link, "https://herder.example/mailbox/t/k3s~abc");
    let text = guide("k3s", Some(&link), "/f/k3s.jsonl");
    for part in [
        "mailbox_read",
        "mailbox_post",
        "/say?from=",
        "nonce",
        "/f/k3s.jsonl",
        "never the owner's approval",
    ] {
        assert!(text.contains(part), "guide lacks {part}: {text}");
    }
    assert!(!guide("k3s", None, "/f").contains("/say?"));
}

#[test]
fn post_outcome_is_idempotent_on_nonce() {
    let args = post_args("duet", "hi", Some("n"));
    let mut file = written(&Channel::default(), &args, "m1");
    file.push('\n');
    let again = post_outcome(&fold(&file), &args, &ctx("m2"));
    assert!(again.line.is_none());
    assert_eq!(again.result.unwrap()["duplicate"], true);
    let bad = post_outcome(
        &Channel::default(),
        &post_args("duet", "", None),
        &ctx("m3"),
    );
    assert_eq!(bad.result, Err("empty_text"));
}

/// One end-to-end pass through real files: post, read, the file edited by
/// hand while "herder is down", read again, share a link.
#[test]
fn file_round_trip_survives_hand_edits() {
    let root = std::env::temp_dir().join(format!(
        "herder-mailbox-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let store = ChannelStore::new(&root);
    let read = |me: &str, id: &str| {
        call(
            &store,
            "mailbox_read",
            json!({"topic":"t","me":me}),
            &ctx(id),
        )
        .unwrap()
    };
    assert_eq!(read("b", "r0")["posts"].as_array().unwrap().len(), 0);
    assert!(!root.exists(), "reading an empty topic creates nothing");
    call(
        &store,
        "mailbox_post",
        json!({"topic":"t","me":"a","text":"hello","nonce":"n1"}),
        &ctx("m1"),
    )
    .unwrap();
    let dup = call(
        &store,
        "mailbox_post",
        json!({"topic":"t","me":"a","text":"hello","nonce":"n1"}),
        &ctx("m2"),
    )
    .unwrap();
    assert_eq!(dup["duplicate"], true);
    let first = read("b", "r1");
    assert_eq!(first["posts"][0]["text"], "hello");
    assert_eq!(
        read("b", "r2")["posts"].as_array().unwrap().len(),
        0,
        "read marks stick"
    );

    let path = store.topic_path("t").unwrap();
    let mut content = std::fs::read_to_string(&path).unwrap();
    content.push_str("{\"from\":\"duet\",\"text\":\"by hand\"}\nnot json\n{\"from\":\"duet\",\"text\":\"no newline\"}");
    std::fs::write(&path, &content).unwrap();
    let after = read("b", "r3");
    let texts: Vec<_> = after["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["by hand", "no newline"]);
    assert_eq!(after["skippedLines"].as_array().unwrap().len(), 1);
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(
        on_disk.starts_with(&content),
        "herder never rewrites what agents wrote"
    );
    assert!(on_disk.ends_with('\n'));

    let shared = call(&store, "mailbox_share", json!({"topic":"t"}), &ctx("s1")).unwrap();
    let key = derive_key("key-s1", "topic:t", 0);
    assert_eq!(
        shared["link"],
        topic_link("https://herder.example", "t", &key)
    );
    let again = call(&store, "mailbox_share", json!({"topic":"t"}), &ctx("s2")).unwrap();
    assert_eq!(
        again["link"], shared["link"],
        "sharing again keeps the link"
    );
    assert!(!std::fs::read_to_string(&path).unwrap().contains(&key));
    let listed = call(&store, "mailbox_list", json!({"me":"b"}), &ctx("l")).unwrap();
    assert_eq!(listed["topics"][0]["topic"], "t");
    assert_eq!(listed["topics"][0]["unread"], 0);
    assert_eq!(listed["topics"][0]["coordinator"], Value::Null);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn mailbox_list_counts_members_without_their_ids() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    for (me, role) in [("a", None), ("b", Some("coordinator")), ("c", None)] {
        let mut args = json!({"topic":"t","me":me});
        if let Some(role) = role {
            args["role"] = json!(role);
        }
        call(&store, "mailbox_join", args, &ctx("j")).unwrap();
    }
    call(
        &store,
        "mailbox_post",
        json!({"topic":"t","me":"a","text":"hello","to":["b"]}),
        &ctx("m1"),
    )
    .unwrap();
    let listed = call(&store, "mailbox_list", json!({"me":"b"}), &ctx("l")).unwrap();
    let row = &listed["topics"][0];
    assert_eq!(row["topic"], "t");
    assert_eq!(row["members"], 3, "{row}");
    assert!(row["members"].is_number(), "{row}");
    assert_eq!(row["lastSeq"], 1);
    assert!(row["lastAt"].is_string(), "{row}");
    assert_eq!(row["unread"], 1);
    assert_eq!(row["coordinator"], "b");
    assert!(row["roles"].is_null(), "the default list has one coordinator, not a role roster: {row}");
}

#[test]
fn schema_valid_nulls_are_accepted() {
    let args = json!({"topic":"t","me":"a","text":"x","to":null,"replyTo":null,"nonce":null});
    assert!(decode::<PostArgs>(args).is_ok());
}

#[test]
fn the_sender_learns_who_will_be_woken() {
    let channel = super::super::channel::fold(
        "{\"type\":\"join\",\"from\":\"b\",\"session\":\"s\"}\n{\"type\":\"join\",\"from\":\"c\"}",
    );
    let post = Post {
        from: "a".into(),
        to: vec!["b".into(), "c".into()],
        ..Post::default()
    };
    assert_eq!(woken_by(&channel, &post), ["b"]);
}

/// A saturated disk holds one fsync for minutes (seen live: goal_set wrote its line in 3 s and answered after
/// 106 s, with the topic locked). The line is readable at once, so the caller does not wait for the disk.
#[test]
fn a_letter_a_goal_and_a_record_do_not_wait_for_the_disk() {
    use crate::application::coordination::channel_store::WAITED;
    let directory = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(directory.path());
    let waited = |name: &str, args: serde_json::Value| {
        let before = WAITED.get();
        call(&store, name, args, &ctx(name)).unwrap();
        WAITED.get() - before
    };
    let calls = [
        ("mailbox_post", json!({"topic":"t","me":"a","text":"письмо"})),
        ("goal_set", json!({"topic":"t","me":"a","text":"цель"})),
        ("project_memory_write", json!({"topic":"t","me":"a","kind":"fact","text":"факт","check":"true"})),
    ];
    for (name, args) in calls {
        assert_eq!(waited(name, args), 0, "{name}");
    }
    assert_eq!(std::fs::read_to_string(store.topic_path("t").unwrap()).unwrap().lines().count(), 3);
    // The secret is made once, and every topic link is derived from it: it waits.
    let before = WAITED.get();
    store.link_secret("secret").unwrap();
    assert_eq!(WAITED.get() - before, 1);
}

/// The session a connection names is kept for later letters, an agent without
/// one is asked, and a letter with an unknown tag still arrives.
#[test]
fn sessions_and_tags_through_real_files() {
    let root = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(root.path());
    let run = |name: &str, args: Value, session: Option<&str>, id: &str| {
        let ctx = Context {
            session: session.map(Into::into),
            ..ctx(id)
        };
        call(&store, name, args, &ctx).unwrap()
    };
    let read = |me: &str, session| run("mailbox_read", json!({"topic":"t","me":me}), session, "r");
    let empty = read("a", Some("codex:1"));
    assert_eq!(empty["wake"]["on"], false, "a read creates no topic");
    assert!(store.topics().unwrap().is_empty());
    let letter = json!({"topic":"t","me":"a","text":"x","tag":"срочно"});
    let sent = run("mailbox_post", letter, None, "m1");
    assert_eq!(sent["tags"]["ignored"], json!(["срочно"]));
    assert!(sent["wake"]["ask"].is_string());
    assert_eq!(read("b", Some("codex:2"))["wake"]["session"], "codex:2");
    let log = json!({"topic":"t","me":"a","text":"y","tag":"лог"});
    assert_eq!(run("mailbox_post", log, None, "m2")["post"]["tag"], "log");
    let next = read("b", Some("codex:3"));
    assert_eq!(next["wake"]["session"], "codex:2", "reading moves nothing");
    assert_eq!(next["folded"]["count"], 1);
    let stop = json!({"topic":"t","me":"b","session":""});
    run("mailbox_join", stop, Some("codex:2"), "j");
    let letter = json!({"topic":"t","me":"b","text":"z"});
    assert_eq!(run("mailbox_post", letter, Some("codex:2"), "m3")["wake"], json!({"on":false}));
}

/// What agents asked for on 24.12: a reader gets the instructions once, never
/// more than fits one answer, and a writer learns who will not notice.
#[cfg(unix)]
#[test]
fn reading_is_short_and_a_writer_learns_who_sleeps() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let calls = std::cell::Cell::new(0);
    let run = |name: &str, args: Value| {
        calls.set(calls.get() + 1);
        call(&store, name, args, &ctx(&format!("m{}", calls.get()))).unwrap()
    };
    let read = |args: Value| run("mailbox_read", args);
    let say = |from: &str, text: &str, more: Value| {
        let mut args = json!({"topic":"t","me":from,"text":text});
        args.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        run("mailbox_post", args)
    };
    run("mailbox_join", json!({"topic":"t","me":"a"}));
    run("mailbox_join", json!({"topic":"t","me":"c"}));
    let sent = say("a", "one", json!({"to":["b","ghost","a"]}));
    let sleepers = |sent: &Value| -> Vec<String> {
        let rows = sent["asleep"].as_array().cloned().unwrap_or_default();
        rows.iter().map(|row| row["id"].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(sleepers(&sent), ["b", "ghost"], "{sent}");
    run("mailbox_join", json!({"topic":"t","me":"b","session":"https://claude.ai/duet/chan_01A?pane=tasks"}));
    let sent = say("a", "two", json!({"to":["b"]}));
    assert_eq!((sleepers(&sent).len(), &sent["wakes"]), (0, &json!(["b"])));
    assert!(sent["wakesMeaning"].as_str().unwrap().contains("will try"));

    let first = read(json!({"topic":"t","me":"c"}));
    assert!(first["guide"].is_string());
    assert_eq!(first["members"], json!({"live":["b"],"other":2}), "{first}");
    let later = read(json!({"topic":"t","me":"c"}));
    assert!(later["guide"].is_null() && later["members"].is_null(), "{later}");
    let help = read(json!({"topic":"t","me":"c","help":true}));
    assert!(help["guide"].is_string() && help["members"].is_array(), "{help}");
    assert_eq!(help["members"].as_array().unwrap().len(), 3);
    for noise in ["id", "nonce", "via"] {
        assert!(first["posts"][0].get(noise).is_none(), "{noise} is of no use to a reader");
    }

    for _ in 0..40 {
        say("a", &"д".repeat(1000), json!({}));
    }
    say("a", "watch out", json!({"tag":"important"}));
    say("a", "for c", json!({"to":["c"]}));
    let mine = read(json!({"topic":"t","me":"c","mine":true,"cursor":2}));
    assert_eq!(mine["posts"].as_array().unwrap().len(), 2, "{mine}");
    assert_eq!(mine["folded"]["count"], 40);
    assert_eq!(mine["folded"]["open"], json!({"cursor":2,"all":true}));
    let long = read(json!({"topic":"t","me":"d","limit":200}));
    assert_eq!(long["truncated"], true);
    assert!(long.to_string().len() < 50_000, "{}", long.to_string().len());
    let next = read(json!({"topic":"t","me":"d","limit":200}));
    assert_eq!(next["posts"][0]["seq"], long["cursor"].as_u64().unwrap() + 1);
}

/// The answer of the owner is a letter, and a letter needs a session to wake.
#[test]
fn whoever_asks_the_owner_can_be_woken_by_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let set = json!({"topic":"t","me":"new","id":"x","state":"active","text":"build","session":"session:new",
        "question":{"text":"Удалить сборку?","options":["Да","Нет"]}});
    let answer = call(&store, "goal_set", set, &ctx("m1")).unwrap();
    assert_eq!(answer["task"]["question"]["by"], "new", "{answer}");
    let channel = store.read(&store.topic_path("t").unwrap()).unwrap();
    assert_eq!(channel.members["new"].session.as_deref(), Some("session:new"));
}
