//! Two real herder processes joined by a stand-in for meshd: each shows, reads and
//! writes the other's chats, and one of them dying does not touch the other's list.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

#[path = "fixtures/mesh.rs"]
mod mesh;

struct Machine {
    name: &'static str,
    root: tempfile::TempDir,
    process: Option<Child>,
    url: String,
}
impl Drop for Machine {
    fn drop(&mut self) {
        self.stop();
    }
}

fn authority(root: &Path) -> (PathBuf, PathBuf) {
    let (db, gate) = (root.join("state.db"), root.join("gate"));
    drop(Writer::create_file(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    for (version, sql) in [
        (1, include_str!("../../herder/src/store/migration_v1_v2.sql")),
        (2, include_str!("../../herder/src/store/migration_v2_v3.sql")),
    ] {
        conn.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, move |_| Ok(version))
            .unwrap();
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    let file = OpenOptions::new().create_new(true).write(true).mode(0o600).open(&gate).unwrap();
    let meta = file.metadata().unwrap();
    let pin = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer.initialize_fresh_stop_authority(&pin, "generation", "fixture").unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    (db, gate)
}

impl Machine {
    /// The files of one machine. Its only native session is `<name>-session`.
    fn new(name: &'static str) -> Self {
        let root = tempfile::Builder::new()
            .prefix("herder-mesh-")
            .tempdir_in(std::env::var_os("HOME").unwrap())
            .unwrap();
        let dir = root.path();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
        let (db, gate) = authority(dir);
        let adapter = include_str!("fixtures/adapter.py")
            .replace("http-session", &format!("{name}-session"))
            // A chat is listed only once it exists, as in a real harness.
            .replace("result = [session]", "result = slow(\"list-delay\", [session] if messages else [])")
            .replace("result = session\n", "result = slow(\"create-delay\", session)\n")
            .replace("        result = messages\n", "        result = slow(\"delay\", messages)\n");
        // A harness as slow as the file `name` says, in seconds.
        let slow = "import os, time\nfrom pathlib import Path\ndef slow(name, value):\n    wait = Path(os.environ[\"HOME\"]) / name\n    time.sleep(float(wait.read_text()) if wait.exists() else 0)\n    return value\n";
        let adapter = format!("{slow}{adapter}");
        fs::write(dir.join("adapter.py"), adapter).unwrap();
        // Real machines run several instances; the spare one never has a chat.
        let spare = dir.join("spare");
        fs::create_dir(&spare).unwrap();
        fs::set_permissions(&spare, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(spare.join("adapter.py"), include_str!("fixtures/adapter.py").replace("http-session", &format!("spare-{name}-session")).replace("result = [session]", "result = slow(\"list-delay\", [session] if messages else [])")).unwrap();
        let (spare_db, spare_gate) = authority(&spare);
        for (instance, home, db, gate) in [
            (format!("chat-{name}"), dir, db, gate),
            (format!("spare-{name}"), spare.as_path(), spare_db, spare_gate),
        ] {
            let owner = json!({"kind":"chatgpt","principal":"test-owner","node":name,"instance":instance,
                "code_home":home,"cwd":home,"executable":fs::canonicalize("/usr/bin/python3").unwrap(),
                "ahap_script":home.join("adapter.py"),"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}});
            let profile = json!({"database":db,"gate":gate,"generation":"generation","owner":owner});
            fs::write(home.join("owner.json"), profile.to_string()).unwrap();
            fs::set_permissions(home.join("owner.json"), fs::Permissions::from_mode(0o600)).unwrap();
        }
        Self { name, root, process: None, url: String::new() }
    }

    fn path(&self, file: &str) -> PathBuf {
        self.root.path().join(file)
    }

    fn start(&mut self, sso: &str, neighbour: &str, extra: &[(&str, &str)]) {
        let mut process = Command::new(env!("CARGO_BIN_EXE_herder-http"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.path())
            .envs(extra.iter().copied())
            .env("AGENT_HERDER_SSO_CHECK_URL", format!("{sso}/check"))
            .env("AGENT_HERDER_MESHD_SOCKET", self.path("core.sock"))
            .env("AGENT_HERDER_MESHD_SERVICE_SOCKET", self.path("herder.sock"))
            .env("AGENT_HERDER_MESHD_ALLOWED_PEERS", neighbour)
            .args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
            .arg(self.path("owner.json"))
            .arg("--trusted-owner-profile")
            .arg(self.path("spare/owner.json"))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut logs = BufReader::new(process.stderr.take().unwrap()).lines().map(Result::unwrap);
        let address = logs
            .by_ref()
            .inspect(|line| eprintln!("{line}"))
            .find_map(|line| Some(line.strip_prefix("herder-http: listening on ")?.to_owned()))
            .expect("herder did not start");
        std::thread::spawn(move || logs.for_each(|line| eprintln!("{line}")));
        self.url = format!("http://{}", address.trim());
        self.process = Some(process);
    }

    fn stop(&mut self) {
        if let Some(mut process) = self.process.take() {
            let _ = process.kill();
            let _ = process.wait();
        }
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let request = reqwest::Client::new().get(format!("{}{path}", self.url)).header("Cookie", "owner=test");
        let response = request.send().await.unwrap();
        (response.status().as_u16(), response.json().await.unwrap_or(Value::Null))
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let response = reqwest::Client::new()
            .post(format!("{}{path}", self.url))
            .header("Cookie", "owner=test")
            .header("Origin", &self.url)
            .header("accept", "application/json, text/event-stream")
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.json().await.unwrap_or(Value::Null))
    }

    /// One MCP tool call; the reply's `result` holds `isError` and `structuredContent`.
    async fn call_tool(&self, name: &str, arguments: Value) -> (u16, Value) {
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let (status, reply) = self.post("/mcp", call).await;
        (status, reply["result"].clone())
    }

    /// Herder lists registered sessions, so the machine's own chat starts with one prompt.
    async fn create_session(&self) {
        let arguments = json!({"instance_ref":format!("chat-{}", self.name),"request_key":"first","prompt":"hello","on_complete":"none"});
        self.tool("session_create", arguments).await;
        self.chats_when(|page| hosts(page).contains(&self.name.to_owned())).await;
    }

    /// One MCP call of an agent connected to this machine.
    async fn tool(&self, name: &str, arguments: Value) -> Value {
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        let (status, reply) = self.post("/mcp", call).await;
        assert_eq!(status, 200, "{name} {reply}");
        assert_ne!(reply["result"]["isError"], true, "{name} {reply}");
        reply["result"]["structuredContent"].clone()
    }

    async fn chats_when(&self, ready: impl Fn(&Value) -> bool) -> Value {
        let started = Instant::now();
        loop {
            let (status, page) = self.get("/api/fleet/chats?scope=all").await;
            assert_eq!(status, 200, "{page}");
            if ready(&page) {
                return page;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{} shows {page}", self.name);
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

/// The machines of the listed chats.
fn hosts(page: &Value) -> Vec<String> {
    let mut hosts: Vec<_> = page["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["hostId"].as_str().map(str::to_owned))
        .collect();
    hosts.sort();
    hosts
}

async fn sso() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let accepted = || async { (axum::http::StatusCode::NO_CONTENT, [("X-GPTAdmin-User", "test-owner")]) };
    let app = axum::Router::new().route("/check", axum::routing::get(accepted));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// Two running machines joined by the stand-in meshd, each with one chat.
async fn linked_pair() -> (Machine, Machine) {
    linked_pair_with(|_| ()).await
}

async fn linked_pair_with(prepare: impl Fn(&Machine)) -> (Machine, Machine) {
    let (key_a, key_b) = ("a".repeat(64), "b".repeat(64));
    let (mut a, mut b) = (Machine::new("machine-a"), Machine::new("machine-b"));
    mesh::daemon(&a.path("core.sock"), key_a.clone(), vec![(key_b.clone(), b.path("herder.sock"))]);
    mesh::daemon(&b.path("core.sock"), key_b.clone(), vec![(key_a.clone(), a.path("herder.sock"))]);
    prepare(&b);
    let sso = sso().await;
    a.start(&sso, &key_b, &[]);
    b.start(&sso, &key_a, &[]);
    a.create_session().await;
    b.create_session().await;
    (a, b)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hosts_are_ready_and_sessions_from_both_local_instances_are_openable() {
    let (a, b) = linked_pair().await;
    for machine in [&a, &b] {
        let created = machine.tool("session_create", json!({"instance_ref":format!("spare-{}", machine.name),"request_key":"second","prompt":"hello second","on_complete":"none"})).await;
        assert!(!created.is_null());
    }
    let (status, hosts) = a.get("/api/fleet/hosts").await;
    assert_eq!(status, 200, "{hosts}");
    assert_eq!(hosts["hosts"].as_array().unwrap().len(), 2, "{hosts}");
    assert!(hosts["hosts"].as_array().unwrap().iter().all(|host| host["state"] == "ready"), "{hosts}");
    let (status, sessions) = a.get("/api/fleet/sessions?scope=all").await;
    assert_eq!(status, 200, "{sessions}");
    let (_, inventory) = a.get("/api/fleet/inventory?limit=100").await;
    let started = Instant::now();
    let sessions = loop {
        let (status, page) = a.get("/api/fleet/sessions?scope=all").await;
        assert_eq!(status, 200, "{page}");
        let has_both = [&a, &b].iter().all(|machine| {
            page["sessions"].as_array().unwrap().iter().any(|row| {
                row["address"]["hostId"] == machine.name
                    && row["address"]["nativeSessionId"] == format!("spare-{}-session", machine.name)
            })
        });
        if has_both {
            break page;
        }
        assert!(started.elapsed() < Duration::from_secs(12), "{page} {inventory}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    for machine in [&a, &b] {
        assert!(sessions["sessions"].as_array().unwrap().iter().any(|row| row["address"]["hostId"] == machine.name && row["address"]["nativeSessionId"] == format!("spare-{}-session", machine.name)), "{sessions} {inventory}");
        let url = format!("/api/fleet/session?hostId={}&harness=chatgpt&sessionId=spare-{}-session", machine.name, machine.name);
        let (status, details) = a.get(&url).await;
        assert_eq!(status, 200, "{details}");
        assert_eq!(details["details"]["session"]["hostId"], machine.name, "{details}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neighbours_show_read_and_write_each_others_chats() {
    let (a, mut b) = linked_pair().await;

    let both = ["machine-a", "machine-b"];
    for (here, there) in [(&a, &b), (&b, &a)] {
        let page = here.chats_when(|page| hosts(page) == both).await;
        let rows = page["sessions"].as_array().unwrap();
        let remote = rows.iter().find(|row| row["hostId"] == there.name).unwrap();
        assert_eq!(remote["remote"], true, "{remote}");
        assert_eq!(remote["harness"], "chatgpt");
        let own = rows.iter().find(|row| row["hostId"] == here.name).unwrap();
        assert_ne!(own["remote"], true, "{own}");

        let (_, directory) = here.get("/api/fleet/hosts").await;
        let listed: Vec<_> = directory["hosts"].as_array().unwrap().iter().map(|h| &h["hostId"]).collect();
        assert_eq!(listed, both, "{directory}");

        // The read outlasts one meshd call (3 s) and still arrives.
        fs::write(there.path("delay"), "4").unwrap();
        let target = format!("/api/fleet/control?hostId={0}&harness=chatgpt&sessionId={0}-session", there.name);
        let (status, details) = here.get(&format!("{target}&operation=details")).await;
        fs::remove_file(there.path("delay")).unwrap();
        assert_eq!(status, 200, "{details}");
        assert_eq!(details["messages"][0]["text"], "hello", "{details}");

        let input = format!("from-{}", here.name);
        let message = json!({"operation":"message","inputId":input,"message":format!("hi from {}", here.name),"mode":"queue"});
        let (status, sent) = here.post(&target, message).await;
        assert_eq!(status, 200, "{sent}");
        let answer = format!("Fixture reply to hi from {}", here.name);
        let started = Instant::now();
        loop {
            let (_, details) = here.get(&format!("{target}&operation=details")).await;
            if details["messages"].as_array().is_some_and(|m| m.iter().any(|m| m["text"] == answer)) {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{sent} {details}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    b.stop();
    for _ in 0..3 {
        let started = Instant::now();
        let (status, page) = a.get("/api/fleet/chats?scope=all").await;
        assert_eq!(status, 200);
        assert!(started.elapsed() < Duration::from_secs(3), "a dead neighbour must not slow the list");
        assert!(hosts(&page).contains(&"machine-a".to_owned()), "{page}");
    }
}

/// The values of one field of the listed rows, sorted.
fn listed(page: &Value, rows: &str, field: &str) -> Vec<String> {
    let mut found: Vec<_> = page[rows]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row.pointer(field)?.as_str().map(str::to_owned))
        .collect();
    found.sort();
    found
}

/// Live, half of the instances of server-100 needed more than 2 s to list their
/// chats, and the neighbour showed the machine without them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_instance_of_the_neighbour_still_shows_its_chats() {
    let (a, _b) = linked_pair_with(|b| fs::write(b.path("list-delay"), "3").unwrap()).await;
    a.chats_when(|page| hosts(page) == ["machine-a", "machine-b"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_reaches_the_chats_of_the_neighbour_through_mcp() {
    let (a, mut b) = linked_pair().await;
    a.chats_when(|page| hosts(page) == ["machine-a", "machine-b"]).await;

    let nodes = a.tool("discover_nodes", json!({})).await;
    assert_eq!(listed(&nodes, "nodes", "/node_ref"), ["machine-a", "machine-b"], "{nodes}");
    let instances = a.tool("discover_instances", json!({})).await;
    assert_eq!(listed(&instances, "instances", "/instance_ref"), ["chat-machine-a", "chat-machine-b", "spare-machine-a", "spare-machine-b"], "{instances}");

    let all = a.tool("session_list", json!({})).await;
    assert_eq!(listed(&all, "sessions", "/id"), ["machine-a-session", "machine-b-session"], "{all}");
    let own = a.tool("session_list", json!({"node_ref":"machine-a"})).await;
    assert_eq!(listed(&own, "sessions", "/id"), ["machine-a-session"], "{own}");
    let remote = a.tool("session_list", json!({"node_ref":"machine-b","limit":10})).await;
    assert_eq!(listed(&remote, "sessions", "/id"), ["machine-b-session"], "{remote}");
    assert_eq!(remote["sessions"][0]["instance_ref"], "chat-machine-b", "{remote}");
    let session = listed(&remote, "sessions", "/session_ref").remove(0);

    let delivery = json!({"session_ref":session,"message":"hi from an agent","mode":"queue","request_key":"agent-1"});
    a.tool("deliver_message", delivery).await;
    let started = Instant::now();
    loop {
        let read = a.tool("session_messages", json!({"session_ref":session})).await;
        if read.to_string().contains("Fixture reply to hi from an agent") {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "{read}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    b.stop();
    let started = Instant::now();
    loop {
        let page = a.tool("session_list", json!({})).await;
        assert!(listed(&page, "sessions", "/id").contains(&"machine-a-session".to_owned()), "{page}");
        if page["complete"] == false {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "a silent neighbour is not named: {page}");
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keyed_create_and_delivery_survive_a_slow_neighbour_once() {
    let (a, b) = linked_pair().await;
    fs::write(b.path("create-delay"), "4").unwrap();
    let created = a
        .tool(
            "session_create",
            json!({"instance_ref":"spare-machine-b","request_key":"slow-create","prompt":"slow hello","on_complete":"none"}),
        )
        .await;
    fs::remove_file(b.path("create-delay")).unwrap();
    // With a first message the answer has two parts: the chat itself and its delivery.
    assert_eq!(created["create"]["effect"], "confirmed", "{created}");
    assert_eq!(created["prompt"]["outcome"], "confirmed", "{created}");
    let session = created["create"]["session_ref"].as_str().unwrap_or_else(|| panic!("{created}"));

    fs::write(b.path("delay"), "4").unwrap();
    let sent = a
        .tool(
            "deliver_message",
            json!({"session_ref":session,"message":"slow delivery","mode":"queue","request_key":"slow-delivery"}),
        )
        .await;
    fs::remove_file(b.path("delay")).unwrap();
    assert_eq!(sent["outcome"], "confirmed", "{sent}");

    // Each machine has its first chat, and the slow call made exactly one more.
    a.chats_when(|page| hosts(page) == ["machine-a", "machine-b", "machine-b"]).await;
}

/// Live, the roster held machines without a herder: each listing names them,
/// and they must not make every listing incomplete for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_without_a_herder_is_named_and_leaves_the_listing_complete() {
    let (key_a, key_b) = ("a".repeat(64), "b".repeat(64));
    let mut a = Machine::new("machine-a");
    mesh::daemon(&a.path("core.sock"), key_a, vec![(key_b.clone(), a.path("nobody.sock"))]);
    a.start(&sso().await, &key_b, &[]);
    for (tool, rows) in [("discover_nodes", "nodes"), ("session_list", "sessions")] {
        let page = a.tool(tool, json!({})).await;
        assert_eq!(page["complete"], true, "{page}");
        let sources = page["sources"].as_array().unwrap();
        assert!(sources.iter().any(|source| source["peer"] == key_b && source["ok"] == false), "{page}");
        assert!(!listed(&page, rows, "/node_ref").contains(&"machine-b".to_owned()), "{page}");
    }
}

/// Machine B keeps its mail on machine A: the coordinator it joins is A's, B writes no
/// topic file, and with A down a post on B says so instead of writing locally.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_machine_with_a_mail_home_keeps_its_mail_there() {
    let (key_a, key_b) = ("a".repeat(64), "b".repeat(64));
    let (mut a, mut b) = (Machine::new("machine-a"), Machine::new("machine-b"));
    mesh::daemon(&a.path("core.sock"), key_a.clone(), vec![(key_b.clone(), b.path("herder.sock"))]);
    mesh::daemon(&b.path("core.sock"), key_b.clone(), vec![(key_a.clone(), a.path("herder.sock"))]);
    let sso = sso().await;
    a.start(&sso, &key_b, &[]);
    b.start(&sso, &key_a, &[("AGENT_HERDER_MAIL_HOME", key_a.as_str())]);
    let topic = ".local/state/agent-herder/channels/topics/ops.jsonl";

    let (status, joined) = b
        .call_tool("mailbox_join", json!({"topic":"ops","me":"coordinator-88","role":"coordinator"}))
        .await;
    assert_eq!(status, 200, "{joined}");
    assert_ne!(joined["isError"], true, "{joined}");
    assert_eq!(joined["structuredContent"]["role"]["holder"], "coordinator-88", "{joined}");
    assert!(a.path(topic).exists(), "the letter file lives on the mail home");
    assert!(!b.path(topic).exists(), "the mail home's file is not copied to B");

    let (_, read) = a.call_tool("mailbox_read", json!({"topic":"ops","help":true})).await;
    assert_eq!(read["structuredContent"]["roles"]["coordinator"]["holder"], "coordinator-88", "{read}");

    let (_, second) = a
        .call_tool("mailbox_join", json!({"topic":"ops","me":"coordinator-99","role":"coordinator"}))
        .await;
    assert_eq!(second["structuredContent"]["role"]["status"], "held", "{second}");
    assert_eq!(second["structuredContent"]["role"]["holder"], "coordinator-88", "{second}");

    let wrong = json!({"topic":"no such topic!","me":"coordinator-88","text":"x"});
    let (_, here) = a.call_tool("mailbox_post", wrong.clone()).await;
    let (_, there) = b.call_tool("mailbox_post", wrong).await;
    assert_eq!(there["isError"], true, "{there}");
    assert_eq!(there["structuredContent"], here["structuredContent"], "the mail home's own reason comes through");

    a.stop();
    let (_, sent) = b
        .call_tool("mailbox_post", json!({"topic":"ops","me":"coordinator-88","text":"ready","nonce":"p1"}))
        .await;
    assert_eq!(sent["isError"], true, "{sent}");
    assert_eq!(sent["structuredContent"]["code"], "mail_home_unreachable", "{sent}");
    assert_eq!(sent["structuredContent"]["effect"], "none", "{sent}");
    assert!(!b.path(topic).exists(), "a post that failed writes nothing on B");
}

/// The progress board of the web UI goes through the same door as the window in a chat.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_progress_board_reads_for_the_owner_and_passes_only_an_answer() {
    let mut machine = Machine::new("machine-a");
    machine.start(&sso().await, &"b".repeat(64), &[]);
    let question = json!({"text":"Удалить?","options":["Да","Нет"]});
    machine.tool("goal_set", json!({"topic":"t","me":"a","id":"i","text":"Goal: x","needsOwner":true,"question":question})).await;

    let (status, list) = machine.get("/api/progress?tool=goal_list&arguments=%7B%22brief%22:false%7D").await;
    assert_eq!((status, &list["structuredContent"]["tasks"][0]["question"]["text"]), (200, &json!("Удалить?")), "{list}");
    let (_, asked) = machine.call_tool("workflow_runs", json!({"state":"waiting"})).await;
    let (_, runs) = machine.get("/api/progress?tool=workflow_runs&arguments=%7B%22state%22:%22waiting%22%7D").await;
    assert_eq!(runs["structuredContent"], asked["structuredContent"]);
    assert_eq!(machine.get("/api/progress?tool=goal_set").await.0, 400);

    let (status, said) = machine.post("/api/progress", json!({"topic":"t","id":"i","choice":{"answer":"Нет","question":"Удалить?"}})).await;
    assert_eq!((status, &said["isError"]), (200, &json!(false)), "{said}");
    let (_, list) = machine.get("/api/progress?tool=goal_list&arguments=%7B%22brief%22:false%7D").await;
    assert_ne!(list["structuredContent"]["tasks"][0]["needsOwner"], true, "{list}");

    let unsigned = reqwest::Client::new().get(format!("{}/api/progress?tool=goal_list", machine.url)).send().await.unwrap();
    assert_eq!(unsigned.status(), 401);
}

/// «Сказать своё»: the owner's word reaches a branch of the plan and it needs a decision at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_owners_word_reaches_a_branch_and_makes_it_decide() {
    let mut machine = Machine::new("machine-a");
    machine.start(&sso().await, &"b".repeat(64), &[]);
    machine.tool("goal_set", json!({"topic":"t","me":"a","id":"g","text":"Goal: grow","level":"goal","lead":"a"})).await;
    machine.tool("goal_set", json!({"topic":"t","me":"a","id":"x","text":"Goal: try","parent":"g","size":"S"})).await;

    let (status, said) = machine.post("/api/progress", json!({"topic":"t","id":"g","say":"Скорость важнее всего"})).await;
    assert_eq!((status, &said["isError"]), (200, &json!(false)), "{said}");
    let (_, list) = machine.get("/api/progress?tool=goal_list&arguments=%7B%22topic%22:%22t%22%7D").await;
    let tasks = list["structuredContent"]["tasks"].as_array().cloned().unwrap_or_default();
    let branch = tasks.iter().find(|task| task["id"] == "g").cloned().unwrap_or_default();
    assert_eq!((&branch["need"], &branch["reason"]), (&json!("decide"), &json!("the owner said their word")), "{list}");
    assert_eq!(branch["ownerSaid"], "Скорость важнее всего", "{branch}");
    assert_eq!(branch["note"], "The owner's own words: Скорость важнее всего", "{branch}");

    // An agent cannot pass its words off as the owner's, nor say them to an ordinary item.
    let (_, forged) = machine.call_tool("goal_set", json!({"topic":"t","me":"a","id":"g","say":"мои слова"})).await;
    assert_eq!(forged["structuredContent"]["code"], "say_owner_only", "{forged}");
    let (_, leaf) = machine.post("/api/progress", json!({"topic":"t","id":"x","say":"слова"})).await;
    assert_eq!(leaf["structuredContent"]["code"], "say_branch_only", "{leaf}");
    assert_eq!(machine.post("/api/progress", json!({"topic":"t","id":"g"})).await.0, 400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn progress_item_settings_require_owner_and_drive_the_hand_out() {
    let mut machine = Machine::new("machine-a");
    let channel = machine.path("inspector-channels");
    fs::create_dir(&channel).unwrap();
    fs::write(channel.join("worker-models.json"), json!({
        "sizes":{"S":["Cheap","Wanted","Blocked","Other account"]},
        "places":{
            "Cheap":{"instance":"oc","model":"test/cheap"},
            "Wanted":{"instance":"oc","model":"test/wanted"},
            "Blocked":{"instance":"oc","model":"test/blocked"},
            "Other account":{"instance":"oc2","model":"second/other"}
        },
        "accountPlaces":{"test/banned":["oc2"]},
        "projects":{"sample":{"without":["Blocked"],"exceptAccounts":["test/banned"]}}
    }).to_string()).unwrap();
    let reset = chrono::Utc::now().timestamp() + 7 * 86400 / 2;
    let past_mark = json!({"weekLeft":20,"weekSize":1,"weekReset":reset,"itemPercent":4,
        "accounts":{"fixture":{}}});
    fs::write(channel.join("worker-limits.json"), json!({
        "plans":[], "limits":{"test/cheap":past_mark,"test/wanted":past_mark}
    }).to_string()).unwrap();
    machine.start(&sso().await, &"b".repeat(64), &[("AGENT_HERDER_CHANNEL_DIR", channel.to_str().unwrap())]);
    machine.tool("goal_set", json!({
        "topic":"sample","me":"filer","id":"item","text":"Work","size":"S","cwd":machine.root.path()
    })).await;

    let read = "/api/progress?tool=goal_list&arguments=%7B%22topic%22:%22sample%22,%22id%22:%22item%22,%22inspector%22:true%7D";
    let save = json!({"topic":"sample","id":"item","settings":{"model":"Wanted","urgent":true}});
    let (_, before) = machine.get(read).await;
    assert_eq!(before["structuredContent"]["inspector"]["models"], json!(["Cheap","Wanted"]), "{before}");
    assert_eq!(before["structuredContent"]["inspector"]["reason"], "time_mark", "{before}");
    let ordinary = machine.tool("goal_list", json!({"topic":"sample","start":1})).await;
    assert_eq!(ordinary["start"], json!([]), "{ordinary}");
    let unsigned = reqwest::Client::new().post(format!("{}/api/progress", machine.url)).json(&save).send().await.unwrap();
    assert_eq!(unsigned.status(), 401);
    let mut banned = save.clone();
    banned["settings"]["model"] = json!("Blocked");
    assert_eq!(machine.post("/api/progress", banned).await.1["isError"], true);
    let (_, rejected) = machine.call_tool("goal_set", json!({
        "topic":"sample","id":"item","me":"owner","settings":{"model":"Wanted","urgent":true}
    })).await;
    assert_ne!(rejected["isError"], false, "MCP must not impersonate the signed-in panel");

    let (_, saved) = machine.post("/api/progress", save).await;
    assert_eq!(saved["isError"], false, "{saved}");
    let (_, observed) = machine.get(read).await;
    let settings = &observed["structuredContent"]["inspector"];
    assert_eq!((settings["model"].clone(), settings["urgent"].clone()), (json!("Wanted"), json!(true)));
    let started = machine.tool("goal_list", json!({"topic":"sample","start":1})).await;
    assert_eq!(started["start"][0]["route"].as_array().unwrap().len(), 1, "{started}");
    assert_eq!(started["start"][0]["route"][0]["model"], "test/wanted");
}
