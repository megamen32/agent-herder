use super::{Fixture, codex_fixture_profile};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

struct Client {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    id: u32,
    transcript: Option<File>,
}

impl Client {
    fn open(f: &Fixture, transcript: Option<File>) -> Self {
        let mut child = Command::new("timeout")
            .args(["--kill-after=2", "45"])
            .arg(std::env::var_os("HERDER_COMPAT_BINARY").expect("build herder-compat first"))
            .arg("--trusted-owner-profile")
            .arg(&f.profile)
            .env_clear()
            .env("HOME", &f.root)
            .env("PATH", "/usr/bin:/bin")
            .env("HERDER_NATIVE_COMMAND", env!("CARGO_BIN_EXE_herder_native_stdio"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut client = Self {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            transcript,
            id: 0,
        };
        let info = client.request("initialize", json!({
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"connector-contract","version":"1"}
        }));
        assert_eq!(info["protocolVersion"], "2025-06-18");
        assert!(info["capabilities"]["tools"].is_object());
        client.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        client
    }

    fn send(&mut self, msg: &Value) {
        if let Some(log) = &mut self.transcript {
            writeln!(log, "> {msg}").unwrap();
        }
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{msg}").unwrap();
        input.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(&json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}));
        let mut line = String::new();
        assert!(self.output.read_line(&mut line).unwrap() > 0, "{method}: unexpected EOF");
        if let Some(log) = &mut self.transcript {
            write!(log, "< {line}").unwrap();
        }
        let msg: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(msg["id"], self.id, "{msg}");
        assert!(msg.get("error").is_none(), "{msg}");
        msg["result"].clone()
    }

    fn call(&mut self, name: &str, args: Value, error: bool) -> Value {
        let result = self.request("tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(result["isError"].as_bool().unwrap_or(false), error, "{result}");
        assert!(result["content"].is_array() && result["structuredContent"].is_object(), "{result}");
        result["structuredContent"].clone()
    }

    fn create(&mut self, instance: &str, key: &str) -> String {
        let accepted = self.call("create", json!({"action":"create","instance_ref":instance,
            "prompt":"unique test prompt","request_key":key}), false);
        assert_eq!(accepted["native_task"], true);
        assert_eq!(accepted["status"], "working");
        let task_ref = accepted["task_ref"].as_str().unwrap();
        let task = self.call("compat_task", json!({"action":"get","task_ref":task_ref}), false);
        assert_eq!(task["taskId"], task_ref);
        assert_eq!(task["status"], "completed", "{task}");
        let done = &task["result"];
        assert_eq!(done["isError"], false, "{done}");
        assert_eq!(done["structuredContent"]["prompt"]["outcome"], "confirmed");
        done["structuredContent"]["create"]["session_ref"].as_str().unwrap().into()
    }

    fn messages(&mut self, session: &str, error: bool) -> Value {
        self.call("session", json!({"action":"messages","session_ref":session}), error)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // EOF lets the edge shut down its native child before timeout exits.
        drop(self.input.take());
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "requires separately built HERDER_COMPAT_BINARY"]
fn claude_stdio_connector_contract() {
    let a = Fixture::new();
    let mut profile = codex_fixture_profile(&a);
    profile["owner"]["codex_metadata_inventory"] = json!(true);
    fs::write(&a.profile, profile.to_string()).unwrap();
    Connection::open(a.root.join("state_5.sqlite")).unwrap().execute_batch(
        "CREATE TABLE threads(id TEXT PRIMARY KEY, archived INTEGER, cwd TEXT, updated_at INTEGER);
         INSERT INTO threads VALUES ('inventory-only',0,'/fixture',10);").unwrap();
    let log = std::env::var_os("HERDER_CONNECTOR_TRANSCRIPT").map(|p| File::create(p).unwrap());
    let mut client = Client::open(&a, log);
    let listing = client.request("tools/list", json!({}));
    let tools = listing["tools"].as_array().unwrap();
    let expected = ["discover","sessions","session","create","deliver","resume","stop","search",
        "export","automation","resource","configure","permission","human_request","compat_task"];
    let mut names = BTreeSet::new();
    for tool in tools {
        assert!(names.insert(tool["name"].as_str().unwrap()));
        assert_eq!(tool["inputSchema"]["type"], "object");
        jsonschema::validator_for(&tool["inputSchema"]).unwrap();
    }
    assert_eq!(names, expected.into_iter().collect());
    let nodes = client.call("discover", json!({"action":"nodes"}), false);
    assert_eq!(nodes["nodes"][0]["node_ref"], "local");
    let inventory = client.call("sessions", json!({"action":"inventory","node_ref":"local","instance_ref":"codex-test"}), false);
    assert_eq!(inventory["sessions"][0]["native_session_id"], "inventory-only");
    assert!(inventory["sessions"][0].get("session_ref").is_none());
    let db = Connection::open(&a.db).unwrap();
    let counts = || db.query_row("SELECT (SELECT count(*) FROM tasks),(SELECT count(*) FROM intents),(SELECT count(*) FROM session_bindings)", [], |r| Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?))).unwrap();
    let before = counts();
    let denied = client.call("deliver", json!({"action":"session","mode":"queue","session_ref":"missing",
        "message":"never send","request_key":"missing"}), true);
    assert_eq!(denied, json!({"code":"session_grant_required","effect":"none"}));
    assert_eq!(counts(), before);
    assert!(!a.root.join("sent").exists());
    let own = client.create("codex-test", "a-create");
    let list = client.call("sessions", json!({"action":"list"}), false);
    assert_eq!(list["sessions"][0]["session_ref"], own);
    assert_eq!(client.messages(&own, false)["page"]["messages"][0]["text"], "unique test prompt");
    drop(client);

    // Two real principals in the same authority database. B must positively read
    // the exact binding that A will subsequently try, ruling out an absent target.
    let mut b = Fixture::new();
    b.profile = a.root.join("profile-b.json");
    fs::copy(&a.profile, &b.profile).unwrap();
    let mut profile = codex_fixture_profile(&b);
    profile["database"] = json!(a.db);
    profile["gate"] = json!(a.gate);
    profile["owner"]["principal"] = json!("other-owner");
    profile["owner"]["instance"] = json!("codex-b");
    fs::write(&b.profile, profile.to_string()).unwrap();
    let mut other = Client::open(&b, None);
    let foreign = other.create("codex-b", "b-create");
    assert_ne!(own, foreign);
    assert_eq!(other.messages(&foreign, false)["page"]["messages"][0]["text"], "unique test prompt");
    drop(other);
    let mut client = Client::open(&a, None);
    assert_eq!(client.messages(&own, false)["page"]["messages"][0]["text"], "unique test prompt");
    let denied = client.messages(&foreign, true);
    assert_eq!(denied["code"], "unauthorized");
    assert_eq!(denied["effect"], "none");
}
