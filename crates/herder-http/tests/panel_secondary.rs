#![cfg(unix)]
use axum::{Json, Router, extract::State};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};

struct Server(Child);

#[path = "fixtures/mcp_lists.rs"]
mod mcp_lists;
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// Seed the private authority only. The scenario below uses public HTTP exclusively.
fn seed(root: &Path, harness: &'static str) {
    use herder::{
        application::{
            scoped_stop::{
                ScopedAuthority,
                registration::{BoundedSessionProbe, RegistrationRequest},
            },
            target_gate::acquire_pinned,
        },
        auth::identity::*,
        domain::{
            adapter::{SessionActivity, SessionSnapshot},
            address::*,
        },
        store::Writer,
    };
    struct Probe(InstanceRef, &'static str);
    impl BoundedSessionProbe for Probe {
        fn instance(&self) -> &InstanceRef {
            &self.0
        }
        fn harness(&self) -> &str {
            self.1
        }
        fn probe_session(&self, id: &str) -> Result<SessionSnapshot, ()> {
            Ok(SessionSnapshot {
                address: SessionAddress {
                    instance: self.0.clone(),
                    native_session_id: id.into(),
                },
                human_stop: false,
                activity: SessionActivity::Idle,
                capabilities: vec![],
            })
        }
    }
    let db = root.join("state.db");
    let gate = root.join("gate");
    drop(Writer::create_file(&db).unwrap());
    let conn = rusqlite::Connection::open(&db).unwrap();
    for (v, sql) in [
        (
            1,
            include_str!("../../herder/src/store/migration_v1_v2.sql"),
        ),
        (
            2,
            include_str!("../../herder/src/store/migration_v2_v3.sql"),
        ),
    ] {
        conn.create_scalar_function(
            "herder_writer_version",
            0,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8,
            move |_| Ok(v),
        )
        .unwrap();
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    fs::write(&gate, []).unwrap();
    fs::set_permissions(&gate, fs::Permissions::from_mode(0o600)).unwrap();
    let m = gate.metadata().unwrap();
    let pin = acquire_pinned(&gate, m.dev(), m.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer
        .initialize_fresh_stop_authority(&pin, "generation", "fixture")
        .unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    drop(pin);
    let probe = Probe(InstanceRef {
        node: NodeRef("secondary".into()),
        instance_id: "second".into(),
    }, harness);
    let principal = PrincipalId("owner".into());
    let who = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let authority = ScopedAuthority::new(db, gate, "generation".into()).unwrap();
    for i in 0..51 {
        let native = if i == 0 {
            "ses_Live".to_owned()
        } else {
            format!("ses_Page{i}")
        };
        authority
            .register_existing(
                &who,
                &[Grant {
                    principal: principal.clone(),
                    action: Action::Write,
                    resource: PrivateResource::Resource(format!(
                        "instance:{}",
                        serde_json::to_string(&probe.0).unwrap()
                    )),
                }],
                &probe,
                RegistrationRequest {
                    native_session_id: &native,
                    workspace: None,
                    request_key: &format!("register-fixture-{i}"),
                    now: "now",
                    wait: std::time::Duration::ZERO,
                },
            )
            .unwrap();
    }
}

/// A letter to a session that only the second owner may write to. Hand-written
/// lines, so the server under test finds them as another agent would leave them.
fn seed_letter(root: &Path, native: &str) {
    let session: String = rusqlite::Connection::open(root.join("state.db"))
        .unwrap()
        .query_row(
            "SELECT session_ref FROM session_bindings WHERE native_session_id=?1",
            [native],
            |row| row.get(0),
        )
        .unwrap();
    let topics = root.join(".local/state/agent-herder/channels/topics");
    fs::create_dir_all(&topics).unwrap();
    let lines = [
        json!({"type":"join","from":"duet","session":session}),
        json!({"from":"claude","to":["duet"],"tag":"important","text":"wake up"}),
    ];
    fs::write(
        topics.join("wake.jsonl"),
        lines.map(|line| format!("{line}\n")).concat(),
    )
    .unwrap();
}

/// One MCP tool call, as a client of the 2025 revisions sends it.
async fn tool(url: &str, name: &str, arguments: Value, meta: Value) -> Value {
    let answer = reqwest::Client::new()
        .post(url)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":arguments,"_meta":meta}}))
        .send()
        .await
        .unwrap();
    let status = answer.status();
    let body = answer.text().await.unwrap();
    assert_eq!(status, 200, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    body["result"]["structuredContent"].clone()
}

/// An agent that only reads and writes mail is woken, because its harness names
/// the session in every call. The second one was never registered in herder.
/// An agent behind a connection that names no session is asked for it once. A
/// room is written down by the instance that serves it, not by its harness.
async fn mail_finds_the_caller(url: &str, posts: &mut tokio::sync::mpsc::UnboundedReceiver<(String, String)>) {
    let read = json!({"topic":"wake","me":"reader"});
    let seen = tool(url, "mailbox_read", read, json!({"ai.opencode/sessionID":"ses_Page49"})).await;
    assert_eq!(seen["wake"]["session"], "opencode:ses_Page49", "{seen}");
    let letter = json!({"topic":"wake","me":"writer","text":"готово","tag":"отчёт"});
    let sent = tool(url, "mailbox_post", letter, json!({"ai.opencode/sessionID":"ses_Unknown"})).await;
    assert_eq!(sent["post"]["tag"], "report", "{sent}");
    let room = json!({"topic":"wake","me":"room","session":"second:ses_Page48"});
    tool(url, "mailbox_join", room, json!({})).await;
    let ask = json!({"topic":"wake","me":"shared","tag":"question","text":"ответьте","to":["reader","writer","room"]});
    let sent = tool(url, "mailbox_post", ask, json!({})).await;
    assert_eq!(sent["wakes"], json!(["reader", "room", "writer"]));
    assert!(sent["wake"]["ask"].as_str().unwrap().contains("mailbox_join"), "{sent}");
    let (mut woken, mut notices) = (Vec::new(), String::new());
    while woken.len() < 3 {
        let next = tokio::time::timeout(std::time::Duration::from_secs(40), posts.recv()).await;
        let (path, body) = next.unwrap_or_else(|_| panic!("woken only {woken:?}")).unwrap();
        if path.ends_with("/prompt") {
            // Only the session at work gets it inside the running turn.
            let how = if path.contains("ses_Page48") { "steer" } else { "queue" };
            assert!(body.contains(&format!("\"delivery\":\"{how}\"")), "{path} {body}");
            assert!(body.contains("ответьте"), "the letter itself is missing: {body}");
            notices.push_str(&body);
            woken.push(path);
        }
    }
    woken.sort();
    let expected = ["ses_Page48", "ses_Page49", "ses_Unknown"];
    assert_eq!(woken, expected.map(|id| format!("/api/session/{id}/prompt")));
    // `room` answers from a chat that shows only an opaque mark. The code in the
    // notice, which nobody else got, ties the mark to the session for good.
    let code = notices.split("room~").nth(1).expect("no code in the notice");
    let code: String = code.chars().take_while(char::is_ascii_alphanumeric).collect();
    let chat = |mark: &str| json!({"openai/session": mark});
    let read = json!({"topic":"wake","me":format!("room~{code}")});
    let seen = tool(url, "mailbox_read", read, chat("v1/chat-a")).await;
    assert_eq!(seen["wake"]["session"], "second:ses_Page48", "{seen}");
    let elsewhere = |me: &str| json!({"topic":"other","me":me,"text":"привет"});
    let sent = tool(url, "mailbox_post", elsewhere("a"), chat("v1/chat-a")).await;
    assert_eq!(sent["wake"]["session"], "second:ses_Page48", "{sent}");
    // Through the GPT Admin hub the same chat may come as its hash alone.
    let hub = json!({"io.gptadmin/caller": {"session_source": "openai/session", "session": "0079f80dcd2eac37852224b0f7356889"}});
    let sent = tool(url, "mailbox_post", elsewhere("c"), hub).await;
    assert_eq!(sent["wake"]["session"], "second:ses_Page48", "{sent}");
    let sent = tool(url, "mailbox_post", elsewhere("b"), chat("v1/chat-b")).await;
    assert_eq!(sent["wake"]["on"], false, "{sent}");
}

const FINISHED_RUNS: u64 = 400;

/// Finished workflow runs as a busy month leaves them: one long line each, 20 MB together.
fn seed_run_history(root: &Path) {
    let journal = "x".repeat(50_000);
    let lines: String = (0..FINISHED_RUNS)
        .map(|n| {
            json!({"id":format!("job-{n}"),"kind":"workflow","request_key":format!("nightly:{n}"),"state":"completed",
                "created_at_ms":n + 1,"updated_at_ms":n + 1,"owner_session_id":null,"progress":100,"status_message":null,
                "result":{"journal":journal},"metadata":{"workflow":"nightly"},"error":null})
            .to_string()
                + "\n"
        })
        .collect();
    fs::write(root.join("state.workflow-jobs.history.jsonl"), lines).unwrap();
}

/// Bytes the server has read so far, page cache included.
#[cfg(target_os = "linux")]
fn bytes_read(pid: u32) -> u64 {
    let io = fs::read_to_string(format!("/proc/{pid}/io")).unwrap();
    io.lines().find_map(|line| line.strip_prefix("rchar: ")).unwrap().parse().unwrap()
}

/// server-100, 26.12: the page asked for 100 jobs, herder read all 14 000 finished runs
/// (126 MB) for it and grew from 1.3 to 5 GiB.
#[cfg(target_os = "linux")]
async fn the_job_list_costs_what_it_shows(client: &reqwest::Client, origin: &str, pid: u32) {
    for path in ["/api/jobs?limit=2", "/api/workflow-runs?limit=2"] {
        let ask = || async {
            let answer = client.get(format!("{origin}{path}")).send().await.unwrap();
            assert_eq!(answer.status(), 200, "{path}");
            answer.json::<Value>().await.unwrap()
        };
        // The first answer may learn where each finished run is.
        ask().await;
        let before = bytes_read(pid);
        let answer = ask().await;
        let read = bytes_read(pid) - before;
        assert!(read < 5_000_000, "{path} read {read} bytes for two rows");
        let rows = answer["jobs"].as_array().or(answer["runs"].as_array()).unwrap();
        let ids: Vec<_> = rows.iter().map(|row| row["id"].as_str().or(row["run_id"].as_str()).unwrap()).collect();
        assert_eq!(ids, ["job-399", "job-398"], "{path}: the newest ones");
    }
}

#[path="fixtures/owner_questions.rs"]
mod owner_questions;
#[path = "fixtures/notices_idle.rs"]
mod notices_idle;
async fn api(
    State(mode): State<Arc<AtomicU8>>,
    uri: axum::http::Uri,
) -> (axum::http::StatusCode, Json<Value>) {
    use axum::http::StatusCode;
    let row = json!({"id":"ses_Live","projectID":"p","location":{"directory":"/work"},"time":{"created":1,"updated":2}});
    let body = match uri.path() {
        "/api/form" | "/api/session/ses_Page49/form/frm_test/reply" => return owner_questions::form(&mode,&uri),
        "/openapi.json" => {
            json!({"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}})
        }
        "/api/session" => match mode.load(Ordering::SeqCst) {
            1 => return (StatusCode::UNAUTHORIZED, Json(json!({}))),
            _ => {
                static REVISION: AtomicU8 = AtomicU8::new(0);
                let mut first = row.clone();
                first["time"]["updated"] =
                    json!(100 + u32::from(REVISION.fetch_add(1, Ordering::SeqCst)) * 1000);
                let mut data = vec![first];
                for i in 1..51 {
                    let mut r = row.clone();
                    r["id"] = json!(format!("ses_Page{i}"));
                    if mode.load(Ordering::SeqCst)>=3 && i>=48 {
                        r["time"]["updated"]=json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64);
                        r["title"]=json!("Ordinary chat");
                        if i==49 {r["location"]["directory"]=json!("/second");}
                    }
                    data.push(r);
                }
                json!({"data":data,"cursor":{}})
            }
        },
        // OpenCode lists a session as running while its question form waits.
        "/api/session/active" if mode.load(Ordering::SeqCst) >= 3 => {
            json!({"data":{"ses_Page49":{"type":"running"}}})
        }
        "/api/session/active" => json!({"data":{}}),
        path if path.starts_with("/api/session/ses_") && !path[13..].contains('/') => {
            let mut r = row;
            r["id"] = json!(path.rsplit('/').next().unwrap());
            if mode.load(Ordering::SeqCst) == 2 && path.ends_with("ses_Page48") {
                r["time"]["busy"] = json!(3);
            }
            json!({"data":r})
        }
        _ => json!({"data":[],"cursor":{}}),
    };
    (StatusCode::OK, Json(body))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secondary_and_transport() {
    let dir = tempfile::Builder::new()
        .prefix("panel-secondary-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let root = dir.path();
    seed(root, "opencode");
    seed_letter(root, "ses_Page50");
    seed_run_history(root);
    let mode = Arc::new(AtomicU8::new(0));
    let (posted, mut posts) = tokio::sync::mpsc::unbounded_channel();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app =
        Router::new()
            .fallback(api)
            .with_state(mode.clone())
            .layer(axum::middleware::from_fn(
                move |request: axum::extract::Request, next: axum::middleware::Next| {
                    let posted = posted.clone();
                    async move {
                        let (parts, body) = request.into_parts();
                        let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
                        if parts.method == axum::http::Method::POST {
                            let text = String::from_utf8_lossy(&body).into_owned();
                            let _ = posted.send((parts.uri.path().to_owned(), text));
                        }
                        next.run(axum::extract::Request::from_parts(parts, body.into())).await
                    }
                },
            ))
            .layer(axum::middleware::map_response(
                |mut r: axum::response::Response| async move {
                    r.headers_mut()
                        .insert("connection", "close".parse().unwrap());
                    r
                },
            ));
    let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first_endpoint = format!("http://{}", first.local_addr().unwrap());
    let first_app=app.clone().route("/api/form",axum::routing::get(||async {axum::http::StatusCode::SERVICE_UNAVAILABLE}));
    let primary = tokio::spawn(async move { axum::serve(first, first_app).await.unwrap() });
    let native = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", root);
    let sso = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    command
        .env(
            "AGENT_HERDER_SSO_CHECK_URL",
            format!("http://{}/check", sso.local_addr().unwrap()),
        )
        .env("AGENT_HERDER_SSO_OWNER", "owner");
    tokio::spawn(async move {
        axum::serve(
            sso,
            Router::new().fallback(|| async {
                (
                    axum::http::StatusCode::NO_CONTENT,
                    [("X-GPTAdmin-User", "owner")],
                )
            }),
        )
        .await
        .unwrap()
    });
    command.args(["--listen", "127.0.0.1:0"]);
    for (host, id) in [("primary", "first"), ("secondary", "second")] {
        let endpoint=if host=="primary"{&first_endpoint}else{&endpoint};
        let profile = root.join(format!("{id}.json"));
        let cfg = json!({"database":root.join("state.db"),"gate":root.join("gate"),"generation":"generation","owner":{"kind":"opencode","principal":"owner","node":host,"instance":id,"code_home":root,"cwd":root,"executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_base_url":endpoint}});
        fs::write(&profile, cfg.to_string()).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
        command.arg("--trusted-owner-profile").arg(profile);
    }
    let mut server = Server(
        command
            .env("HOME", root)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut lines = BufReader::new(server.0.stderr.take().unwrap()).lines();
    let base = lines
        .by_ref()
        .map(Result::unwrap)
        .find_map(|s| {
            eprintln!("{s}");
            s.strip_prefix("herder-http: listening on ")
                .map(|a| format!("http://{a}/api/sessions"))
        })
        .unwrap();
    // The letter waits for a session of the second owner, not the first one.
    let woken = tokio::time::timeout(std::time::Duration::from_secs(10), posts.recv()).await;
    assert_eq!(
        woken.expect("no wake-up").map(|(path, _)| path).as_deref(),
        Some("/api/session/ses_Page50/prompt")
    );
    assert_eq!(reqwest::get(&base).await.unwrap().status(), 401);
    let events = base.replace("/sessions", "/events");
    for url in [&events, &format!("{events}/stream")] {
        assert_eq!(reqwest::get(url).await.unwrap().status(), 401);
    }
    let client = reqwest::Client::builder()
        .default_headers(
            [(reqwest::header::COOKIE, "owner=test".parse().unwrap())]
                .into_iter()
                .collect(),
        )
        .build()
        .unwrap();
    let list = || async {
        client
            .get(&base)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    #[cfg(target_os = "linux")]
    the_job_list_costs_what_it_shows(&client, base.trim_end_matches("/api/sessions"), server.0.id()).await;
    let warm = list().await;
    assert_eq!(client.get(&events).send().await.unwrap().status(), 200);
    assert_eq!(warm["sessions"][0]["hostId"], "secondary", "{warm}");
    assert_eq!(warm["total"], 51);
    let legacy = client
        .post(format!("{base}/opencode/ses_Live/message"))
        .json(&json!({"message":"test","mode":"queue","inputId":"legacy","humanRequested":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(legacy.status(), 400, "{}", legacy.text().await.unwrap());
    let last = warm["sessions"][50]["id"].as_str().unwrap();
    let last_details = client
        .get(format!("{base}/opencode/{last}/details"))
        .send()
        .await
        .unwrap();
    assert_eq!(last_details.status(), 200);
    let wrong = client
        .get(format!(
            "{base}/opencode/{last}/details?runtimeHostId=primary"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 404);
    let details = format!("{base}/opencode/ses_Live/details?hostId=secondary");
    let opened = client
        .get(&details)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    mode.store(2, Ordering::SeqCst);
    mail_finds_the_caller(&base.replace("/api/sessions", "/mcp"), &mut posts).await;
    owner_questions::check(&client,&base,&mode,&mut posts).await;
    mode.store(1, Ordering::SeqCst);
    let denied = list().await;
    mode.store(0, Ordering::SeqCst);
    let refreshed = list().await;
    // One more than before: the mailbox registered `ses_Unknown`.
    assert_eq!(refreshed["total"], 52);
    assert_ne!(warm["sessions"], refreshed["sessions"]);
    native.abort();
    primary.abort();
    let _ = primary.await;
    let _ = native.await;
    let stale = list().await;
    assert_eq!(opened["session"]["hostId"], "secondary");
    // A refused adapter leaves only what the registry itself knows.
    for listing in [&denied, &stale] {
        let rows = listing["sessions"].as_array().unwrap();
        assert!(rows.iter().all(|row| row["source"] == "registered"));
    }
    assert_eq!(stale["degraded"][0]["cached"], false);
    assert!(
        !client
            .get(details)
            .send()
            .await
            .unwrap()
            .status()
            .is_success()
    );
}
