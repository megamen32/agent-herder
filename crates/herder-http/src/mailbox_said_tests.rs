use super::*;
use herder::application::coordination::mailbox;
use std::sync::Mutex;

/// Owner's wish of 25.12: an agent answers with what it writes after thinking,
/// without a tool call; herder makes a letter of it.
#[tokio::test(flavor = "multi_thread")]
async fn plain_words_become_the_answer_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, args| mailbox::call(&store, name, args, &context).unwrap();
    for me in ["asker", "b"] {
        call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
    }
    call("mailbox_post", json!({"topic":"t","me":"asker","text":"port?","to":["b"],"tag":"question"}));
    let path = store.topic_path("t").unwrap();
    let mut file = std::fs::read_to_string(&path).unwrap();
    file.push_str("{\"type\":\"wake\",\"from\":\"b\",\"upTo\":1,\"atMs\":1000,\"given\":[1]}\n");
    std::fs::write(&path, file).unwrap();

    let reads = Mutex::new(0);
    let page = Mutex::new((json!({"status":"running","lastActivityAt":2000}), vec!["Looking"]));
    let read = |listen: Listen, _heard: Heard| {
        assert_eq!(listen.session, "session:b");
        *reads.lock().unwrap() += 1;
        let (status, words) = page.lock().unwrap().clone();
        let rows: Vec<Value> = words.iter().map(|text| json!({"role":"assistant","text":text})).collect();
        async move { Some(Shown { status, page: json!({"messages": rows}), last: None }) }
    };
    let letters = || {
        let read = store.read(&path).unwrap();
        read.posts.iter().map(|post| (post.from.clone(), post.reply_to, post.text.clone())).skip(1).collect::<Vec<_>>()
    };
    let mut listener = Listener::default();
    listener.round(&store, 2000, read).await.unwrap();
    assert_eq!(*reads.lock().unwrap(), 0, "it has hardly begun");
    *page.lock().unwrap() = (json!({"status":"running","lastActivityAt":2000}), vec!["Looking", "Answer t#1: 80"]);
    listener.round(&store, 40_000, read).await.unwrap();
    assert_eq!(letters(), [], "perhaps half written");
    *page.lock().unwrap() = (json!({"status":"idle","lastActivityAt":90_000}), vec!["Looking", "Answer t#1: 8080"]);
    listener.round(&store, 41_000, read).await.unwrap();
    assert_eq!(*reads.lock().unwrap(), 1, "not on every round");
    listener.round(&store, 100_000, read).await.unwrap();
    let answer = [("b".to_owned(), Some(1), "8080".to_owned())];
    assert_eq!(letters(), answer);
    listener.round(&store, 200_000, read).await.unwrap();
    Listener::default().round(&store, 200_000, read).await.unwrap();
    assert_eq!(letters(), answer, "also after a restart");
    assert_eq!(*reads.lock().unwrap(), 2, "nothing is left to wait for");
}

/// Live 26.12: a read of a long claude.ai chat takes 5 to 40 seconds, and an
/// answer needs two of them, so the answer of such a chat was never taken.
#[tokio::test(start_paused = true)]
async fn a_session_that_is_slow_to_read_is_still_heard() {
    let listen = Listen {
        topic: "t".into(),
        member: "b".into(),
        session: "session:b".into(),
        woken_at_ms: 1000,
        open: [1].into(),
    };
    let ask = |tool: &'static str, _| async move {
        tokio::time::sleep(Duration::from_secs(35)).await;
        Some(match tool {
            "session_status" => json!({"status":"idle","lastActivityAt":2000}),
            _ => json!({"page":{"messages":[{"role":"assistant","text":"Answer t#1: yes"}],"next_cursor":null}}),
        })
    };
    let heard = Heard::of(None, &listen);
    let shown = shown(listen, heard, ask).await.expect("read, although slowly");
    assert_eq!(shown.page["messages"][0]["text"], "Answer t#1: yes");
}

/// The answer of one agent does not wait until a slow chat of another is read.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_session_does_not_hold_the_answers_of_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, args| mailbox::call(&store, name, args, &context).unwrap();
    for me in ["asker", "slow", "quick"] {
        call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
    }
    call("mailbox_post", json!({"topic":"t","me":"asker","text":"port?","to":["slow","quick"],"tag":"question"}));
    let path = store.topic_path("t").unwrap();
    let mut file = std::fs::read_to_string(&path).unwrap();
    for me in ["slow", "quick"] {
        file.push_str(&format!("{{\"type\":\"wake\",\"from\":\"{me}\",\"upTo\":1,\"atMs\":1000,\"given\":[1]}}\n"));
    }
    std::fs::write(&path, file).unwrap();
    let (asked, mut slow_is_read) = tokio::sync::mpsc::unbounded_channel();
    let read = |listen: Listen, _heard: Heard| {
        let asked = asked.clone();
        async move {
            if listen.session == "session:slow" {
                asked.send(()).unwrap();
                std::future::pending::<()>().await;
            }
            let page = json!({"messages":[{"role":"assistant","text":"Answer t#1: 8080"}]});
            Some(Shown { status: json!({"status":"idle","lastActivityAt":2000}), page, last: None })
        }
    };
    let mut listener = Listener::default();
    let taken = async {
        slow_is_read.recv().await.unwrap();
        while store.read(&path).unwrap().posts.len() < 2 {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        _ = listener.round(&store, 100_000, read) => unreachable!("the slow one is never read"),
        () = taken => {}
        () = tokio::time::sleep(Duration::from_secs(20)) => panic!("the quick answer waits for the slow chat"),
    }
}


/// Unchanged completed activity is checked by status only; a new activity still reads.
#[tokio::test(flavor = "multi_thread")]
async fn unchanged_activity_skips_messages_but_new_activity_is_taken() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let call = |name: &str, args| mailbox::call(&store, name, args, &context).unwrap();
    for me in ["asker", "b"] {
        call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
    }
    call("mailbox_post", json!({"topic":"t","me":"asker","text":"port?","to":["b"],"tag":"question"}));
    let path = store.topic_path("t").unwrap();
    let mut file = std::fs::read_to_string(&path).unwrap();
    file.push_str("{\"type\":\"wake\",\"from\":\"b\",\"upTo\":1,\"atMs\":1000,\"given\":[1]}\n");
    std::fs::write(&path, file).unwrap();

    let calls = Mutex::new(Vec::<&'static str>::new());
    let status_reads = Mutex::new(0usize);
    let read = |listen: Listen, heard: Heard| {
        let calls = &calls;
        let status_reads = &status_reads;
        async move {
            calls.lock().unwrap().push("session_status");
            let n = {
                let mut n = status_reads.lock().unwrap();
                *n += 1;
                *n
            };
            let activity = if n <= 2 { 2000 } else { 300_000 };
            let status = json!({"status":"running","lastActivityAt":activity});
            if !has_new_words(&status, listen.woken_at_ms, heard.last_activity_ms(), heard.was_running(), heard.needs_retry()) {
                return Some(Shown { status, page: json!({"messages":[]}), last: None });
            }
            calls.lock().unwrap().push("session_messages");
            Some(Shown {
                status,
                page: json!({"messages":[{"role":"assistant","text":"Answer t#1: yes"}]}),
                last: None,
            })
        }
    };
    let mut listener = Listener::default();
    listener.round(&store, 40_000, read).await.unwrap();
    listener.round(&store, 100_000, read).await.unwrap();
    listener.round(&store, 220_000, read).await.unwrap();
    assert_eq!(*calls.lock().unwrap(), [
        "session_status", "session_messages", "session_status", "session_status",
        "session_messages"
    ]);
}
