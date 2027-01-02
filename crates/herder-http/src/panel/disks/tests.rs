use super::*;

#[tokio::test]
async fn http_reads_only_the_requested_snapshot_and_write_methods_do_not_exist() {
    let source = Router::new().route(
        "/mcp",
        axum::routing::post(|Json(call): Json<Value>| async move {
            assert_eq!(call["method"], "tools/call");
            assert_eq!(call["params"]["name"], "disk_usage");
            let args = &call["params"]["arguments"];
            let host = args["host"].as_str().unwrap();
            assert!(matches!(host, "server-100" | "mac-intel-node"));
            let measured = json!({"root":"/","hours_ago":4,"unreadable_folders":0});
            let data = if args.get("path").is_some() {
                assert_eq!(args["path"], "/fixture");
                json!({"host":host,"measured":measured,
                    "folder":{"path":"/fixture","gib":60.0,"other_gib":10.0,
                        "children":[{"path":"/fixture/src","gib":50.0,"idle_days":1}]}})
            } else {
                json!({"host":host,"disks":[{"measured":measured,"rubbish":{
                    "groups":[],"in_use_gib":1.5,"unsaved_work":[
                        {"path":"/fixture/wip","gib":3.0,"idle_days":1,
                         "worktree":{"branch":"not displayed"}},
                        {"path":"/fixture/../unsafe","gib":3.0,"idle_days":1}
                    ]
                }}]})
            };
            Json(json!({"jsonrpc":"2.0","id":1,"result":{
                "isError":false,"content":[{"type":"text","text":data.to_string()}]
            }}))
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
    let response = client
        .get(&url)
        .query(&[("host", "server-100"), ("path", "/fixture")])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[axum::http::header::CACHE_CONTROL],
        "no-store"
    );
    let data: Value = response.json().await.unwrap();
    assert_eq!(data["folder"]["children"][0]["path"], "/fixture/src");
    assert_eq!(data["folder"]["other_gib"], 10.0);
    let response = client
        .get(&url)
        .query(&[("host", MAC)])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let data: Value = response.json().await.unwrap();
    assert_eq!(data["host"], MAC);
    assert_eq!(data["disks"][0]["measured"]["free_bytes"], Value::Null);
    assert_eq!(data["disks"][0]["rubbish"]["in_use_gib"], 1.5);
    assert_eq!(
        data["disks"][0]["rubbish"]["unsaved_work"],
        json!([
            {"path":"/fixture/wip","gib":3.0,"idle_days":1,"dir":null}
        ])
    );
    for method in [reqwest::Method::POST, reqwest::Method::DELETE] {
        assert_eq!(
            client.request(method, &url).send().await.unwrap().status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    assert_eq!(
        client
            .get(&url)
            .query(&[("host", "server-100"), ("path", "/a/../etc")])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    service.abort();
    upstream.abort();
}

#[tokio::test]
async fn disk_snapshot_names_are_private_even_without_an_oauth_service() {
    let directory = tempfile::tempdir().unwrap();
    let oauth = Arc::new(crate::oauth::OAuthService::new(
        directory.path().join("oauth.json"),
        "https://agent.example".into(),
        "https://agent.example/mcp".into(),
    ));
    for service in [Some(oauth), None] {
        let local = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", local.local_addr().unwrap());
        let panel = Panel {
            sources: super::super::fixed_sources(vec![]),
            server: herder_http::primary::Primary::live(|| {
                panic!("disk review bypassed its owner guard")
            }),
            harness: "fixture".into(),
            host: "fixture-node".into(),
        };
        let server =
            tokio::spawn(async move { axum::serve(local, routes(panel, service)).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for path in [
            "/api/disks?host=server-100",
            "/api/disks/review?host=server-100",
        ] {
            assert_eq!(
                client
                    .get(format!("{base}{path}"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let comparison = client
            .post(format!("{base}/api/disks/copies"))
            .json(&json!({"scopes":[{"host":"server-100","path":"/fixture"}]}))
            .send()
            .await
            .unwrap();
        assert_eq!(comparison.status(), StatusCode::UNAUTHORIZED);
        let response = client
            .put(format!("{base}/api/disks/review"))
            .json(
                &json!({"host":"server-100","id":"01234567-89ab-4cde-8f01-23456789abcd",
                "decisions":[{"path":"/fixture","action":"remove"}]}),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        server.abort();
    }
}
