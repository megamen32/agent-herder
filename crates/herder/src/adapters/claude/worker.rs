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

fn reconcile(dir: &Path, _guard: &File) -> io::Result<Value> {
    let mut row = read(dir)?;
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
    use super::owner_binding::{OwnerLaunchBinding,OWNER_BINDING_ENV};
    let metadata=env::var(OWNER_BINDING_ENV).ok();
    let launch_args=env::args().skip(1).collect::<Vec<_>>();
    let question_owner=match OwnerLaunchBinding::from_launch(metadata.as_deref(),&launch_args){
        Ok(binding)=>binding,
        Err(_)=>{
            // A mismatch disables metadata propagation, not ordinary
            // worker execution. No fallback owner identity is invented.
            crate::adapters::chatgpt::diag_emit("Claude question owner binding unavailable");
            None
        }
    };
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
        invoke(&root, call,question_owner.as_ref()).map_err(|_| Fault {
            code: -32000,
            message: "Claude worker state unavailable",
            data: None,
        })
    })
}

fn invoke(root: &Path, call: &Call,question_owner:Option<&super::owner_binding::OwnerLaunchBinding>) -> io::Result<Value> {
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
        "sendMessage" => send_with(&dir, id, opts, env::current_exe,question_owner),
        _ => Ok(json!({"ok":false,"error":"No running turn"})),
    }
}

fn send_with(
    dir: &Path,
    id: &str,
    opts: &Value,
    executable: impl FnOnce() -> io::Result<PathBuf>,
    question_owner:Option<&super::owner_binding::OwnerLaunchBinding>,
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
    row["info"]["status"] = json!("running");
    row["info"]["event"] = Value::Null;
    row["info"]["lastActivity"] = json!(at);
    // The helper inherits the locked file on stdin. No pipes to the runner survive exec.
    let mut cmd = Command::new(executable()?);
    crate::child_env::strip_owner_credentials(&mut cmd);
    cmd.env_remove(super::owner_binding::OWNER_BINDING_ENV);
    if let Some(binding)=question_owner{
        binding.forward_to_detached(&mut cmd).map_err(io::Error::other)?;
    }
    cmd.args(env::args_os().skip(1))
        .env(TASK, id)
        .process_group(0)
        .stdin(guard.try_clone()?)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let path = dir.join("session");
    atomic(&path, &row)?;
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            atomic(&path, &original)?;
            return Err(error);
        }
    };
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(receipt(&mid))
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
                || Ok(dir.join("missing")),
                None,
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

#[cfg(target_os = "linux")]
#[test]
fn detached_worker_receives_only_validated_owner_metadata_on_actual_spawn() {
    use crate::{adapters::claude::owner_binding::{install_verified_owner_metadata,OwnerLaunchBinding,OWNER_BINDING_ENV},
        auth::identity::{PrincipalId,VerifiedPrincipal},domain::address::{InstanceRef,NodeRef}};
    use std::os::unix::fs::PermissionsExt;
    let root=tempfile::tempdir().unwrap();
    let dir=root.path().join("worker");
    let original=json!({"info":{"status":"idle"},"messages":[]});
    create_dir_with(&dir,|path|atomic(path,&original)).unwrap();
    let exe=root.path().join("fake-worker");
    // Actual detached process, but only a local fixture writing the reserved
    // metadata. It never starts Claude or connects to an API.
    fs::write(&exe,format!(r#"#!/usr/bin/python3
import os,pathlib,signal
signal.alarm(5)
pathlib.Path(__file__).with_name("observed").write_text(os.environ.get("{}", "missing"))
"#,OWNER_BINDING_ENV)).unwrap();
    fs::set_permissions(&exe,fs::Permissions::from_mode(0o700)).unwrap();
    let instance=InstanceRef{node:NodeRef("fixture-host".into()),instance_id:"fixture-instance".into()};
    let verified=VerifiedPrincipal{id:PrincipalId("fixture-principal".into())};
    let mut metadata=vec![(OWNER_BINDING_ENV.into(),"profile-spoof".into())];
    install_verified_owner_metadata(&mut metadata,Some(&verified),&instance,true).unwrap();
    let launch_args=["--harness","claude","--node","fixture-host","--instance","fixture-instance"].map(str::to_owned);
    let binding=OwnerLaunchBinding::from_launch(Some(&metadata[0].1),&launch_args).unwrap().unwrap();
    send_with(&dir,"fixture",&json!({"message":"fixture","inputId":"fixture"}),
        ||Ok(exe.clone()),Some(&binding)).unwrap();
    // The existing inherited ownership lock is our completion witness, not a
    // time sleep or a guess based on an output file appearing.
    let finished=lock(&dir).unwrap();
    finished.lock().unwrap();
    let observed=fs::read_to_string(root.path().join("observed")).unwrap();
    assert_eq!(observed,metadata[0].1);
    assert!(!observed.contains("profile-spoof"));
}
