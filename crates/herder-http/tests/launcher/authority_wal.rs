use super::*;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    process::{Child, Stdio},
    time::Duration,
};

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start(root: &Path) -> (Server, String) {
    let path = root.join("owner.json");
    fs::write(&path, json!({
        "database":root.join("state.db"), "gate":root.join("gate"), "generation":"generation",
        "owner":{"kind":"chatgpt","principal":"test-owner","node":"http-node",
                 "instance":"fixture","code_home":root,"cwd":root,"executable":root.join("peer"),
                 "ahap_script":root.join("peer"),"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}}
    }).to_string()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let log_path = root.join("server.log");
    let log = fs::File::create(&log_path).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    command
        .args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
        .arg(path)
        .env("HOME", root)
        .env("XDG_STATE_HOME", root.join(".local/state"))
        .env("XDG_CONFIG_HOME", root.join(".config"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    let mut server = Server(command.spawn().unwrap());
    for _ in 0..400 {
        let logs = BufReader::new(fs::File::open(&log_path).unwrap());
        for line in logs.lines().map_while(Result::ok) {
            if let Some((_, address)) = line.split_once("listening on ") {
                return (server, format!("http://{address}/mcp"));
            }
        }
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "{:?}",
            fs::read_to_string(&log_path)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "HTTP listener never started: {:?}",
        fs::read_to_string(log_path)
    )
}

async fn tool(url: &str, name: &str, arguments: Value) -> Value {
    let protocol = "2026-07-28";
    let result: Value = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(25))
        .build()
        .unwrap()
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", protocol)
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", name)
        .json(
            &json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "_meta":{"io.modelcontextprotocol/protocolVersion":protocol,
                "io.modelcontextprotocol/clientCapabilities":{},
                "io.modelcontextprotocol/clientInfo":{"name":"http-fixture","version":"1"}},
            "name":name,"arguments":arguments}}),
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        result["error"].is_null() && result["result"]["isError"] != true,
        "{result}"
    );
    result["result"]["structuredContent"].clone()
}

async fn create(url: &str, key: &str) -> Value {
    tool(
        url,
        "session_create",
        json!({
            "instance_ref":"fixture","prompt":"first","request_key":key
        }),
    )
    .await["create"]["session_ref"]
        .clone()
}

#[tokio::test]
async fn writes_survive_restart_after_unlinking_the_live_authority_wal() {
    let root = isolated_root();
    let (server, url) = start(root.path()).await;
    let before = create(&url, "before-unlink").await;
    let wal = root.path().join("state.db-wal");
    fs::remove_file(wal).unwrap();
    let after = create(&url, "after-unlink").await;
    assert!(before.is_string() && after.is_string() && before != after);
    // Abrupt restart: do not let an orderly shutdown mask a lost WAL.
    drop(server);
    let (_server, _) = start(root.path()).await;
    // Inspect authority directly; native inventory could rediscover a session
    // and hide the loss of its original binding.
    let db_path = root.path().join("state.db");
    let db =
        Connection::open_with_flags(&db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    for expected in [before, after] {
        let present: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM session_bindings WHERE session_ref=?1)",
                [expected.as_str().unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        assert!(present, "lost {expected} after restart");
    }
    for key in ["before-unlink", "after-unlink"] {
        let present: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM intents WHERE request_key=?1)",
                [key],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            present,
            "lost the durable create intent {key} after restart"
        );
    }
    let Err(error) = Writer::open_file(&db_path) else {
        panic!("a second process opened live authority for writing");
    };
    assert!(
        error
            .to_string()
            .contains("another process owns the authority writer"),
        "{error}"
    );
    let recovered: Vec<_> = fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".herder-recovery-")
        })
        .collect();
    assert_eq!(recovered.len(), 1);
    let backup = Connection::open_with_flags(
        recovered[0].join("recovered.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let bindings: i64 = backup
        .query_row("SELECT count(*) FROM session_bindings", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(
        bindings >= 1,
        "incident snapshot lost the pre-unlink binding"
    );
}
