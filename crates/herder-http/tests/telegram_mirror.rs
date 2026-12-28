use axum::{Json, Router, extract::Path, routing::post};
use herder_http::telegram_mirror::run;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};
#[tokio::test]
async fn topics() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let token = root.join("token");
    fs::write(&token, "22:test").unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(root.join("telegram-mirror.json"),json!({"enabled":true,"owner":1,"token_file":token,"poll_seconds":1,"letters":false,"sessions":[{"session_ref":"session:a","title":"A"},{"session_ref":"session:b","title":"B"}]}).to_string()).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sent = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handler = move |Path(method): Path<String>, Json(v): Json<Value>| {
        let sent = sent.clone();
        async move {
            let result = match method.as_str() {
                "createForumTopic" => json!({"message_thread_id":if v["name"]=="A"{10}else{20}}),
                "getUpdates" => {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    let mut rows = vec![];
                    if v["offset"] == 0 {
                        for (id, sender, kind) in
                            [(1, 2, "private"), (2, 1, "group"), (3, 1, "private")]
                        {
                            rows.push(json!({"update_id":id,"message":{
                                "chat":{"type":kind,"id":1},"from":{"id":sender},
                                "message_thread_id":20,"message_id":id,"text":"hello"
                            }}));
                        }
                    }
                    json!(rows)
                }
                "sendMessage" | "setMessageReaction" => {
                    sent.lock().unwrap().push(v);
                    json!({"message_id":7})
                }
                _ => panic!(),
            };
            Json(json!({"ok":true,"result":result}))
        }
    };
    let app = Router::new().route("/bot22:test/{method}", post(handler));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let deliveries = Arc::new(Mutex::new(Vec::new()));
    for _ in 0..2 {
        let d = deliveries.clone();
        let task = tokio::spawn(run(
            root.clone(),
            base.clone(),
            move |tool: &'static str, args: Value| {
                let d = d.clone();
                async move {
                    if args["session_ref"] == "session:a" {
                        std::future::pending::<()>().await;
                    }
                    let mut log = d.lock().unwrap();
                    if tool == "deliver_message" {
                        log.push(args);
                        return Ok(json!({}));
                    }
                    let mut rows = vec![json!({"id":"old","role":"user","text":"old"})];
                    if !log.is_empty() {
                        rows.extend([
                            json!({"id":"u","role":"user","text":"hello"}),
                            json!({"id":"r","role":"assistant","text":"answer"}),
                        ]);
                    }
                    Ok(json!({"page":{"messages":rows,"ended_message_ids":["r"]}}))
                }
            },
        ));
        tokio::time::sleep(Duration::from_millis(2400)).await;
        assert!(!task.is_finished());
        task.abort();
        let _ = task.await;
    }
    server.abort();
    let log = deliveries.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0]["message"], "hello");
    assert_eq!(log[0]["mode"], "queue");
    assert_eq!(log[0]["session_ref"], "session:b");
    assert_eq!(log[0]["request_key"], "telegram-22-1-3");
    let sent = calls.lock().unwrap();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0]["message_id"], 3);
    assert_eq!(sent[0]["reaction"][0]["emoji"], "👀");
    assert_eq!(sent[1]["reaction"][0]["emoji"], "👌");
    assert_eq!(sent[2]["text"], "answer");
    assert_eq!(sent[2]["message_thread_id"], 20);
}
