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
    let read = |listen: Listen| {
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
