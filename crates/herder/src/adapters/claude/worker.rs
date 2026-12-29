//! Opt-in Claude Code runner. Each turn owns its lock across runner replacement.
use crate::adapters::ahap_dispatch::{Call, Fault, Profile, stdio};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    os::unix::{fs::DirBuilderExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};
mod turn;
pub(in crate::adapters) use turn::cached_plan;

const MODE: &str = "CLAUDE_WORKER_PERMISSION_MODE";
const TASK: &str = "HERDER_CLAUDE_TURN";
fn uuid() -> io::Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/uuid")?
        .trim()
        .to_owned())
}
fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}
fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}
fn read(dir: &Path) -> io::Result<Value> {
    Ok(serde_json::from_reader(File::open(dir.join("session"))?)?)
}
fn atomic(path: &Path, value: &Value) -> io::Result<()> {
    let tmp = path.with_extension(uuid()?);
    let mut file = File::create_new(&tmp)?;
    serde_json::to_writer(&mut file, value)?;
    file.sync_all()?;
    fs::rename(tmp, path)
}
fn lock(dir: &Path) -> io::Result<File> {
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
}
fn create_dir_with(dir: &Path, write: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    fs::create_dir(dir)?;
    write(&dir.join("session")).inspect_err(|_| {
        let _ = fs::remove_dir_all(dir);
    })
}

#[derive(Debug, PartialEq)]
enum Recovery {
    Wait,
    Stop,
    Resume,
    Fail,
}

/// How long a turn must have been seen dead before it is resumed. A restart stops the CLI, its helper and this
/// runner within a second; a resume started in between would be stopped as well and use up the one attempt.
const SETTLE_MS: i64 = 5_000;

fn recovery(stopped: bool, gone: bool, resumed: bool, dead_ms: i64) -> Recovery {
    match (stopped, gone, resumed) {
        (true, _, _) => Recovery::Stop,
        (_, false, _) => Recovery::Wait,
        (_, _, true) => Recovery::Fail,
        _ if dead_ms < SETTLE_MS => Recovery::Wait,
        _ => Recovery::Resume,
    }
}

#[test]
fn recovery_requires_a_dead_worker_and_one_unused_attempt() {
    for (stop, gone, tried, dead_ms, expected) in [
        (true, true, false, 0, Recovery::Stop),
        (true, true, true, SETTLE_MS, Recovery::Stop),
        (false, false, false, SETTLE_MS, Recovery::Wait),
        (false, false, true, SETTLE_MS, Recovery::Wait),
        (false, true, false, SETTLE_MS - 1, Recovery::Wait),
        (false, true, false, SETTLE_MS, Recovery::Resume),
        (false, true, true, 0, Recovery::Fail),
    ] {
        assert_eq!(recovery(stop, gone, tried, dead_ms), expected);
    }
}

fn reconcile(dir: &Path, guard: &File) -> io::Result<Value> {
    let mut row = read(dir)?;
    if row["info"]["status"] == "running"
        && row["turn"].is_string()
        && row["info"]["nativeLastTurn"]["turnId"] == row["turn"]
        && row["info"]["nativeLastTurn"]["status"] == "running"
    {
        let stopped = dir
            .join(format!("stop-{}", row["turn"].as_str().unwrap()))
            .try_exists()?;
        let gone = row["process"].is_null()
            || crate::process::observe_process(&serde_json::from_value(row["process"].clone())?)
                == crate::process::ProcessObservation::Gone;
        let at = chrono::Utc::now().timestamp_millis();
        let dead_ms = row["deadSince"].as_i64().map_or(0, |since| at - since);
        let status = match recovery(stopped, gone, row["resumed"] == true, dead_ms) {
            Recovery::Wait => {
                if gone && row["deadSince"].is_null() {
                    row["deadSince"] = json!(at);
                    atomic(&dir.join("session"), &row)?;
                }
                return Ok(row);
            }
            Recovery::Stop => "stopped",
            Recovery::Fail => "failed",
            Recovery::Resume => {
                // Keep the original prompt and receipt so the pending ask owns the reply.
                row["resumed"] = json!(true);
                row["deadSince"] = Value::Null;
                atomic(&dir.join("session"), &row)?;
                if env::current_exe()
                    .and_then(|exe| launch(exe, row["info"]["id"].as_str().unwrap(), guard))
                    .is_ok()
                {
                    return Ok(row);
                }
                "failed"
            }
        };
        row["info"]["status"] = json!(status);
        row["info"]["nativeLastTurn"]["status"] =
            json!(if stopped { "interrupted" } else { "failed" });
        atomic(&dir.join("session"), &row)?;
    }
    if row["info"]["status"] == "running" {
        row["info"]["status"] = json!("unknown");
        row["info"]["nativeLastTurn"] = Value::Null;
        mark_unknown(&mut row);
        atomic(&dir.join("session"), &row)?;
    }
    Ok(row)
}

fn mark_unknown(row: &mut Value) {
    let turn = row["turn"].clone();
    if let Some(message) = row["messages"]
        .as_array_mut()
        .and_then(|ms| ms.iter_mut().find(|m| m["id"] == turn))
    {
        message["unknown"] = json!(true);
    }
}

fn snapshot(dir: &Path) -> io::Result<Value> {
    let mut row = read(dir)?;
    if row["info"]["status"] == "running" {
        let guard = lock(dir)?;
        if guard.try_lock().is_ok() {
            row = reconcile(dir, &guard)?;
        }
    }
    Ok(row)
}

pub(super) fn serve() -> io::Result<()> {
    let root = env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .ok_or(io::ErrorKind::InvalidInput)?
        .join("herder-workers");
    let mode = env::var(MODE).map_err(|_| io::ErrorKind::InvalidInput)?;
    if !matches!(mode.as_str(), "dontAsk" | "acceptEdits") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if let Ok(id) = env::var(TASK) {
        if !valid_id(&id) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        return turn::run(&root.join(id), &mode);
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root)?;
    let profile = Profile::new(
        "claude",
        &[
            "init",
            "createSession",
            "listSessions",
            "getSession",
            "getCoordinationActiveTurnId",
            "getSessionMessages",
            "sendMessage",
            "stopSession",
            "getTranscript",
        ],
    )
    .unwrap()
    .with_launcher_caps(&["quotaFallback", "statusFromSession", "modelAtCreate"])
    .with_delivery_modes(&["queue"]);
    stdio::serve(&profile, io::stdin().lock(), io::stdout().lock(), |call| {
        invoke(&root, call).map_err(|_| Fault {
            code: -32000,
            message: "Claude worker state unavailable",
            data: None,
        })
    })
}

fn invoke(root: &Path, call: &Call) -> io::Result<Value> {
    let opts = call.params.options.as_ref().unwrap_or(&Value::Null);
    let id = call.params.id.as_deref().unwrap_or_default();
    match call.method() {
        "init" => return Ok(Value::Null),
        "createSession" => {
            let model = opts["model"].as_str().unwrap_or("sonnet");
            if model.is_empty()
                || model.starts_with('-')
                || !model
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b))
                || !Path::new(opts["cwd"].as_str().unwrap_or_default()).is_dir()
            {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let id = uuid()?;
            let dir = root.join(&id);
            let info = json!({"id":id,"harness":"claude","hostId":env::var("HERDER_HOST_ID").unwrap_or_else(|_|"local".into()),"title":opts["name"],"cwd":opts["cwd"],"model":model,"status":"idle","needsPermission":false,"lastActivity":now()});
            create_dir_with(&dir, |path| {
                atomic(path, &json!({"info":info,"messages":[]}))
            })?;
            return Ok(info);
        }
        "listSessions" => {
            let mut rows = vec![];
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                if valid_id(&entry.file_name().to_string_lossy()) {
                    let Ok(row) = snapshot(&entry.path()) else {
                        continue;
                    };
                    if opts["cwd"].is_null() || row["info"]["cwd"] == opts["cwd"] {
                        rows.push(row["info"].clone());
                    }
                }
            }
            rows.sort_by(|a, b| b["lastActivity"].as_str().cmp(&a["lastActivity"].as_str()));
            return Ok(Value::Array(rows));
        }
        _ => {}
    }
    if !valid_id(id) || !root.join(id).is_dir() {
        return Ok(Value::Null);
    }
    let dir = root.join(id);
    let mut row = if call.method() == "stopSession" {
        read(&dir)?
    } else {
        snapshot(&dir)?
    };
    match call.method() {
        "getSession" => Ok(row["info"].take()),
        "getCoordinationActiveTurnId" if row["info"]["status"] == "running" => {
            Ok(row["turn"].take())
        }
        "getCoordinationActiveTurnId" => Ok(Value::Null),
        "getTranscript" => Ok(super::native::transcript(
            row["messages"].as_array().unwrap(),
        )),
        "getSessionMessages" => {
            let list = row["messages"].as_array_mut().unwrap();
            let n = call.params.limit.unwrap_or(u32::MAX) as usize;
            Ok(Value::Array(list.split_off(list.len().saturating_sub(n))))
        }
        "stopSession" if row["info"]["status"] == "running" => {
            fs::write(
                dir.join(format!("stop-{}", row["turn"].as_str().unwrap())),
                "",
            )?;
            Ok(json!({"ok":true}))
        }
        "sendMessage" => send_with(&dir, id, opts, env::current_exe),
        _ => Ok(json!({"ok":false,"error":"No running turn"})),
    }
}

fn send_with(
    dir: &Path,
    id: &str,
    opts: &Value,
    executable: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<Value> {
    let guard = lock(dir)?;
    let acquired = guard.try_lock().is_ok();
    let mut row = if acquired {
        reconcile(dir, &guard)?
    } else {
        read(dir)?
    };
    let receipt = |mid: &Value| json!({"ok":true,"admitted":true,"nativeInputMessageId":mid,"sessionId":id,"harness":"claude"});
    if opts["inputId"].is_string()
        && let Some(previous) = row["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["inputId"] == opts["inputId"])
    {
        if previous["unknown"] == true
            || (row["info"]["status"] == "unknown" && previous["id"] == row["turn"])
        {
            return Ok(json!({"ok":false,"error":"Turn outcome unknown"}));
        }
        if previous["text"] != opts["message"] {
            return Ok(json!({"ok":false,"notSubmitted":true}));
        }
        return Ok(receipt(&previous["id"]));
    }
    if !acquired
        || !matches!(
            row["info"]["status"].as_str(),
            Some("idle" | "failed" | "stopped" | "unknown")
        )
        || (row["info"]["status"] == "unknown"
            && opts["inputId"].as_str().is_none_or(str::is_empty))
    {
        return Ok(json!({"ok":false,"notSubmitted":true,"error":"Worker not idle"}));
    }
    let original = row.clone();
    if row["info"]["status"] == "unknown" {
        mark_unknown(&mut row);
    }
    row["info"]["failure"] = Value::Null;
    let mid = json!(uuid()?);
    let at = now();
    row["messages"].as_array_mut().unwrap().push(json!({
        "id":mid,"nativeMessageId":mid,"role":"user","text":opts["message"],
        "inputId":opts["inputId"],"timestamp":at,"sessionId":id
    }));
    row["info"]["nativeLastTurn"] = json!({"turnId":mid,"status":"running"});
    row["turn"] = mid.clone();
    row["resumed"] = json!(false);
    row["deadSince"] = Value::Null;
    row["process"] = Value::Null;
    row["info"]["status"] = json!("running");
    row["info"]["event"] = Value::Null;
    row["info"]["lastActivity"] = json!(at);
    let exe = executable()?;
    let path = dir.join("session");
    atomic(&path, &row)?;
    if let Err(error) = launch(exe, id, &guard) {
        atomic(&path, &original)?;
        return Err(error);
    }
    Ok(receipt(&mid))
}

fn launch(exe: PathBuf, id: &str, guard: &File) -> io::Result<()> {
    // The helper inherits the locked file on stdin. No pipes to the runner survive exec.
    let mut cmd = Command::new(exe);
    crate::child_env::strip_owner_credentials(&mut cmd);
    cmd.args(env::args_os().skip(1))
        .env(TASK, id)
        .process_group(0)
        .stdin(guard.try_clone()?)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[test]
fn failed_writes_and_launches_leave_no_admission() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("worker");
    assert!(create_dir_with(&dir, |_| Err(io::ErrorKind::Other.into())).is_err());
    assert!(!dir.exists());
    let original = json!({"info":{"status":"idle"},"messages":[]});
    create_dir_with(&dir, |path| atomic(path, &original)).unwrap();
    for _ in 0..2 {
        assert!(
            send_with(
                &dir,
                "test",
                &json!({"message":"test","inputId":"once"}),
                || Ok(dir.join("missing"))
            )
            .is_err()
        );
        assert_eq!(read(&dir).unwrap(), original);
    }
}

#[test]
fn session_paths() {
    for (s, ok) in [
        ("00000000-0000-0000-0000-000000000000", true),
        ("../other", false),
        ("", false),
    ] {
        assert_eq!(valid_id(s), ok);
    }
}
