//! Recover an interrupted turn under its original receipt and the driver's budget.
use super::*;
use super::super::owner_binding::OwnerLaunchBinding;

#[derive(Debug, PartialEq)]
enum Recovery {
    Wait,
    Stop,
    Resume,
    Fail,
}

/// A herder restart may kill the CLI some seconds before the runner that looks
/// at it. A turn resumed in that moment is cut again and has no attempt left.
const SETTLE_MS: i64 = 5_000;

fn recovery(stopped: bool, gone: bool, remaining: bool, dead_ms: i64) -> Recovery {
    match (stopped, gone, remaining) {
        (true, _, _) => Recovery::Stop,
        (_, false, _) => Recovery::Wait,
        (_, _, false) => Recovery::Fail,
        _ if dead_ms < SETTLE_MS => Recovery::Wait,
        _ => Recovery::Resume,
    }
}

pub(in crate::adapters) fn recovery_attempts(row: &Value) -> u64 {
    row["recoveryAttempts"]
        .as_u64()
        .unwrap_or_else(|| u64::from(row["resumed"] == true))
}

#[test]
fn old_receipts_keep_their_attempt_count() {
    for (row, expected) in [(json!({}), 0), (json!({"resumed":true}), 1),
        (json!({"resumed":true, "recoveryAttempts":2}), 2)] {
        assert_eq!(recovery_attempts(&row), expected);
    }
}

#[test]
fn recovery_requires_a_dead_worker_and_an_unused_attempt() {
    for (stop, gone, tried, dead_ms, expected) in [
        (true, true, false, 0, Recovery::Stop),
        (true, true, true, SETTLE_MS, Recovery::Stop),
        (false, false, false, SETTLE_MS, Recovery::Wait),
        (false, false, true, SETTLE_MS, Recovery::Wait),
        (false, true, false, SETTLE_MS - 1, Recovery::Wait),
        (false, true, false, SETTLE_MS, Recovery::Resume),
        (false, true, true, 0, Recovery::Fail),
    ] {
        assert_eq!(recovery(stop, gone, !tried, dead_ms), expected);
    }
}

pub(super) fn reconcile(
    recovery_limit: u64, dir:&Path,guard:&File,question_owner:Option<&OwnerLaunchBinding>,registry:Option<&registry::Registry>,
)->io::Result<Value>{
    reconcile_with(recovery_limit,dir,guard,question_owner,registry,env::current_exe)
}

fn reconcile_with(
    recovery_limit: u64, dir:&Path,guard:&File,question_owner:Option<&OwnerLaunchBinding>,registry:Option<&registry::Registry>,
    executable:impl FnOnce()->io::Result<PathBuf>,
)->io::Result<Value>{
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
        let attempts = recovery_attempts(&row);
        let status = match recovery(stopped, gone, attempts < recovery_limit, dead_ms) {
            Recovery::Wait => {
                if gone && row["deadSince"].is_null() {
                    row["deadSince"] = json!(at);
                    atomic(&dir.join("session"), &row)?;
                }
                return Ok(row);
            }
            Recovery::Stop => "stopped",
            Recovery::Fail => {
                if recovery_limit == 2 {
                    row["info"]["failure"] = json!("FastAgent worker stopped after two recovery attempts");
                }
                "failed"
            }
            Recovery::Resume => {
                let id=row["info"]["id"].as_str().ok_or(io::ErrorKind::InvalidData)?;
                let turn=row["turn"].as_str().ok_or(io::ErrorKind::InvalidData)?;
                // Never downgrade an owned question turn to ordinary stdin.
                // Wait for the new verified owner's private registry to be
                // armed; do not adopt an old registry entry or guessed identity.
                let resume_registry=if row["questionOwner"].is_null(){
                    None
                }else{
                    let exact=question_owner.is_some_and(|owner|
                        serde_json::to_value(owner).is_ok_and(|value|value==row["questionOwner"]));
                    if !exact || row["process"].is_null(){
                        return unknown(dir,row);
                    }
                    let Some(registry)=registry else{return Ok(row);};
                    if registry.has_turn(id,turn)?{return unknown(dir,row);}
                    Some(registry)
                };
                // Keep the original prompt/receipt. Only a new authenticated
                // process generation may produce new native question forms.
                row["resumed"] = json!(true);
                row["recoveryAttempts"] = json!(attempts + 1);
                row["deadSince"] = Value::Null;
                atomic(&dir.join("session"), &row)?;
                match executable().map_err(SpawnFailure::BeforeSpawn).and_then(|exe|
                    launch(exe,row["info"]["id"].as_str().unwrap(),row["turn"].as_str().unwrap(),guard,
                        question_owner,resume_registry)){
                    Ok(())|Err(SpawnFailure::AfterSpawn(_))=>return Ok(row),
                    Err(SpawnFailure::BeforeSpawn(_)) if attempts + 1 < recovery_limit => return Ok(row),
                    Err(SpawnFailure::BeforeSpawn(_)) => {
                        if recovery_limit == 2 {
                            row["info"]["failure"] = json!("FastAgent worker could not start after two recovery attempts");
                        }
                        "failed"
                    }
                }
            }
        };
        row["info"]["status"] = json!(status);
        row["info"]["nativeLastTurn"]["status"] =
            json!(if stopped { "interrupted" } else { "failed" });
        atomic(&dir.join("session"), &row)?;
    }
    if row["info"]["status"] == "running" {return unknown(dir,row);}
    Ok(row)
}

fn unknown(dir:&Path,mut row:Value)->io::Result<Value>{
    row["info"]["status"] = json!("unknown");
    row["info"]["nativeLastTurn"] = Value::Null;
    mark_unknown(&mut row);
    atomic(&dir.join("session"), &row)?;
    Ok(row)
}

pub(super) fn mark_unknown(row: &mut Value) {
    let turn = row["turn"].clone();
    if let Some(message) = row["messages"]
        .as_array_mut()
        .and_then(|ms| ms.iter_mut().find(|m| m["id"] == turn))
    {
        message["unknown"] = json!(true);
    }
}

/// Look after the turns that run when a runner starts until each has ended, so
/// that a cut one goes on even if nobody asks about its session.
pub(super) fn follow(root:&Path,look:impl Fn(&Path)->io::Result<Value>+Send+'static){
    let running=|row:io::Result<Value>|row.is_ok_and(|row|row["info"]["status"]=="running");
    let mut turns:Vec<PathBuf>=fs::read_dir(root).into_iter().flatten().flatten()
        .map(|entry|entry.path()).filter(|dir|running(read(dir))).collect();
    thread::spawn(move||while !turns.is_empty(){
        // The watcher only recovers persisted running turns. Do not have it
        // compete with the next send just to observe an already settled row.
        turns.retain(|dir|running(read(dir)) && running(look(dir)));
        thread::sleep(std::time::Duration::from_millis(SETTLE_MS as u64));
    });
}

pub(super) fn snapshot(
    recovery_limit: u64, dir:&Path,question_owner:Option<&OwnerLaunchBinding>,registry:Option<&registry::Registry>,
)->io::Result<Value>{
    let guard = lock(dir)?;
    match guard.try_lock() {
        Ok(()) => reconcile(recovery_limit, dir, &guard, question_owner, registry),
        Err(fs::TryLockError::WouldBlock) => Ok(while_owned(read(dir)?)),
        Err(fs::TryLockError::Error(error)) => Err(error),
    }
}

/// A terminal row is durable before the detached owner drops the same lock
/// needed for the next send. Until then, expose the turn as still running.
fn while_owned(mut row: Value) -> Value {
    if row["info"]["status"] != "running" {
        row["info"]["status"] = json!("running");
        row["info"]["nativeLastTurn"] = row["turn"].as_str().map_or(Value::Null, |turn| {
            json!({"turnId":turn,"status":"running"})
        });
        row["info"]["event"] = Value::Null;
        row["info"]["failure"] = Value::Null;
    }
    row
}

#[test]
fn held_worker_lock_defers_terminal_status_and_metadata() {
    for (status, terminal) in [
        ("idle", json!({"turnId":"turn","status":"completed"})),
        ("failed", json!({"turnId":"turn","status":"failed"})),
        ("stopped", json!({"turnId":"turn","status":"interrupted"})),
        ("unknown", Value::Null),
    ] {
        let row = json!({"turn":"turn","info":{
            "status":status,"nativeLastTurn":terminal,"event":"completed","failure":"fixture"
        },"messages":["result"]});
        let projected = while_owned(row);
        assert_eq!(projected["info"], json!({
            "status":"running","nativeLastTurn":{"turnId":"turn","status":"running"},
            "event":null,"failure":null
        }));
        assert_eq!(projected["messages"], json!(["result"]));
        assert_eq!(while_owned(projected.clone()), projected);
    }
    let idle = json!({"info":{"status":"idle"}});
    assert!(while_owned(idle)["info"]["nativeLastTurn"].is_null());
}

#[cfg(target_os="linux")]
#[cfg(test)]
mod tests{
    use super::*;
    use crate::{
        adapters::claude::owner_binding::{install_verified_owner_metadata,OwnerLaunchBinding},
        auth::identity::{PrincipalId,VerifiedPrincipal},
        domain::address::{InstanceRef,NodeRef,SessionAddress},
    };
    use std::{collections::BTreeMap,os::unix::fs::PermissionsExt,sync::Arc,time::{Duration,Instant}};

    fn binding(owner:&VerifiedPrincipal,instance:&InstanceRef)->OwnerLaunchBinding{
        let mut metadata=vec![];
        install_verified_owner_metadata(&mut metadata,Some(owner),instance,true).unwrap();
        let args=["--harness","claude","--node",instance.node.0.as_str(),"--instance",instance.instance_id.as_str()].map(str::to_owned);
        OwnerLaunchBinding::from_launch(Some(&metadata[0].1),&args).unwrap().unwrap()
    }
    fn interrupted(root:&Path,id:&str,turn:&str,owner:&OwnerLaunchBinding)->Value{
        // Capture an actual synthetic child before reaping it; the recovery
        // boundary must prove that the recorded process is gone.
        let mut child=Command::new("/bin/sleep").arg("20").spawn().unwrap();
        let process=crate::process::capture_process(child.id(),"local").unwrap();
        child.kill().unwrap();child.wait().unwrap();
        json!({"info":{"id":id,"status":"running","cwd":root,"model":"fixture",
                "nativeLastTurn":{"turnId":turn,"status":"running"}},
            "turn":turn,"resumed":false,"deadSince":1,"process":process,"questionOwner":owner,
            "messages":[{"id":turn,"nativeMessageId":turn,"role":"user","text":"original prompt","inputId":"original-input"}]})
    }

    #[test]
    fn owned_recovery_does_not_fallback_without_exact_fresh_authority(){
        let root=tempfile::tempdir().unwrap();
        let id=uuid().unwrap();let turn=uuid().unwrap();
        let owner=VerifiedPrincipal{id:PrincipalId("owner".into())};
        let instance=InstanceRef{node:NodeRef("fixture-host".into()),instance_id:"fixture-instance".into()};
        let launch=binding(&owner,&instance);
        let foreign=binding(&VerifiedPrincipal{id:PrincipalId("foreign".into())},&instance);
        let original=interrupted(root.path(),&id,&turn,&launch);
        let dir=root.path().join(&id);
        create_dir_with(&dir,|path|atomic(path,&original)).unwrap();
        let guard=lock(&dir).unwrap();guard.lock().unwrap();
        let impossible=||->io::Result<PathBuf>{panic!("recovery must not spawn without the exact fresh owner")};
        assert_eq!(reconcile_with(1,&dir,&guard,Some(&launch),None,impossible).unwrap(),original);
        let registry=registry::Registry::new(Arc::new(||{}));
        for candidate in [None,Some(&foreign)]{
            atomic(&dir.join("session"),&original).unwrap();
            let row=reconcile_with(1,&dir,&guard,candidate,Some(&registry),impossible).unwrap();
            assert_eq!(row["info"]["status"],"unknown");
            assert_eq!(row["messages"][0]["unknown"],true);
            assert_eq!(row["turn"],turn);
        }
        let mut missing=original.clone();missing["process"]=Value::Null;
        atomic(&dir.join("session"),&missing).unwrap();
        let row=reconcile_with(1,&dir,&guard,Some(&launch),Some(&registry),impossible).unwrap();
        assert_eq!(row["info"]["status"],"unknown");
        assert_eq!(row["messages"][0]["unknown"],true);
    }

    #[test]
    fn owned_recovery_resumes_original_receipt_through_fresh_native_generation(){
        let root=tempfile::tempdir().unwrap();
        let id=uuid().unwrap();let turn=uuid().unwrap();
        let owner=VerifiedPrincipal{id:PrincipalId("fixture-principal".into())};
        let instance=InstanceRef{node:NodeRef("fixture-host".into()),instance_id:"fixture-instance".into()};
        let launch=binding(&owner,&instance);
        let original=interrupted(root.path(),&id,&turn,&launch);
        let dir=root.path().join(&id);
        create_dir_with(&dir,|path|atomic(path,&original)).unwrap();
        let template=root.path().join("cli-template");
        // The row has no conversation on disk, so the resumed turn starts it
        // over: `--session-id` with the original prompt, not a continue hint.
        let source=super::super::super::native_stream::tests::SCRIPT.replace("fixture-session",&id)
            .replace("fixture prompt","original prompt");
        fs::write(&template,source).unwrap();
        let wrapper=root.path().join("fixture-worker");
        let test_exe=env::current_exe().unwrap();
        let literal=|path:&Path|serde_json::to_string(path.to_str().unwrap()).unwrap();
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
        let registry=registry::Registry::new(Arc::new(||{}));
        let guard=lock(&dir).unwrap();guard.lock().unwrap();
        let row=reconcile_with(1,&dir,&guard,Some(&launch),Some(&registry),||Ok(wrapper)).unwrap();
        assert_eq!(row["resumed"],true);
        assert_eq!(row["turn"],turn);
        assert_eq!(row["messages"],original["messages"]);
        drop(guard);
        let address=SessionAddress{instance,native_session_id:id};
        let generation=registry.generation_for(&owner,&address,&turn).unwrap();
        let deadline=Instant::now()+Duration::from_secs(8);
        let question=loop{
            if let Some(q)=registry.pending(&owner,&address,&turn,&generation).unwrap().into_iter().next(){break q;}
            assert!(Instant::now()<deadline,"no fresh native question");
            thread::sleep(Duration::from_millis(10));
        };
        let selections=BTreeMap::from([("q1".to_owned(),vec!["Detailed".to_owned()])]);
        assert!(registry.answer(&owner,&address,&turn,"old-generation",&question.id,selections.clone()).is_err());
        registry.answer(&owner,&address,&turn,&generation,&question.id,selections).unwrap();
        while !registry.resolved(&owner,&address,&turn,&generation,&question.id).unwrap(){
            assert!(Instant::now()<deadline,"no exact typed receipt");
            thread::sleep(Duration::from_millis(10));
        }
        let guard=lock(&dir).unwrap();
        while guard.try_lock().is_err(){
            assert!(Instant::now()<deadline,"recovered worker did not finish");
            thread::sleep(Duration::from_millis(10));
        }
        let row=read(&dir).unwrap();
        assert_eq!(row["info"]["status"],"idle");
        assert_eq!(row["messages"][0],original["messages"][0]);
        // A retained old registry entry cannot be reused even if a stale row
        // happens to be observed again. No second process is spawned.
        atomic(&dir.join("session"),&original).unwrap();
        let row=reconcile_with(1,&dir,&guard,Some(&launch),Some(&registry),
            ||->io::Result<PathBuf>{panic!("old registry must not replay")}).unwrap();
        assert_eq!(row["info"]["status"],"unknown");
    }
}
