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
fn snapshot(dir: &Path) -> io::Result<Value> {
    let mut row = read(dir)?;
    if row["info"]["status"] == "running" {
        let guard = lock(dir)?;
        if guard.try_lock().is_ok() {
            row = read(dir)?;
            if row["info"]["status"] == "running" {
                row["info"]["status"] = json!("unknown");
                row["info"]["nativeLastTurn"] = Value::Null;
            }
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
            fs::create_dir(&dir)?;
            let info = json!({"id":id,"harness":"claude","hostId":env::var("HERDER_HOST_ID").unwrap_or_else(|_|"local".into()),"title":opts["name"],"cwd":opts["cwd"],"model":model,"status":"idle","needsPermission":false,"lastActivity":now()});
            atomic(&dir.join("session"), &json!({"info":info,"messages":[]}))?;
            return Ok(info);
        }
        "listSessions" => {
            let mut rows = vec![];
            for entry in fs::read_dir(root)? {
                let entry = entry?;
                if valid_id(&entry.file_name().to_string_lossy()) {
                    let row = snapshot(&entry.path())?;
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
    let mut row = snapshot(&dir)?;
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
        "sendMessage" => send(&dir, id, opts),
        _ => Ok(json!({"ok":false,"error":"No running turn"})),
    }
}

fn send(dir: &Path, id: &str, opts: &Value) -> io::Result<Value> {
    let guard = lock(dir)?;
    let acquired = guard.try_lock().is_ok();
    let mut row = read(dir)?;
    let receipt = |mid: &Value| json!({"ok":true,"admitted":true,"nativeInputMessageId":mid,"sessionId":id,"harness":"claude"});
    if opts["inputId"].is_string()
        && let Some(previous) = row["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["inputId"] == opts["inputId"])
    {
        if previous["text"] != opts["message"] {
            return Ok(json!({"ok":false,"notSubmitted":true}));
        }
        return Ok(receipt(&previous["id"]));
    }
    if !acquired || row["info"]["status"] != "idle" {
        return Ok(json!({"ok":false,"notSubmitted":true,"error":"Worker not idle"}));
    }
    let mid = json!(uuid()?);
    let at = now();
    row["messages"].as_array_mut().unwrap().push(json!({
        "id":mid,"nativeMessageId":mid,"role":"user","text":opts["message"],
        "inputId":opts["inputId"],"timestamp":at,"sessionId":id
    }));
    row["info"]["nativeLastTurn"] = json!({"turnId":mid,"status":"running"});
    row["turn"] = mid.clone();
    row["info"]["status"] = json!("running");
    row["info"]["event"] = Value::Null;
    row["info"]["lastActivity"] = json!(at);
    atomic(&dir.join("session"), &row)?;
    // The helper inherits the locked file on stdin. No pipes to the runner survive exec.
    let mut cmd = Command::new(env::current_exe()?);
    crate::child_env::strip_owner_credentials(&mut cmd);
    let mut child = cmd
        .args(env::args_os().skip(1))
        .env(TASK, id)
        .process_group(0)
        .stdin(guard)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(receipt(&mid))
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
