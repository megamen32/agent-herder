use super::*;
use herder::{
    application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    domain::unfinished::{Evidence, Todo},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use rusqlite::Connection;
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

fn item(harness: &str, id: &str, moved_at_ms: i64) -> Unfinished {
    let todos = vec![Todo { text: "left".into(), status: "pending".into() }];
    row(harness, Evidence { id: id.into(), moved_at_ms, todos, ..Evidence::default() }).unwrap()
}

#[test]
fn a_failed_harness_keeps_its_last_rows_and_is_named() {
    let mut good = Good::new();
    assert!(settle(&mut good, vec![("a", Ok(vec![item("a", "1", 1)]))], 10).is_empty());
    let degraded = settle(&mut good, vec![("a", Err("timeout")), ("b", Err("store_unreadable"))], 20);
    assert_eq!(
        json!(degraded),
        json!([
            json!({"harness": "a", "error": "timeout", "lastReadAtMs": 10}),
            json!({"harness": "b", "error": "store_unreadable", "lastReadAtMs": null}),
        ])
    );
    assert_eq!(good["a"].1.len(), 1);
}

#[test]
fn sessions_that_work_now_are_left_out() {
    let list = [
        json!({"harness": "a", "id": "1", "status": "running"}),
        json!({"harness": "a", "id": "2", "status": "idle"}),
        json!({"harness": "b", "id": "3", "status": "needs_input"}),
    ];
    let mut good = Good::new();
    settle(&mut good, vec![("a", Ok(vec![item("a", "1", 1), item("a", "2", 2), item("a", "3", 3)]))], 0);
    let answer = body(&good, &busy(&list), vec![], 5);
    let ids: Vec<_> = answer["items"].as_array().unwrap().iter().map(|r| r["id"].clone()).collect();
    assert_eq!(ids, [json!("3"), json!("2")]);
}

struct Owner {
    others: Arc<AtomicUsize>,
}
impl ApplicationPort for Owner {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if matches!(request, catalog::Request::Sessions(catalog::Sessions::List { .. })) {
                return Some(CallToolResult::structured(json!({"sessions": [], "complete": true})));
            }
            self.others.fetch_add(1, Ordering::SeqCst);
            Some(CallToolResult::structured(json!({"state": [{"key": "autopilot/chat/1", "value": {
                "chat": "chat-1", "queue": [], "last_answer": {"text": "step 1 of 3", "create_time": 4.0},
                "last_stop": {"reason": "progress timed out", "at": 5}}}]})))
        })
    }
}

fn store(path: &Path, sql: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    Connection::open(path).unwrap().execute_batch(sql).unwrap();
}

const SESSIONS: &str = "CREATE TABLE session (id TEXT, parent_id TEXT, directory TEXT, title TEXT,
      time_updated INTEGER, time_archived INTEGER, metadata TEXT);
    CREATE TABLE todo (session_id TEXT, content TEXT, status TEXT, position INTEGER, time_updated INTEGER);";

/// The real boundary: the stores as the harnesses write them, read over HTTP.
#[tokio::test]
async fn the_page_shows_open_work_of_every_harness_when_one_store_is_broken() {
    let home = tempfile::tempdir().unwrap();
    let at = |path: &str| home.path().join(path);
    store(
        &at(".codex/goals_1.sqlite"),
        "CREATE TABLE thread_goals (thread_id TEXT, objective TEXT, status TEXT, updated_at_ms INTEGER);
         INSERT INTO thread_goals VALUES ('t1','ship the shop','blocked',3000), ('t2','finished','complete',9000),
           ('t3','archived','active',9000), ('t4','child','active',9000);",
    );
    store(
        &at(".codex/state_5.sqlite"),
        "CREATE TABLE threads (id TEXT, cwd TEXT, title TEXT, updated_at INTEGER, updated_at_ms INTEGER,
           archived INTEGER, thread_source TEXT);
         INSERT INTO threads VALUES ('t1','/work/shop','Shop',2,2000,0,'user'), ('t2','/w','Done',9,9000,0,'user'),
           ('t3','/w','Old',9,9000,1,'user'), ('t4','/w','Child',9,9000,0,'subagent');",
    );
    store(
        &at(".local/share/opencode/opencode.db"),
        &format!(
            "{SESSIONS}
             INSERT INTO session VALUES ('ses_1',NULL,'/work/site','Site',2000,NULL,
               '{{\"openchamber\":{{\"goal\":{{\"status\":\"paused\",\"objective\":\"\"}}}}}}');
             INSERT INTO todo VALUES ('ses_1','draw','completed',0,2000), ('ses_1','build','in_progress',1,2000);"
        ),
    );
    std::fs::create_dir_all(at(".config/openchamber/goals")).unwrap();
    std::fs::write(at(".config/openchamber/goals/ses_1.md"), "launch the site").unwrap();
    std::fs::create_dir_all(at(".zcode/cli/db")).unwrap();
    std::fs::write(at(".zcode/cli/db/db.sqlite"), "this is not a database, only a broken file").unwrap();

    let transcript = at(".claude-work/projects/-work-blog/s-1.jsonl");
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        [
            json!({"type": "ai-title", "aiTitle": "Blog", "sessionId": "s-1"}),
            json!({"type": "assistant", "sessionId": "s-1", "cwd": "/work/blog", "timestamp": "1970-01-01T00:00:01.500Z",
                "message": {"content": [{"type": "tool_use", "id": "t1", "name": "TaskCreate",
                    "input": {"subject": "write", "description": "d"}}]}}),
        ]
        .map(|line| format!("{line}\n"))
        .concat(),
    )
    .unwrap();
    let project = at(".config/openchamber/projects/git_1/context.json");
    std::fs::create_dir_all(project.parent().unwrap()).unwrap();
    std::fs::write(
        &project,
        r#"{"version":2,"todos":[{"id":"a","text":"plan","completed":false,"createdAt":1000},
            {"id":"b","text":"rent","completed":true,"createdAt":900}]}"#,
    )
    .unwrap();
    std::fs::write(
        at(".config/openchamber/settings.json"),
        r#"{"projects":[{"id":"path_x","path":"/work/shop"}]}"#,
    )
    .unwrap();
    std::fs::write(
        at(".config/openchamber/project-identities.json"),
        r#"{"version":1,"projects":{"path_x":{"identity":{"kind":"git","id":"git_1","subpath":""}}}}"#,
    )
    .unwrap();

    let others = Arc::new(AtomicUsize::new(0));
    let state = tempfile::tempdir().unwrap();
    let authority =
        ScopedAuthority::new(state.path().join("db"), state.path().join("gate"), "test".into()).unwrap();
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal { id: PrincipalId("test".into()) }),
        None,
    );
    let owner = Arc::new(Owner { others: others.clone() });
    let server = Arc::new(ScopedTaskServer::new(identity, vec![], Arc::new(authority), owner));
    let panel = Panel {
        sources: crate::panel::fixed_sources(vec![]),
        server: server.into(),
        harness: "codex".into(),
        host: "node".into(),
    };
    let app = routes_with(unfinished::local(home.path())).with_state(panel);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/unfinished", listener.local_addr().unwrap());
    let served = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let read = || async { client.get(&url).send().await.unwrap().json::<Value>().await.unwrap() };
    let answer = read().await;
    let again = read().await;
    served.abort();

    let seen: Vec<_> = answer["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["harness"].as_str().unwrap(), r["id"].as_str().unwrap(), r["state"].as_str().unwrap()))
        .collect();
    assert_eq!(
        seen,
        [("chatgpt", "chatgpt::chat-1", "stopped"), ("codex", "t1", "blocked"), ("opencode", "ses_1", "paused"),
            ("claude", "s-1", "open_items"), ("openchamber", "git_1", "open_items")]
    );
    let site = &answer["items"][2];
    assert_eq!(site["goal"], "launch the site");
    assert_eq!(site["project"], "site");
    assert_eq!(site["remaining"], json!(["build"]));
    assert_eq!((&site["openCount"], &site["doneCount"]), (&json!(1), &json!(1)));
    assert_eq!((&answer["items"][3]["title"], &answer["items"][3]["remaining"]), (&json!("Blog"), &json!(["write"])));
    assert_eq!((&answer["items"][4]["project"], &answer["items"][4]["doneCount"]), (&json!("shop"), &json!(1)));
    assert_eq!(answer["degraded"][0]["harness"], "zcode");
    assert_eq!(answer["degraded"].as_array().unwrap().len(), 1);
    // The second page load is served from the cache.
    assert_eq!(again, answer);
    assert_eq!(others.load(Ordering::SeqCst), 1);
}
