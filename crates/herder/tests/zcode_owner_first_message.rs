//! The whole send path with nothing simplified in between: the real owner process
//! (`herder_native_stdio`), the real ZCode runner it spawns and a fake native server. It holds
//! the request shape the owner really sends, which tests of the runner alone cannot.
#![cfg(target_os = "linux")]

#[path = "support/owner_state.rs"]
mod owner_state;
#[path = "support/zcode_fake.rs"]
mod zcode_fake;

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};
use zcode_fake::*;

struct Owner {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

/// Without the tasks extension the reply to a call is its result. With it a mutation answers at
/// once with a task that lasts until the native turn ends; the fake never ends one.
fn meta(tasks: bool) -> Value {
    let extensions = if tasks { json!({"io.modelcontextprotocol/tasks":{}}) } else { json!({}) };
    json!({
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{"extensions":extensions},
        "io.modelcontextprotocol/clientInfo":{"name":"zcode-owner-test","version":"1"}
    })
}

impl Owner {
    fn start(profile: &Path, stops: &Path) -> Owner {
        let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--trusted-owner-profile")
            .arg(profile)
            .env("AGENT_HERDER_HUMAN_STOP_STORE", stops)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Owner {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }

    fn tool(&mut self, tasks: bool, name: &str, arguments: Value) -> Value {
        self.call("tools/call", json!({"_meta":meta(tasks),"name":name,"arguments":arguments}))
    }

    /// The result of a task, once it has one.
    fn finished(&mut self, id: &Value) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let task = self.call("tasks/get", json!({"_meta":meta(true),"taskId":id}));
            if task["status"] == "completed" || Instant::now() > deadline {
                return task;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let call = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{call}").unwrap();
        input.flush().unwrap();
        let mut line = String::new();
        assert!(self.output.read_line(&mut line).unwrap() > 0, "owner exited, see its stderr");
        serde_json::from_str::<Value>(&line).unwrap()["result"].clone()
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.input.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The profile of an installed Rust ZCode instance. The runner is copied into the private root,
/// because the owner refuses an executable under a shared directory.
fn profile(fixture: &Fixture, cwd: &Path) -> PathBuf {
    let root = fixture.home.parent().unwrap();
    let runner = root.join("herder_zcode_ahap");
    let copied = Command::new("cp").arg(env!("CARGO_BIN_EXE_herder_zcode_ahap")).arg(&runner).status().unwrap();
    assert!(copied.success());
    fs::set_permissions(&runner, fs::Permissions::from_mode(0o700)).unwrap();
    let (db, gate, path) = (root.join("state.db"), root.join("gate"), root.join("profile.json"));
    owner_state::create(&db, &gate);
    let profile = json!({"database": db, "gate": gate, "generation": owner_state::GENERATION, "owner": {
        "kind": "zcode", "principal": "owner", "node": "node", "instance": "zcode-fixture",
        "executable": runner, "code_home": fixture.home, "cwd": cwd,
        "ahap_env": {"AHAP_ZCODE_TRANSPORT": "official-server", "AHAP_ZCODE_CWD": cwd}}});
    fs::write(&path, profile.to_string()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

fn private_fixture() -> Fixture {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let dir = tempfile::Builder::new().prefix("herder-zcode-owner-").tempdir_in(home).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    Fixture::in_dir(dir)
}

/// ZCode 4.1.2 took 1.5 to 4.4 seconds to turn an accepted input into a message.
const STORED_AFTER: Duration = Duration::from_secs(3);

fn index_completed_task(fixture: &Fixture) {
    index_task(&fixture.home, FREE, &fixture.cwd);
    rusqlite::Connection::open(fixture.home.join(".zcode/v2/tasks-index.sqlite")).unwrap()
        .execute_batch("ALTER TABLE tasks ADD workspace_identity;
            ALTER TABLE tasks ADD cli_deleted DEFAULT 0;
            ALTER TABLE tasks ADD cli_title;
            ALTER TABLE tasks ADD cli_updated_at;
            ALTER TABLE tasks ADD cli_last_outcome;
            UPDATE tasks SET task_status='completed';").unwrap();
}

#[test]
fn running_app_session_overrides_completed_index_and_accepts_one_queue_input() {
    let fixture = private_fixture();
    let cwd = &fixture.cwd;
    let fake = Fake::spawn(&fixture.server_root(), Scenario {
        running: true, refuse_read_any_at: Some(2), ..Scenario::default()
    });
    register_projects(&fixture.server_root(), &[("p-work", cwd.to_str().unwrap())]);
    index_completed_task(&fixture);
    let mut owner = Owner::start(&profile(&fixture, cwd), &fixture.stops);
    let registered = owner.tool(false, "session_register", json!({
        "instance_ref":"zcode-fixture", "native_session_id":FREE, "request_key":"register-app"
    }));
    let session = &registered["structuredContent"]["session_ref"];
    assert!(session.is_string(), "{registered}");
    let status = owner.tool(false, "session_status", json!({"session_ref":session}));
    assert_eq!(status["structuredContent"]["status"], "running", "{status}");
    let unavailable = owner.tool(false, "session_status", json!({"session_ref":session}));
    assert_eq!(unavailable["structuredContent"]["status"], "unknown", "{unavailable}");
    assert_eq!(fake.subscribes(), 0);
    let input = json!({"session_ref":session,"message":"follow up","mode":"queue","request_key":"app-input"});
    let sent = owner.tool(true, "deliver_message", input.clone());
    assert!(sent["taskId"].is_string(), "{sent}");
    let replay = owner.tool(true, "deliver_message", input);
    assert_eq!(replay["taskId"], sent["taskId"], "{replay}");
    let task = owner.finished(&sent["taskId"]);
    drop(owner);
    assert_eq!(task["status"], "completed", "{task}");
    assert_eq!(fake.creates(), 0);
    assert_eq!(fake.sends(), 1, "{task}");
    assert_eq!(fake.sent()[0]["payload"]["text"], "follow up");
    assert_eq!(fake.sent()[0]["payload"]["requestedDelivery"], "queue");
}

#[test]
fn running_app_session_overrides_completed_index_and_accepts_one_queue_input_while_approval_pending() {
    let fixture = private_fixture();
    let cwd = &fixture.cwd;
    let fake = Fake::spawn(&fixture.server_root(), Scenario {
        running: true, pending_approval: true, ..Scenario::default()
    });
    register_projects(&fixture.server_root(), &[("p-work", cwd.to_str().unwrap())]);
    index_completed_task(&fixture);
    let mut owner = Owner::start(&profile(&fixture, cwd), &fixture.stops);
    let registered = owner.tool(false, "session_register", json!({
        "instance_ref":"zcode-fixture", "native_session_id":FREE, "request_key":"register-approval"
    }));
    let session = &registered["structuredContent"]["session_ref"];
    assert!(session.is_string(), "{registered}");
    let status = owner.tool(false, "session_status", json!({"session_ref":session}));
    drop(owner);
    assert_eq!(status["structuredContent"]["status"], "needs_input", "{status}");
    assert_eq!(status["structuredContent"]["source"], "zcode_live_session", "{status}");
    assert_eq!(fake.reads(), 1);
    assert_eq!(fake.subscribes(), 0);
}

#[test]
fn running_app_session_overrides_completed_index_and_accepts_one_queue_input_while_runtime_unloaded() {
    let fixture = private_fixture();
    let cwd = fixture.cwd.clone();
    let fake = Fake::spawn(&fixture.server_root(), Scenario { cold: true, ..Scenario::default() });
    register_projects(&fixture.server_root(), &[("p-work", cwd.to_str().unwrap())]);
    index_completed_task(&fixture);
    let mut owner = Owner::start(&profile(&fixture, &cwd), &fixture.stops);
    let registered = owner.tool(false, "session_register", json!({
        "instance_ref":"zcode-fixture", "native_session_id":FREE, "request_key":"register-cold"
    }));
    let session = &registered["structuredContent"]["session_ref"];
    assert!(session.is_string(), "{registered}");
    let status = owner.tool(false, "session_status", json!({"session_ref":session}));
    drop(owner);
    assert_eq!(status["structuredContent"]["status"], "completed", "{status}");
    assert_eq!(status["structuredContent"]["source"], "zcode_tasks_index_sqlite", "{status}");
    assert_eq!(fake.reads(), 1);
}

/// The first turn fails (as with a refused provider key), which must not close the session.
#[test]
fn the_first_prompt_and_a_queued_message_reach_the_native_server_once() {
    let fixture = private_fixture();
    let cwd = fixture.cwd.clone();
    let fake = Fake::spawn(
        &fixture.server_root(),
        Scenario { store_inputs_after: Some(STORED_AFTER), failed_turns: true, ..Scenario::default() },
    );
    // The project root is registered with a trailing slash, and the task index repeats it.
    let root = cwd.join("");
    register_projects(&fixture.server_root(), &[("p-work", root.to_str().unwrap())]);
    index_task(&fixture.home, NEW_SESSION, &root);
    let mut owner = Owner::start(&profile(&fixture, &cwd), &fixture.stops);

    let create = owner.tool(
        false,
        "session_create",
        json!({"instance_ref":"zcode-fixture","prompt":"first","request_key":"create"}),
    );
    let create = &create["structuredContent"];
    assert_eq!(create["create"]["effect"], "confirmed", "{create}");
    // The message is in the native store by now, and the owner names it.
    let prompt = &create["prompt"];
    assert_eq!(prompt["outcome"], "confirmed", "{create}");
    assert!(prompt["native_receipt_id"].as_str().unwrap().contains("m-agent-herder:auto:create-prompt"), "{create}");

    let second = json!({"session_ref":create["create"]["session_ref"],"message":"second",
        "mode":"queue","request_key":"second"});
    let sent = owner.tool(true, "deliver_message", second.clone());
    assert_eq!(sent["status"], "working", "{sent}");
    let repeated = owner.tool(true, "deliver_message", second);
    assert_eq!(repeated["taskId"], sent["taskId"], "{repeated}");

    let texts = || -> Vec<Value> { fake.sent().iter().map(|e| e["payload"]["text"].clone()).collect() };
    let deadline = Instant::now() + Duration::from_secs(10);
    while texts().len() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    // Closing the owner ends every send in flight, so a duplicate could not come later.
    drop(owner);
    assert_eq!(texts(), ["first", "second"]);
}

/// A model ZCode does not have never refuses the create: the session starts on the default one,
/// and every form of the answer says so.
#[test]
fn an_unknown_model_starts_on_the_default_with_a_warning_in_every_answer() {
    let fixture = private_fixture();
    let cwd = fixture.cwd.clone();
    let fake = Fake::spawn(
        &fixture.server_root(),
        Scenario { store_inputs_after: Some(Duration::from_millis(100)), ..Scenario::default() },
    );
    register_projects(&fixture.server_root(), &[("p-work", cwd.to_str().unwrap())]);
    index_task(&fixture.home, NEW_SESSION, &cwd);
    let mut owner = Owner::start(&profile(&fixture, &cwd), &fixture.stops);
    let ask = json!({"instance_ref":"zcode-fixture","prompt":"first","request_key":"unknown","model":"prov/other$high"});
    let task = owner.tool(true, "session_create", ask.clone());
    let task = owner.finished(&task["taskId"]);
    let plain = owner.tool(false, "session_create", ask);
    drop(owner);
    assert_eq!(fake.creates(), 1, "{plain}");
    assert_eq!(fake.created()[0].get("model"), None, "{plain}");
    for result in [&task["result"], &plain] {
        assert_eq!(result["structuredContent"]["warnings"][0]["code"], "unsupported_model", "{result}");
        assert_eq!(result["structuredContent"]["warnings"][0]["model"], "prov/other$high", "{result}");
        assert!(result["content"][0]["text"].as_str().unwrap().contains("unsupported_model"), "{result}");
    }
}

/// ZCode names a model `provider/model$level`. The owner must hand it to the runner as it is.
#[test]
fn a_create_through_the_owner_reaches_the_native_server_with_the_model_it_asks_for() {
    let fixture = private_fixture();
    let cwd = fixture.cwd.clone();
    let fake = Fake::spawn(
        &fixture.server_root(),
        Scenario { store_inputs_after: Some(Duration::from_millis(100)), ..Scenario::default() },
    );
    register_projects(&fixture.server_root(), &[("p-work", cwd.to_str().unwrap())]);
    index_task(&fixture.home, NEW_SESSION, &cwd);
    let mut owner = Owner::start(&profile(&fixture, &cwd), &fixture.stops);
    let mut create = |key: &str, model: &str| {
        let ask = json!({"instance_ref":"zcode-fixture","prompt":"first","request_key":key,"model":model});
        owner.tool(false, "session_create", ask)["structuredContent"].clone()
    };
    let reply = create("known", "prov/glm$high");
    drop(owner);
    assert_eq!(fake.creates(), 1, "{reply}");
    assert_eq!(
        fake.created()[0]["model"],
        json!({"providerId":"prov","modelId":"glm","options":{"reasoningLevel":"high"}}),
        "{reply}"
    );
}
