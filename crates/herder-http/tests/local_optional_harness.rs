//! Real cabinet regression: only the harness executable and page shell are fixtures.
use reqwest::{Client, Response};
use serde_json::{json, Value};
use std::{
    env, fs,
    net::TcpListener,
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
use tempfile::TempDir;

const WEB_SHELL: &str = "<!doctype html><title>Local cabinet fixture</title>";
const TOPIC: &str = "local-cabinet-smoke";
const WORKFLOW: &str = "local-cabinet-smoke";

// No real provider credentials, browser or daemon. The Codex fixture implements
// the read-only app-server handshake; other fixtures are packages without accounts.
const CODEX: &str = r#"#!/usr/bin/python3 -I
import json, os, sys
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    result = {'codexHome': os.environ['CODEX_HOME']} if request['method'] == 'initialize' else {'data': [], 'nextCursor': None}
    print(json.dumps({'id': request['id'], 'result': result}), flush=True)
"#;

#[derive(Clone, Copy, Debug)]
enum Harness {
    None,
    Installed(&'static str),
    Missing(&'static str),
}

struct Cabinet {
    child: Child,
    root: TempDir,
    client: Client,
    origin: String,
}

impl Cabinet {
    fn start(harness: Harness) -> Self {
        // The real authority rejects writable ancestors such as /tmp.
        let protected = PathBuf::from(env::var_os("HOME").expect("runner HOME"))
            .canonicalize()
            .unwrap();
        let root = tempfile::Builder::new()
            .prefix("herder-optional-")
            .tempdir_in(protected)
            .unwrap();
        let home = root.path().join("home");
        let install = root.path().join("install");
        let release = install.join("releases/fixture");
        let path = root.path().join("path");
        for dir in [
            &home,
            &release.join("bin"),
            &release.join("web-static"),
            &path,
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let bootstrap = env::var_os("HERDER_OWNER_BOOTSTRAP")
            .expect("CI builds ahap-owner-bootstrap before this integration test");
        symlink(
            PathBuf::from(bootstrap).canonicalize().unwrap(),
            release.join("bin/ahap-owner-bootstrap"),
        )
        .unwrap();
        symlink(
            env!("CARGO_BIN_EXE_herder-http"),
            release.join("bin/herder-http"),
        )
        .unwrap();
        symlink(&release, install.join("current")).unwrap();
        fs::write(release.join("web-static/index.html"), WEB_SHELL).unwrap();
        let node = env::split_paths(&env::var_os("PATH").unwrap())
            .map(|dir| dir.join("node"))
            .find(|bin| bin.is_file())
            .expect("Node for the workflow compiler");
        symlink(node.canonicalize().unwrap(), path.join("node")).unwrap();
        if let Harness::Installed(kind) = harness {
            let bin = path.join(kind);
            let stub = if kind == "codex" {
                CODEX
            } else {
                "#!/bin/sh\nexit 1\n"
            };
            fs::write(&bin, stub).unwrap();
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let probe = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = probe.local_addr().unwrap();
        let launcher = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/start-local.py");
        let log = fs::File::create(root.path().join("launcher.log")).unwrap();
        let mut command = Command::new("/usr/bin/python3");
        command
            .arg(launcher)
            .arg(&install)
            .env_clear()
            .env("HOME", home)
            .env("PATH", path)
            .env("AGENT_HERDER_LOCAL_PORT", address.port().to_string())
            .env(
                "AGENT_HERDER_TYPESCRIPT_MODULE",
                env::var_os("AGENT_HERDER_TYPESCRIPT_MODULE").unwrap(),
            )
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log);
        if let Harness::Installed(kind) | Harness::Missing(kind) = harness {
            command.env("AGENT_HERDER_HARNESS", kind);
        }
        drop(probe);
        let child = command.spawn().unwrap();
        Self {
            child,
            root,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(8))
                .build()
                .unwrap(),
            origin: format!("http://{address}"),
        }
    }

    async fn ready(&mut self, harness: Harness) {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(40) {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "{harness:?}: launcher exited"
            );
            let log = fs::read_to_string(self.root.path().join("launcher.log")).unwrap_or_default();
            if log.contains(&format!("Healthy local cabinet: {}/", self.origin)) {
                let health = self.get_json("/health").await;
                assert_eq!(health["ok"], true);
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{harness:?}: the real cabinet did not become healthy");
    }

    async fn get(&self, path: &str) -> Response {
        self.client
            .get(format!("{}{path}", self.origin))
            .send()
            .await
            .unwrap()
    }

    async fn get_json(&self, path: &str) -> Value {
        let response = self.get(path).await;
        let status = response.status();
        let body = response.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {body}");
        serde_json::from_str(&body).unwrap()
    }

    async fn tool(&self, name: &str, arguments: Value) -> Value {
        let reply: Value = self
            .client
            .post(format!("{}/mcp", self.origin))
            .header("Accept", "application/json, text/event-stream")
            .header("Mcp-Protocol-Version", "2025-11-25")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":name,"arguments":arguments}}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_ne!(reply["result"]["isError"], true, "{name}: {reply}");
        let content = &reply["result"]["structuredContent"];
        assert!(content.is_object(), "{name}: {reply}");
        content.clone()
    }
}

impl Drop for Cabinet {
    fn drop(&mut self) {
        if std::thread::panicking() {
            for path in ["launcher.log", "install/local/herder-http.log"] {
                eprintln!(
                    "{path}:\n{}",
                    fs::read_to_string(self.root.path().join(path)).unwrap_or_default()
                );
            }
        }
        if matches!(self.child.try_wait(), Ok(None)) {
            // The starter forwards TERM and waits for its own HTTP server.
            let _ = Command::new("/bin/kill")
                .args(["-TERM", &self.child.id().to_string()])
                .status();
            for _ in 0..50 {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

async fn exercise(harness: Harness, scheduled: bool) {
    let mut cabinet = Cabinet::start(harness);
    cabinet.ready(harness).await;

    let cases = cabinet.get_json("/api/adapters").await;
    let rows = cases["adapters"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{harness:?}: {cases}");
    match harness {
        Harness::Installed(kind) => {
            assert_eq!(rows[0]["id"], kind);
            assert_ne!(rows[0]["status"], "not_installed");
        }
        Harness::None | Harness::Missing(_) => {
            assert_eq!(rows[0]["status"], "not_installed", "{cases}");
            assert_eq!(rows[0]["ready"], false);
            let runtime = cabinet.get_json("/api/harness-runtime").await;
            assert_eq!(runtime["harnesses"][0]["availability"], "not_installed");
        }
    }

    for path in ["/", "/harnesses", "/workflows", "/questions"] {
        let response = cabinet.get(path).await;
        assert!(response.status().is_success(), "{harness:?} {path}");
        assert_eq!(response.text().await.unwrap(), WEB_SHELL);
    }

    let item = cabinet
        .tool(
            "goal_set",
            json!({
                "topic":TOPIC,"me":"tester","id":"smoke-item","state":"open",
                "title":"Проверка кабинета","text":"Local shared item","check":"Read it back"
            }),
        )
        .await;
    assert_eq!(item["task"]["id"], "smoke-item", "{item}");
    let goals = cabinet.tool("goal_list", json!({"topic":TOPIC})).await;
    assert!(
        goals["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|task| task["id"] == "smoke-item"),
        "{goals}"
    );

    cabinet
        .tool(
            "mailbox_post",
            json!({"topic":TOPIC,"me":"tester","text":"Local smoke letter","nonce":"smoke-letter"}),
        )
        .await;
    let mail = cabinet
        .tool("mailbox_read", json!({"topic":TOPIC,"me":"reader"}))
        .await;
    assert!(
        mail["posts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|post| post["text"] == "Local smoke letter"),
        "{mail}"
    );
    let share = cabinet.tool("mailbox_share", json!({"topic":TOPIC})).await;
    let link = reqwest::Url::parse(share["link"].as_str().unwrap()).unwrap();
    assert_eq!(link.origin().ascii_serialization(), cabinet.origin);
    assert!(cabinet
        .get(link.path())
        .await
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap()
        .contains(TOPIC));

    let source = if scheduled {
        "export const on = {cron: '* * * * *'}; async function main() { return 42; }"
    } else {
        "async function main() { return 42; }"
    };
    cabinet
        .tool(
            "workflow_save",
            json!({"name":WORKFLOW,"source":source,"keep_days":0}),
        )
        .await;
    // The browser uses REST, not MCP, to load the workflow definitions.
    let list = cabinet.get_json("/api/workflows").await;
    assert!(
        list["workflows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|workflow| workflow["name"] == WORKFLOW),
        "{list}"
    );
    if !scheduled {
        cabinet
            .tool("workflow_run", json!({"name":WORKFLOW,"args":{}}))
            .await;
    }
    let deadline = Instant::now() + Duration::from_secs(if scheduled { 75 } else { 15 });
    loop {
        let runs = cabinet
            .tool("workflow_runs", json!({"name":WORKFLOW}))
            .await;
        if let Some(run) = runs["runs"].as_array().and_then(|runs| runs.first()) {
            assert_ne!(run["state"], "failed", "{run}");
            if run["state"] == "completed" {
                assert_eq!(run["result"], 42);
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "the local workflow did not complete: {runs}"
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[tokio::test]
#[ignore = "requires the release bootstrap and workflow compiler; run by cabinet CI"]
async fn no_harness_starts_the_cabinet_and_runs_its_own_cron() {
    exercise(Harness::None, true).await;
}

#[tokio::test]
#[ignore = "requires the release bootstrap and workflow compiler; run by cabinet CI"]
async fn a_selected_but_absent_harness_is_not_installed() {
    exercise(Harness::Missing("opencode"), false).await;
}

#[tokio::test]
#[ignore = "requires the release bootstrap and workflow compiler; run by cabinet CI"]
async fn each_single_harness_leaves_the_core_available() {
    for kind in ["codex", "opencode", "claude", "zcode", "chatgpt", "zai"] {
        eprintln!("Clean cabinet with exactly one installed harness fixture: {kind}");
        exercise(Harness::Installed(kind), false).await;
    }
}
