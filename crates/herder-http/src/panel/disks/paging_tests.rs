use super::*;

#[tokio::test]
async fn catalog_pages_preserve_cursor_type_and_snapshot_truth() {
    let source = Router::new().route(
        "/mcp",
        axum::routing::post(|Json(call): Json<Value>| async move {
            let args = &call["params"]["arguments"];
            assert_eq!(call["params"]["name"], "disk_usage");
            assert_eq!(args["path"], "/fixture");
            let cursor = json!({"started":"100","folder":"/fixture","after_bytes":1073741824,"after_path":"/fixture/child-79"});
            let (start, end, next) = match args.get("cursor") {
                None => (0, 80, cursor.clone()),
                Some(value) if value == &cursor => (80, 81, Value::Null),
                Some(value) if value == "immutable-token" => (80, 81, Value::Null),
                _ => return Json(json!({"jsonrpc":"2.0","id":1,"error":{"message":"disk_usage cursor is for a different folder or scan; restart from the first page"}})),
            };
            let children: Vec<_> = (start..end).map(|i| json!({
                "path": format!("/fixture/child-{i:02}"),
                "gib": 1.0, "idle_days": 0,
                "node_type": if i == 80 { "file" } else { "directory" }
            })).collect();
            Json(json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{
                "host":"server-100",
                "measured":{"root":"/fixture","hours_ago":0,"oldest_age_seconds":691200,
                    "unreadable_folders":0,"missing":{"mount_boundaries":1,"excluded":0,
                    "unreadable":0,"vanished_or_unrepresentable":0,"entries_below_file_threshold":2}},
                "folder":{"path":"/fixture","gib":82.0,"other_gib":82-(end-start),
                    "children":children,"next_cursor":next}
            }}}))
        }),
    );
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", upstream.local_addr().unwrap());
    let upstream = tokio::spawn(async move { axum::serve(upstream, source).await.unwrap() });
    let local = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/disks", local.local_addr().unwrap());
    let service = tokio::spawn(async move {
        axum::serve(local, read_routes(Source::new(endpoint).unwrap()))
            .await
            .unwrap()
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let first: Value = client
        .get(&url)
        .query(&[("host", "server-100"), ("path", "/fixture")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["folder"]["children"].as_array().unwrap().len(), 80);
    assert_eq!(first["folder"]["children"][0]["dir"], true);
    assert_eq!(first["measured"]["oldest_age_seconds"], 691200);
    assert_eq!(first["measured"]["missing"]["mount_boundaries"], 1);
    let cursor = first["folder"]["next_cursor"].clone();
    assert!(cursor.is_object());
    for cursor in [cursor, json!("immutable-token")] {
        let wire = cursor.to_string();
        let second: Value = client
            .get(&url)
            .query(&[
                ("host", "server-100"),
                ("path", "/fixture"),
                ("cursor", &wire),
            ])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(second["folder"]["children"].as_array().unwrap().len(), 1);
        assert_eq!(second["folder"]["children"][0]["path"], "/fixture/child-80");
        assert_eq!(second["folder"]["children"][0]["dir"], false);
        assert!(second["folder"]["next_cursor"].is_null());
    }
    let response = client
        .get(&url)
        .query(&[
            ("host", "server-100"),
            ("path", "/fixture"),
            ("cursor", "\"stale\""),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "disk_snapshot_changed"
    );
    service.abort();
    upstream.abort();
}

#[test]
fn parse_cursor_accepts_only_supported_json_within_size_limits() {
    assert_eq!(parse_cursor(r#"{"offset":7}"#), Some(json!({"offset":7})));
    assert_eq!(parse_cursor(r#""token""#), Some(json!("token")));

    for invalid in ["", "not-json", "null", "true", "7", "[]"] {
        assert_eq!(parse_cursor(invalid), None, "accepted {invalid:?}");
    }

    let max_string = format!("\"{}\"", "x".repeat(16_384));
    assert_eq!(max_string.len(), 16_386);
    assert!(parse_cursor(&max_string).is_some());
    let too_long_string = format!("\"{}\"", "x".repeat(16_385));
    assert!(parse_cursor(&too_long_string).is_none());

    let max_object = format!("{{\"p\":\"{}\"}}", "x".repeat(65_528));
    assert_eq!(max_object.len(), 65_536);
    assert!(parse_cursor(&max_object).is_some());
    let too_large_object = format!("{{\"p\":\"{}\"}}", "x".repeat(65_529));
    assert_eq!(too_large_object.len(), 65_537);
    assert!(parse_cursor(&too_large_object).is_none());
}
