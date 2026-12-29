use axum::{routing::post, Json, Router};
use herder::application::coordination::first_answer::{FirstAnswer, Model};
use herder_http::mailbox_first::{ask_api, Edges};
use herder_http::next_steps::Judge;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

async fn serve(app: Router) -> String {
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
    url
}

#[tokio::test]
async fn finished_turn_is_private_and_judged_once_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let fake=serve(Router::new().route("/read",post(|Json(body):Json<Value>|async move {
        Json(if body["tool"]=="session_status" {json!({"status":"idle","request_key":if body["session_ref"]=="session:self" {"first-x"}else{"normal"}})} else {json!({"page":{"messages":[
            {"role":"user","text":"finish the list"},{"role":"user","text":"Mail in herder: hidden"},
            {"role":"user","text":"<system-reminder>hidden"},{"role":"assistant","text":"token=secret-value shall I start point 28?"}
        ]}})})
    })).route("/model",post(move |Json(body):Json<Value>|{
        let seen=seen.clone();async move {
            let model=body["model"].as_str().unwrap();
            seen.lock().unwrap().push(body.clone());
            if model=="late" {tokio::time::sleep(std::time::Duration::from_secs(5)).await;}
            let content=if model=="good" {r#"<escape>{"verdict":"go_on","summary":"Остался пункт","options":[{"label":"Начать","text":"Продолжай"}]}</escape>"#}else{"?"};
            Json(json!({"choices":[{"message":{"content":content}}]}))
        }
    }))).await;
    for session in ["self", "one", "one", "bad", "bad"] {
        let mut models = vec!["late", "broken"];
        if session != "bad" {
            models.push("good")
        }
        let first:FirstAnswer=serde_json::from_value(json!({"name":"judge","timeout_seconds":1,"models":models.iter().map(|m|json!({"model":m,"url":format!("{fake}/model")})).collect::<Vec<_>>()})).unwrap();
        let url = format!("{fake}/read");
        let judge = Judge::new(
            dir.path().into(),
            move || Some(first.clone()),
            move |tool, session, args| {
                let url = url.clone();
                Box::pin(async move {
                    reqwest::Client::new()
                        .post(url)
                        .json(&json!({"tool":tool,"session_ref":session,"args":args}))
                        .send()
                        .await
                        .ok()?
                        .json()
                        .await
                        .ok()
                })
            },
            Edges {
                ask: Arc::new(|m, p| {
                    Box::pin(async move {
                        let Model::Api { url, model } = m else {
                            panic!()
                        };
                        ask_api(&url, &model, p).await
                    })
                }),
                recall: Arc::new(|_, _| Box::pin(async { None })),
            },
        );
        let site = serve(judge.routes()).await;
        let answer: Value = reqwest::get(format!(
            "{site}/api/next-steps?session_ref=session:{session}"
        ))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        if session == "one" {
            assert_eq!(answer["verdict"], "go_on");
            assert_eq!(answer["options"][0]["label"], "Начать");
        } else {
            assert!(answer.is_null());
        }
    }
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|b| b["model"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["late", "broken", "good", "late", "broken"]
    );
    for call in calls.iter() {
        let text = call.to_string();
        assert!(
            text.contains("point 28")
                && text.contains("finish the list")
                && !text.contains("hidden")
                && !text.contains("secret-value")
        );
    }
}
