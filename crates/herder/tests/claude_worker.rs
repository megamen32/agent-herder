use herder::workflows::{Journal, JournalValue, StepResult, remote_answer, run_step};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
use workflows_core::{
    provider_error::{AskError, classify},
    retry::retry_at,
};

fn runner(root: &Path) -> impl FnMut(&str, Value) -> Value + use<> {
    runner_with(root, &[])
}

/// Started as herder starts the instance of a verified owner: questions travel
/// on a private channel between this runner and the helper of the turn.
fn owned_runner(root: &Path) -> impl FnMut(&str, Value) -> Value + use<> {
    let owner = json!({"principal":"owner","instance":{"node":"here","instance_id":"claude"}});
    let env = [("HERDER_CLAUDE_QUESTION_OWNER_BINDING", owner.to_string())];
    let mut rpc = runner_with(root, &env);
    // As herder does: turns get the channel only after the first list of questions.
    rpc("subscribeEvents", json!({}));
    rpc("herder.private.claude.questions.list", json!({}));
    rpc
}

fn runner_with(root: &Path, env: &[(&str, String)]) -> impl FnMut(&str, Value) -> Value + use<> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_claude_ahap"))
        .args(["--harness", "claude", "--node", "here", "--instance", "claude"])
        .env_clear()
        .env("HOME", root)
        .env("ENABLE_CLAUDE_SDK", "false")
        .env("CLAUDE_CONFIG_DIR", root)
        .env("CLAUDE_BIN", root.join("claude"))
        .env("CLAUDE_WORKER_PERMISSION_MODE", "dontAsk")
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = move |method: &str, params: Value| {
        writeln!(
            child.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
        )
        .unwrap();
        let v = loop {
            let mut line = String::new();
            assert_ne!(output.read_line(&mut line).unwrap(), 0, "runner is gone");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v.get("id").is_some() {
                break v;
            }
        };
        assert!(v.get("result").is_some(), "{v}");
        v["result"].clone()
    };
    let init = rpc(
        "initialize",
        json!({"harness":"claude","ahapVersion":"0.1"}),
    );
    assert_eq!(init["capabilities"]["modelAtCreate"], true);
    rpc("init", json!({}));
    rpc
}

fn fixture(root: &Path) {
    let cli = root.join("claude");
    fs::write(&cli,r#"#!/bin/sh
set -eu
echo "$*" >> calls
mode=; sid=; prev=
for a in "$@"; do
  case "$prev" in --session-id|--resume) mode=$prev; sid=$a;; esac
  prev=$a
done
conv="$CLAUDE_CONFIG_DIR/projects/$(printf %s "$PWD" | sed 's|[/.]|-|g')/$sid.jsonl"
if [ "$mode" = "--resume" ] && [ ! -e "$conv" ]; then
  echo "No conversation found with session ID $sid" >&2
  exit 1
fi
read -r prompt || :
case "$prompt" in
  # Dies before Claude Code wrote anything down: no init frame, no transcript.
  startup*) if [ ! -e go ]; then while [ ! -e cut ]; do /bin/sleep .02; done; kill -9 "$PPID"; exit 1; fi;;
esac
if [ "$mode" = "--session-id" ]; then
  echo "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"$sid\"}"
  mkdir -p "${conv%/*}"
  touch "$conv"
fi
case "$prompt" in
 restart*|twice*) while [ ! -e cut ]; do /bin/sleep .02; done; kill -9 "$PPID"; exit 1;;
 'Your turn was cut off'*) if [ -e twice ]; then kill -9 "$PPID"; exit 1; fi
  echo '{"type":"result","subtype":"success","is_error":false,"result":"","modelUsage":{},"origin":{"kind":"task-notification"}}'; /bin/sleep .3;;
 signal*) echo '{"type":"assistant"}'; kill -TERM $$;;
 exit143*) echo '{"type":"assistant"}'; exit 143;;
 wait) while [ ! -e release ]; do /bin/sleep .02; done;;
 limit) echo '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","resetsAt":1900000000}}'; exit 1;;
 crash) echo '{"type":"assistant"}'; exit 2;;
 # Frames of Claude Code 2.1.x signed in with a key the API refuses.
 auth) echo "{\"type\":\"assistant\",\"session_id\":\"$sid\",\"error\":\"authentication_failed\",\"api_error_status\":401,\"message\":{\"model\":\"<synthetic>\",\"content\":[{\"type\":\"text\",\"text\":\"Invalid API key · Fix external API key\"}]}}"
  echo "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"api_error_status\":401,\"terminal_reason\":\"api_error\",\"session_id\":\"$sid\",\"result\":\"Invalid API key · Fix external API key\"}"; exit 1;;
 hold) exec /bin/sleep 20;;
 inherited) /bin/sleep 20 & ;;
esac
echo '{"type":"result","subtype":"success","is_error":false,"result":"{\"ok\":true}"}'
"#).unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn worker_survives_runner_restart_and_recovers_with_fresh_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let mut rpc = runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let id = rpc("createSession", create.clone())["id"].clone();
    let key = json!({"id":id});
    let send = |msg: &str| json!({"id":id,"options":{"message":msg,"inputId":msg}});
    assert_eq!(rpc("sendMessage", send("wait"))["ok"], true);
    drop(rpc);
    let mut rpc = runner(root);
    assert_eq!(rpc("getSession", key.clone())["status"], "running");
    rpc("sendMessage", send("wait"));
    fs::write(root.join("release"), "").unwrap();
    for msg in [
        "wait",
        "correct",
        "limit",
        "inherited",
        "crash",
        "repair",
        "hold",
        "again",
    ] {
        let current = id.clone();
        let k = json!({"id":current});
        if msg != "wait" {
            let mut p = send(msg);
            p["id"] = current;
            assert_eq!(rpc("sendMessage", p)["ok"], true);
        }
        if msg == "hold" {
            assert_eq!(rpc("stopSession", k.clone())["ok"], true);
        }
        let mut row = Value::Null;
        for _ in 0..250 {
            row = rpc("getSession", k.clone());
            if row["status"] != "running" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        match msg {
            "limit" => assert!(row["failure"].as_str().unwrap().contains("quota exhausted")),
            "crash" => {
                assert_eq!(row["status"], "unknown");
                assert_ne!(rpc("sendMessage", send(msg))["admitted"], true);
            }
            "hold" => {
                assert_eq!(row["status"], "stopped");
                assert!(
                    remote_answer(&row, &Value::Null, None, None)
                        .unwrap_err()
                        .contains("stopped")
                );
            }
            _ => {
                assert_eq!(row["status"], "idle");
                assert!(row["failure"].is_null());
                let messages = rpc("getSessionMessages", k);
                assert_eq!(
                    messages.as_array().unwrap().last().unwrap()["text"],
                    r#"{"ok":true}"#
                );
            }
        }
    }
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(
        calls
            .matches(&format!("--session-id {}", id.as_str().unwrap()))
            .count(),
        1
    );
    // Stop may arrive before the helper launches the CLI.
    assert!(
        (6..=7).contains(
            &calls
                .matches(&format!("--resume {}", id.as_str().unwrap()))
                .count()
        )
    );
    assert!(calls.contains("--model opus"));
}

#[test]
fn an_own_limit_refuses_new_turns_and_lets_a_running_one_finish() {
    type Rpc<'a> = &'a mut dyn FnMut(&str, Value) -> Value;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let (cache, state) = (root.join(".cache/agent-herder"), root.join(".local/state/agent-herder/autopilot-live"));
    fs::create_dir_all(&cache).unwrap();
    fs::create_dir_all(&state).unwrap();
    let mut rpc = runner(root);
    let turn = |rpc: Rpc, msg: &str| {
        let id = rpc("createSession", json!({"options":{"name":msg,"cwd":root,"model":"opus"}}))["id"].clone();
        assert_eq!(rpc("sendMessage", json!({"id":id,"options":{"message":msg,"inputId":msg}}))["ok"], true);
        id
    };
    let soon = |check: &mut dyn FnMut() -> bool| {
        assert!((0..250).any(|_| check() || { std::thread::sleep(Duration::from_millis(20)); false }));
    };
    let end = |rpc: Rpc, id: &Value| {
        let mut row = Value::Null;
        soon(&mut || { row = rpc("getSession", json!({"id":id})); row["status"] != "running" });
        row
    };
    let calls = || fs::read_to_string(root.join("calls")).unwrap_or_default().lines().count();
    let begun = turn(&mut rpc, "wait");
    soon(&mut || calls() == 1);
    fs::write(cache.join("claude-limit.json"), json!({"provider":"claude","windows":[
        {"window":"session","used_percent":92.0,"reset_at":1900000000}]}).to_string()).unwrap();
    let own = |percent: u8| fs::write(state.join("harness-runtime-settings.json"),
        json!({"ownLimits":{"claude":{"session":percent,"until":"2030-01-01T00:00:00Z"}}}).to_string()).unwrap();
    own(90);
    let refused = turn(&mut rpc, "fresh");
    let row = end(&mut rpc, &refused);
    assert_eq!(row["status"], "failed", "{row}");
    let failure = row["failure"].as_str().unwrap();
    assert!(failure.contains("quota exhausted") && failure.contains("1893456000"), "free again at `until`: {row}");
    assert_eq!(calls(), 1, "the CLI is not asked");
    fs::write(root.join("release"), "").unwrap();
    assert_eq!(end(&mut rpc, &begun)["status"], "idle");
    own(95);
    let free = turn(&mut rpc, "raised");
    assert_eq!(end(&mut rpc, &free)["status"], "idle");
}

#[test]
fn orphan_is_durable_and_broken_sibling_does_not_hide_it() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let mut rpc = runner(root);
    let id = rpc(
        "createSession",
        json!({"options":{"cwd":root,"model":"opus","name":"test"}}),
    )["id"]
        .clone();
    let workers = root.join("herder-workers");
    let path = workers.join(id.as_str().unwrap()).join("session");
    let mut row: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    row["info"]["status"] = json!("running");
    row["turn"] = json!("lost");
    row["messages"] = json!([{"id":"lost","inputId":"once","text":"hello"}]);
    fs::write(&path, row.to_string()).unwrap();
    let reply = rpc(
        "sendMessage",
        json!({"id":id,"options":{"inputId":"once","message":"hello"}}),
    );
    assert_ne!(reply["admitted"], true);
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap()["info"]["status"],
        "unknown"
    );
    fs::create_dir(workers.join("00000000-0000-0000-0000-000000000000")).unwrap();
    assert_eq!(rpc("listSessions", json!({"options":{}}))[0]["id"], id);
}

#[test]
fn workflow_ask_replays_answer_or_dispatches_the_opencode_place() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let mut rpc = runner(root);
    // signal, exit143: a herder restart kills the CLI first and our helper sees it end without a result.
    for prompt in ["answer", "limit", "signal", "exit143", "restart", "twice"] {
        let source=r#"async function main(){return await ask('PROMPT',{schema:{type:'object',properties:{ok:{type:'boolean'}},required:['ok'],additionalProperties:false},route:[{instance:'claude-code-local',model:'opus',cwd:DIR},{instance:'opencode-local',model:'opencodex/astra',cwd:DIR}]});}"#
            .replace("PROMPT",prompt).replace("DIR",&json!(root).to_string());
        let mut journal = Journal::new();
        let StepResult::Suspended(calls) = run_step(&source, &journal, &Value::Null) else {
            panic!("expected Claude dispatch")
        };
        let call = &calls[0];
        let args = &call.args;
        assert_eq!(args["instance"], "claude-code-local");
        let session = rpc(
            "createSession",
            json!({"options":{"name":"ask","cwd":args["cwd"],"model":args["model"]}}),
        );
        let key = json!({"id":session["id"]});
        let sent = rpc(
            "sendMessage",
            json!({"id":session["id"],"options":{"message":args["prompt"],"inputId":call.key}}),
        );
        if matches!(prompt, "restart" | "twice") {
            drop(rpc);
            if prompt == "twice" {
                fs::write(root.join("twice"), "").unwrap();
            }
            fs::write(root.join("cut"), "").unwrap();
            rpc = runner(root);
        }
        let receipt = format!(
            "ahap-receipt:v1:{}",
            json!({"kind":"message","native_id":sent["nativeInputMessageId"]})
        );
        let mut status = Value::Null;
        // A turn that dies at once is resumed up to the crash-loop limit
        // before it fails, so the fallback may take three settle windows.
        for _ in 0..2500 {
            status = rpc("getSession", key.clone());
            if status["status"] != "running" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let messages = json!({"page":{"messages":rpc("getSessionMessages",key)}});
        if prompt == "restart" {
            fs::remove_file(root.join("cut")).unwrap();
        }
        let entry = match remote_answer(&status, &messages, None, Some(&receipt)) {
            Ok(Some(answer)) => JournalValue::Ok {
                ok: true,
                value: serde_json::from_str(&answer.text).unwrap(),
                rev: 0,
                issued_rev: 0,
            },
            Err(error) => {
                let class = classify(&error);
                if prompt == "twice" {
                    assert_eq!(class, AskError::Transient);
                } else {
                    assert_eq!(class, AskError::Quota);
                    assert_eq!(retry_at(call, class, &error, 0, "test"), None);
                }
                JournalValue::Err {
                    ok: false,
                    error: format!(
                        "workflow_ask:{}",
                        json!({"action":"fallback","error":error})
                    ),
                    rev: 0,
                    issued_rev: 0,
                }
            }
            _ => panic!("missing terminal response"),
        };
        journal.insert(call.key.clone(), entry);
        let result = run_step(&source, &journal, &Value::Null);
        if matches!(prompt, "answer" | "restart" | "signal" | "exit143") {
            assert_eq!(result, StepResult::Completed(json!({"ok":true})));
            if prompt != "answer" {
                let calls = fs::read_to_string(root.join("calls")).unwrap();
                let id = session["id"].as_str().unwrap();
                assert_eq!(calls.matches(&format!("--session-id {id}")).count(), 1);
                assert_eq!(calls.matches(&format!("--resume {id}")).count(), 1);
            }
        } else {
            let StepResult::Suspended(next) = result else {
                panic!("expected fallback")
            };
            assert_eq!(next[0].args["instance"], "opencode-local");
            if prompt == "twice" {
                continue;
            }
            let plan: Value = serde_json::from_slice(
                &fs::read(root.join(".cache/agent-herder/claude-limit.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(plan["windows"][0]["used_percent"], 100.0);
        }
    }
}

/// Speaks the question protocol of the real CLI. `ask*` asks its question again when resumed.
const OWNED_CLI: &str = r#"#!/usr/bin/python3
import json,os,re,signal,sys,time
signal.alarm(60)
open("calls","a").write(" ".join(sys.argv[1:])+"\n")
mode=sid=""
for n,a in enumerate(sys.argv[1:]):
    if a in ("--session-id","--resume"): mode,sid=a,sys.argv[n+2]
conv=os.path.join(os.environ["CLAUDE_CONFIG_DIR"],"projects",re.sub(r"[/.]","-",os.getcwd()),sid+".jsonl")
if mode=="--resume" and not os.path.exists(conv):
    sys.stderr.write("No conversation found with session ID "+sid+"\n"); sys.exit(1)
def send(frame): print(json.dumps(frame),flush=True)
# Like the real CLI: the init frame names the session, the transcript appears with it.
send({"type":"system","subtype":"init","session_id":sid,"modelUsage":{}})
os.makedirs(os.path.dirname(conv),exist_ok=True); open(conv,"a").close()
i=json.loads(sys.stdin.readline())
# Claude Code 2.1.333 names all its commands and agents here: 77 KB on server-100.
send({"type":"control_response","response":{"subtype":"success","request_id":i["request_id"],"response":{"commands":"x"*77000}}})
u=json.loads(sys.stdin.readline())
text=u["message"]["content"][0]["text"]
def wait(name):
    while not os.path.exists(name): time.sleep(.02)
def ask():
    q=[{"question":"Which?","header":"Pick","options":[{"label":"A","description":"a"},{"label":"B","description":"b"}],"multiSelect":False}]
    send({"type":"control_request","request_id":"q","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"toolu_q","input":{"questions":q}}})
    open("asked","w").close()
    time.sleep(60)
if os.path.exists("die-now"):
    os.kill(os.getppid(), signal.SIGKILL)
    os._exit(1)
if text.startswith("Your turn was cut off"):
    if os.path.exists("resume-work") and not os.path.exists("resume-release"):
        send({"type":"assistant"})
        wait("resume-release")
    send({"type":"result","subtype":"success","is_error":False,"result":"","modelUsage":{},"origin":{"kind":"task-notification"}}); time.sleep(.3)
    if os.path.exists("hold-resume"): wait("second-release")
if text=="works": open("begun","w").close(); wait("release")
if text=="asks": ask()
if text=="asks later": open("begun","w").close(); wait("release"); ask()
if text=="signal": open("begun","w").close(); wait("release"); os.kill(os.getpid(),signal.SIGTERM)
if text=="breaks": print("no frame",flush=True); time.sleep(60)
if text=="after lost jobs":
    # Claude Code 2.1.333 on --resume after a former turn left a background command.
    a=sys.argv[1:]; sid=a[a.index("--session-id")+1] if "--session-id" in a else a[a.index("--resume")+1]
    send({"type":"result","subtype":"success","is_error":False,"num_turns":0,"result":"","session_id":sid,"modelUsage":{},"origin":{"kind":"task-notification"}})
    send({"type":"system","subtype":"init","session_id":sid})
    send({"type":"assistant","session_id":sid,"message":{"role":"assistant","content":[{"type":"text","text":"answer"}]}})
    send({"type":"result","subtype":"success","is_error":False,"result":"answer","session_id":sid}); sys.exit(0)
send({"type":"result","subtype":"success","is_error":False,"result":"done"})
"#;

#[test]
fn an_owned_turn_outlives_its_runner() {
    // (prompt, file that shows the turn is under way, final status, times the CLI was resumed)
    for (prompt, begun, expected, resumed) in [
        ("works", Some("begun"), "idle", 0),
        ("asks", Some("asked"), "idle", 1),
        ("asks later", Some("begun"), "idle", 1),
        ("signal", Some("begun"), "idle", 1),
        ("breaks", None, "unknown", 0),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(root.join("claude"), OWNED_CLI).unwrap();
        fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
        let mut rpc = owned_runner(root);
        let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
        let key = json!({"id":rpc("createSession", create)["id"]});
        let send = json!({"id":key["id"],"options":{"message":prompt,"inputId":"once"}});
        assert_eq!(rpc("sendMessage", send)["ok"], true);
        if let Some(begun) = begun {
            for _ in 0..500 {
                if root.join(begun).exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            drop(rpc);
            rpc = owned_runner(root);
            std::thread::sleep(Duration::from_millis(300));
            fs::write(root.join("release"), "").unwrap();
        }
        let mut status = Value::Null;
        for _ in 0..750 {
            status = rpc("getSession", key.clone())["status"].take();
            if status != "running" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(status, expected, "{prompt}");
        let calls = fs::read_to_string(root.join("calls")).unwrap();
        assert_eq!(calls.matches("--resume").count(), resumed, "{prompt}: {calls}");
    }
}

/// The CLI first reports the background jobs its former process lost, as an
/// empty result of our session. The question channel must stay open for the
/// real answer that follows.
#[test]
fn an_owned_turn_after_lost_jobs_records_the_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("claude"), OWNED_CLI).unwrap();
    fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    let mut rpc = owned_runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let key = json!({"id":rpc("createSession", create)["id"]});
    let send = json!({"id":key["id"],"options":{"message":"after lost jobs","inputId":"once"}});
    assert_eq!(rpc("sendMessage", send)["ok"], true);
    let mut row = Value::Null;
    for _ in 0..750 {
        row = rpc("getSession", key.clone());
        if row["status"] != "running" {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(row["status"], "idle", "{row}");
    let messages = rpc("getSessionMessages", key);
    assert_eq!(messages.as_array().unwrap().last().unwrap()["text"], "answer", "{messages}");
}

/// A turn that nobody asks about goes on as well: its answer is waited for by a callback.
#[test]
fn a_cut_turn_goes_on_without_being_asked_about() {
    for owned in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fixture(root);
        if owned {
            fs::write(root.join("claude"), OWNED_CLI).unwrap();
        }
        let start = |root: &Path| -> Box<dyn FnMut(&str, Value) -> Value> {
            if owned { Box::new(owned_runner(root)) } else { Box::new(runner(root)) }
        };
        let mut rpc = start(root);
        let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
        let id = rpc("createSession", create)["id"].clone();
        let prompt = if owned { "asks" } else { "restart" };
        let send = json!({"id":id,"options":{"message":prompt,"inputId":"once"}});
        assert_eq!(rpc("sendMessage", send)["ok"], true);
        for _ in 0..500 {
            if root.join(if owned { "asked" } else { "calls" }).exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(rpc);
        fs::write(root.join("cut"), "").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let _rpc = start(root);
        let file = root.join("herder-workers").join(id.as_str().unwrap()).join("session");
        let mut status = Value::Null;
        for _ in 0..1000 {
            let row: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
            status = row["info"]["status"].clone();
            if status != "running" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(status, "idle", "owned {owned}");
    }
}

/// Kills the helper and the CLI of the turn recorded in this session row:
/// the CLI's own process group and, through its parent, the helper's group.
fn kill_turn(file: &Path) -> u64 {
    let row: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    let cli = row["process"]["pid"].as_u64().unwrap() as i32;
    let out = Command::new("ps")
        .args(["-o", "ppid=", "-p", &cli.to_string()])
        .output()
        .unwrap();
    let helper: i32 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap();
    for group in [helper, cli] {
        // "--" keeps "-PGID" a kill operand: without it the option parser
        // misreads it and TERMs the caller's own group (the agent's on CI).
        Command::new("/bin/kill")
            .args(["-s", "TERM", "--", &format!("-{group}")])
            .output()
            .unwrap();
    }
    cli as u64
}

/// A kill under a living runner must not leave the turn unknown: the runner
/// follows the turn it started itself and resumes it. The same turn killed a
/// second time goes on too when it moved on in between (the resumed
/// generation answered); only a turn that dies at once without any new frame
/// again and again is failed after the limit.
#[test]
fn a_killed_turn_goes_on_under_a_living_runner() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("claude"), OWNED_CLI).unwrap();
    fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    let mut rpc = owned_runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let key = json!({"id":rpc("createSession", create)["id"]});
    let id = key["id"].as_str().unwrap().to_owned();
    let file = root.join("herder-workers").join(&id).join("session");
    let row = || serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap();
    let calls = || fs::read_to_string(root.join("calls")).unwrap_or_default();
    let mut send = |input: &str| {
        assert_eq!(
            rpc("sendMessage", json!({"id":key["id"],"options":{"message":"works","inputId":input}}))["ok"],
            true
        );
    };
    let begun = || {
        for _ in 0..500 {
            if root.join("begun").exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the CLI never began the turn");
    };
    // The turn is killed while the runner stays alive and nobody asks about
    // the session: only the runner's own following can bring it back.
    send("once");
    begun();
    let first_cli = kill_turn(&file);
    let mut ended = Value::Null;
    for _ in 0..2000 {
        ended = row();
        if ended["info"]["status"] != "running" {
            break;
        }
        assert!(
            calls().matches("--resume").count() <= 1,
            "the dead turn was resumed more than once: {}",
            calls()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ended["info"]["status"], "idle");
    assert_eq!(ended["messages"].as_array().unwrap().last().unwrap()["text"], "done");
    assert_eq!(calls().matches("--resume").count(), 1, "{}", calls());
    // The same turn killed a second time goes on too when it moved on.
    fs::write(root.join("hold-resume"), "").unwrap();
    fs::remove_file(root.join("begun")).unwrap();
    send("twice");
    begun();
    // The session's second turn already resumes from its own start; the
    // resumed generation after the kill is told apart by its fresh pid.
    let killed = kill_turn(&file);
    assert_ne!(killed, first_cli, "a fresh turn must run its own CLI");
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    loop {
        let resumed = row();
        let pid = resumed["process"]["pid"].as_u64().unwrap_or(0);
        if pid != 0 && pid != killed {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the runner never resumed the killed turn");
        std::thread::sleep(Duration::from_millis(20));
    }
    // The resumed generation answers and is killed before its helper can
    // record the answer. The turn moved on since the last resume (a new
    // frame in the usage trace), so the runner resumes it once more and the
    // answer still lands.
    kill_turn(&file);
    fs::write(root.join("second-release"), "").unwrap();
    let mut status = Value::Null;
    for _ in 0..2000 {
        status = row()["info"]["status"].clone();
        if status != "running" {
            break;
        }
        assert!(
            calls().matches("--resume").count() <= 4,
            "the turn was restarted without moving on: {}",
            calls()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(status, "idle");
    assert_eq!(row()["messages"].as_array().unwrap().last().unwrap()["text"], "done");
    assert_eq!(calls().matches("--resume").count(), 4, "{}", calls());
}

/// A herder restart replaces the runner and cuts the turn with it. The turn
/// is resumed by the new runner, moves on (a new frame in the usage trace),
/// and is cut by a second replacement — and still ends idle with its answer:
/// one long turn survives every rollout, not only the first one.
#[test]
fn a_turn_cut_by_two_runner_replacements_ends_with_the_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("claude"), OWNED_CLI).unwrap();
    fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("resume-work"), "").unwrap();
    let mut rpc = owned_runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let key = json!({"id":rpc("createSession", create)["id"]});
    let id = key["id"].as_str().unwrap().to_owned();
    let file = root.join("herder-workers").join(&id).join("session");
    let row = || serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap();
    let calls = || fs::read_to_string(root.join("calls")).unwrap_or_default();
    let usage = root.join("herder-workers").join(&id).join("usage.jsonl");
    let frames = || fs::read_to_string(&usage).map_or(0, |text| text.matches('\n').count());
    assert_eq!(
        rpc("sendMessage", json!({"id":key["id"],"options":{"message":"works","inputId":"once"}}))["ok"],
        true
    );
    for _ in 0..500 {
        if root.join("begun").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // Replacement one cuts the turn and nobody asks about the session.
    drop(rpc);
    kill_turn(&file);
    let rpc = owned_runner(root);
    for _ in 0..1000 {
        if frames() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(frames() > 0, "the resumed turn never moved on");
    assert_eq!(calls().matches("--resume").count(), 1, "{}", calls());
    // Replacement two cuts the resumed generation. The turn moved on since
    // the first resume, so the third runner resumes it again.
    drop(rpc);
    kill_turn(&file);
    fs::write(root.join("resume-release"), "").unwrap();
    let _rpc = owned_runner(root);
    let mut status = Value::Null;
    for _ in 0..2000 {
        status = row()["info"]["status"].clone();
        if status != "running" {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(status, "idle");
    assert_eq!(row()["messages"].as_array().unwrap().last().unwrap()["text"], "done");
    assert_eq!(calls().matches("--resume").count(), 2, "{}", calls());
    assert_eq!(calls().matches(&format!("--session-id {id}")).count(), 1);
}

/// A CLI that dies at once every time it is started, helper killed with it,
/// never moves on: the runner tries twice more and then fails the turn
/// instead of resuming it forever.
#[test]
fn a_cli_that_dies_at_once_each_time_ends_failed_after_the_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(root.join("claude"), OWNED_CLI).unwrap();
    fs::set_permissions(root.join("claude"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(root.join("die-now"), "").unwrap();
    let mut rpc = owned_runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let key = json!({"id":rpc("createSession", create)["id"]});
    let id = key["id"].as_str().unwrap().to_owned();
    assert_eq!(
        rpc("sendMessage", json!({"id":key["id"],"options":{"message":"loop","inputId":"loop"}}))["ok"],
        true
    );
    let mut status = Value::Null;
    for _ in 0..4500 {
        status = rpc("getSession", key.clone())["status"].clone();
        if status != "running" {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(status, "failed");
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(calls.matches("--resume").count(), 3, "{calls}");
    assert_eq!(calls.matches(&format!("--session-id {id}")).count(), 1);
}

/// A first turn killed before the CLI wrote its conversation used to be
/// unresumable: `--resume` found nothing. It now starts the conversation over.
#[test]
fn a_first_turn_killed_before_any_output_answers_when_resumed() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let mut rpc = runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let id = rpc("createSession", create)["id"].clone();
    let key = json!({"id":id});
    assert_eq!(
        rpc("sendMessage", json!({"id":id,"options":{"message":"startup","inputId":"once"}}))["ok"],
        true
    );
    for _ in 0..250 {
        if root.join("calls").exists() { break; }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(rpc);
    fs::write(root.join("cut"), "").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    // Let the retried turn through: the CLI answers a fresh start only.
    fs::remove_file(root.join("cut")).unwrap();
    fs::write(root.join("go"), "").unwrap();
    rpc = runner(root);
    let mut row = Value::Null;
    for _ in 0..1000 {
        row = rpc("getSession", key.clone());
        if row["status"] != "running" { break; }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(row["status"], "idle", "{row}");
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    let id = id.as_str().unwrap();
    assert_eq!(calls.matches(&format!("--resume {id}")).count(), 0, "{calls}");
    assert_eq!(calls.matches(&format!("--session-id {id}")).count(), 2, "{calls}");
    let messages = rpc("getSessionMessages", key);
    assert_eq!(messages.as_array().unwrap().last().unwrap()["text"], r#"{"ok":true}"#);
}

/// The first turn failed for good; the next message begins the conversation
/// the CLI never wrote, with the new message as its first prompt.
#[test]
fn a_second_message_after_a_failed_first_turn_answers() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let mut rpc = runner(root);
    let create = json!({"options":{"name":"test","cwd":root,"model":"opus"}});
    let id = rpc("createSession", create)["id"].clone();
    let key = json!({"id":id});
    assert_eq!(
        rpc("sendMessage", json!({"id":id,"options":{"message":"startup","inputId":"once"}}))["ok"],
        true
    );
    for _ in 0..250 {
        if root.join("calls").exists() { break; }
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(rpc);
    fs::write(root.join("cut"), "").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    rpc = runner(root);
    let mut row = Value::Null;
    for _ in 0..1000 {
        row = rpc("getSession", key.clone());
        if row["status"] == "failed" { break; }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(row["status"], "failed", "{row}");
    assert_eq!(
        rpc("sendMessage", json!({"id":id,"options":{"message":"now answer","inputId":"twice"}}))["ok"],
        true
    );
    for _ in 0..1000 {
        row = rpc("getSession", key.clone());
        if row["status"] != "running" { break; }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(row["status"], "idle", "{row}");
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(
        calls.matches(&format!("--resume {}", id.as_str().unwrap())).count(),
        0,
        "{calls}"
    );
    let messages = rpc("getSessionMessages", key);
    assert_eq!(messages.as_array().unwrap().last().unwrap()["text"], r#"{"ok":true}"#);
}

/// Started in the home folder, Claude Code would read the home profile of
/// another setup as project settings; a repository keeps its own. A refused
/// key ends the turn as a failed sign-in with the words of the CLI.
#[test]
fn the_home_folder_skips_project_settings_and_a_401_fails_the_sign_in() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fixture(root);
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    let mut rpc = runner(root);
    let mut turn = |cwd: &Path, msg: &str| {
        let id = rpc("createSession", json!({"options":{"name":msg,"cwd":cwd,"model":"haiku"}}))["id"].clone();
        assert_eq!(rpc("sendMessage", json!({"id":id,"options":{"message":msg,"inputId":msg}}))["ok"], true);
        let mut row = Value::Null;
        for _ in 0..500 {
            row = rpc("getSession", json!({"id":id}));
            if row["status"] != "running" { break; }
            std::thread::sleep(Duration::from_millis(20));
        }
        row
    };
    assert_eq!(turn(&repo, "plain")["status"], "idle");
    let row = turn(root, "auth");
    assert_eq!(row["status"], "failed", "{row}");
    let failure = row["failure"].as_str().unwrap_or_default();
    assert!(failure.contains("sign-in") && failure.contains("Invalid API key"), "{row}");
    // The fake CLI writes down its calls in the folder it was started in.
    let call = |dir: &Path| fs::read_to_string(dir.join("calls")).unwrap();
    let (in_repo, at_home) = (call(&repo), call(root));
    assert!(!in_repo.contains("--setting-sources"), "repository: {in_repo}");
    assert_eq!(at_home.matches("--setting-sources user,local").count(), 1, "home: {at_home}");
}
