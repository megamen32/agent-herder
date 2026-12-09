use super::*;
use axum::{
    Json, Router,
    extract::State,
    http::HeaderMap,
    routing::{get, post},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEXT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "cccccccccccccccccccccccccccccccccccccccc";

struct Fixture {
    repo: &'static str,
    pr: u64,
    open: bool,
    close_on_recheck: bool,
    target_reads: usize,
    draft: bool,
    branch: &'static str,
    head: &'static str,
    race: bool,
    lose_response: bool,
    symlink: bool,
    blob: &'static str,
    attempts: usize,
    message: Option<Value>,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            repo: "repo-id",
            pr: 17,
            open: true,
            close_on_recheck: false,
            target_reads: 0,
            draft: false,
            branch: "repair",
            head: BASE,
            race: false,
            lose_response: false,
            symlink: false,
            blob: "bmV3\n",
            attempts: 0,
            message: None,
        }
    }
}

type Shared = Arc<Mutex<Fixture>>;

async fn graphql(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(query): Json<Value>,
) -> (axum::http::StatusCode, Json<Value>) {
    use axum::http::StatusCode;
    assert_eq!(headers["authorization"], "Bearer fixture-owner");
    let mut state = state.lock().unwrap();
    let response = if query["query"].as_str().unwrap().starts_with("mutation") {
        let input = &query["variables"]["input"];
        assert_eq!(input["expectedHeadOid"], BASE);
        assert_eq!(input["branch"], json!({"id":"ref-id"}));
        assert_eq!(
            input["fileChanges"]["additions"],
            json!([{"path":"src/main.rs","contents":"bmV3"}])
        );
        state.attempts += 1;
        if state.race {
            state.head = OTHER;
        }
        if input["expectedHeadOid"] != state.head {
            json!({"errors":[{"message":"head changed"}]})
        } else {
            state.head = NEXT;
            state.message = Some(input["message"]["headline"].clone());
            if state.lose_response {
                return (StatusCode::BAD_GATEWAY, Json(json!({})));
            }
            json!({"data":{"createCommitOnBranch":{"commit":{"oid":NEXT}}}})
        }
    } else {
        state.target_reads += 1;
        if state.close_on_recheck && state.target_reads == 2 {
            state.open = false;
        }
        assert_eq!(
            query["variables"],
            json!({"repo":"repo-id","pr":17,"reference":"refs/heads/repair"})
        );
        json!({"data":{"node":{"id":state.repo,"nameWithOwner":"owner/project","defaultBranchRef":{"name":"main"},
            "pullRequest":{"number":state.pr,"state":if state.open {"OPEN"} else {"CLOSED"},"isDraft":state.draft,
            "baseRefName":"main","headRefName":state.branch,"headRefOid":state.head,"headRepository":{"id":state.repo}},
            "ref":{"id":"ref-id","target":{"oid":state.head}}}}})
    };
    (StatusCode::OK, Json(response))
}

async fn git_object(
    State(state): State<Shared>,
    axum::extract::Path((kind, oid)): axum::extract::Path<(String, String)>,
    headers: HeaderMap,
) -> Json<Value> {
    assert_eq!(headers["authorization"], "Bearer fixture-owner");
    let oid = oid.as_str();
    let state = state.lock().unwrap();
    Json(match (kind.as_str(), oid) {
        ("commits", BASE) => json!({"sha":BASE,"tree":{"sha":BASE}}),
        ("commits", NEXT) => {
            json!({"sha":NEXT,"tree":{"sha":NEXT},"parents":[{"sha":BASE}],"message":state.message})
        }
        ("commits", OTHER) => {
            json!({"sha":OTHER,"tree":{"sha":OTHER},"parents":[{"sha":BASE}],"message":"other"})
        }
        ("trees", BASE | NEXT) => json!({"sha":oid,"truncated":false,"tree":[
            {"path":"src","mode":"040000","type":"tree","sha":oid},
            {"path":"src/main.rs","mode":if state.symlink {"120000"} else {"100644"},"type":"blob","sha":oid}
        ]}),
        ("blobs", NEXT) => json!({"sha":NEXT,"encoding":"base64","content":state.blob}),
        _ => panic!("unexpected GitHub request: {kind} {oid}"),
    })
}

async fn fixture(initial: Fixture) -> (Publisher, Shared) {
    let state = Arc::new(Mutex::new(initial));
    let app = Router::new()
        .route("/graphql", post(graphql))
        .route("/repos/owner/project/git/{kind}/{oid}", get(git_object))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let policy = Policy {
        repository: "owner/project".into(),
        repository_node_id: "repo-id".into(),
        pr: 17,
        head_ref: "repair".into(),
        expected_head_oid: BASE.into(),
        allowed_paths: vec!["src/main.rs".into()],
        token_file: "/unused".into(),
    };
    (
        Publisher::new(policy, "fixture-owner".into(), url).unwrap(),
        state,
    )
}

fn change(path: &str) -> Change {
    Change {
        path: path.into(),
        contents_base64: Some("bmV3".into()),
    }
}

#[tokio::test]
async fn authority_and_path_failures_never_send_a_mutation() {
    for (initial, path) in [
        (
            Fixture {
                repo: "wrong-id",
                ..Fixture::default()
            },
            "src/main.rs",
        ),
        (
            Fixture {
                pr: 18,
                ..Fixture::default()
            },
            "src/main.rs",
        ),
        (
            Fixture {
                branch: "wrong",
                ..Fixture::default()
            },
            "src/main.rs",
        ),
        (
            Fixture {
                head: OTHER,
                ..Fixture::default()
            },
            "src/main.rs",
        ),
        (
            Fixture {
                open: false,
                ..Fixture::default()
            },
            "src/main.rs",
        ),
        (
            Fixture {
                close_on_recheck: true,
                ..Fixture::default()
            },
            "src/main.rs",
        ),
        (
            Fixture {
                draft: true,
                ..Fixture::default()
            },
            "src/main.rs",
        ),
        (
            Fixture {
                symlink: true,
                ..Fixture::default()
            },
            "src/main.rs",
        ),
        (Fixture::default(), "src/../main.rs"),
        (Fixture::default(), "src/extra.rs"),
    ] {
        let (publisher, state) = fixture(initial).await;
        assert!(
            publisher.publish(vec![change(path)]).await.is_err(),
            "{path}"
        );
        assert_eq!(state.lock().unwrap().attempts, 0);
    }
}

#[tokio::test]
async fn ref_race_and_lost_response_are_reconciled_without_another_write() {
    let (publisher, state) = fixture(Fixture {
        race: true,
        ..Fixture::default()
    })
    .await;
    assert!(
        publisher
            .publish(vec![change("src/main.rs")])
            .await
            .is_err()
    );
    assert!(
        publisher
            .publish(vec![change("src/main.rs")])
            .await
            .is_err()
    );
    {
        let state = state.lock().unwrap();
        assert_eq!(state.attempts, 1);
        assert_eq!(state.head, OTHER);
    }

    for lose_response in [false, true] {
        let (publisher, state) = fixture(Fixture {
            lose_response,
            ..Fixture::default()
        })
        .await;
        let first = publisher
            .publish(vec![change("src/main.rs")])
            .await
            .unwrap();
        let replay = publisher
            .publish(vec![change("src/main.rs")])
            .await
            .unwrap();
        assert_eq!((first.oid.as_str(), replay.oid.as_str()), (NEXT, NEXT));
        assert_eq!(first.read_back, lose_response);
        assert!(replay.read_back);
        state.lock().unwrap().blob = "YmFk";
        assert!(
            publisher
                .publish(vec![change("src/main.rs")])
                .await
                .is_err()
        );
        assert_eq!(state.lock().unwrap().attempts, 1);
    }
}
/// Subprocess entry for the signed HTTP fixture. It runs the CLI's actual
/// stdin, policy and permit path with a loopback GitHub fixture instead.
#[tokio::test]
#[ignore = "subprocess for tests/native/coderabbit_isolated.py"]
async fn fixture_owner_publisher_cli() {
    let api = std::env::var("FIXTURE_GITHUB_API").unwrap();
    let url = reqwest::Url::parse(&api).unwrap();
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    assert_eq!(url.scheme(), "http");
    let policy = std::path::PathBuf::from(std::env::var_os("FIXTURE_OWNER_POLICY").unwrap());
    let permit = std::path::PathBuf::from(std::env::var_os("FIXTURE_OWNER_PERMIT").unwrap());
    let receipt = super::publish_from_stdin(&policy, api, Some(&permit))
        .await
        .unwrap();
    println!(
        "FIXTURE_RECEIPT {}",
        serde_json::to_string(&receipt).unwrap()
    );
}
