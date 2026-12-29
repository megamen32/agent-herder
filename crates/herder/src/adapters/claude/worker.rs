//! Durable CLI workers. Each turn owns its lock across runner replacement.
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
#[path = "../fast_agent/worker.rs"]
mod fast_agent;
#[path = "worker/owner_binding.rs"]
pub mod owner_binding;
#[cfg(unix)]
#[path = "worker/owner_ipc.rs"]
pub mod owner_ipc;
#[path = "worker/native_stream.rs"]
pub mod native_stream;
pub(super) use fast_agent::{HARNESS as FAST_AGENT, serve as serve_fast_agent};

pub fn runner_args(args: &[String], harness: &str) -> bool {
    args.len() == 6
        && args
            .chunks(2)
            .all(|pair| matches!(pair[0].as_str(), "--harness" | "--node" | "--instance"))
        && args
            .chunks(2)
            .any(|pair| pair[0] == "--harness" && pair[1] == harness)
}
use std::time::Duration;
type ResumeError = fn(&Value) -> Option<&'static str>;
struct Driver {
    resume_error: ResumeError,
    harness: &'static str,
    home: &'static str,
    default_model: &'static str,
    punctuation: &'static [u8],
    execute:
        fn(&Path, &mut Value, &Path, &str, Option<owner_ipc::ChildChannel>) -> io::Result<Outcome>,
}

pub mod native_stream;
pub mod owner_binding;
pub mod owner_ipc;
mod private_stdio;
mod recovery;
mod registry;
use super::claude::private_questions;
use owner_ipc::SpawnFailure;
use recovery::{mark_unknown, reconcile, snapshot};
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

pub(in crate::adapters) fn transcript(messages: &[Value]) -> Value {
    json!(
        messages
            .iter()
            .map(|m| {
                let role = if m["role"] == "user" {
                    "User"
                } else {
                    "Assistant"
                };
                format!(
                    "{role}: {}",
                    m["text"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(2000)
                        .collect::<String>()
                )
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    )
}

fn serve(driver: Driver) -> io::Result<()> {
    let root = env::var_os(driver.home)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .ok_or(io::ErrorKind::InvalidInput)?
        .join("herder-workers");
    serve_bound(&driver, root, "", None, io::stdout().lock())
}
fn serve_bound(
    driver: &Driver,
    root: PathBuf,
    mode: &str,
    question_owner: Option<owner_binding::OwnerLaunchBinding>,
    output: impl Write,
) -> io::Result<()> {
    if let Ok(id) = env::var(TASK) {
        if !valid_id(&id) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        return run_detached(driver, &root.join(&id), &id, mode, question_owner.as_ref());
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root)?;
    let mut methods = vec![
        "init",
        "createSession",
        "listSessions",
        "getSession",
        "getCoordinationActiveTurnId",
        "getSessionMessages",
        "sendMessage",
        "stopSession",
        "getTranscript",
    ];
    if question_owner.is_some() {
        methods.push("subscribeEvents");
    }
    let mut profile = Profile::new(driver.harness, &methods)
        .unwrap()
        .with_delivery_modes(&["queue"]);
    if let Some(launch) = question_owner.as_ref() {
        profile = profile.with_launcher_caps(&[
            "quotaFallback",
            "statusFromSession",
            "modelAtCreate",
            private_questions::CAPABILITY,
            private_questions::PRIVATE_CAPABILITY,
        ]);
        return private_stdio::serve(&profile, launch, output, |call, registry| {
            invoke(driver, &root, call, Some(launch), registry).map_err(|_| Fault {
                code: -32000,
                message: "Worker state unavailable",
                data: None,
            })
        });
    }
    profile = profile.with_launcher_caps(&["quotaFallback", "statusFromSession", "modelAtCreate"]);
    stdio::serve(&profile, io::stdin().lock(), output, |call| {
        invoke(driver, &root, call, None, None).map_err(|_| Fault {
            code: -32000,
            message: "Worker state unavailable",
            data: None,
        })
    })
}

fn run_detached(
    driver: &Driver,
    dir: &Path,
    id: &str,
    mode: &str,
    question_owner: Option<&owner_binding::OwnerLaunchBinding>,
) -> io::Result<()> {
    let row = read(dir)?;
    let owner = if env::var_os(owner_ipc::FD_ENV).is_some() {
        let launch = question_owner.ok_or(io::ErrorKind::PermissionDenied)?;
        let turn = row["turn"].as_str().ok_or(io::ErrorKind::InvalidData)?;
        if row["info"]["id"] != id || row["questionOwner"] != serde_json::to_value(launch)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let generation =
            env::var(owner_ipc::GENERATION_ENV).map_err(|_| io::ErrorKind::PermissionDenied)?;
        // Only detached invocation of our own authenticated launch may
        // adopt the anonymous inherited descriptor.
        let channel = unsafe {
            owner_ipc::ChildChannel::from_inherited(&launch.address(id.into()), turn, &generation)
        }?;
        if channel.dispatcher_scope().principal != launch.principal_id() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Some(channel)
    } else {
        if !row["questionOwner"].is_null() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        None
    };
    run(dir, driver, mode, owner)
}

fn invoke(
    driver: &Driver,
    root: &Path,
    call: &Call,
    question_owner: Option<&owner_binding::OwnerLaunchBinding>,
    registry: Option<&registry::Registry>,
) -> io::Result<Value> {
    let opts = call.params.options.as_ref().unwrap_or(&Value::Null);
    let id = call.params.id.as_deref().unwrap_or_default();
    match call.method() {
        "init" | "subscribeEvents" => return Ok(Value::Null),
        "createSession" => {
            let model = opts["model"].as_str().unwrap_or(driver.default_model);
            if model.is_empty()
                || model.starts_with('-')
                || !model
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || driver.punctuation.contains(&b))
                || !Path::new(opts["cwd"].as_str().unwrap_or_default()).is_dir()
            {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            let id = uuid()?;
            let dir = root.join(&id);
            let info = json!({"id":id,"harness":driver.harness,"hostId":env::var("HERDER_HOST_ID").unwrap_or_else(|_|"local".into()),"title":opts["name"],"cwd":opts["cwd"],"model":model,"status":"idle","needsPermission":false,"lastActivity":now()});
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
                    let Ok(row) =
                        snapshot(driver.resume_error, &entry.path(), question_owner, registry)
                    else {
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
        snapshot(driver.resume_error, &dir, question_owner, registry)?
    };
    match call.method() {
        "getSession" => Ok(row["info"].take()),
        "getCoordinationActiveTurnId" if row["info"]["status"] == "running" => {
            Ok(row["turn"].take())
        }
        "getCoordinationActiveTurnId" => Ok(Value::Null),
        "getTranscript" => Ok(transcript(row["messages"].as_array().unwrap())),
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
        "sendMessage" => send_with(
            driver.resume_error,
            &dir,
            id,
            opts,
            env::current_exe,
            question_owner,
            registry,
        ),
        _ => Ok(json!({"ok":false,"error":"No running turn"})),
    }
}

fn send_with(
    resume_error: ResumeError,
    dir: &Path,
    id: &str,
    opts: &Value,
    executable: impl FnOnce() -> io::Result<PathBuf>,
    question_owner: Option<&owner_binding::OwnerLaunchBinding>,
    registry: Option<&registry::Registry>,
) -> io::Result<Value> {
    let guard = lock(dir)?;
    let acquired = guard.try_lock().is_ok();
    let mut row = if acquired {
        reconcile(resume_error, dir, &guard, question_owner, registry)?
    } else {
        read(dir)?
    };
    let harness = row["info"]["harness"].clone();
    let receipt = |mid: &Value| json!({"ok":true,"admitted":true,"nativeInputMessageId":mid,"sessionId":id,"harness":harness});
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
    row["process"] = Value::Null;
    // Only compare this inert binding with a fresh, protected launch after
    // a restart. It is not a credential or an answer authorization.
    row["questionOwner"] = serde_json::to_value(question_owner.filter(|_| registry.is_some()))?;
    row["info"]["status"] = json!("running");
    row["info"]["event"] = Value::Null;
    row["info"]["lastActivity"] = json!(at);
    let exe = executable()?;
    let path = dir.join("session");
    atomic(&path, &row)?;
    match launch(
        exe,
        id,
        mid.as_str().expect("UUID turn"),
        &guard,
        question_owner,
        registry,
    ) {
        Ok(()) => Ok(receipt(&mid)),
        Err(SpawnFailure::BeforeSpawn(error)) => {
            atomic(&path, &original)?;
            Err(error)
        }
        // A post-spawn IPC failure is not proof that native work did not
        // start. Never roll back the already admitted turn in that case.
        Err(SpawnFailure::AfterSpawn(error)) => Err(error),
    }
}

fn launch(
    exe: PathBuf,
    id: &str,
    turn: &str,
    guard: &File,
    question_owner: Option<&owner_binding::OwnerLaunchBinding>,
    registry: Option<&registry::Registry>,
) -> Result<(), SpawnFailure> {
    // The detached helper inherits the locked file and, only on a verified
    // private launch, its fresh anonymous question channel.
    let mut cmd = Command::new(exe);
    crate::child_env::strip_owner_credentials(&mut cmd);
    cmd.env_remove(owner_binding::OWNER_BINDING_ENV);
    cmd.env_remove(owner_ipc::FD_ENV)
        .env_remove(owner_ipc::GENERATION_ENV);
    if let Some(binding) = question_owner {
        binding
            .forward_to_detached(&mut cmd)
            .map_err(io::Error::other)?;
    }
    cmd.args(env::args_os().skip(1))
        .env(TASK, id)
        .process_group(0)
        .stdin(guard.try_clone()?)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = match (question_owner, registry) {
        (Some(launch), Some(registry)) => {
            let generation = uuid()?;
            let (channel, mut child) =
                owner_ipc::OwnerChannel::spawn_for_launch(cmd, launch, id, turn, &generation)?;
            if let Err(error) = registry.register(id.into(), turn.into(), channel) {
                // Registry rejection drops the channel. The actual child
                // observes EOF and reaps its CLI; preserve the admission.
                thread::spawn(move || {
                    let _ = child.wait();
                });
                return Err(SpawnFailure::AfterSpawn(error));
            }
            child
        }
        _ => cmd.spawn()?,
    };
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[derive(Default, Debug, PartialEq)]
enum Outcome {
    #[default]
    Unknown,
    Answer(String),
    Quota(Option<i64>),
    Failed(String),
    Stopped,
}
fn prompt(row: &Value) -> &str {
    if row["resumed"] == true {
        "Your turn was cut off by a Herder restart. Continue where you left off."
    } else {
        row["messages"].as_array().unwrap().last().unwrap()["text"]
            .as_str()
            .unwrap()
    }
}

fn record_process(dir: &Path, row: &Value, child: &mut std::process::Child) -> io::Result<()> {
    let mut running = row.clone();
    crate::process::capture_process(child.id(), "local")
        .and_then(|process| {
            running["process"] = json!(process);
            atomic(&dir.join("session"), &running)
        })
        .inspect_err(|_| {
            let _ = child.kill();
            let _ = child.wait();
        })
}

fn supervise(mut child: std::process::Child, stop: &Path) -> io::Result<std::process::ExitStatus> {
    while !stop.exists() && !crate::process::child_exited_without_reap(child.id())? {
        thread::sleep(Duration::from_millis(50));
    }
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    child.wait()
}
fn run(
    dir: &Path,
    driver: &Driver,
    mode: &str,
    owner: Option<owner_ipc::ChildChannel>,
) -> io::Result<()> {
    let mut row = read(dir)?;
    if row["info"]["status"] != "running" {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let stop = dir.join(format!("stop-{}", row["turn"].as_str().unwrap()));
    let result = if stop.exists() {
        Outcome::Stopped
    } else {
        (driver.execute)(dir, &mut row, &stop, mode, owner).unwrap_or_default()
    };
    let outcome = if stop.exists() {
        Outcome::Stopped
    } else {
        result
    };
    let at = now();
    let status = match outcome {
        Outcome::Answer(text) => {
            let message = json!({"id":uuid()?,"sessionId":row["info"]["id"],"role":"assistant","text":text,"timestamp":at,"endTurn":true,"completionStatus":"finished_successfully"});
            row["messages"].as_array_mut().unwrap().push(message);
            row["info"]["event"] = json!("completed");
            "idle"
        }
        Outcome::Unknown | Outcome::Quota(_) if row["resumed"] == true => "failed",
        Outcome::Quota(reset) => {
            row["info"]["failure"] =
                json!(json!({"message":"quota exhausted","resetsAt":reset}).to_string());
            "failed"
        }
        Outcome::Failed(text) => {
            row["info"]["failure"] = json!(text);
            "failed"
        }
        Outcome::Unknown => {
            mark_unknown(&mut row);
            "unknown"
        }
        Outcome::Stopped => "stopped",
    };
    row["info"]["lastActivity"] = json!(at);
    row["info"]["nativeLastTurn"]["status"] = json!(match status {
        "idle" => "completed",
        "stopped" => "interrupted",
        other => other,
    });
    row["info"]["status"] = json!(status);
    atomic(&dir.join("session"), &row)
}

#[cfg(test)]
mod tests;
