//! Exercise Settings through the protected HTTP launcher in a disposable owner home.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Child, Command, Stdio},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn owner_home() -> tempfile::TempDir {
    let root = tempfile::Builder::new()
        .prefix("herder-http-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let db = root.path().join("state.db");
    drop(Writer::create_file(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    for (version, sql) in [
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
            FunctionFlags::SQLITE_UTF8,
            move |_| Ok(version),
        )
        .unwrap();
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    let gate = root.path().join("gate");
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&gate)
        .unwrap();
    let meta = file.metadata().unwrap();
    let pin = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer
        .initialize_fresh_stop_authority(&pin, "generation", "fixture")
        .unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    drop(pin);
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::copy(fixtures.join("adapter.py"), root.path().join("adapter.py")).unwrap();
    let profile = root.path().join("owner.json");
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    let cfg = json!({"database": db,"gate": gate,"generation":"generation","owner":{"kind":"chatgpt","principal":"test-owner","node":"http-node","instance":"fixture","code_home":root.path(),"cwd":root.path(),"executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":root.path().join("adapter.py"),"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}}});
    fs::write(&profile, cfg.to_string()).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    root
}

#[tokio::test]
async fn mounted_owner_settings() {
    use serde_json::json;

    let root = owner_home();
    let (server, addr) = start(root.path());
    let response = reqwest::get(format!("http://{addr}/api/settings/background-indexing"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<serde_json::Value>().await.unwrap(),
        json!({"enabled":true})
    );
    let client = reqwest::Client::new();
    let origin = format!("http://{addr}");
    let endpoint = format!("{origin}/api/settings/background-indexing");
    assert_eq!(
        client
            .put(&endpoint)
            .json(&json!({"enabled":false}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for enabled in [false, true] {
        let response = client
            .put(&endpoint)
            .header("Origin", &origin)
            .json(&json!({"enabled":enabled}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let data = fs::read(
            root.path()
                .join(".local/state/agent-herder/indexing-settings.json"),
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&data).unwrap()["enabled"],
            enabled
        );
    }

    let endpoint = format!("{origin}/api/settings/worker-models");
    let wanted = json!({"sizes":{"S":["Dot"]},"off":["Dot"],"parallel":3,
        "projects":{"x":{"without":["GPT"]},"plan":{"handOut":true,"parallel":2}},
        "places":{"Dot":{"instance":"oc","model":"unknown/dot"},"Luna":{"instance":"oc","model":"opencodex/gpt-6-luna"}},
        "notes":{"Advice":"  only by hand  ","Blank":" "}});
    let put = || client.put(&endpoint).json(&wanted);
    assert_eq!(put().send().await.unwrap().status(), 403);
    let response = put().header("Origin", &origin).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let read = client.get(&endpoint).send().await.unwrap().json::<serde_json::Value>().await.unwrap();
    assert_eq!(read["models"]["sizes"]["S"], json!(["Dot"]));
    assert_eq!(read["models"]["off"], json!(["Dot"]));
    assert_eq!(read["models"]["parallel"], 3);
    assert!(read["models"]["projects"]["plan"].get("handOut").is_none());
    assert_eq!(read["knownProjects"]["plan"]["openSized"], 0);
    assert_eq!(read["models"]["projects"]["x"]["without"], json!(["GPT"]));
    assert_eq!(read["models"]["notes"], json!({"Advice":"only by hand"}));
    assert!(root.path().join(".local/state/agent-herder/channels/worker-models.json").is_file());

    let cached = root.path().join(".local/state/agent-herder/channels/worker-limits.json");
    std::fs::write(&cached, json!({"checkedAt":"fixture","quotaWeeks":[],"limits":{"opencodex/astra":{
        "remainingPercent":82,"window":"weekly","itemPercent":0.17}}}).to_string()).unwrap();
    // Rows of the Arena agent rating as the price file on disk has them.
    std::fs::write(root.path().join(".local/state/agent-herder/channels/worker-prices.json"), json!({"models":{
        "openai/gpt-6-luna":{"arena_agent":{"rank":48,"of":81,"score":-0.007,"effort":"Max","variants":[
            {"effort":"Max","rank":48,"score":-0.007},{"effort":"Medium","rank":61,"score":-0.05},{"effort":"Low","rank":66,"score":-0.06}]}}}})
        .to_string()).unwrap();
    let limits = format!("{endpoint}/limits");
    let response = client.get(&limits).send().await.unwrap();
    assert_eq!(response.status(), 200);
    let snapshot = response.json::<serde_json::Value>().await.unwrap();
    assert_eq!(snapshot["limits"], json!({}));
    assert_eq!(snapshot["strength"], json!({"Luna":{"rank":66,"of":81,"coding":0,"effort":"low","ours":null}}));
    assert!(snapshot["checkedAt"].is_string());
    assert_eq!(client.get(&limits).send().await.unwrap().json::<serde_json::Value>().await.unwrap(), snapshot);

    let topics = root.path().join(".local/state/agent-herder/channels/topics");
    std::fs::create_dir_all(&topics).unwrap();
    // Lesson definitions now live in the shared Markdown memory. Keep a
    // different legacy value in the journal to prove it is not the source.
    let memory = root.path().join("memory/common");
    std::fs::create_dir_all(&memory).unwrap();
    std::fs::write(memory.join("network.md"),
        "---\nname: network\nkind: lesson\nsource: five builds\n---\n\nlook first\n").unwrap();
    std::fs::write(topics.join("lessons.jsonl"), concat!(
        r#"{"type":"memory","from":"a","id":"network","kind":"lesson","text":"stale legacy lesson","source":"legacy journal"}"#, "\n",
        r#"{"type":"task","id":"i","from":"a","text":"t","state":"done","trial":{"with":["lessons/network"],"again":1,"workedMs":120000,"finished":true}}"#, "\n",
    )).unwrap();
    let lessons = client.get(format!("{endpoint}/lessons")).send().await.unwrap().json::<serde_json::Value>().await.unwrap();
    assert_eq!(lessons["lessons"], json!([{"key":"lessons/network","text":"look first","source":"five builds","verdict":"early",
        "with":{"items":1,"trouble":1,"minutes":2},"without":{"items":0,"trouble":0,"minutes":0}}]));

    let mut grouped = wanted.clone();
    grouped["sizes"]["S"] = json!([["Dot", "Astra"]]);
    grouped["places"]["Astra"] = json!({"instance":"oc","model":"opencodex/astra"});
    let saved = client.put(&endpoint).header("Origin", &origin).json(&grouped).send().await.unwrap();
    assert_eq!(saved.json::<serde_json::Value>().await.unwrap()["models"]["sizes"]["S"], grouped["sizes"]["S"]);
    let result = client.get(&limits).send().await.unwrap().json::<serde_json::Value>().await.unwrap();
    assert_eq!(result["limits"]["Astra"]["itemPercent"], 0.17);

    let endpoint = format!("{origin}/api/settings");
    let view = client
        .get(&endpoint)
        .send()
        .await
        .unwrap()
        .json::<serde_json::Value>()
        .await
        .unwrap();
    let etag = view["etag"].as_str().expect("initial revision");
    let patch = json!({"environment":{"NOTIFY_CENTER_PROJECT":"fixture-project","NOTIFY_CENTER_TOKEN":"redaction-test-marker"}});
    let response = client
        .put(&endpoint)
        .header("Origin", &origin)
        .header("If-Match", etag)
        .json(&patch)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(
        !body.contains("redaction-test-marker"),
        "settings mutation returned a secret"
    );
    let applied: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        applied["environment"]["values"]["NOTIFY_CENTER_PROJECT"]["value"],
        "fixture-project"
    );
    assert_eq!(
        client
            .put(&endpoint)
            .header("Origin", &origin)
            .header("If-Match", etag)
            .json(&patch)
            .send()
            .await
            .unwrap()
            .status(),
        412
    );
    let audit = client
        .get(format!("{endpoint}/audit"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !audit.contains("redaction-test-marker"),
        "audit exposed a secret"
    );
    let result: serde_json::Value = serde_json::from_str(&audit).unwrap();
    assert!(
        result["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["key"] == "NOTIFY_CENTER_TOKEN")
    );
    drop(server);
    let (_server, addr) = start(root.path());
    let origin = format!("http://{addr}");
    let endpoint = format!("{origin}/api/settings");
    let rollback = client
        .post(format!("{endpoint}/rollback"))
        .header("Origin", &origin)
        .json(&json!({"entity":"herder.env","key":"NOTIFY_CENTER_PROJECT"}))
        .send()
        .await
        .unwrap();
    assert_eq!(rollback.status(), 200);
    let view = rollback.json::<serde_json::Value>().await.unwrap();
    assert_eq!(
        view["environment"]["values"]["NOTIFY_CENTER_PROJECT"]["present"],
        false
    );
}

#[tokio::test]
async fn hook_switch_persists() {
    use serde_json::{json, Value};

    let root = owner_home();
    let home = root.path();
    let dir = herder::application::harness_hook::settings::directory(home);
    fs::create_dir_all(&dir).unwrap();
    let part = |id| {
        json!({"id":id,"title":"Test","description":"Runs at chat start.",
        "events":["SessionStart"],"timeoutMs":800,"command":["/bin/echo","{}"]})
    };
    fs::write(
        dir.join("settings.json"),
        json!({"external":[part("test-a"),part("test-b")]}).to_string(),
    )
    .unwrap();
    let (server, addr) = start(home);
    let origin = format!("http://{addr}");
    let client = reqwest::Client::new();
    let event = || {
        use std::io::Write;
        let mut child = Command::new(env!("CARGO_BIN_EXE_herder-http"))
            .arg("--hook")
            .env_clear()
            .env("HOME", home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                br#"{"hook_event_name":"SessionStart","transcript_path":"/tmp/projects/test"}"#,
            )
            .unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
    };
    let read = |origin: &str| {
        let request = client.get(format!("{origin}/api/hooks/parts"));
        async move {
            request
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        }
    };
    fn part_view(panel: &Value, id: &str) -> Value {
        panel["parts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap()
            .clone()
    }

    event();
    let first = read(&origin).await;
    for id in [
        "hidden-keys",
        "turn-end",
        "account-rule",
        "loop-guard",
        "memory-brief",
    ] {
        let view = part_view(&first, id);
        for field in ["title", "description"] {
            assert!(view[field].as_str().is_some_and(|s| !s.trim().is_empty()));
        }
    }
    assert_eq!(first["parts"].as_array().unwrap().len(), 7);
    assert_eq!(part_view(&first, "test-a")["enabled"], true);
    assert!(part_view(&first, "test-a")["lastRun"]["at"].is_string());
    assert!(part_view(&first, "test-b")["lastRun"]["at"].is_string());

    let reply: Value = client
        .post(format!("{origin}/api/hooks/parts/test-a"))
        .header("Origin", &origin)
        .json(&json!({"source":"owner","enabled":false}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply, json!({"ok":true,"id":"test-a","enabled":false}));
    for id in ["test-a", "test-b"] {
        fs::remove_file(dir.join("last").join(id)).unwrap();
    }
    event();
    let next = read(&origin).await;
    assert!(part_view(&next, "test-a")["lastRun"].is_null());
    assert_eq!(part_view(&next, "test-b")["enabled"], true);
    assert!(part_view(&next, "test-b")["lastRun"]["at"].is_string());

    drop(server);
    let (_restarted, addr) = start(home);
    assert_eq!(
        part_view(&read(&format!("http://{addr}")).await, "test-a")["enabled"],
        false
    );
}

fn start(home: &Path) -> (Server, String) {
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_herder-http"))
            .args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
            .arg(home.join("owner.json"))
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", home)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(server.0.stderr.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line
        .trim()
        .strip_prefix("herder-http: listening on ")
        .expect("fixture startup");
    (server, addr.to_owned())
}
