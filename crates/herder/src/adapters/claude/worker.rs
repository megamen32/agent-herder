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
    time::{Duration, Instant},
};
pub(super) mod turn;
pub(super) mod registry;
mod private_stdio;
mod recovery;
pub(in crate::adapters) use recovery::recovery_attempts;
use recovery::{follow, follow_dir, mark_unknown, reconcile, snapshot};
use super::owner_ipc::SpawnFailure;
pub(in crate::adapters) use turn::cached_plan;
pub(in crate::adapters) use turn::{Outcome, ended, record_process, supervise};
/// What differs between the command line workers that share this runner.
pub(in crate::adapters) struct Driver {
    pub harness: &'static str,
    /// Variable that names the CLI's home; the sessions live below it.
    pub home: &'static str,
    pub default_model: &'static str,
    /// Characters of a model name besides letters and digits.
    pub punctuation: &'static [u8],
    /// Exact worker interruption diagnostic if recovery cannot launch.
    pub interruption_failure: Option<&'static str>,
    /// Run one turn: session folder, its row, permission mode, question channel.
    pub execute: fn(&Path, &mut Value, &str, Option<super::owner_ipc::ChildChannel>) -> io::Result<Outcome>,
}
const CLAUDE: Driver = Driver {
    harness: "claude",
    home: "CLAUDE_CONFIG_DIR",
    default_model: "sonnet",
    punctuation: b"._-:",
    interruption_failure: None,
    execute: turn::execute,
};

const MODE: &str = "CLAUDE_WORKER_PERMISSION_MODE";
pub(in crate::adapters) const TASK: &str = "HERDER_CLAUDE_TURN";
// A child forked by this process keeps a copy of the lock file's open file
// description between its fork and exec, so a try_lock can fail while no
// live turn holds the lock. That hold always clears within the exec window.
const LOCK_RETRY: Duration = Duration::from_millis(600);
const LOCK_RETRY_STEP: Duration = Duration::from_millis(10);
pub(in crate::adapters) fn uuid() -> io::Result<String> {
    Ok(fs::read_to_string("/proc/sys/kernel/random/uuid")?
        .trim()
        .to_owned())
}
pub(in crate::adapters) fn now() -> String {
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
    // Whole file at once: serde_json reads an unbuffered File byte by byte.
    Ok(serde_json::from_slice(&fs::read(dir.join("session"))?)?)
}
pub(in crate::adapters) fn atomic(path: &Path, value: &Value) -> io::Result<()> {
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
    let mode = env::var(MODE).map_err(|_| io::ErrorKind::InvalidInput)?;
    if !matches!(mode.as_str(), "dontAsk" | "acceptEdits") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    serve_driver(&CLAUDE,&mode,question_owner)
}

pub(in crate::adapters) fn serve_driver(driver:&Driver,mode:&str,question_owner:Option<super::owner_binding::OwnerLaunchBinding>)->io::Result<()>{
    let root = env::var_os(driver.home)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .ok_or(io::ErrorKind::InvalidInput)?
        .join("herder-workers");
    serve_bound(driver,root,mode,question_owner,io::stdout().lock())
}

fn serve_bound(driver:&Driver,root:PathBuf,mode:&str,question_owner:Option<super::owner_binding::OwnerLaunchBinding>,output:impl Write)->io::Result<()>{
    if let Ok(id) = env::var(TASK) {
        if !valid_id(&id) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        return run_detached(driver,&root.join(&id), &id, mode, question_owner.as_ref());
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root)?;
    let mut methods=vec![
        "init","createSession","listSessions","getSession","getCoordinationActiveTurnId",
        "getSessionMessages","sendMessage","stopSession","cancelTurn","getTranscript",
    ];
    if question_owner.is_some(){methods.push("subscribeEvents");}
    let mut profile=Profile::new(driver.harness,&methods).unwrap().with_delivery_modes(&["queue"]);
    if let Some(launch)=question_owner.as_ref(){
        profile=profile.with_launcher_caps(&["quotaFallback","statusFromSession","modelAtCreate","cancelByInput",
            super::private_questions::CAPABILITY,super::private_questions::PRIVATE_CAPABILITY]);
        let (dir,owner,interruption_failure)=(root.clone(),launch.clone(),driver.interruption_failure);
        let watch=move|registry:std::sync::Arc<registry::Registry>,active:std::sync::Arc<std::sync::atomic::AtomicBool>|
            follow(&dir,move|dir|snapshot(interruption_failure,dir,Some(&owner),
                active.load(std::sync::atomic::Ordering::Acquire).then_some(&*registry)));
        return private_stdio::serve(&profile,launch,output,watch,|call,registry| {
            invoke(driver,&root,call,Some(launch),registry).map_err(|_|Fault{
                code:-32000,message:"Worker state unavailable",data:None})
        });
    }
    profile=profile.with_launcher_caps(&["quotaFallback","statusFromSession","modelAtCreate","cancelByInput"]);
    let interruption_failure=driver.interruption_failure;
    follow(&root,move|dir|snapshot(interruption_failure,dir,None,None));
    stdio::serve(&profile,io::stdin().lock(),output,|call|{
        invoke(driver,&root,call,None,None).map_err(|_|Fault{
            code:-32000,message:"Worker state unavailable",data:None})
    })
}

fn run_detached(driver:&Driver,dir:&Path,id:&str,mode:&str,question_owner:Option<&super::owner_binding::OwnerLaunchBinding>)->io::Result<()> {
    let row=read(dir)?;
    let owner=if env::var_os(super::owner_ipc::FD_ENV).is_some(){
        let launch=question_owner.ok_or(io::ErrorKind::PermissionDenied)?;
        let turn=row["turn"].as_str().ok_or(io::ErrorKind::InvalidData)?;
        if row["info"]["id"]!=id || row["questionOwner"]!=serde_json::to_value(launch)? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let generation=env::var(super::owner_ipc::GENERATION_ENV).map_err(|_|io::ErrorKind::PermissionDenied)?;
        // Only detached invocation of our own authenticated launch may
        // adopt the anonymous inherited descriptor.
        let channel=unsafe{super::owner_ipc::ChildChannel::from_inherited(&launch.address(id.into()),turn,&generation)}?;
        if channel.dispatcher_scope().principal!=launch.principal_id(){
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Some(channel)
    }else{
        if !row["questionOwner"].is_null(){return Err(io::ErrorKind::PermissionDenied.into());}
        None
    };
    crate::process::durable_turn::initialize()?;
    turn::run(driver.execute, dir, mode, owner)
}

fn invoke(driver:&Driver,root: &Path, call: &Call,question_owner:Option<&super::owner_binding::OwnerLaunchBinding>,registry:Option<&registry::Registry>) -> io::Result<Value> {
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
                    let Ok(row) = snapshot(driver.interruption_failure,&entry.path(),question_owner,registry) else {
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
    if call.method() == "sendMessage" {
        return send_with(driver, &dir, id, opts, env::current_exe, question_owner, registry);
    }
    let mut row = if matches!(call.method(), "stopSession" | "cancelTurn") {
        read(&dir)?
    } else {
        snapshot(driver.interruption_failure,&dir,question_owner,registry)?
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
            request_stop(&dir, &row)?;
            Ok(json!({"ok":true}))
        }
        "cancelTurn" => {
            let input = call.params.input_message_id.as_deref();
            let cancelled = runs_input(&row, input);
            if cancelled {
                request_stop(&dir, &row)?;
            }
            Ok(json!({"sessionId":id,"inputMessageId":input,"cancelled":cancelled}))
        }
        _ => Ok(json!({"ok":false,"error":"No running turn"})),
    }
}

/// A stop names the input it means, so a late one never cuts the turn after it.
fn runs_input(row: &Value, input: Option<&str>) -> bool {
    input.is_some() && row["info"]["status"] == "running" && row["turn"].as_str() == input
}

#[test]
fn a_stop_cuts_only_the_input_it_names() {
    let row = |status: &str| json!({"turn":"now","info":{"status":status}});
    assert!(runs_input(&row("running"), Some("now")));
    assert!(!runs_input(&row("running"), Some("before")));
    assert!(!runs_input(&row("running"), None));
    assert!(!runs_input(&row("idle"), Some("now")));
}

fn request_stop(dir: &Path, row: &Value) -> io::Result<()> {
    fs::write(dir.join(format!("stop-{}", row["turn"].as_str().unwrap())), "")
}

fn send_with(
    driver:&Driver,
    dir: &Path,
    id: &str,
    opts: &Value,
    executable: impl FnOnce() -> io::Result<PathBuf>,
    question_owner:Option<&super::owner_binding::OwnerLaunchBinding>,
    registry: Option<&registry::Registry>,
) -> io::Result<Value> {
    let guard = lock(dir)?;
    let mut acquired = guard.try_lock().is_ok();
    let mut row = if acquired {
        reconcile(driver.interruption_failure,dir,&guard,question_owner,registry)?
    } else {
        read(dir)?
    };
    if !acquired
        && !matches!(row["info"]["status"].as_str(), Some("running"))
    {
        // A row that is not running has no live turn that could hold the
        // lock: the holder is a forked child's transient description copy,
        // not a busy worker. Wait out the exec window before "not idle";
        // a busy worker's row says running and is answered immediately.
        let deadline = Instant::now() + LOCK_RETRY;
        while Instant::now() < deadline {
            thread::sleep(LOCK_RETRY_STEP);
            if guard.try_lock().is_ok() {
                acquired = true;
                row = reconcile(driver.interruption_failure,dir,&guard,question_owner,registry)?;
                break;
            }
        }
    }
    let receipt = |mid: &Value| json!({"ok":true,"admitted":true,"nativeInputMessageId":mid,"sessionId":id,"harness":driver.harness});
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
    row["recoveryAttempts"] = json!(0);
    row["resumedAt"] = Value::Null;
    row["resumedFrames"] = Value::Null;
    row["resumedDeaths"] = json!(0);
    row["deadSince"] = Value::Null;
    row["process"] = Value::Null;
    // Only compare this inert binding with a fresh, protected launch after
    // a restart. It is not a credential or an answer authorization.
    row["questionOwner"]=serde_json::to_value(question_owner.filter(|_|registry.is_some()))?;
    row["info"]["status"] = json!("running");
    row["info"]["event"] = Value::Null;
    row["info"]["lastActivity"] = json!(at);
    let exe = executable()?;
    let path = dir.join("session");
    atomic(&path, &row)?;
    match launch(exe,id,mid.as_str().expect("UUID turn"),&guard,question_owner,registry) {
        // The runner looks after its own turn: a kill under a living runner
        // is resumed even if nobody asks about the session.
        Ok(())=>{follow_dir(dir);Ok(receipt(&mid))},
        Err(SpawnFailure::BeforeSpawn(error))=>{
            atomic(&path,&original)?;
            Err(error)
        }
        // A post-spawn IPC failure is not proof that native work did not
        // start. Never roll back the already admitted turn in that case.
        Err(SpawnFailure::AfterSpawn(error))=>Err(error),
    }
}

fn launch(
    exe:PathBuf,id:&str,turn:&str,guard:&File,
    question_owner:Option<&super::owner_binding::OwnerLaunchBinding>,
    registry:Option<&registry::Registry>,
)->Result<(),SpawnFailure>{
    // The detached helper inherits the locked file and, only on a verified
    // private launch, its fresh anonymous question channel.
    let mut cmd = Command::new(exe);
    crate::child_env::strip_owner_credentials(&mut cmd);
    cmd.env_remove(super::owner_binding::OWNER_BINDING_ENV);
    cmd.env_remove(super::owner_ipc::FD_ENV).env_remove(super::owner_ipc::GENERATION_ENV);
    if let Some(binding)=question_owner{
        binding.forward_to_detached(&mut cmd).map_err(io::Error::other)?;
    }
    cmd.args(env::args_os().skip(1))
        .env(TASK,id)
        .process_group(0)
        .stdin(guard.try_clone()?)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child=match (question_owner,registry){
        (Some(launch),Some(registry))=>{
            let generation=uuid()?;
            let (channel,mut child)=super::owner_ipc::OwnerChannel::spawn_for_launch(cmd,launch,id,turn,&generation)?;
            if let Err(error)=registry.register(id.into(),turn.into(),channel){
                // Registry rejection drops the channel. The actual child
                // observes EOF and reaps its CLI; preserve the admission.
                thread::spawn(move||{let _=child.wait();});
                return Err(SpawnFailure::AfterSpawn(error));
            }
            child
        }
        _=>cmd.spawn()?,
    };
    thread::spawn(move||{let _=child.wait();});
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
                &CLAUDE,
                &dir,
                "test",
                &json!({"message":"test","inputId":"once"}),
                || Ok(dir.join("missing")),
                None,
                None,
            )
            .is_err()
        );
        assert_eq!(read(&dir).unwrap(), original);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn forked_child_lock_copy_does_not_report_worker_not_idle() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("worker");
    let original = json!({"info":{"status":"idle"},"messages":[]});
    create_dir_with(&dir, |path| atomic(path, &original)).unwrap();
    // A child forked by this process between fork and exec keeps a copy of
    // the locked lock-file description, so the next send's try_lock fails
    // while the row is idle. Hand a locked copy to a real child to hold the
    // window open: the send must wait it out, never answer "Worker not idle".
    let guard = lock(&dir).unwrap();
    guard.lock().unwrap();
    let mut child = Command::new("sleep")
        .arg("0.3")
        .stdin(Stdio::from(guard.try_clone().unwrap()))
        .spawn()
        .unwrap();
    drop(guard);
    assert!(
        send_with(
            &CLAUDE,
            &dir,
            "test",
            &json!({"message":"test","inputId":"once"}),
            || Ok(dir.join("missing")),
            None,
            None,
        )
        .is_err()
    );
    assert_eq!(read(&dir).unwrap(), original);
    child.wait().unwrap();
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
    send_with(&CLAUDE,&dir,"fixture",&json!({"message":"fixture","inputId":"fixture"}),
        ||Ok(exe.clone()),Some(&binding),None).unwrap();
    // The existing inherited ownership lock is our completion witness, not a
    // time sleep or a guess based on an output file appearing.
    let finished=lock(&dir).unwrap();
    finished.lock().unwrap();
    let observed=fs::read_to_string(root.path().join("observed")).unwrap();
    assert_eq!(observed,metadata[0].1);
    assert!(!observed.contains("profile-spoof"));
}

#[cfg(target_os = "linux")]
#[test]
fn owned_spawn_fixture_child() {
    // The test runner is explicitly exec'ed by the synthetic wrapper below.
    let Ok(dir)=env::var("HERDER_CLAUDE_OWNED_SPAWN_FIXTURE") else{return;};
    let id=env::var(TASK).unwrap();
    let raw=env::var(super::owner_binding::OWNER_BINDING_ENV).unwrap();
    let args=["--harness","claude","--node","fixture-host","--instance","fixture-instance"].map(str::to_owned);
    let binding=super::owner_binding::OwnerLaunchBinding::from_launch(Some(&raw),&args).unwrap().unwrap();
    run_detached(&CLAUDE,Path::new(&dir),&id,"dontAsk",Some(&binding)).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn actual_send_admission_attaches_owned_registry_and_native_answer() {
    use crate::{adapters::claude::owner_binding::{install_verified_owner_metadata,OwnerLaunchBinding},
        auth::identity::{PrincipalId,VerifiedPrincipal},domain::address::{InstanceRef,NodeRef,SessionAddress}};
    use std::{collections::BTreeMap,os::unix::fs::PermissionsExt,sync::{Arc,atomic::{AtomicUsize,Ordering}},time::{Duration,Instant}};
    let root=tempfile::tempdir().unwrap();
    let id=uuid().unwrap();
    let dir=root.path().join(&id);
    let original=json!({"info":{"status":"idle","id":id,"cwd":root.path(),"model":"fixture"},"messages":[]});
    create_dir_with(&dir,|path|atomic(path,&original)).unwrap();
    let template=root.path().join("cli-template");
    fs::write(&template,super::native_stream::tests::SCRIPT.replace("fixture-session",&id)).unwrap();
    let wrapper=root.path().join("fixture-worker");
    let test_exe=env::current_exe().unwrap();
    let literal=|path:&Path|serde_json::to_string(path.to_str().unwrap()).unwrap();
    // Real send_with spawn, inherited ownership lock + anonymous FD. The
    // fixture wrapper supplies only synthetic CLI code and execs our actual
    // detached entry boundary inside a separate test process.
    fs::write(&wrapper,format!(r##"#!/usr/bin/python3
import os,pathlib,signal
signal.alarm(12)
dir=pathlib.Path({})
cli=dir.parent/"fake-cli"
source=pathlib.Path({}).read_text().replace("fixture-connection",os.environ["HERDER_CLAUDE_QUESTION_GENERATION"])
cli.write_text("#!/usr/bin/python3\n"+source)
cli.chmod(0o700)
os.environ["CLAUDE_BIN"]=str(cli)
os.environ["HERDER_CLAUDE_OWNED_SPAWN_FIXTURE"]=str(dir)
os.execv({},[{},"--exact","adapters::claude::worker::owned_spawn_fixture_child","--nocapture"])
"##,literal(&dir),literal(&template),literal(&test_exe),literal(&test_exe))).unwrap();
    fs::set_permissions(&wrapper,fs::Permissions::from_mode(0o700)).unwrap();
    let instance=InstanceRef{node:NodeRef("fixture-host".into()),instance_id:"fixture-instance".into()};
    let owner=VerifiedPrincipal{id:PrincipalId("fixture-principal".into())};
    let mut metadata=vec![];
    install_verified_owner_metadata(&mut metadata,Some(&owner),&instance,true).unwrap();
    let args=["--harness","claude","--node","fixture-host","--instance","fixture-instance"].map(str::to_owned);
    let binding=OwnerLaunchBinding::from_launch(Some(&metadata[0].1),&args).unwrap().unwrap();
    let address=SessionAddress{instance,native_session_id:id.clone()};
    let changes=Arc::new(AtomicUsize::new(0));
    let observed=Arc::clone(&changes);
    let registry=registry::Registry::new(Arc::new(move||{observed.fetch_add(1,Ordering::Relaxed);}));
    let ack=send_with(&CLAUDE,&dir,&id,&json!({"message":"fixture prompt","inputId":"fixture-input"}),
        ||Ok(wrapper.clone()),Some(&binding),Some(&registry)).unwrap();
    assert_eq!(ack["admitted"],true);
    let turn=ack["nativeInputMessageId"].as_str().unwrap();
    let generation=registry.generation_for(&owner,&address,turn).unwrap();
    let deadline=Instant::now()+Duration::from_secs(8);
    let question=loop{
        if let Some(question)=registry.pending(&owner,&address,turn,&generation).unwrap().into_iter().next(){break question;}
        assert!(Instant::now()<deadline,"no native question from actual worker");
        thread::sleep(Duration::from_millis(10));
    };
    let foreign=VerifiedPrincipal{id:PrincipalId("foreign".into())};
    let selections=BTreeMap::from([("q1".to_owned(),vec!["Detailed".to_owned()])]);
    assert!(registry.generation_for(&foreign,&address,turn).is_err());
    assert!(registry.answer(&foreign,&address,turn,&generation,&question.id,selections.clone()).is_err());
    assert!(registry.answer(&owner,&address,turn,"wrong-generation",&question.id,selections.clone()).is_err());
    assert_eq!(registry.answer(&owner,&address,turn,&generation,&question.id,selections.clone()).unwrap(),
        super::owner_ipc::OwnerDispatch::QueuedAwaitingChild);
    assert!(registry.answer(&owner,&address,turn,&generation,&question.id,selections).is_err());
    while !registry.resolved(&owner,&address,turn,&generation,&question.id).unwrap(){
        assert!(Instant::now()<deadline,"no exact typed receipt");
        thread::sleep(Duration::from_millis(10));
    }
    let guard=lock(&dir).unwrap();
    while guard.try_lock().is_err(){
        assert!(Instant::now()<deadline,"detached worker did not finish");
        thread::sleep(Duration::from_millis(10));
    }
    let row=read(&dir).unwrap();
    assert_eq!(row["info"]["status"],"idle");
    assert_eq!(row["messages"].as_array().unwrap().last().unwrap()["text"],"fixture answer");
    assert!(changes.load(Ordering::Relaxed)>=3);
}

#[cfg(target_os="linux")]
#[test]
fn owned_ahap_fixture_child(){
    let Ok(root)=env::var("HERDER_CLAUDE_AHAP_FIXTURE") else{return;};
    let raw=env::var(super::owner_binding::OWNER_BINDING_ENV).unwrap();
    let args=["--harness","claude","--node","fixture-host","--instance","fixture-instance"].map(str::to_owned);
    let binding=super::owner_binding::OwnerLaunchBinding::from_launch(Some(&raw),&args).unwrap().unwrap();
    if env::var_os(TASK).is_some(){
        serve_bound(&CLAUDE,PathBuf::from(root).join("herder-workers"),"dontAsk",Some(binding),io::sink()).unwrap();
    }else{
        // Fixture wrapper transfers protocol stdout to FD 3; libtest writes
        // human progress to stderr, never to the actual AHAP frame stream.
        use std::os::fd::FromRawFd;
        let flags=unsafe{libc::fcntl(3,libc::F_GETFD)};
        assert!(flags>=0&&unsafe{libc::fcntl(3,libc::F_SETFD,flags|libc::FD_CLOEXEC)}>=0);
        let output=unsafe{File::from_raw_fd(3)};
        let _=serve_bound(&CLAUDE,PathBuf::from(root).join("herder-workers"),"dontAsk",Some(binding),output);
    }
}

#[cfg(target_os="linux")]
#[tokio::test]
async fn verified_private_ahap_owns_actual_worker_and_native_answer(){
    use crate::{adapters::{ahap::{AhapClient,AhapConfig},claude::owner_binding::install_verified_owner_metadata},
        auth::identity::{PrincipalId,VerifiedPrincipal},domain::address::{InstanceRef,NodeRef,SessionAddress}};
    use std::{collections::BTreeMap,os::unix::fs::PermissionsExt,time::{Duration,Instant}};
    let root=tempfile::tempdir().unwrap();
    let exe=root.path().join("herder_claude_ahap");
    let cli=root.path().join("fixture-cli");
    let test_exe=env::current_exe().unwrap();
    let literal=|path:&Path|serde_json::to_string(path.to_str().unwrap()).unwrap();
    // Only a synthetic Rust subprocess, no real Claude or credentials.
    fs::write(&exe,format!("#!/usr/bin/python3\nimport os\nos.dup2(1,3,inheritable=True)\nos.dup2(2,1)\nos.execv({},[{},'--exact','adapters::claude::worker::owned_ahap_fixture_child','--nocapture'])\n",
        literal(&test_exe),literal(&test_exe))).unwrap();
    fs::set_permissions(&exe,fs::Permissions::from_mode(0o700)).unwrap();
    let script=super::native_stream::tests::SCRIPT
        .replace("herder-initialize-fixture-connection","PLACEHOLDER")
        .replace("\"request_id\":\"PLACEHOLDER\"","\"request_id\":i[\"request_id\"]")
        .replace("i=read()","i=read()\nassert i['request_id'].startswith('herder-initialize-')")
        .replace("u=read()","u=read()\nsession=u['session_id']")
        .replace("\"fixture-session\"","session");
    fs::write(&cli,format!("#!/usr/bin/python3\n{script}")).unwrap();
    fs::set_permissions(&cli,fs::Permissions::from_mode(0o700)).unwrap();
    let owner=VerifiedPrincipal{id:PrincipalId("fixture-principal".into())};
    let instance=InstanceRef{node:NodeRef("fixture-host".into()),instance_id:"fixture-instance".into()};
    let mut env=vec![("HERDER_CLAUDE_AHAP_FIXTURE".into(),root.path().to_string_lossy().into_owned()),
        ("CLAUDE_BIN".into(),cli.to_string_lossy().into_owned())];
    install_verified_owner_metadata(&mut env,Some(&owner),&instance,true).unwrap();
    let config=AhapConfig{instance_id:instance.instance_id.clone(),harness:"claude".into(),executable:exe,
        args:["--harness","claude","--node","fixture-host","--instance","fixture-instance"].map(str::to_owned).to_vec(),
        cwd:root.path().to_owned(),env,timeout:Duration::from_secs(5)};
    let mut watch=crate::mcp::catalog_watch::question_changes();
    let client=AhapClient::open_owned_claude_question_runner(config,Duration::from_secs(7),None,&owner,&instance).unwrap();
    assert!(client.call(super::private_questions::LIST,json!({})).is_err());
    let foreign=VerifiedPrincipal{id:PrincipalId("foreign".into())};
    assert!(client.owned_claude_questions(&foreign,&instance).is_err());
    let created=client.call("createSession",json!({"options":{"name":"Fixture","cwd":root.path(),"model":"fixture"}})).unwrap();
    let id=created["id"].as_str().unwrap().to_owned();
    let address=SessionAddress{instance:instance.clone(),native_session_id:id.clone()};
    let ack=client.call("sendMessage",json!({"id":id,"options":{"message":"fixture prompt","inputId":"fixture-input"}})).unwrap();
    assert_eq!(ack["ok"],true);
    tokio::time::timeout(Duration::from_secs(5),watch.changed()).await.unwrap().unwrap();
    let deadline=Instant::now()+Duration::from_secs(5);
    let question=loop{
        let list=client.owned_claude_questions(&owner,&instance).unwrap();
        if let Some(row)=list["questions"].as_array().unwrap().first(){
            assert_eq!(row["native_session_id"],id);
            break row["question"]["id"].as_str().unwrap().to_owned();
        }
        assert!(Instant::now()<deadline);
        thread::sleep(Duration::from_millis(10));
    };
    let answers=BTreeMap::from([("q1".into(),vec!["Detailed".into()])]);
    assert!(client.owned_claude_question_answer(&foreign,&address,&question,answers.clone()).is_err());
    let wrong=SessionAddress{instance:instance.clone(),native_session_id:"foreign-session".into()};
    assert!(client.owned_claude_question_answer(&owner,&wrong,&question,answers.clone()).is_err());
    assert!(client.owned_claude_question_answer(&owner,&address,&question,answers.clone()).unwrap());
    assert!(client.owned_claude_question_answer(&owner,&address,&question,answers).is_err());
}
#[cfg(all(test, target_os = "linux"))]
#[path = "worker/read_tests.rs"]
mod read_tests;
