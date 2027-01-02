use super::*;
use axum::http::{StatusCode, Uri};
pub(super) fn form(mode: &AtomicU8, uri: &Uri) -> (StatusCode, Json<Value>) {
    if uri.path().ends_with("/reply") {
        let taken = mode
            .compare_exchange(3, 4, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        return (
            if taken {
                StatusCode::NO_CONTENT
            } else {
                StatusCode::CONFLICT
            },
            Json(Value::Null),
        );
    }
    let url = reqwest::Url::parse(&format!("http://localhost{uri}")).unwrap();
    let second = url
        .query_pairs()
        .any(|(k, v)| k == "location[directory]" && v == "/second");
    let data = if second && mode.load(Ordering::SeqCst) == 3 {
        json!([{"sessionID":"ses_Page49","id":"frm_test","metadata":{"kind":"question"},"fields":[{"key":"q0","title":"Which?","type":"string","required":true,"options":[{"label":"Yes","value":"y","description":"Continue"}]}]}])
    } else {
        json!([])
    };
    (
        StatusCode::OK,
        Json(json!({"location":{"directory":if second{"/second"}else{"/work"}},"data":data})),
    )
}
pub(super) async fn check(
    client: &reqwest::Client,
    base: &str,
    mode: &AtomicU8,
    posts: &mut tokio::sync::mpsc::UnboundedReceiver<(String, String)>,
) {
    let url = base.replace("/sessions", "/human-questions");
    let read = || async {
        client
            .get(&url)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let reply = |id: Value, key: &str, value: &str| {
        client
            .post(format!("{url}/reply"))
            .json(&json!({"id":id,"answers":{(key):[value]}}))
    };
    mode.store(3, Ordering::SeqCst);
    let list = read().await;
    assert_eq!(list["partial"], true, "{list}");
    assert!(
        list["failed_sources"]
            .to_string()
            .contains("opencode:primary:first"),
        "{list}"
    );
    let q = list["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["session"]["hostId"] == "secondary" && q["source"] == "opencode")
        .expect("ordinary form in second directory");
    assert_eq!(q["title"], "Ordinary chat");
    assert_eq!(q["fields"][0]["options"][0]["description"], "Continue");
    for status in ["answered", "already_closed"] {
        let result = reply(q["id"].clone(), "q0", "Yes")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(result["status"], status, "{result}");
    }
    let (path, body) = posts.try_recv().unwrap();
    assert_eq!(path, "/api/session/ses_Page49/form/frm_test/reply");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"answer":{"q0":"y"}})
    );
    assert!(posts.try_recv().is_err());
    let mcp = base.replace("/api/sessions", "/mcp");
    let long_line = "й".repeat(150);
    tool(&mcp,"goal_set",json!({"topic":"fixture","id":"pick","me":"helper","text":format!("{long_line}\nNot a title"),"question":{"text":"Which color?","options":["Blue"]}}),json!({})).await;
    let list = read().await;
    assert_eq!(list["partial"], true);
    assert!(list["failed_sources"].to_string().contains("primary"));
    let q = list["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["source"] == "goal")
        .unwrap();
    assert_eq!(q["title"], format!("{}…", "й".repeat(119)));
    let result = reply(q["id"].clone(), "answer", "Blue")
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["status"], "answered", "{result}");
    let goals = tool(&mcp, "goal_list", json!({"topic":"fixture"}), json!({})).await;
    assert!(goals["tasks"][0]["note"].as_str().unwrap().contains("Blue"));
}
