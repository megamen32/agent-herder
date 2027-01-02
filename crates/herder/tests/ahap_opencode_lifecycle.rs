// Reuse the native stdio fixture without depending on the launcher suite's CI filters.
#[cfg(target_os = "linux")]
#[path = "support/fixture_root.rs"]
mod fixture_root;
#[cfg(target_os = "linux")]
#[allow(dead_code)]
#[path = "launcher_scoped_profile/support.rs"]
mod owner_fixture_support;
#[cfg(target_os = "linux")]
use herder::{application::target_gate::acquire_pinned, store::Writer};
#[cfg(target_os = "linux")]
use rusqlite::{Connection, functions::FunctionFlags};
#[cfg(target_os = "linux")]
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};

use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Command, Stdio},
    thread,
};

#[test]
fn native_lifecycle_checks_lineage_and_never_replays_unknown() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let mut row = json!({"id":"ses_root","projectID":"p","location":{"directory":"/a"},"time":{"created":1,"updated":2},"title":"old"});
        let mut child = row.clone();
        child["id"] = json!("ses_child");
        child["parentID"] = json!("ses_root");
        let mut forks = 0;
        let mut prompts = 0;
        let mut rename_patches = 0;
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&socket);
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let mut len = 0;
            for h in reader.by_ref().lines() {
                let h = h.unwrap().to_lowercase();
                if h.is_empty() {
                    break;
                }
                if let Some(n) = h.strip_prefix("content-length: ") {
                    len = n.parse().unwrap();
                }
            }
            let mut bytes = vec![0; len];
            reader.read_exact(&mut bytes).unwrap();
            let body = || serde_json::from_slice::<Value>(&bytes).unwrap();
            let reply = match line.split_whitespace().take(2).collect::<Vec<_>>().as_slice() {
                ["GET", "/openapi.json"] => {
                    json!({"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}})
                }
                ["GET", "/api/experimental/job"] => json!({"data":[{"sessionID":"ses_child","status":"running","time":{"started":chrono::Utc::now().timestamp_millis()}}]}),
                ["GET", "/api/experimental/job?sessionID=ses_root"] => json!({"data":[]}),
                ["GET", "/api/session/ses_root"] => json!({"data":row}),
                ["GET", "/api/session/ses_permission_missing"] | ["GET", "/api/session/ses_permission_empty"] => {
                    let mut view = row.clone();
                    view["id"] = json!(line.split_whitespace().nth(1).unwrap().rsplit('/').next().unwrap());
                    json!({"data":view})
                }
                ["GET", "/api/session/ses_permission_missing/permission"] => {
                    write!(socket, "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").unwrap();
                    continue;
                }
                ["GET", "/api/session/ses_permission_empty/permission"] => json!([]),
                ["GET", "/api/session/ses_child"] => {
                    let mut view = child.clone();
                    if forks == 2 {
                        view["parentID"] = json!("ses_foreign");
                    }
                    view
                }
                ["GET", "/api/session?parentID=ses_root&order=asc"] => json!({"data":[child]}),
                ["POST", "/api/session/ses_root/fork"] => {
                    forks += 1;
                    child.clone()
                }
                ["PATCH", "/api/session/ses_root"] => {
                    if body().get("title").is_some(){rename_patches+=1;}
                    row.as_object_mut().unwrap().extend(body().as_object().unwrap().clone());
                    write!(socket, "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").unwrap();
                    continue;
                }
                ["GET", "/api/session/ses_root/permission"] if forks == 0 => {
                    json!([{"id":"req_a","sessionID":"ses_root"}])
                }
                ["POST", "/api/session/ses_root/permission/req_a/reply"] => {
                    assert_eq!(body()["decision"], "once");
                    json!({})
                }
                ["POST", "/api/experimental/session/ses_root/wait"] | ["GET", "/api/session/active"] => json!({}),
                [
                    "GET",
                    "/api/session/ses_root/permission" | "/api/session/ses_root/form" | "/api/session/ses_root/inbox",
                ] => json!([]),
                ["POST", "/api/session/ses_root/prompt"] => {
                    assert_eq!(body()["delivery"], "queue");
                    prompts += 1;
                    continue; // Lost response after submission.
                }
                _ => panic!("unexpected {line}"),
            }
            .to_string();
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
        (forks, prompts, rename_patches)
    });
    let mut process = Command::new(env!("CARGO_BIN_EXE_herder_ahap_opencode"))
        .env("OPENCODE_URL", format!("http://{addr}"))
        .env_remove("OPENCODE_SERVER_PASSWORD")
        .env("AHAP_HOST_ID", "local")
        .env("AHAP_INSTANCE_ID", "fixture")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = process.stdin.take().unwrap();
    let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
    let mut call = |method: &str, params: Value| {
        writeln!(
            input,
            "{}",
            json!({"jsonrpc":"2.0","method":method,"params":params,"id":method})
        )
        .unwrap();
        let v: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert!(v.get("error").is_none(), "{v}");
        v["result"].clone()
    };
    let caps=call("initialize", json!({"ahapVersion":"0.1","harness":"opencode"}));
    call("init", json!({}));
    let root = json!({"id":"ses_root"});
    assert_eq!(
        call("renameSession", json!({"id":"ses_root","options":{"title":"new"}}))["previousTitle"],
        "old"
    );
    let stale=call("renameSession",json!({"id":"ses_root","options":{"title":"never-write","expectedPriorTitle":"old"}}));
    assert_eq!(stale["state"],"not_attempted");
    let guarded=call("renameSession",json!({"id":"ses_root","options":{"title":"guarded","expectedPriorTitle":"new"}}));
    assert_eq!(guarded["ok"],true);
    assert_eq!(guarded["previousTitle"],"new");
    assert_eq!(guarded["title"],"guarded");
    assert_eq!(caps["capabilities"]["renameSessionExpectedTitleV1"],true);
    assert_eq!(
        call("setPermissions", json!({"id":"ses_root","options":{"mode":"plan"}}))["ok"],
        true
    );
    assert_eq!(call("getPermissionState", root.clone())["currentMode"], "ask");
    assert_eq!(
        call(
            "respondPermission",
            json!({"id":"ses_root","permissionId":"req_a","response":"allow"})
        )["ok"],
        true
    );
    let absent = call("getPermissionState", json!({"id":"ses_permission_missing"}));
    assert!(absent.is_null(), "404 permission collection is unsupported, not observed zero: {absent}");
    let empty = call("getPermissionState", json!({"id":"ses_permission_empty"}));
    assert_eq!(empty["target"]["sessionId"], "ses_permission_empty");
    assert_eq!(empty["pendingRequests"], json!([]), "200 empty collection is known zero");
    // The synthetic server permits no POST for either read-only fixture.
    let children = call("listChildren", root.clone());
    assert_eq!(children[0]["id"], "ses_child");
    assert_eq!(children[0]["status"], "running");
    assert_eq!(call("getParent", json!({"id":"ses_child"}))["id"], "ses_root");
    assert_eq!(call("forkSession", root)["sessionId"], "ses_child");
    let prompt = json!({"id":"ses_root","message":"continue"});
    assert_eq!(call("forkSession", prompt.clone())["nonRetryable"], true);
    assert_eq!(call("recover", prompt)["admissionUnknown"], true);
    drop(input);
    assert!(process.wait().unwrap().success());
    drop(TcpStream::connect(addr).unwrap());
    assert_eq!(server.join().unwrap(), (2, 1, 2));
}

#[test]
fn one_shot_permission_receipt_requires_exact_post_readback() {
    use std::collections::BTreeMap;
    let listener=TcpListener::bind("127.0.0.1:0").unwrap();
    let addr=listener.local_addr().unwrap();
    let server=thread::spawn(move||{
        let mut posts=BTreeMap::<String,usize>::new();
        for socket in listener.incoming() {
            let mut socket=socket.unwrap();
            let mut reader=BufReader::new(&socket);
            let mut line=String::new();
            if reader.read_line(&mut line).unwrap()==0 {break;}
            let mut len=0;
            for header in reader.by_ref().lines(){
                let header=header.unwrap().to_lowercase();
                if header.is_empty(){break;}
                if let Some(n)=header.strip_prefix("content-length: "){len=n.parse().unwrap();}
            }
            let mut bytes=vec![0;len];reader.read_exact(&mut bytes).unwrap();
            let pieces=line.split_whitespace().take(2).collect::<Vec<_>>();
            let (method,path)=(pieces[0],pieces[1]);
            let reply=if path=="/openapi.json" {
                json!({"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}})
            }else{
                let parts=path.trim_start_matches("/api/session/").split('/').collect::<Vec<_>>();
                let id=parts[0];
                let submitted=posts.contains_key(id);
                match(method,parts.as_slice()){
                    ("GET",[_])=>json!({"id":if id=="ses_foreign"&&submitted {"ses_other"}else{id}}),
                    ("GET",[_, "permission"])=>{
                        if !submitted {
                            if id.starts_with("ses_bound_"){
                                let resources=match id {"ses_bound_collision"=>json!(["a","b"]),"ses_bound_single"=>json!(["a, b"]),"ses_bound_changed"=>json!(["printf changed"]),_=>json!(["printf fixture"])};
                                json!([{"id":"req_a","sessionID":id,"action":"Fixture tool","message":"Fixture reason","resources":resources}])
                            }
                            else{json!([{"id":"req_a","sessionID":id}])}
                        }
                        else{ match id {
                            "ses_still"=>json!([{"id":"req_a","sessionID":id}]),
                            "ses_partial"=>json!({"data":[],"cursor":{"next":"next"}}),
                            "ses_malformed"=>json!([{"id":"req_other","sessionID":"ses_other"}]),
                            "ses_wrapper_foreign"=>json!({"sessionID":"ses_other","data":[],"complete":true}),
                            "ses_wrapper_malformed"=>json!({"sessionId":7,"data":[]}),
                            "ses_wrapper_match"=>json!({"sessionId":id,"sessionID":id,"data":[],"complete":true}),
                            _=>json!([]),
                        }}
                    }
                    ("POST",[_, "permission","req_a","reply"])=>{
                        let body:Value=serde_json::from_slice(&bytes).unwrap();
                        assert_eq!(body["decision"],if id=="ses_deny"{"reject"}else{"once"});
                        *posts.entry(id.into()).or_default()+=1;
                        if id=="ses_lost"{continue;} // no transport acknowledgement
                        json!({})
                    }
                    _=>panic!("unexpected {line}"),
                }
            }.to_string();
            write!(socket,"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{reply}",reply.len()).unwrap();
        }
        posts
    });
    let mut process=Command::new(env!("CARGO_BIN_EXE_herder_ahap_opencode"))
        .env_clear().env("PATH","/usr/bin:/bin").env("OPENCODE_URL",format!("http://{addr}"))
        .env("AHAP_HOST_ID","local").env("AHAP_INSTANCE_ID","fixture")
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut input=process.stdin.take().unwrap();
    let mut lines=BufReader::new(process.stdout.take().unwrap()).lines();
    let mut call=|method:&str,params:Value|{
        writeln!(input,"{}",json!({"jsonrpc":"2.0","method":method,"params":params,"id":method})).unwrap();
        let value:Value=serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        assert!(value.get("error").is_none(),"{value}");
        value["result"].clone()
    };
    let caps=call("initialize",json!({"ahapVersion":"0.1","harness":"opencode"}));
    call("init",json!({}));
    let mut outcomes=vec![];
    for (id,choice,expected,ack) in [
        ("ses_gone","allow","request_gone",true),("ses_deny","deny","request_gone",true),
        ("ses_still","allow","unknown",true),("ses_foreign","allow","unknown",true),
        ("ses_partial","allow","unknown",true),("ses_malformed","allow","unknown",true),
        ("ses_lost","allow","unknown",false),
        ("ses_wrapper_foreign","allow","unknown",true),
        ("ses_wrapper_malformed","allow","unknown",true),
        ("ses_wrapper_match","allow","request_gone",true),
    ]{
        let reply=call("respondPermission",json!({"id":id,"permissionId":"req_a","response":choice,"remember":false}));
        outcomes.push((id,choice,expected,ack,reply));
    }
    let separate=call("getPermissionState",json!({"id":"ses_bound_collision"}));
    let joined=call("getPermissionState",json!({"id":"ses_bound_single"}));
    assert_eq!(separate["pendingRequests"][0]["command"],joined["pendingRequests"][0]["command"]);
    assert_eq!(separate["pendingRequests"][0]["resources"],json!(["a","b"]));
    assert_eq!(joined["pendingRequests"][0]["resources"],json!(["a, b"]));
    let expected_detail=json!({"toolName":"Fixture tool","reason":"Fixture reason","command":"printf fixture","resources":["printf fixture"]});
    let matched=call("respondPermission",json!({"id":"ses_bound_match","permissionId":"req_a","response":"allow","remember":false,"expectedDetail":expected_detail}));
    assert_eq!(matched["permissionReplyReceipt"]["state"],"request_gone");
    drop(call);
    writeln!(input,"{}",json!({"jsonrpc":"2.0","method":"respondPermission","params":{"id":"ses_bound_changed","permissionId":"req_a","response":"allow","remember":false,"expectedDetail":expected_detail},"id":"changed"})).unwrap();
    let changed:Value=serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert!(changed.get("error").is_some(),"changed same-ID native detail must be refused: {changed}");
    writeln!(input,"{}",json!({"jsonrpc":"2.0","method":"respondPermission","params":{"id":"ses_bound_collision","permissionId":"req_a","response":"allow","remember":false,"expectedDetail":{"toolName":"Fixture tool","reason":"Fixture reason","command":"a, b","resources":["a, b"]}},"id":"collision"})).unwrap();
    let collision:Value=serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
    assert!(collision.get("error").is_some(),"a different resource list must not pass just because the joined text matches: {collision}");
    drop(input);assert!(process.wait().unwrap().success());
    drop(TcpStream::connect(addr).unwrap());
    let posts=server.join().unwrap();
    assert_eq!(posts.len(),11);assert!(!posts.contains_key("ses_bound_changed"));assert!(!posts.contains_key("ses_bound_collision"));assert!(posts.values().all(|n|*n==1),"{posts:?}");
    for (id,choice,expected,ack,reply) in outcomes {
        assert_eq!(reply["permissionReplyReceipt"],json!({"receiptType":"permission-reply-readback-v1","sessionId":id,
            "permissionId":"req_a","response":choice,"acknowledged":ack,"state":expected}),"{id}: {reply}");
        assert_eq!(reply["ok"],ack,"preserve legacy acknowledgement meaning");
        if expected=="unknown"{assert_eq!(reply["nonRetryable"],true);}
    }
    assert_eq!(caps["capabilities"]["permissionReplyReadbackV1"],true);
    assert_eq!(caps["capabilities"]["permissionReplyDetailV1"],true);
}

#[cfg(target_os = "linux")]
#[test]
fn native_opencode_status_reports_callback_delivery() {
    use owner_fixture_support::{Fixture, call_opencode_fixture, start_opencode_fixture};
    use herder::{
        application::completion::CompletionCore,
        domain::{address::SessionRef, completion::ChildCompletion},
    };
    use serde_json::json;
    let f = Fixture::new();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let child = session.as_str().unwrap();
    let event = ChildCompletion {
        event_id: "turn-fixture".into(),
        child: SessionRef(child.into()),
        parent: Some(SessionRef(
            "callback-parent:opencode:local:ses_parent".into(),
        )),
        confirmed: true,
        parent_stopped: false,
    };
    // The test advances this outbox by hand. Keep its logical clock ahead of
    // the real owner process so its reactive callback worker cannot claim it.
    let wall_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let now = std::cell::Cell::new(wall_ms + 86_400_000);
    let mut core = CompletionCore::new(Writer::open_file(&f.db).unwrap(), || now.get());
    core.accept_payload(&event, json!({"message":"fixture"})).unwrap();
    let result = call_opencode_fixture(
        &mut owner.0,
        "session_status",
        json!({"session_ref":session}),
    );
    assert_eq!(result["callbacks"][0]["state"], "queued", "{result}");
    assert_eq!(result["callbacks"][0]["delivery_outcome"], "waiting", "{result}");
    assert_eq!(result["callbacks"][0]["attempts"], 0, "{result}");
    let lease = core.acquire_lease(&event, 100).unwrap();
    let error = herder::application::completion::ParentSinkError::unknown("offline");
    assert!(core.release(&event, lease, &error).unwrap());
    let retry = call_opencode_fixture(&mut owner.0, "session_status", json!({"session_ref":session}));
    let callback = &retry["callbacks"][0];
    assert_eq!(callback["state"], "queued");
    assert_eq!(callback["delivery_outcome"], "retrying");
    assert_eq!(callback["last_error"], "offline");
    now.set(callback["next_try"].as_u64().unwrap());
    let lease = core.acquire_lease(&event, 100).unwrap();
    assert!(core.complete(&event, lease, Some(json!({"outcome":"confirmed"}))).unwrap());
    drop(core);
    let done = call_opencode_fixture(&mut owner.0, "session_status", json!({"session_ref":session}));
    let callback = &done["callbacks"][0];
    assert_eq!(callback["target"], "callback-parent:opencode:local:ses_parent");
    assert_eq!(callback["state"], "acked");
    assert_eq!(callback["delivery_outcome"], "delivered");
    assert_eq!(callback["attempts"], 2);
    assert!(callback["next_try"].is_null());
}
