use herder::application::coordination::{
    channel_store::ChannelStore,
    mailbox::{self, Context},
    mailbox_wake,
};
use herder_http::mailbox::{
    LimitRead, Waker,
    experiment::{Trial, remember},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// The chat is as the last observation says.
fn unchanged() -> LimitRead {
    Arc::new(|_| Box::pin(async { Some(Value::Null) }))
}

#[tokio::test(flavor = "multi_thread")]
async fn fake_claude_gets_one_copy() {
    for (share, outcome, old, fresh) in [
        (0, "created", 1, 0),
        (100, "created", 0, 1),
        (100, "not_created", 1, 1),
        (100, "unknown", 0, 1),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path().join("mail"));
        let context = Context::now("mcp:test".into()).unwrap();
        let call = |name, args| {
            mailbox::call(
                &store,
                name,
                args,
                &Context::now("mcp:test".into()).unwrap(),
            )
            .unwrap()
        };
        let session = "claude-web:session_ABC123";
        for (me, address) in [("a", "session:a"), ("b", session)] {
            call(
                "mailbox_join",
                json!({"topic":"t","me":me,"session":address}),
            );
        }
        call(
            "mailbox_post",
            json!({"topic":"t","me":"a","to":["b"],"text":"private task","tag":"important","nonce":"example-nonce"}),
        );
        let due = mailbox_wake::Scan::default()
            .due(&store, context.now_ms, true)
            .unwrap()
            .pop()
            .unwrap();
        let baseline = mailbox_wake::delivery(&store, &due, 0, &context).unwrap().0;
        let cache = store.root().join(".observations");
        remember(
            &store,
            &json!({"share":100,"members":["a"]}),
            session,
            &json!({"cut":"secret"}),
        )
        .unwrap();
        assert!(!cache.exists());
        if share != 0 {
            std::fs::create_dir(&cache).unwrap();
            std::fs::File::create(cache.join("expired"))
                .unwrap()
                .set_modified(std::time::SystemTime::UNIX_EPOCH)
                .unwrap();
        }
        remember(
            &store,
            &json!({"share":share,"members":["b"]}),
            session,
            &json!({"status":"idle","model":"opus-5-6","lastActivityAt":context.now_ms-7200000,
            "meta":{"contextTokens":300000,"cut":"private summary"}}),
        )
        .unwrap();
        assert_eq!(store.root().join(".observations").exists(), share != 0);
        assert!(!cache.join("expired").exists());
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let trace = attempts.clone();
        let mut waker = Waker::default().experiment(Trial {
            look: unchanged(),
            status: unchanged(),
            settings: Arc::new(move || json!({"prices":{"opus-5-6":{"write":8,"read":0.2}},"hand_over":{"share":share,"members":"*"}})),
            create: Arc::new(move |_, _, prompt| {
                trace.lock().unwrap().push(prompt);
                Box::pin(async move {
                    json!({"outcome":outcome,"session_ref":(outcome=="created").then_some("fresh"),
                        "reason":(outcome=="not_created").then_some("No matching routine")})
                })
            }),
        });
        let sent = Arc::new(Mutex::new(Vec::new()));
        for _ in 0..2 {
            waker
                .round(&store, true, |args: Value| {
                    let sent = sent.clone();
                    async move {
                        sent.lock().unwrap().push(args);
                        Ok(())
                    }
                })
                .await
                .unwrap();
            while waker.settle(&store).await.unwrap() {}
        }
        // A wake whose outcome is unknown is also told to the writer of the letter.
        let (writer, reader): (Vec<Value>, Vec<Value>) =
            sent.lock().unwrap().drain(..).partition(|wake| wake["session_ref"] == "session:a");
        assert_eq!(reader.len(), old, "{outcome}");
        if old == 1 {
            assert_eq!(reader[0], baseline);
        }
        assert_eq!(writer.len(), usize::from(outcome == "unknown"), "{outcome}: {writer:?}");
        assert!(writer.iter().all(|wake| wake["message"].as_str().unwrap().contains("unconfirmed")), "{writer:?}");
        if outcome == "unknown" {
            let alerts = store
                .read(&store.topic_path("agent-herder").unwrap())
                .unwrap();
            assert_eq!(alerts.posts.len(), 1);
            assert_eq!(alerts.posts[0].to, ["agent-herder-chats"]);
        }
        if outcome == "not_created" {
            let raw = std::fs::read_to_string(store.topic_path("t").unwrap()).unwrap();
            assert!(raw.contains(r#""why":"No matching routine""#), "{raw}");
        }
        let prompts = attempts.lock().unwrap();
        assert_eq!(prompts.len(), fresh);
        for prompt in prompts.iter() {
            assert!(
                prompt.find("example-nonce").unwrap() < prompt.find("private summary").unwrap()
            );
            assert!(
                prompt.contains("private summary")
                    && prompt.contains("private task")
                    && prompt.contains("example-nonce")
            );
        }
        let file = std::fs::read_to_string(store.topic_path("t").unwrap()).unwrap();
        assert_eq!(
            file.lines().filter(|l| l.contains("handover") && l.contains(r#""from":"b""#)).count(),
            fresh
        );
        assert!(!file.contains("private summary"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn one_daily_slot_across_topics_and_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("mail"));
    let session = "claude-web:session_Test";
    let now = Context::now("test".into()).unwrap().now_ms;
    let trace = Arc::new(Mutex::new(Vec::new()));
    for (topic, state, last) in [
        ("running", "running", now - 7200000),
        ("warm", "idle", now),
        ("missing", "idle", 0),
        ("first", "idle", now - 7200000),
        ("second", "idle", now - 7200000),
    ] {
        let call = |name, args| {
            mailbox::call(
                &store,
                name,
                args,
                &Context::now("mcp:test".into()).unwrap(),
            )
            .unwrap()
        };
        call(
            "mailbox_join",
            json!({"topic":topic,"me":"b","session":session}),
        );
        call(
            "mailbox_post",
            json!({"topic":topic,"me":"a","to":["b"],"tag":"question","text":topic}),
        );
        let mut row = json!({"status":state,"model":"opus-5-6","lastActivityAt":last,"meta":{"contextTokens":300000,"cut":"brief"}});
        if last == 0 {
            row["lastActivityAt"] = Value::Null;
        }
        remember(&store, &json!({"share":100,"members":"*"}), session, &row).unwrap();
        let fresh = trace.clone();
        let mut waker = Waker::default().experiment(Trial {
            look: unchanged(),
            status: unchanged(),
            settings: Arc::new(|| json!({"prices":{"opus-5-6":{"write":8,"read":0.2}},"hand_over":{"members":["b"],"share":100,"per_day":1}})),
            create: Arc::new(move |_, _, _| {
                fresh.lock().unwrap().push("fresh");
                Box::pin(async {
                    json!({"create":{"effect":"confirmed","session_ref":"session:new"}})
                })
            }),
        });
        waker
            .round(&store, true, |_| {
                let old = trace.clone();
                async move {
                    old.lock().unwrap().push("old");
                    Ok(())
                }
            })
            .await
            .unwrap();
        while waker.settle(&store).await.unwrap() {}
    }
    assert_eq!(
        *trace.lock().unwrap(),
        ["old", "old", "old", "fresh", "old"]
    );
}

/// The observation dates from just after the previous letter: what the chat did
/// with that letter is not in it, and somebody may have written there since.
#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_chat_gets_the_old_one_as_it_is_now() {
    let cfg = || json!({"share":100,"members":"*"});
    let hours_ago = |now: i64, hours: i64| now - hours * 3600000;
    for (case, stored, seen, idle_hours, expected, looks) in [
        ("still cold", true, true, 2, vec!["fresh"], 1),
        ("warm again", true, true, 0, vec!["old"], 1),
        ("cannot be read", true, false, 2, vec!["old"], 1),
        // 29.12, live: nothing stored, so a chat quiet for two hours was woken unasked.
        ("never seen, cold", false, true, 2, vec!["fresh"], 1),
        ("never seen, warm", false, true, 0, vec!["old"], 0),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path().join("mail"));
        let now = Context::now("test".into()).unwrap().now_ms;
        let session = "claude-web:session_Test";
        let observe = move |store: &ChannelStore, status: &str, cut: &str, last: i64| {
            let row = json!({"status":status,"model":"opus-5-6","lastActivityAt":last,
                "meta":{"contextTokens":300000,"cut":cut}});
            remember(store, &cfg(), session, &row).unwrap();
        };
        for (tool, args) in [
            (
                "mailbox_join",
                json!({"topic":"t","me":"b","session":session}),
            ),
            (
                "mailbox_post",
                json!({"topic":"t","me":"a","to":["b"],"tag":"question","text":"?"}),
            ),
        ] {
            mailbox::call(
                &store,
                tool,
                args,
                &Context::now("mcp:test".into()).unwrap(),
            )
            .unwrap();
        }
        // Seen while it still worked on the previous letter, as nearly always.
        if stored {
            observe(&store, "running", "before the last turn", hours_ago(now, 5));
        }
        let looked = Arc::new(Mutex::new(0));
        let count = looked.clone();
        let (went, prompts) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
        let (to_fresh, given, mail) = (went.clone(), prompts.clone(), store.clone());
        let mut waker = Waker::default().experiment(Trial {
            settings: Arc::new(move || json!({"prices":{"opus-5-6":{"write":8,"read":0.2}},"hand_over":cfg()})),
            status: Arc::new(move |_| {
                Box::pin(async move {
                    Some(json!({"status":"idle","model":"opus-5-6","lastActivityAt":hours_ago(now, idle_hours)}))
                })
            }),
            look: Arc::new(move |_| {
                *count.lock().unwrap() += 1;
                if seen {
                    observe(&mail, "idle", "after the last turn", hours_ago(now, idle_hours));
                }
                Box::pin(async move { seen.then_some(Value::Null) })
            }),
            create: Arc::new(move |_, _, prompt| {
                to_fresh.lock().unwrap().push("fresh");
                given.lock().unwrap().push(prompt);
                Box::pin(async { json!({"session_ref":"session:new"}) })
            }),
        });
        waker
            .round(&store, true, |_| {
                let old = went.clone();
                async move {
                    old.lock().unwrap().push("old");
                    Ok(())
                }
            })
            .await
            .unwrap();
        while waker.settle(&store).await.unwrap() {}
        assert_eq!(*went.lock().unwrap(), expected, "{case}");
        assert_eq!(*looked.lock().unwrap(), looks, "{case}");
        for prompt in prompts.lock().unwrap().iter() {
            assert!(prompt.contains("after the last turn"), "{case}");
            assert!(!prompt.contains("before the last turn"), "{case}");
        }
    }
}

#[test]
fn handover_batches_old_letters_once_and_keeps_today_separate() {
    batches(25, 1);
}

/// A nonce holds 128 bytes and a letter 16 KiB, whatever the backlog.
#[test]
fn a_long_backlog_is_handed_over_whole() {
    batches(250, 3);
}

fn batches(old_letters: u64, reports: usize) {
    use chrono::{DateTime, Duration, SecondsFormat, Utc};
    use herder::application::coordination::{
        channel::{Finished, Wake},
        handover,
    };
    use std::fs;

    const NOW: i64 = 1_798_206_298_705;
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("mail"));
    let path = store.topic_path("t").unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let now = DateTime::<Utc>::from_timestamp_millis(NOW).unwrap();
    let today = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let old = (now - Duration::hours(25)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let mut raw = vec![
        json!({"type":"join","from":"old","session":"session:old"}),
        json!({"type":"join","from":"lead","session":"session:lead"}),
    ];
    for seq in 0..old_letters {
        raw.push(json!({"from":format!("writer-{seq}"),"to":["old"],"tag":"important","text":format!("old-{seq}"),"at":old}));
    }
    raw.push(
        json!({"from":"writer-today","to":["old"],"tag":"important","text":"today","at":today}),
    );
    fs::write(
        &path,
        raw.into_iter()
            .map(|line| format!("{line}\n"))
            .collect::<String>(),
    )
    .unwrap();

    let channel = store.read(&path).unwrap();
    let letters = channel
        .posts
        .iter()
        .filter(|post| post.to == ["old"])
        .cloned()
        .collect::<Vec<_>>();
    let wake = Wake {
        member: "old".into(),
        session: "session:old".into(),
        up_to: letters.last().unwrap().seq,
        letters,
        lapsed: vec![],
        roles: vec![],
        waits: None,
        asks: vec![],
        finished: Some(Finished {
            lead: Some("lead".into()),
            lead_is: Some("session:lead".into()),
        }),
    };
    let ctx = Context {
        now_ms: NOW,
        at: today,
        new_id: "handover-test".into(),
        new_key: String::new(),
        via: "test".into(),
        session: None,
        mark: None,
        public_base: String::new(),
        harnesses: Default::default,
    };

    assert!(handover::send(&store, "t", &wake, &ctx).unwrap());
    let first = fs::read_to_string(&path).unwrap();
    let first_channel = store.read(&path).unwrap();
    let handed = first_channel
        .posts
        .iter()
        .filter(|post| post.via.as_deref() == Some(handover::VIA))
        .collect::<Vec<_>>();
    assert_eq!(handed.len(), reports + 1, "{first}");
    let (batched, today) = handed.split_at(reports);
    assert!(batched.iter().all(|post| post.tag.as_ref().map(|tag| tag.name()) == Some("report") && post.text.contains("mailbox_read")));
    let named = |seq: u64| batched.iter().filter(|post| post.text.contains(&format!("\n#{seq} "))).count();
    assert!((1..=old_letters).all(|seq| named(seq) == 1));
    assert_eq!(named(old_letters + 1), 0);
    assert_eq!(today[0].text, format!("old has finished its work and sleeps, so this letter comes to you, who lead it now. Answer writer-today yourself, or do what it asks. Only if nobody but old can know it, ask old: a question to it with replyTo set to this letter wakes it. Letter #{}:\ntoday", old_letters + 1));

    assert!(handover::send(&store, "t", &wake, &ctx).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), first);
}

#[test]
fn old_letters_without_a_lead_or_with_a_lead_question_stay_unhanded() {
    use chrono::{DateTime, Duration, SecondsFormat, Utc};
    use herder::application::coordination::{
        channel::{Finished, Wake},
        handover,
    };
    use std::fs;

    const NOW: i64 = 1_798_206_298_705;
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("mail"));
    let path = store.topic_path("t").unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let now = DateTime::<Utc>::from_timestamp_millis(NOW).unwrap();
    let old = (now - Duration::hours(25)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let raw = [
        json!({"type":"join","from":"old","session":"session:old"}),
        json!({"type":"join","from":"lead","session":"session:lead"}),
        json!({"from":"lead","to":["old"],"tag":"report","text":"handover","via":"lead","nonce":"lead-9-old","at":old}),
        json!({"from":"lead","to":["old"],"replyTo":1,"tag":"question","text":"only old knows","at":old}),
        json!({"from":"ordinary","to":["old"],"tag":"important","text":"ordinary","at":old}),
    ];
    fs::write(&path, raw.into_iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
    let channel = store.read(&path).unwrap();
    let letters = channel.posts.iter().filter(|post| post.to == ["old"]).cloned().collect::<Vec<_>>();
    let wake = Wake {
        member: "old".into(), session: "session:old".into(), up_to: letters.last().unwrap().seq,
        letters, lapsed: vec![], roles: vec![], waits: None, asks: vec![],
        finished: Some(Finished { lead: Some("lead".into()), lead_is: Some("session:lead".into()) }),
    };
    let ctx = Context {
        now_ms: NOW, at: now.to_rfc3339_opts(SecondsFormat::Millis, true), new_id: "handover-test".into(),
        new_key: String::new(), via: "test".into(), session: None, mark: None, public_base: String::new(),
        harnesses: Default::default,
    };
    assert!(!handover::send(&store, "t", &wake, &ctx).unwrap());
    let handed = store.read(&path).unwrap().posts.into_iter().filter(|post| post.via.as_deref() == Some(handover::VIA)).collect::<Vec<_>>();
    assert_eq!(handed.len(), 2);
    let report = &handed[1];
    assert!(report.text.contains("\n#3 ") && !report.text.contains("#1 ") && !report.text.contains("#2 "), "{}", report.text);
}
