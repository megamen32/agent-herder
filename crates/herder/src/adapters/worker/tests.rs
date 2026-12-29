use super::*;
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
            send_with(claude::DRIVER.resume_error,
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
    send_with(claude::DRIVER.resume_error,&dir,"fixture",&json!({"message":"fixture","inputId":"fixture"}),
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
    let raw=env::var(owner_binding::OWNER_BINDING_ENV).unwrap();
    let args=["--harness","claude","--node","fixture-host","--instance","fixture-instance"].map(str::to_owned);
    let binding=owner_binding::OwnerLaunchBinding::from_launch(Some(&raw),&args).unwrap().unwrap();
    run_detached(&claude::DRIVER,Path::new(&dir),&id,"dontAsk",Some(&binding)).unwrap();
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
    fs::write(&template,native_stream::tests::SCRIPT.replace("fixture-session",&id)).unwrap();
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
os.execv({},[{},"--exact","adapters::worker::tests::owned_spawn_fixture_child","--nocapture"])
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
    let ack=send_with(claude::DRIVER.resume_error,&dir,&id,&json!({"message":"fixture prompt","inputId":"fixture-input"}),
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
        owner_ipc::OwnerDispatch::QueuedAwaitingChild);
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
    let raw=env::var(owner_binding::OWNER_BINDING_ENV).unwrap();
    let args=["--harness","claude","--node","fixture-host","--instance","fixture-instance"].map(str::to_owned);
    let binding=owner_binding::OwnerLaunchBinding::from_launch(Some(&raw),&args).unwrap().unwrap();
    if env::var_os(TASK).is_some(){
        serve_bound(&claude::DRIVER,PathBuf::from(root).join("herder-workers"),"dontAsk",Some(binding),io::sink()).unwrap();
    }else{
        // Fixture wrapper transfers protocol stdout to FD 3; libtest writes
        // human progress to stderr, never to the actual AHAP frame stream.
        use std::os::fd::FromRawFd;
        let flags=unsafe{libc::fcntl(3,libc::F_GETFD)};
        assert!(flags>=0&&unsafe{libc::fcntl(3,libc::F_SETFD,flags|libc::FD_CLOEXEC)}>=0);
        let output=unsafe{File::from_raw_fd(3)};
        let _=serve_bound(&claude::DRIVER,PathBuf::from(root).join("herder-workers"),"dontAsk",Some(binding),output);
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
    fs::write(&exe,format!("#!/usr/bin/python3\nimport os\nos.dup2(1,3,inheritable=True)\nos.dup2(2,1)\nos.execv({},[{},'--exact','adapters::worker::tests::owned_ahap_fixture_child','--nocapture'])\n",
        literal(&test_exe),literal(&test_exe))).unwrap();
    fs::set_permissions(&exe,fs::Permissions::from_mode(0o700)).unwrap();
    let script=native_stream::tests::SCRIPT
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
    assert!(client.call(private_questions::LIST,json!({})).is_err());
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
