#[path = "telegram_mirror/friends_fixture.rs"]
mod friends_fixture;
use axum::{extract::Path, response::IntoResponse, routing::post, Json, Router};
use herder_http::telegram_mirror::run;
use serde_json::{json, Value};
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
                    Ok(json!({"page":{"messages":rows,"ended_message_ids":[]}}))
                }
            },
        ));
        tokio::time::sleep(Duration::from_millis(3600)).await;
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

#[tokio::test]
async fn friends_only_reach_the_connected_child() {
    let chat = json!({"id":-5,"type":"group","title":"Клуб"});
    let by = |update: i64, user: i64| json!({"update_id":update,"message":{"message_id":update,"chat":chat,"from":{"id":user},"text":"/connect"}});
    friends([by(1, 2), by(2, 1)], "Выберите сессию", false).await;
}
/// The owner adds the bot and needs no command: it offers the sessions by itself. A stranger who adds it hears nothing.
#[tokio::test]
async fn the_bot_offers_its_sessions_when_the_owner_adds_it() {
    let chat = json!({"id":-5,"type":"group","title":"Клуб"});
    let by = |update: i64, user: i64| json!({"update_id":update,"my_chat_member":{"chat":chat,"from":{"id":user},"old_chat_member":{"status":"left"},"new_chat_member":{"status":"member"}}});
    friends([by(1, 2), by(2, 1)], "Кто будет отвечать", false).await;
}
#[tokio::test]
async fn hidden_service_letter_does_not_consume_group_reply() {
    let chat = json!({"id":-5,"type":"group","title":"Клуб"});
    let by = |update: i64, user: i64| json!({"update_id":update,"message":{"message_id":update,"chat":chat,"from":{"id":user},"text":"/connect"}});
    friends([by(1, 2), by(2, 1)], "Выберите сессию", true).await;
}

async fn friends(opening: [Value; 2], menu: &str, hidden_letter: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let token = root.join("token");
    fs::write(&token, "22:test").unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(root.join("telegram-mirror.json"),json!({"enabled":true,"owner":1,"token_file":token,"poll_seconds":1,"letters":false,"sessions":[{"session_ref":"session:a","title":"A"}]}).to_string()).unwrap();
    let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
    let output = sent.clone();
    let completed = Arc::new(tokio::sync::Notify::new());
    let orphan_attempts = Arc::new(Mutex::new(Vec::<Value>::new()));
    let attempts = orphan_attempts.clone();
    let gap_stage = Arc::new(friends_fixture::GapFixture::default());
    let bot_gap = gap_stage.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route("/bot22:test/{method}",post(move |Path(method):Path<String>,Json(v):Json<Value>| {
        let (output,opening,attempts,bot_gap)=(output.clone(),opening.clone(),attempts.clone(),bot_gap.clone());
        async move {
            let result=match method.as_str(){
                "getMe"=>json!({"id":22,"username":"testbot"}),
                "createForumTopic"=>json!({"message_thread_id":10}),
                "sendMessage"=>{
                    if v["text"] == "orphaned-fixture-response" {
                        attempts.lock().unwrap().push(v.clone());
                        // Telegram would publish a non-reply if the missing target
                        // were allowed; otherwise both HTML/plain attempts fail.
                        if v["reply_parameters"]["allow_sending_without_reply"] != true {
                            return Json(json!({"ok":false,"error_code":400,"description":"Bad Request: message to reply not found"}));
                        }
                    }
                    bot_gap.sent(&v);
                    let mut log = output.lock().unwrap();
                    let id = log.len() + 17;
                    log.push(v);
                    json!({"message_id":id})
                },
                "getUpdates"=>{
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    let msg=|id:i64,chat:i64,user:i64,text:&str|json!({"update_id":id,"message":{"message_id":id,"chat":{"id":chat,"type":if chat<0{"group"}else{"private"},"title":"Клуб"},"from":{"id":user,"first_name":"Лев"},"text":text}});
                    let log=output.lock().unwrap();
                    let tap=|id:i64,user:i64|json!({"update_id":id,"callback_query":{"id":id.to_string(),"from":{"id":user},"message":{"message_id":17,"chat":{"id":-5,"type":"group","title":"Клуб"}},"data":log[0]["reply_markup"]["inline_keyboard"][0][0]["callback_data"]}});
                    match v["offset"].as_i64().unwrap(){
                        0=>json!(opening),
                        3 if !log.is_empty()=>json!([
                            tap(3,2),msg(4,-5,2,"/ask early"),
                            tap(5,1),tap(6,1),tap(6,1),
                            msg(7,-6,2,"/ask outside"),msg(8,2,2,"/ask private"),
                            msg(9,-5,2,"ordinary")
                        ]),
                        10 if log.iter().any(|v|v["text"].as_str().is_some_and(|t|t.starts_with("Группа подключена"))) =>
                            json!([msg(10,-5,1,"/connect")]),
                        11 if log.iter().any(|v|v["text"].as_str().is_some_and(|t|t.starts_with("Группа уже подключена"))) => {
                            if let Some(at) = log.iter().position(|v| v["text"].as_str().is_some_and(|t|t.starts_with("Группа подключена"))) {
                                let mut reply = msg(11,-5,2,"привет");
                                reply["message"]["reply_to_message"] = json!({"message_id": at + 17, "from": {"id":22,"is_bot":true}});
                                json!([reply.clone(), reply])
                            } else {
                                json!([])
                            }
                        }
                        12 if bot_gap.ready() =>
                            json!([msg(12,-5,2,"/ask пропавшая цель")]),
                        _=>json!([]),
                    }
                },
                _=>json!(true),
            };
            Json(json!({"ok":true,"result":result}))
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let checked = completed.clone();
    let tried = orphan_attempts.clone();
    let observed_replies = sent.clone();
    let observed_root = root.to_owned();
    let task = tokio::spawn(run(root.to_owned(), base, move |tool, args: Value| {
        let mut log = seen.lock().unwrap();
        let result = match tool {
            "session_create" => {
                log.push(args);
                // A busy session is still starting the chain (30.12): one tap is enough all the same.
                if log.len() == 1 { json!({"code":"create_pending","effect":"unknown","retry":"safe_same_key"}) }
                else { json!({"create":{"session_ref":"session:child"}}) }
            }
            "deliver_message" => {
                log.push(args);
                json!({})
            }
            "session_display" => {
                let (reference, id) = if args["session_ref"] == "session:child" {
                    ("session:child", "thread-child")
                } else {
                    ("session:a", "thread-parent")
                };
                json!(herder::session_link::session_link("https://herder.example", "codex", id,
                    herder::session_link::SessionRoute::Reference(reference)))
            }
            "session_messages" if args["session_ref"] == "session:child" => {
                // A later poll with the answer consumed in the persisted
                // cursor but no publication is a precise failure, rather
                // than waiting for the fixture's next group question forever.
                if hidden_letter && friends_fixture::group_cursor_is(&observed_root, "a")
                    && !observed_replies.lock().unwrap().iter().any(|v| v["text"] == "ответ") {
                    checked.notify_one();
                }
                if let Some(page) = gap_stage.window(&args, log.get(3).is_some()) {
                    page
                } else {
                    let mut messages = vec![json!({"id":"first","role":"assistant","text":"unbound-opening-fixture"})];
                    if let Some(delivered) = log.get(2) {
                        messages.push(json!({"id":"u","role":"user","text":delivered["message"]}));
                        if hidden_letter {
                            messages.push(json!({"id":"letter","role":"user","text":"Mail in herder (пастух), topic fixture, synthetic service notice"}));
                        }
                        messages.push(json!({"id":"a","role":"assistant","text":"ответ"}));
                    }
                    if let Some(delivered) = log.get(3) {
                        messages.extend([
                            friends_fixture::GapFixture::row(),
                            json!({"id":"u2","role":"user","text":delivered["message"]}),
                            json!({"id":"a2","role":"assistant","text":"orphaned-fixture-response"}),
                            json!({"id":"local","role":"user","text":"synthetic-local-only-fixture"}),
                            json!({"id":"unbound","role":"assistant","text":"unbound-local-fixture"}),
                        ]);
                        // A later poll proves that the preceding rows were handled,
                        // including the refused/orphaned reply and unbound output.
                        if !tried.lock().unwrap().is_empty() { checked.notify_one(); }
                    }
                    json!({"page":{"messages":messages,"ended_message_ids":["first","a","gap","a2","unbound"]}})
                }
            }
            _ => json!({"page":{"messages":[],"ended_message_ids":[]}}),
        };
        async move { Ok(result) }
    }));
    tokio::time::timeout(Duration::from_secs(20), completed.notified())
        .await
        .expect("the same Dot should answer the Telegram reply");
    task.abort();
    server.abort();
    let _ = task.await;
    let _ = server.await;
    if hidden_letter {
        let output = sent.lock().unwrap();
        assert_eq!(output.iter().filter(|v| v["text"] == "ответ").count(), 1,
            "confirmed group reply lost after hidden service letter: {output:?}");
    }
    let log = calls.lock().unwrap();
    assert_eq!(log.len(), 4, "{log:?}");
    assert_eq!(log[0]["parent"], "session:a");
    let first = log[0]["prompt"].as_str().unwrap();
    assert!(
        first.contains("«Клуб»") && first.contains("вложенным ответом"),
        "{first}"
    );
    assert_eq!(log[0]["request_key"], log[1]["request_key"]);
    assert_eq!(log[2]["session_ref"], "session:child");
    assert_eq!(log[2]["message"], "Лев: привет");
    assert_eq!(log[3]["session_ref"], "session:child");
    assert_eq!(log[3]["message"], "Лев: пропавшая цель");
    let output = sent.lock().unwrap();
    assert!(output.iter().all(|v| v["chat_id"] == -5));
    let texts: Vec<_> = output.iter().map(|v| v["text"].as_str().unwrap()).collect();
    assert_eq!(texts.len(), 5, "{texts:?}");
    assert!(texts[0].contains(menu), "{texts:?}");
    assert!(texts[1].starts_with("Подключаю группу."));
    assert!(texts[2].starts_with("Группа подключена."));
    assert_eq!(output[0]["reply_markup"]["inline_keyboard"][0][1]["text"], "codex/thread-parent");
    assert_eq!(output[2]["reply_markup"]["inline_keyboard"][0][0],
        json!({"text":"codex/thread-child","url":"https://herder.example/#/session/session%3Achild"}));
    assert!(texts.iter().any(|t| t.starts_with("Группа уже подключена")));
    assert_eq!(texts[4], "ответ");
    assert_eq!(output[4]["reply_parameters"]["message_id"], 11);
    assert_eq!(output[4]["reply_parameters"]["allow_sending_without_reply"], false);
    let tried = orphan_attempts.lock().unwrap();
    assert!((1..=2).contains(&tried.len()), "{tried:?}");
    assert!(tried.iter().all(|v| v["chat_id"] == -5
        && v["reply_parameters"]["message_id"] == 12
        && v["reply_parameters"]["allow_sending_without_reply"] == false), "{tried:?}");
    friends_fixture::assert_group_state(root);
}
/// herder stopped while a message was on its way: the next start finds it in the
/// room, whether or not the same request key still knows its receipt.
#[tokio::test]
async fn an_interrupted_delivery_is_found_again() {
    let lost = || Err("outcome_unknown".to_string());
    // A message with nothing but an attachment reaches the room as 📎.
    for (receipt, text, words) in [
        (Ok(json!({"message_id":"u"})), "hello", "hello"),
        (lost(), "hello", "hello"),
        (lost(), "", "📎"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let token = root.join("token");
        fs::write(&token, "22:test").unwrap();
        fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(root.join("telegram-mirror.json"),json!({"enabled":true,"owner":1,"token_file":token,"poll_seconds":1,"letters":false,"sessions":[{"session_ref":"session:a","title":"A"}]}).to_string()).unwrap();
        fs::write(root.join("telegram-mirror-state.json"),json!({"bot":"22","owner":1,"offset":3,"received":3,
            "pending":[{"id":3,"session":"session:a","started":true,"message":{"message_id":3,"chat":{"id":1,"type":"private"},"from":{"id":1},"text":text}}],
            "topics":[{"place":{"chat":1,"topic":10,"private":true},"session_ref":"session:a","last":"old","pairs":[]}]}).to_string()).unwrap();
        let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
        let output = sent.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/bot22:test/{method}",
            post(move |Path(method): Path<String>, Json(v): Json<Value>| {
                let output = output.clone();
                async move {
                    let result = if method == "getUpdates" {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        json!([])
                    } else {
                        output.lock().unwrap().push(v);
                        json!({"message_id":17})
                    };
                    Json(json!({"ok":true,"result":result}))
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let keys = Arc::new(Mutex::new(Vec::new()));
        let seen = keys.clone();
        let task = tokio::spawn(run(root.to_owned(), base, move |tool, args: Value| {
            let answer = if tool == "deliver_message" {
                seen.lock().unwrap().push(args["request_key"].clone());
                receipt.clone()
            } else {
                Ok(json!({"page":{"messages":[
                    {"id":"old","role":"user","text":"old"},
                    {"id":"u","role":"user","text":words},
                    {"id":"r","role":"assistant","text":"answer"},
                ],"ended_message_ids":[]}}))
            };
            async move { answer }
        }));
        tokio::time::sleep(Duration::from_millis(3000)).await;
        task.abort();
        server.abort();
        let keys = keys.lock().unwrap();
        assert!(
            !keys.is_empty() && keys.iter().all(|key| key == "telegram-22-1-3"),
            "{keys:?}"
        );
        let sent = sent.lock().unwrap();
        let texts: Vec<_> = sent.iter().filter_map(|v| v["text"].as_str()).collect();
        assert_eq!(texts, ["answer"]);
        let marks: Vec<_> = sent
            .iter()
            .filter_map(|v| v["reaction"][0]["emoji"].as_str())
            .collect();
        assert_eq!(marks, ["👌"]);
    }
}
#[tokio::test]
async fn notice_store_path_validation_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let token = root.join("token");
    fs::write(&token, "22:test").unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = calls.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/bot22:test/{method}",
        post(move |Path(method): Path<String>, Json(_): Json<Value>| {
            let seen = seen.clone();
            async move {
                seen.lock().unwrap().push(method);
                Json(json!({"ok":true,"result":[]}))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    fs::write(
        root.join("telegram-mirror.json"),
        json!({
            "enabled": true, "owner": 1, "token_file": token, "poll_seconds": 1,
            "letters": false, "sessions": [{"session_ref":"session:a","title":"A"}],
            "notices": true, "notice_store": "relative/notices.json"
        })
        .to_string(),
    )
    .unwrap();
    let task = tokio::spawn(run(root.clone(), base.clone(), |_tool, _args| async {
        Ok(json!({}))
    }));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        calls.lock().unwrap().is_empty(),
        "relative notice_store must reject notices=true"
    );
    task.abort();
    let _ = task.await;

    fs::write(
        root.join("telegram-mirror.json"),
        json!({
            "enabled": true, "owner": 1, "token_file": root.join("token"), "poll_seconds": 1,
            "letters": false, "sessions": [{"session_ref":"session:a","title":"A"}],
            "notices": false, "notice_store": "relative/notices.json"
        })
        .to_string(),
    )
    .unwrap();
    let task = tokio::spawn(run(root, base, |_tool, _args| async { Ok(json!({})) }));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|method| method == "getUpdates"),
        "notices=false must not require notice_store path"
    );
    task.abort();
    let _ = task.await;
    server.abort();
}

#[tokio::test]
async fn voice_is_downloaded_retried_and_delivered_as_transcript() {
    use axum::{body::to_bytes, extract::Request, http::StatusCode, routing::get};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let token = root.join("token");
    fs::write(&token, "22:test").unwrap();
    fs::set_permissions(&token, fs::Permissions::from_mode(0o600)).unwrap();
    let transcription_calls = Arc::new(AtomicUsize::new(0));
    let received_forms = Arc::new(Mutex::new(Vec::new()));
    let received_auth = Arc::new(Mutex::new(Vec::new()));
    let calls = transcription_calls.clone();
    let forms = received_forms.clone();
    let auth = received_auth.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let transcription_base = format!("http://{}", listener.local_addr().unwrap());
    let transcription_app = Router::new().route(
        "/v1/audio/transcriptions",
        post(move |request: Request| {
            let calls = calls.clone();
            let forms = forms.clone();
            async move {
                auth.lock().unwrap().push(
                    request
                        .headers()
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned(),
                );
                let body = to_bytes(request.into_body(), 2 * 1024 * 1024)
                    .await
                    .unwrap();
                forms.lock().unwrap().push(body.to_vec());
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    (StatusCode::SERVICE_UNAVAILABLE, Json(json!({}))).into_response()
                } else {
                    (StatusCode::OK, Json(json!({"text":"распознанная фраза"}))).into_response()
                }
            }
        }),
    );
    let transcription_server =
        tokio::spawn(async move { axum::serve(listener, transcription_app).await.unwrap() });
    let key = root.join("transcription.key");
    fs::write(&key, "test-key").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(
        root.join("transcription.json"),
        json!({
            "endpoint": format!("{transcription_base}/v1/audio/transcriptions"),
            "model": "test-model",
            "key_file": key,
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        root.join("telegram-mirror.json"),
        json!({
            "enabled": true, "owner": 1, "token_file": token, "poll_seconds": 1,
            "letters": false, "sessions": [
                {"session_ref":"session:a","title":"A"},
                {"session_ref":"session:b","title":"B"}
            ]
        })
        .to_string(),
    )
    .unwrap();

    let sent = Arc::new(Mutex::new(Vec::<Value>::new()));
    let output = sent.clone();
    let completed = Arc::new(tokio::sync::Notify::new());
    let observed = completed.clone();
    let target_ready = Arc::new(AtomicBool::new(false));
    let topic_registered = target_ready.clone();
    let telegram_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let telegram_base = format!("http://{}", telegram_listener.local_addr().unwrap());
    let app = Router::new()
        .route(
            "/bot22:test/{method}",
            post(
                move |Path(method): Path<String>, Json(value): Json<Value>| {
                    let output = output.clone();
                    let observed = observed.clone();
                    let topic_registered = topic_registered.clone();
                    async move {
                        if method == "getUpdates" {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                        let result = match method.as_str() {
                            "createForumTopic" => json!({
                                "message_thread_id":if value["name"] == "A" {10} else {20}
                            }),
                            "getFile" => json!({"file_path":"voice.ogg","file_size":4}),
                            "getUpdates" if value["offset"] == 0
                                && topic_registered.load(Ordering::Acquire) =>
                            {
                                json!([{"update_id":1,"message":{
                                    "message_id":9,"message_thread_id":20,"chat":{"id":1,"type":"private"},"from":{"id":1},
                                    "voice":{"file_id":"voice-1","file_size":4}
                                }}])
                            }
                            "getUpdates" => json!([]),
                            "sendMessage" | "setMessageReaction" => {
                                let done = method == "setMessageReaction"
                                    && value["reaction"][0]["emoji"] == "👌";
                                output.lock().unwrap().push(value);
                                if done {
                                    observed.notify_one();
                                }
                                json!({"message_id":17})
                            }
                            _ => json!({}),
                        };
                        Json(json!({"ok":true,"result":result}))
                    }
                },
            ),
        )
        .route(
            "/file/bot22:test/voice.ogg",
            get(|| async { (StatusCode::OK, "OGG!") }),
        );
    let telegram_server =
        tokio::spawn(async move { axum::serve(telegram_listener, app).await.unwrap() });
    let deliveries = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen = deliveries.clone();
    let task = tokio::spawn(run(root, telegram_base, move |tool, args: Value| {
        let seen = seen.clone();
        let target_ready = target_ready.clone();
        async move {
            if tool == "deliver_message" {
                seen.lock().unwrap().push(args);
                Ok(json!({}))
            } else {
                if tool == "session_messages" && args["session_ref"] == "session:b" {
                    target_ready.store(true, Ordering::Release);
                }
                Ok(json!({"page":{"messages":[],"ended_message_ids":[]}}))
            }
        }
    }));
    tokio::time::timeout(Duration::from_secs(15), completed.notified())
        .await
        .expect("the recorded voice should reach the session");
    task.abort();
    telegram_server.abort();
    transcription_server.abort();
    let _ = task.await;
    let _ = telegram_server.await;
    let _ = transcription_server.await;

    let deliveries = deliveries.lock().unwrap();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0]["session_ref"], "session:b");
    assert_eq!(deliveries[0]["message"], "распознанная фраза");
    assert!(deliveries[0]["attachments"].as_array().unwrap().is_empty());
    assert_eq!(transcription_calls.load(Ordering::SeqCst), 2);
    let forms = received_forms.lock().unwrap();
    assert!(forms
        .iter()
        .all(|body| body.windows(4).any(|window| window == b"OGG!")));
    assert!(forms[0]
        .windows(b"test-model".len())
        .any(|window| window == b"test-model"));
    assert!(received_auth
        .lock()
        .unwrap()
        .iter()
        .all(|value| value == "Bearer test-key"));
    assert!(sent
        .lock()
        .unwrap()
        .iter()
        .any(|value| value["text"] == "Услышал: распознанная фраза"
            && value["chat_id"] == 1
            && value["message_thread_id"] == 20
            && value["reply_parameters"]["message_id"] == 9));
}
