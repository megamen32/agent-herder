//! Recover at most one interrupted turn under its original receipt.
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

fn activity_timestamp(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        value
            .as_str()
            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
            .map(|timestamp| timestamp.timestamp_millis())
    })
}

fn recovered_status(
    event: Option<&str>, failure: bool, turn_ended: bool, activity_recent: bool,
) -> &'static str {
    if failure || event == Some("failed") { "failed" }
    else if turn_ended || event == Some("completed") { "idle" }
    else if activity_recent { "running" }
    else { "unknown" }
}

fn recovery(
    stopped: bool, gone: bool, resumed: bool, dead_ms: i64,
    resume_deaths: u8, advanced_since_resume: bool, terminal_failure: bool,
) -> Recovery {
    match (stopped, gone) {
        (true, _) => Recovery::Stop,
        (_, false) => Recovery::Wait,
        _ if terminal_failure => Recovery::Fail,
        _ if !resumed => if dead_ms < SETTLE_MS { Recovery::Wait } else { Recovery::Resume },
        _ if advanced_since_resume => Recovery::Resume,
        _ if dead_ms < SETTLE_MS => Recovery::Wait,
        _ if resume_deaths >= 3 => Recovery::Fail,
        _ => Recovery::Resume,
    }
}

#[test]
fn terminal_failure_wins_over_recent_activity() {
    for (event, failure, ended, recent, expected) in [
        (None, false, false, true, "running"),
        (None, false, false, false, "unknown"),
        (Some("failed"), false, false, true, "failed"),
        (None, true, false, true, "failed"),
        (Some("completed"), false, false, true, "idle"),
        (None, false, true, true, "idle"),
    ] {
        assert_eq!(recovered_status(event, failure, ended, recent), expected);
    }
}

#[test]
fn recovery_requires_a_dead_worker_and_one_unused_attempt() {
    for (stop, gone, tried, dead_ms, deaths, advanced, terminal_failure, expected) in [
        (true, true, false, 0, 0, false, false, Recovery::Stop),
        (true, true, true, SETTLE_MS, 3, false, false, Recovery::Stop),
        (false, false, false, SETTLE_MS, 0, false, false, Recovery::Wait),
        (false, false, true, SETTLE_MS, 0, false, false, Recovery::Wait),
        (false, true, false, SETTLE_MS - 1, 0, false, false, Recovery::Wait),
        (false, true, false, SETTLE_MS, 0, false, false, Recovery::Resume),
        (false, true, true, SETTLE_MS - 1, 0, false, false, Recovery::Wait),
        (false, true, true, SETTLE_MS, 0, false, false, Recovery::Resume),
        (false, true, true, SETTLE_MS, 2, false, false, Recovery::Resume),
        (false, true, true, SETTLE_MS, 3, false, false, Recovery::Fail),
        (false, true, true, 0, 3, true, false, Recovery::Resume),
        (false, true, true, SETTLE_MS, 0, true, true, Recovery::Fail),
    ] {
        assert_eq!(recovery(stop, gone, tried, dead_ms, deaths, advanced, terminal_failure), expected);
    }
}

pub(super) fn reconcile(
    resume_error: super::ResumeError, dir:&Path,guard:&File,question_owner:Option<&OwnerLaunchBinding>,registry:Option<&registry::Registry>,
)->io::Result<Value>{
    reconcile_with(resume_error,dir,guard,question_owner,registry,env::current_exe)
}

fn reconcile_with(
    resume_error: super::ResumeError, dir:&Path,guard:&File,question_owner:Option<&OwnerLaunchBinding>,registry:Option<&registry::Registry>,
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
        let resumed = row["resumed"] == true;
        let resume_deaths = row["resumeDeaths"].as_u64().unwrap_or(0).min(u8::MAX as u64) as u8;
        let activity_recent = row["resumeAt"].as_i64().is_some_and(|resume_at|
            activity_timestamp(&row["info"]["lastActivity"]).is_some_and(|activity| activity > resume_at));
        let prior_status = recovered_status(
            row["info"]["event"].as_str(),
            !row["info"]["failure"].is_null(),
            row["info"]["nativeLastTurn"]["status"].as_str().is_some_and(|status| status != "running"),
            activity_recent,
        );
        let terminal_failure = prior_status == "failed";
        let status = match (
            recovery(stopped, gone, resumed, dead_ms, resume_deaths, activity_recent, terminal_failure),
            resume_error(&row),
        ) {
            (Recovery::Wait, _) => {
                if gone && row["deadSince"].is_null() {
                    row["deadSince"] = json!(at);
                    atomic(&dir.join("session"), &row)?;
                }
                return Ok(row);
            }
            (Recovery::Stop, _) => "stopped",
            (Recovery::Fail, _) => "failed",
            (Recovery::Resume, Some(reason)) => { row["info"]["failure"] = json!(reason); "failed" }
            (Recovery::Resume, None) => {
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
                row["resumeAt"] = json!(at);
                row["resumeDeaths"] = json!(if activity_recent {
                    0
                } else if resumed {
                    resume_deaths.saturating_add(1)
                } else {
                    0
                });
                row["deadSince"] = Value::Null;
                atomic(&dir.join("session"), &row)?;
                match executable().map_err(SpawnFailure::BeforeSpawn).and_then(|exe|
                    launch(exe,row["info"]["id"].as_str().unwrap(),row["turn"].as_str().unwrap(),guard,
                        question_owner,resume_registry)){
                    Ok(())|Err(SpawnFailure::AfterSpawn(_))=>return Ok(row),
                    Err(SpawnFailure::BeforeSpawn(_))=>"failed",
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
        turns.retain(|dir|running(look(dir)));
        thread::sleep(std::time::Duration::from_millis(SETTLE_MS as u64));
    });
}

pub(super) fn snapshot(
    resume_error: super::ResumeError, dir:&Path,question_owner:Option<&OwnerLaunchBinding>,registry:Option<&registry::Registry>,
)->io::Result<Value>{
    let mut row = read(dir)?;
    if row["info"]["status"] == "running" {
        let guard = lock(dir)?;
        if guard.try_lock().is_ok() {
            row = reconcile(resume_error,dir,&guard,question_owner,registry)?;
        }
    }
    Ok(row)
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
    fn parses_last_activity_as_epoch_or_rfc3339() {
        assert_eq!(activity_timestamp(&json!(1_700_000_000_123_i64)), Some(1_700_000_000_123));
        assert_eq!(
            activity_timestamp(&json!("2023-11-14T22:13:20.123Z")),
            Some(1_700_000_000_123)
        );
        assert_eq!(activity_timestamp(&json!("not-a-timestamp")), None);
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
        assert_eq!(reconcile_with(|_|None,&dir,&guard,Some(&launch),None,impossible).unwrap(),original);
        let registry=registry::Registry::new(Arc::new(||{}));
        for candidate in [None,Some(&foreign)]{
            atomic(&dir.join("session"),&original).unwrap();
            let row=reconcile_with(|_|None,&dir,&guard,candidate,Some(&registry),impossible).unwrap();
            assert_eq!(row["info"]["status"],"unknown");
            assert_eq!(row["messages"][0]["unknown"],true);
            assert_eq!(row["turn"],turn);
        }
        let mut missing=original.clone();missing["process"]=Value::Null;
        atomic(&dir.join("session"),&missing).unwrap();
        let row=reconcile_with(|_|None,&dir,&guard,Some(&launch),Some(&registry),impossible).unwrap();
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
        let source=super::super::super::native_stream::tests::SCRIPT.replace("fixture-session",&id)
            .replace("fixture prompt","Your turn was cut off by a Herder restart. Continue where you left off.")
            .replace("i=read()","assert '--resume' in sys.argv and '--session-id' not in sys.argv\ni=read()");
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
        let row=reconcile_with(|_|None,&dir,&guard,Some(&launch),Some(&registry),||Ok(wrapper)).unwrap();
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
        let row=reconcile_with(|_|None,&dir,&guard,Some(&launch),Some(&registry),
            ||->io::Result<PathBuf>{panic!("old registry must not replay")}).unwrap();
        assert_eq!(row["info"]["status"],"unknown");
    }
}
