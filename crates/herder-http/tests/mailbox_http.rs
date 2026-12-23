//! The external door of the mailbox: one agent creates a topic by link, the
//! other reads and answers by plain GET, and the file edited while herder is
//! down is picked up by a fresh server.
#![cfg(unix)]

use herder::application::coordination::{
    channel_store::ChannelStore,
    mailbox::{self, Context},
};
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

#[tokio::test]
async fn a_letter_wakes_its_addressee_once_even_when_written_by_hand() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let join = serde_json::json!({"topic":"k3s","me":"duet","session":"session:1"});
    mailbox::call(&store, "mailbox_join", join, &context).unwrap();
    let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let start = |store: ChannelStore| {
        let sent = sent.clone();
        tokio::spawn(herder_http::mailbox::wake_loop(
            store,
            std::time::Duration::from_millis(10),
            move |args| {
                sent.lock().unwrap().push(args);
                async { Ok(()) }
            },
        ))
    };
    let first = start(store.clone());
    let path = store.topic_path("k3s").unwrap();
    let write = |line: &str| {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
    };
    write(r#"{"from":"claude","text":"всем"}"#);
    write(r#"{"from":"claude","text":"тебе","to":["duet"]}"#);
    let recorded = || {
        std::fs::read_to_string(&path)
            .unwrap()
            .matches("\"type\":\"wake\"")
            .count()
    };
    for _ in 0..500 {
        if recorded() == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    first.abort();
    // A restarted herder reads the wake line and stays quiet.
    let second = start(store.clone());
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    second.abort();
    let sent = sent.lock().unwrap();
    assert_eq!((sent.len(), recorded()), (1, 1));
    assert_eq!(sent[0]["session_ref"], "session:1");
    let text = sent[0]["message"].as_str().unwrap();
    assert!(
        text.contains("from claude") && !text.contains("тебе"),
        "{text}"
    );
}
