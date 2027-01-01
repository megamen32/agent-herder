use super::*;
use axum::{Router, routing::post};

fn scope(host: &str, path: &str) -> Scope {
    Scope {
        host: host.into(),
        path: path.into(),
    }
}

fn file(host: &str, path: &str, id: &str, digit: &str) -> Value {
    json!({"host_id":host,"path":path,"size":128,"sha256":digit.repeat(64),"physical_file_id":id,"hard_link_count":1})
}

fn sample(host: &str, files: Vec<Value>) -> Value {
    json!({"files":files,"host_status":[{"host_id":host,"state":"ok"}],"partial":false,
        "truncated":false,"skipped_oversized":0,"skipped_unsafe_paths":0})
}

#[test]
fn comparison_scope_must_be_explicit_distinct_and_local() {
    assert!(!valid(&[]));
    assert!(!valid(&[scope(SERVER, "/")]));
    assert!(!valid(&[scope(SERVER, "/a/../b")]));
    assert!(!valid(&[scope("*", "/a")]));
    assert!(!valid(&[scope(SERVER, "/a"), scope(SERVER, "/a")]));
    assert!(valid(&[scope(SERVER, "/a"), scope(MAC, "/a")]));
    assert_eq!(
        arguments(&scope(SERVER, "/a?b")),
        json!({"hosts":[SERVER],"roots":["/a?b"],"paths":["/a?b"],"max_files":100})
    );
}

#[test]
fn uses_registered_mac_id_only_at_the_grepmesh_boundary() {
    assert_eq!(upstream_host(MAC), "mac-intel-node");
    assert_eq!(upstream_host(SERVER), SERVER);
    let mac = scope(MAC, "/fixture");
    assert_eq!(arguments(&mac)["hosts"], json!(["mac-intel-node"]));
    assert!(!valid(&[scope("mac-intel-node", "/fixture")]));
    let aliased = sample(MAC, vec![file(MAC, "/fixture/a", "1:2", "b")]);
    let (status, files) = checked_sample(&mac, Some(serde_json::from_value(aliased).unwrap()));
    assert!(matches!(status, Status::Unavailable));
    assert!(files.is_empty());
}

#[test]
fn same_host_aliases_are_one_file_and_different_hosts_are_distinct() {
    let a = sample(
        SERVER,
        vec![
            file(SERVER, "/a/original", "1:2", "b"),
            file(SERVER, "/a/sub/link", "1:2", "b"),
            file(SERVER, "/outside/private", "1:8", "b"),
            file(SERVER, "/a/another", "1:3", "c"),
        ],
    );
    let b = sample(
        "mac-intel-node",
        vec![
            file("mac-intel-node", "/a/backup", "1:2", "b"),
            file("mac-intel-node", "/a/other", "1:4", "d"),
        ],
    );
    let report = report(vec![
        (
            scope(SERVER, "/a"),
            Some(serde_json::from_value(a).unwrap()),
        ),
        (scope(MAC, "/a"), Some(serde_json::from_value(b).unwrap())),
    ]);
    let data = serde_json::to_value(report).unwrap();
    assert_eq!(data["scopes"][0]["status"], "partial");
    assert_eq!(
        data["groups"],
        json!([{"bytes_per_file":128,"can_plan":false,"members":[
            {"host":"mac-mini","paths":["/a/backup"]},
            {"host":"server-100","paths":["/a/original","/a/sub/link"]}
        ]}])
    );
    assert!(!data.to_string().contains("/outside/private"));
}

#[test]
fn repeated_or_changed_inodes_never_create_copies() {
    let a = sample(
        SERVER,
        vec![
            file(SERVER, "/a/movie", "1:2", "a"),
            file(SERVER, "/a/sub/movie", "1:3", "a"),
            file(SERVER, "/a/sub/link", "1:2", "a"),
        ],
    );
    let b = sample(
        SERVER,
        vec![
            file(SERVER, "/a/sub/movie", "1:3", "b"),
            file(SERVER, "/a/sub/link", "1:2", "a"),
        ],
    );
    let data = serde_json::to_value(report(vec![
        (
            scope(SERVER, "/a"),
            Some(serde_json::from_value(a).unwrap()),
        ),
        (
            scope(SERVER, "/a/sub"),
            Some(serde_json::from_value(b).unwrap()),
        ),
    ]))
    .unwrap();
    assert_eq!(data["groups"], json!([]));
    assert_eq!(data["scopes"][0]["status"], "partial");
    assert_eq!(data["scopes"][1]["status"], "partial");
}

#[test]
fn bulk_plan_requires_single_links_and_one_known_filesystem() {
    let a = file(SERVER, "/a/1", "1:2", "b");
    let can_plan_with = |b: Value| {
        let sample = serde_json::from_value(sample(SERVER, vec![a.clone(), b])).unwrap();
        let data = serde_json::to_value(report(vec![(scope(SERVER, "/a"), Some(sample))])).unwrap();
        data["groups"][0]["can_plan"].as_bool().unwrap()
    };
    assert!(can_plan_with(file(SERVER, "/a/2", "1:3", "b")));
    assert!(!can_plan_with(file(SERVER, "/a/2", "2:3", "b")));
    assert!(!can_plan_with(file(SERVER, "/a/2", "opaque", "b")));
    let mut b = file(SERVER, "/a/2", "1:3", "b");
    b["hard_link_count"] = json!(2); // The other name may be outside the scan.
    assert!(!can_plan_with(b.clone()));
    b["hard_link_count"] = Value::Null;
    assert!(!can_plan_with(b));
}

#[tokio::test]
async fn api_compares_explicit_folders_and_keeps_good_results_when_peer_is_unavailable() {
    let stub = Router::new().route(
        "/mcp",
        post(|Json(call): Json<Value>| async move {
            assert_eq!(call["params"]["name"], "find_duplicates");
            let args = &call["params"]["arguments"];
            assert_eq!(args["paths"], args["roots"]);
            assert_eq!(args["max_files"], 100);
            if args["hosts"] == json!(["mac-intel-node"]) {
                assert_eq!(args["paths"], json!(["/remote"]));
                return Json(json!({"jsonrpc":"2.0","id":1,"error":{"message":"unknown host"}}));
            }
            assert_eq!(args["hosts"], json!([SERVER]));
            assert_eq!(args["paths"], json!(["/fixture"]));
            Json(
                json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"data":
                    sample(SERVER, vec![
                        file(SERVER, "/fixture/a", "1:1", "b"),
                        file(SERVER, "/fixture/b", "1:2", "b"),
                    ])
                }}}),
            )
        }),
    );
    let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", upstream.local_addr().unwrap());
    let upstream = tokio::spawn(async move { axum::serve(upstream, stub).await.unwrap() });
    let local = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{}", local.local_addr().unwrap(), PATH);
    let router = super::super::read_routes(Source::new(endpoint).unwrap());
    let local = tokio::spawn(async move { axum::serve(local, router).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response = client
        .post(&url)
        .json(&json!({"scopes":[
            {"host":SERVER,"path":"/fixture"},{"host":MAC,"path":"/remote"}
        ]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let report: Value = response.json().await.unwrap();
    assert_eq!(report["scopes"][1]["status"], "unavailable");
    assert_eq!(report["groups"][0]["can_plan"], true);
    assert_eq!(
        report["groups"][0]["members"][1]["paths"],
        json!(["/fixture/b"])
    );
    let invalid = client
        .post(&url)
        .json(&json!({"scopes":[{"host":SERVER,"path":"/"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
    local.abort();
    upstream.abort();
}
