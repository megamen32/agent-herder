//! An invalidation notice on the verified owner's already-owned AHAP
//! connection. No question content, native id, permission or authorization is
//! carried in the event; the owner question resource re-reads independently.
use serde_json::{Value,json};
use std::sync::atomic::{AtomicBool,Ordering};

pub(super) const CAPABILITY:&str="nativeQuestionInvalidationV1";

/// All JSON-RPC event notifications belong to the event path, never to the
/// bounded response queue. Unknown events are consumed without effects.
fn event_frame(frame:&Value)->bool{
    frame["jsonrpc"]=="2.0" && frame.get("id").is_none() && frame["method"]=="event"
}
fn exact_invalidation(frame:&Value)->bool{
    frame.as_object().is_some_and(|object|object.len()==3)
        &&frame["params"]==json!({"kind":"session.updated","harness":"claude","nativeType":"human_question.invalidated"})
}
fn consume_with(frame:&Value,armed:bool,notify:impl FnOnce())->bool{
    if !event_frame(frame){return false;}
    if armed&&exact_invalidation(frame){notify();}
    true
}

pub(super) fn consume(frame:&Value,armed:&AtomicBool)->bool{
    consume_with(frame,armed.load(Ordering::Acquire),crate::mcp::catalog_watch::question_changed)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[cfg(unix)]
    fn fixture(unsolicited:bool)->(tempfile::TempDir,super::super::AhapConfig,
        crate::auth::identity::VerifiedPrincipal,crate::domain::address::InstanceRef){
        use crate::{adapters::{ahap::AhapConfig,claude::owner_binding::install_verified_owner_metadata},
            auth::identity::{PrincipalId,VerifiedPrincipal},domain::address::{InstanceRef,NodeRef}};
        use std::{fs,os::unix::fs::PermissionsExt,time::Duration};
        let dir=tempfile::tempdir().unwrap();
        let executable=dir.path().join("herder_claude_ahap");
        let script=r#"#!/usr/bin/python3
import json,sys,os,signal
signal.alarm(12)
def send(v): print(json.dumps(v),flush=True)
def reply(r,result): send({"jsonrpc":"2.0","id":r["id"],"result":result})
def event(params): send({"jsonrpc":"2.0","method":"event","params":params})
exact={"kind":"session.updated","harness":"claude","nativeType":"human_question.invalidated"}
def burst():
    for _ in range(80): event({"kind":"message.updated","harness":"claude"})
    event(dict(exact,harness="foreign"))
    event(dict(exact,data={"private":"fixture"}))
    event(exact)
for line in sys.stdin:
    r=json.loads(line)
    m=r["method"]
    if m=="initialize":
        if os.environ.get("FIXTURE_UNSOLICITED")=="1": burst()
        owned="HERDER_CLAUDE_QUESTION_OWNER_BINDING" in os.environ
        methods=["init","getSession"]+(["subscribeEvents"] if owned else [])
        reply(r,{"harness":"claude","capabilities":{"methods":methods,"nativeQuestionInvalidationV1":True}})
    elif m=="init": reply(r,None)
    elif m=="subscribeEvents":
        open("subscribed","w").close()
        reply(r,None)
        burst()
    elif m=="getSession":
        for _ in range(80): event({"kind":"message.updated","harness":"claude"})
        reply(r,{"id":"fixture","status":"idle"})
"#;
        fs::write(&executable,script).unwrap();
        fs::set_permissions(&executable,fs::Permissions::from_mode(0o700)).unwrap();
        let principal=VerifiedPrincipal{id:PrincipalId("fixture-owner".into())};
        let instance=InstanceRef{node:NodeRef("fixture-host".into()),instance_id:"fixture-instance".into()};
        let mut env=Vec::new();
        if unsolicited{env.push(("FIXTURE_UNSOLICITED".into(),"1".into()));}
        install_verified_owner_metadata(&mut env,Some(&principal),&instance,true).unwrap();
        let config=AhapConfig{instance_id:instance.instance_id.clone(),harness:"claude".into(),executable,
            args:["--harness","claude","--node","fixture-host","--instance","fixture-instance"].map(str::to_owned).to_vec(),
            cwd:dir.path().to_owned(),env,timeout:Duration::from_secs(5)};
        (dir,config,principal,instance)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn idle_owned_runner_event_burst_wakes_watch_and_pending_rpc_still_reads_response(){
        use super::super::AhapClient;
        use std::time::Duration;
        let (dir,config,principal,instance)=fixture(false);
        let mut changes=crate::mcp::catalog_watch::question_changes();
        let before=*changes.borrow_and_update();
        let client=AhapClient::open_owned_claude_question_runner(
            config,Duration::from_secs(5),None,&principal,&instance).unwrap();
        // 80 unrelated events precede the exact notification. Require the
        // real owner watch edge BEFORE making another RPC, not while draining
        // that RPC response queue. The original implementation cannot do it.
        tokio::time::timeout(Duration::from_secs(5),changes.changed()).await.unwrap().unwrap();
        assert_ne!(*changes.borrow_and_update(),before);
        assert!(dir.path().join("subscribed").is_file());
        assert_eq!(client.call("getSession",json!({"id":"fixture"})).unwrap(),
            json!({"id":"fixture","status":"idle"}));
    }

    /// Server-100, 29.12 18:30: `subscribeEvents is no longer advertised` refused every new runner of the Claude
    /// adapter, because the swap started it without the owner launch metadata that a herder restart gives it.
    #[cfg(unix)]
    #[test]
    fn an_owned_runner_is_replaced_by_an_owned_one_and_only_by_a_native_worker(){
        use super::super::{AhapClient,replace::{ReplaceError,RunnerLaunch}};
        use std::{fs,time::Duration};
        let (dir,config,principal,instance)=fixture(false);
        let args=config.args.clone();
        let source=config.executable.clone();
        let copy=|name:&str|{
            let path=dir.path().join("new").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::copy(&source,&path).unwrap();
            path
        };
        let client=AhapClient::open_owned_claude_question_runner(
            config,Duration::from_secs(5),None,&principal,&instance).unwrap();
        let subscribed=dir.path().join("subscribed");
        fs::remove_file(&subscribed).unwrap();
        let swap=|name:&str,args:&[String]|client.replace_runner(
            RunnerLaunch{executable:copy(name),args:args.to_vec()},Duration::from_secs(5));
        let mut foreign=args.clone();
        foreign[3]="another-host".into();
        assert!(matches!(swap("another_program",&args),Err(ReplaceError::Incompatible(_))));
        assert!(matches!(swap("herder_native_stdio",&foreign),Err(ReplaceError::Incompatible(_))));
        // The binding check precedes startup even when no replacement can be launched.
        let missing = dir.path().join("missing").join("herder_native_stdio");
        assert!(matches!(
            client.replace_runner(
                RunnerLaunch { executable: missing, args: foreign },
                Duration::from_secs(5),
            ),
            Err(ReplaceError::Incompatible(_))
        ));
        assert_eq!(client.runner_executable(), source);
        assert!(!subscribed.exists());
        for name in ["herder_native_stdio","herder_claude_ahap"]{
            swap(name,&args).unwrap();
            assert_eq!(client.runner_executable(),dir.path().join("new").join(name));
            assert!(subscribed.exists(),"the new runner is armed for owner questions");
            fs::remove_file(&subscribed).unwrap();
            assert_eq!(client.call("getSession",json!({"id":"fixture"})).unwrap(),
                json!({"id":"fixture","status":"idle"}));
        }
    }

    #[cfg(unix)]
    #[test]
    fn generic_runner_cannot_subscribe_by_claiming_capability_or_spoofing_metadata(){
        use super::super::AhapClient;
        let (dir,config,_,_)=fixture(true);
        // Same fake executable claims native event capability AND contains
        // owner-like metadata, but generic open has no verified owner context.
        let client=AhapClient::open(config).unwrap();
        assert!(!dir.path().join("subscribed").exists());
        assert_eq!(client.call("getSession",json!({"id":"fixture"})).unwrap(),
            json!({"id":"fixture","status":"idle"}));
    }

    #[test]
    fn only_owned_exact_payload_free_notification_signals_and_all_events_leave_rpc_queue(){
        let base=json!({"jsonrpc":"2.0","method":"event","params":{
            "kind":"session.updated","harness":"claude","nativeType":"human_question.invalidated"}});
        for (frame,armed,consumed,signalled) in [
            (base.clone(),true,true,true),
            (base.clone(),false,true,false),
            (json!({"jsonrpc":"2.0","method":"event","params":{"kind":"session.updated","harness":"codex","nativeType":"human_question.invalidated"}}),true,true,false),
            (json!({"jsonrpc":"2.0","method":"event","params":{"kind":"session.updated","harness":"claude","nativeType":"human_question.invalidated","data":{"private":"fixture"}}}),true,true,false),
            (json!({"jsonrpc":"2.0","method":"event","params":{"kind":"permission.requested","harness":"claude"}}),true,true,false),
            (json!({"jsonrpc":"2.0","id":9,"result":{"ok":true}}),true,false,false),
        ]{
            let mut notified=false;
            assert_eq!(consume_with(&frame,armed,||notified=true),consumed);
            assert_eq!(notified,signalled);
        }
    }
}
