//! The binary's notice loop and inbox share one fake native instance.
use super::*;
use axum::http::{StatusCode, Uri};
use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Default)]
struct Reads {
    activity: usize,
    pages: usize,
    listing_pages: usize,
    details: usize,
    forms: usize,
}

#[derive(Clone)]
struct Harness {
    reads: Arc<Mutex<Reads>>,
    updated: u64,
}

async fn respond(State(h): State<Harness>, uri: Uri) -> (StatusCode, Json<Value>) {
    let row = |id: &str, directory: &str| {
        json!({"id":id,"title":"Same name","projectID":"p","location":{"directory":directory},
            "time":{"created":h.updated - 1000,"updated":h.updated}})
    };
    let query = uri.query().unwrap_or_default();
    let data = match uri.path() {
        "/openapi.json" => json!({"openapi":"3.1.0","paths":{
            "/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}
        }}),
        "/api/session/active" => {
            h.reads.lock().unwrap().activity += 1;
            json!({"data":{"ses_Live":{"type":"running"},"ses_Page1":{"type":"running"}}})
        }
        "/api/session" if query.split('&').any(|p| p == "limit=100") => {
            h.reads.lock().unwrap().pages += 1;
            if query.contains("cursor=") {
                json!({"data":[row("ses_Page1","/older")],"cursor":{}})
            } else {
                json!({"data":[row("ses_Live","/recent")],"cursor":{"next":"older"}})
            }
        }
        "/api/session" => {
            h.reads.lock().unwrap().listing_pages += 1;
            json!({"data":[row("ses_Live","/recent"),row("ses_Page1","/older")],"cursor":{}})
        }
        "/api/session/ses_Live" => {
            h.reads.lock().unwrap().details += 1;
            json!({"data":row("ses_Live","/recent")})
        }
        "/api/session/ses_Page1" => {
            h.reads.lock().unwrap().details += 1;
            json!({"data":row("ses_Page1","/older")})
        }
        "/api/form" => {
            h.reads.lock().unwrap().forms += 1;
            let (id, session) = if query.contains("older") {
                ("frm_older", "ses_Page1")
            } else {
                ("frm_recent", "ses_Live")
            };
            json!({"data":[{"id":id,"sessionID":session,"metadata":{"kind":"question"},
                "fields":[{"key":"answer","type":"string","title":"Continue?"}]}]})
        }
        _ => json!({"data":[],"cursor":{}}),
    };
    (StatusCode::OK, Json(data))
}

fn start(root: &Path, endpoint: &str, notices: bool) -> (Server, String) {
    seed(root, "opencode");
    let profile = root.join("profile.json");
    fs::write(
        &profile,
        json!({"database":root.join("state.db"),"gate":root.join("gate"),
        "generation":"generation","owner":{"kind":"opencode","principal":"owner","node":"secondary",
            "instance":"second","code_home":root,"cwd":root,
            "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_base_url":endpoint}})
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("AGENT_HERDER_SSO_CHECK_URL", format!("{endpoint}/check"))
        .env("AGENT_HERDER_SSO_OWNER", "owner");
    if notices {
        let dir = root.join("notices");
        fs::create_dir(&dir).unwrap();
        command.env("AGENT_HERDER_OWNER_NOTICES_DIR", dir);
    }
    let mut server = Server(
        command
            .args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
            .arg(&profile)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut lines = BufReader::new(server.0.stderr.take().unwrap()).lines();
    let addr = lines
        .by_ref()
        .map(Result::unwrap)
        .find_map(|s| {
            eprintln!("{s}");
            s.strip_prefix("herder-http: listening on ")
                .map(str::to_owned)
        })
        .expect("herder-http listened");
    std::thread::spawn(move || {
        for line in lines.map_while(Result::ok) {
            eprintln!("{line}");
        }
    });
    (server, format!("http://{addr}/api/human-questions"))
}

async fn open_inbox(client: &reqwest::Client, url: &str) {
    let value: Value = client
        .get(url)
        .header("Cookie", "owner=test")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let count = value["questions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|q| q["source"] == "opencode")
        .count();
    assert_eq!(count, 2, "{value}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_notices_idle_minute_does_not_reread_native_folders() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let reads = Arc::new(Mutex::new(Reads::default()));
    let updated = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let app = Router::new()
        .route(
            "/check",
            axum::routing::get(|| async {
                (StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "owner")])
            }),
        )
        .fallback(respond)
        .with_state(Harness {
            reads: reads.clone(),
            updated,
        });
    let fake = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let home = || {
        tempfile::Builder::new()
            .prefix("notice-cost-")
            .tempdir_in(std::env::var_os("HOME").unwrap())
            .unwrap()
    };
    let baseline_home = home();
    let (baseline, url) = start(baseline_home.path(), &endpoint, false);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    // With no sharing, the minute's three loop reads and four page reads each
    // cost a full scan. Replay those requests without waiting between them.
    for _ in 0..7 {
        open_inbox(&client, &url).await;
    }
    drop(baseline);
    let before = std::mem::take(&mut *reads.lock().unwrap());
    assert_eq!((before.activity, before.pages, before.forms), (7, 14, 14), "{before:?}");

    let cached_home = home();
    let (_cached, url) = start(cached_home.path(), &endpoint, true);
    open_inbox(&client, &url).await; // warm the shared scan
    *reads.lock().unwrap() = Reads::default();
    let minute = tokio::time::Instant::now();
    for seconds in [0, 15, 30, 45] {
        tokio::time::sleep_until(minute + Duration::from_secs(seconds)).await;
        open_inbox(&client, &url).await;
    }
    tokio::time::sleep_until(minute + Duration::from_secs(60)).await;
    let after = *reads.lock().unwrap();
    // Publish the measurement in the normal GitHub test log, even on success.
    writeln!(
        std::io::stderr().lock(),
        "OpenCode requests in an idle minute: before {before:?}, after {after:?}"
    )
    .unwrap();
    assert!((2..=4).contains(&after.pages), "{after:?}");
    // The question snapshot reads one activity inventory per incremental
    // page. The finished-session look has its own owner-authorized listing
    // (60-second cache) which also reads the activity inventory. The initial
    // look and the minute boundary may both fall in this measured window.
    assert!((after.pages..=after.pages + 2).contains(&after.activity), "{after:?}");
    assert!(after.listing_pages <= 2, "{after:?}");
    assert!(after.details <= 4, "{after:?}");
    assert_eq!(after.forms, 0, "{after:?}");
    let total = |r: Reads| r.activity + r.pages + r.listing_pages + r.details + r.forms;
    assert!(total(after) * 2 < total(before), "before {before:?}, after {after:?}");
    fake.abort();
}
