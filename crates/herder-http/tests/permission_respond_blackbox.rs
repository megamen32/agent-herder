//! Actual Rust HTTP launcher and declared synthetic AHAP owner, no real permission effects.
#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
    process::{Child, Command, Stdio},
};
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn seed(root: &Path, harness: &'static str) -> String {
    use herder::{
        application::{
            scoped_stop::{
                ScopedAuthority,
                registration::{BoundedSessionProbe, RegistrationRequest},
            },
            target_gate::acquire_pinned,
        },
        auth::identity::*,
        domain::{
            adapter::{SessionActivity, SessionSnapshot},
            address::*,
        },
        store::Writer,
    };
    struct Probe(InstanceRef, &'static str);
    impl BoundedSessionProbe for Probe {
        fn instance(&self) -> &InstanceRef {
            &self.0
        }
        fn harness(&self) -> &str {
            self.1
        }
        fn probe_session(&self, id: &str) -> Result<SessionSnapshot, ()> {
            Ok(SessionSnapshot {
                address: SessionAddress {
                    instance: self.0.clone(),
                    native_session_id: id.into(),
                },
                human_stop: false,
                activity: SessionActivity::Idle,
                capabilities: vec![],
            })
        }
    }
    let db = root.join("state.db");
    let gate = root.join("gate");
    drop(Writer::create_file(&db).unwrap());
    let conn = rusqlite::Connection::open(&db).unwrap();
    for (v, sql) in [
        (
            1,
            include_str!("../../herder/src/store/migration_v1_v2.sql"),
        ),
        (
            2,
            include_str!("../../herder/src/store/migration_v2_v3.sql"),
        ),
    ] {
        conn.create_scalar_function(
            "herder_writer_version",
            0,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8,
            move |_| Ok(v),
        )
        .unwrap();
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    fs::write(&gate, []).unwrap();
    fs::set_permissions(&gate, fs::Permissions::from_mode(0o600)).unwrap();
    let m = gate.metadata().unwrap();
    let pin = acquire_pinned(&gate, m.dev(), m.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer
        .initialize_fresh_stop_authority(&pin, "generation", "fixture")
        .unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    drop(pin);
    let probe = Probe(
        InstanceRef {
            node: NodeRef("fixture-host".into()),
            instance_id: "fixture-instance".into(),
        },
        harness,
    );
    let principal = PrincipalId("owner".into());
    let who = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let authority = ScopedAuthority::new(db, gate, "generation".into()).unwrap();
    {
        let native = "http-session".to_owned();
        authority
            .register_existing(
                &who,
                &[Grant {
                    principal: principal.clone(),
                    action: Action::Write,
                    resource: PrivateResource::Resource(format!(
                        "instance:{}",
                        serde_json::to_string(&probe.0).unwrap()
                    )),
                }],
                &probe,
                RegistrationRequest {
                    native_session_id: &native,
                    workspace: None,
                    request_key: "register-fixture",
                    now: "now",
                },
            )
            .unwrap()
            .session_ref
    }
}

const ADAPTER: &str = r#"import json,os,sys
from pathlib import Path
home=Path(os.environ['HOME'])
scenario=(home/'scenario').read_text()
session={'id':'http-session','harness':'chatgpt','title':'Synthetic permission fixture','status':'idle','meta':{'nativeStateObserved':True},'cwd':os.getcwd(),'lastActivity':'2026-12-25T00:00:00Z'}
for line in sys.stdin:
 r=json.loads(line); m=r['method']; params=r.get('params',{})
 if m=='initialize': v={'harness':'chatgpt','capabilities':{'methods':['init','listSessions','getSession','getSessionMessages','getPermissionState','respondPermission','sendMessage'],'deliveryModes':['queue'],'permissionReplyReadbackV1':True,'permissionReplyDetailV1':scenario!='unsupported','controlCapabilities':{'permissionReply':True}}}
 elif m=='init':v=None
 elif m=='listSessions':v=[session]
 elif m=='getSession':v=session
 elif m=='getSessionMessages':v=[]
 elif m=='getPermissionState':
  assert params.get('id')=='http-session',params
  (home/'permission_read_marker').write_text('read')
  mode=(home/'mode').read_text() if (home/'mode').exists() else ''
  if mode=='hold':
   import time
   (home/'read_entered').write_text('entered')
   while not (home/'release_read').exists():time.sleep(.005)
  detail={'toolName':'Synthetic tool','reason':'Synthetic reason','command':'printf fixture'} if mode!='no_detail' else {}
  if mode=='changed': detail['command']='printf changed'
  pending=[] if (home/'synthetic_respond_marker').exists() and scenario in ('gone','deny') else [{'id':'synthetic-pending','canRespond':True,**detail}]
  if mode=='multiple':pending.append({'id':'synthetic-extra','canRespond':True})
  if scenario.startswith('multi'):
   sent=[json.loads(x)['permissionId'] for x in (home/'synthetic_respond_marker').read_text().splitlines()] if (home/'synthetic_respond_marker').exists() and scenario=='multi_gone' else []
   pending=[{'id':'native-only','canRespond':False,'command':'native-only private'}]
   for key in ('request-A','request-B'):
    if key in sent or (key=='request-A' and mode=='remove_first'):continue
    intended='printf '+key
    if key=='request-A' and mode=='changed':intended='printf changed'
    pending.append({'id':key,'canRespond':True,'toolName':'Synthetic tool','command':intended})
  v={'target':{'hostId':'foreign' if mode=='foreign' else 'fixture-host','harness':'chatgpt','sessionId':'http-session'},'scope':'session','canSetMode':False,'pendingRequests':pending,'observedAt':'2026-12-25T00:00:00Z'}
 elif m=='respondPermission':
  if scenario.startswith('multi'):
   key=params['permissionId']
   assert key in ('request-A','request-B') and params['id']=='http-session' and params['remember']==False,params
   assert params['expectedDetail']=={'toolName':'Synthetic tool','command':'printf '+key},params
   with (home/'synthetic_respond_marker').open('a') as marker:marker.write(json.dumps(params)+'\n')
   v={'ok':True,'sessionId':'http-session','permissionReplyReceipt':{'receiptType':'permission-reply-readback-v1','sessionId':'http-session','permissionId':key,'response':params['response'],'acknowledged':True,'state':'request_gone' if scenario=='multi_gone' else 'unknown'}}
  else:
   with (home/'synthetic_respond_marker').open('a') as marker:marker.write(json.dumps(params)+'\n')
   assert params=={'id':'http-session','permissionId':'synthetic-pending','response':'deny' if scenario=='deny' else 'allow','remember':False,'expectedDetail':{'toolName':'Synthetic tool','reason':'Synthetic reason','command':'printf fixture'}},params
   v={'ok':True,'sessionId':'http-session','permissionReplyReceipt':{'receiptType':'permission-reply-readback-v1','sessionId':'http-session','permissionId':'synthetic-pending','response':'deny' if scenario=='deny' else 'allow','acknowledged':True,'state':'request_gone' if scenario in ('gone','deny') else 'unknown'}}
 else:raise Exception(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#;

fn launch(root: &Path, profile: &Path) -> (Server, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    child
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .args(["--listen", "127.0.0.1:0", "--trusted-owner-profile"])
        .arg(profile)
        .stderr(Stdio::piped());
    let mut server = Server(child.spawn().unwrap());
    let mut logs = BufReader::new(server.0.stderr.take().unwrap())
        .lines()
        .map(Result::unwrap);
    let addr = logs
        .by_ref()
        .inspect(|l| eprintln!("{l}"))
        .find_map(|l| {
            Some(
                l.strip_prefix("herder-http: listening on ")?
                    .trim()
                    .to_owned(),
            )
        })
        .expect("fixture failed to start");
    std::thread::spawn(move || {
        for line in logs {
            eprintln!("{line}")
        }
    });
    (server, addr)
}

async fn run_case(scenario: &str) {
    let root = tempfile::Builder::new()
        .prefix("herder-permission-red-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let session_ref = seed(root.path(), "chatgpt");
    fs::write(root.path().join("scenario"), scenario).unwrap();
    fs::write(root.path().join("adapter.py"), ADAPTER).unwrap();
    // The cloud sandbox maps system executable ownership to overflow UID.
    // Use a private exact copy in this test root, never relax launch trust.
    let executable = root.path().join("fixture-python");
    fs::copy(fs::canonicalize("/usr/bin/python3").unwrap(), &executable).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let profile = root.path().join("owner.json");
    let cfg = json!({"database":root.path().join("state.db"),"gate":root.path().join("gate"),"generation":"generation","owner":{
        "kind":"chatgpt","principal":"owner","node":"fixture-host","instance":"fixture-instance","code_home":root.path(),"cwd":root.path(),
        "executable":executable,"ahap_script":root.path().join("adapter.py"),"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}}});
    fs::write(&profile, cfg.to_string()).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    let (server, addr) = launch(root.path(), &profile);
    let choice = if scenario == "deny" { "deny" } else { "allow" };
    let other = if choice == "allow" { "deny" } else { "allow" };
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap();
    let endpoint = format!("http://{addr}/api/sessions/chatgpt/http-session/permissions");
    let read = client
        .get(format!("{endpoint}?hostId=fixture-host"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    eprintln!("exact declared fake owner permission state: {read}");
    assert_eq!(read["available"], true);
    assert_eq!(
        read["permissionState"]["pendingCount"],
        if scenario.starts_with("multi") { 3 } else { 1 }
    );
    assert!(read["permissionState"].get("pendingRequests").is_none());
    assert!(root.path().join("permission_read_marker").exists());
    let discovery = format!(
        "http://{addr}/api/sessions/chatgpt/http-session/permissions-actionable?hostId=fixture-host"
    );
    if scenario == "read_gate" || scenario == "read_hold" {
        use herder::{
            application::scoped_stop::ScopedAuthority, auth::identity::*, domain::address::*,
        };
        fs::write(root.path().join("mode"), "hold").unwrap();
        let read_client = client.clone();
        let url = discovery.clone();
        let reading = tokio::spawn(async move {
            read_client
                .get(url)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        });
        tokio::time::timeout(std::time::Duration::from_secs(4), async {
            while !root.path().join("read_entered").exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("fake native read never entered");
        let authority = ScopedAuthority::new(
            root.path().join("state.db"),
            root.path().join("gate"),
            "generation".into(),
        )
        .unwrap();
        let unlocked = authority
            .lock_bounded(std::time::Duration::ZERO)
            .map(|guard| drop(guard))
            .is_ok();
        let wrote = if unlocked {
            let principal = PrincipalId("owner".into());
            let identity = ConnectionIdentity::new(
                Caller::Principal(VerifiedPrincipal {
                    id: principal.clone(),
                }),
                None,
            );
            let session = SessionRef(session_ref);
            let instance = InstanceRef {
                node: NodeRef("fixture-host".into()),
                instance_id: "fixture-instance".into(),
            };
            if scenario == "read_hold" {
                authority
                    .stop(
                        &identity,
                        &[Grant {
                            principal,
                            action: Action::Write,
                            resource: PrivateResource::Session(session.clone()),
                        }],
                        &format!("session:{}", session.0),
                        "synthetic held during read",
                        "now",
                    )
                    .is_ok()
            } else {
                authority
                    .set_archived(
                        &identity,
                        &[Grant {
                            principal,
                            action: Action::Write,
                            resource: PrivateResource::Session(session.clone()),
                        }],
                        &session,
                        &instance,
                        "unrelated-fixture-write",
                        true,
                        |id| Ok(json!({"ok":true,"sessionId":id})),
                    )
                    .is_ok_and(|v| v["effect"] == "confirmed")
            }
        } else {
            false
        };
        fs::write(root.path().join("release_read"), "release").unwrap();
        let reply = reading.await.unwrap();
        if scenario == "read_hold" {
            assert_ne!(reply["state"], "actionable");
            assert!(reply.get("detail").is_none());
            assert_eq!(reply["permissionId"], "");
        } else {
            assert_eq!(reply["state"], "actionable");
            assert_eq!(reply["detail"]["command"], "printf fixture");
        }
        assert!(
            unlocked && wrote,
            "slow permission discovery held the exclusive authority write gate"
        );
        return;
    }
    let response = client.get(&discovery).send().await.unwrap();
    assert!(
        response.status().is_success(),
        "exact selected-session discovery status={}",
        response.status()
    );
    let action = response.json::<Value>().await.unwrap();
    if scenario.starts_with("multi") {
        assert_eq!(
            action["state"], "actionable",
            "must pick first answerable in native order"
        );
        assert_eq!(action["permissionId"], "request-A");
        assert_eq!(action["pendingCount"], 3);
        assert_eq!(action["position"], 2);
        assert_eq!(action["detail"]["command"], "printf request-A");
        assert!(!action.to_string().contains("native-only private"));
        assert!(!action.to_string().contains("request-B"));
        let hash = action["detailHash"].as_str().unwrap().to_owned();
        let answer = |id: &str, choice: &str, hash: &str| {
            let client = client.clone();
            let url = format!("{endpoint}/{id}");
            let body = json!({"hostId":"fixture-host","response":choice,"remember":false,"detailHash":hash});
            async move {
                client
                    .post(url)
                    .json(&body)
                    .send()
                    .await
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            }
        };
        fs::write(root.path().join("mode"), "remove_first").unwrap();
        let b = client
            .get(format!("{endpoint}/request-B?hostId=fixture-host"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(b["state"], "actionable");
        let b_hash = b["detailHash"].as_str().unwrap().to_owned();
        fs::remove_file(root.path().join("mode")).unwrap();
        let blocked = client
            .get(format!("{endpoint}/request-B?hostId=fixture-host"))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let early = answer("request-B", "allow", &b_hash).await;
        assert_eq!(
            early["state"], "not_attempted",
            "B own genuine hash must not bypass earlier A"
        );
        assert_ne!(blocked["state"], "actionable");
        assert!(blocked.get("detailHash").is_none() && blocked.get("detail").is_none());
        assert!(!root.path().join("synthetic_respond_marker").exists());
        // A selected request disappearing or changing must never turn into B.
        fs::write(root.path().join("mode"), "remove_first").unwrap();
        assert_eq!(
            answer("request-A", "allow", &hash).await["state"],
            "not_attempted"
        );
        fs::write(root.path().join("mode"), "changed").unwrap();
        assert_eq!(
            answer("request-A", "allow", &hash).await["state"],
            "detail_changed"
        );
        fs::remove_file(root.path().join("mode")).unwrap();
        assert_eq!(
            answer("request-B", "allow", &hash).await["state"],
            "not_attempted"
        );
        assert!(!root.path().join("synthetic_respond_marker").exists());
        let first = answer("request-A", "allow", &hash).await;
        let expected = if scenario == "multi_gone" {
            "request_gone"
        } else {
            "unknown"
        };
        assert_eq!(first["state"], expected);
        let next = client
            .get(&discovery)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        if scenario == "multi_gone" {
            assert_eq!(next["state"], "actionable");
            assert_eq!(next["permissionId"], "request-B");
            assert_eq!(next["pendingCount"], 2);
            assert_eq!(next["position"], 2);
            let b = client
                .get(format!("{endpoint}/request-B?hostId=fixture-host"))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(b["state"], "actionable");
            assert_eq!(b["detailHash"], b_hash);
            assert_eq!(
                answer("request-A", "allow", &hash).await["state"],
                "request_gone",
                "prior exact replay is retained after A disappears"
            );
            assert_eq!(next["detail"]["command"], "printf request-B");
            assert_eq!(
                fs::read_to_string(root.path().join("synthetic_respond_marker"))
                    .unwrap()
                    .lines()
                    .count(),
                1,
                "no auto-answer"
            );
            assert_eq!(
                answer("request-B", "deny", next["detailHash"].as_str().unwrap()).await["state"],
                "request_gone"
            );
            let remaining = client
                .get(&discovery)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(remaining["state"], "unsupported");
            assert_eq!(remaining["pendingCount"], 1);
            assert_eq!(remaining["permissionId"], "");
            assert!(remaining.get("detail").is_none());
        } else {
            assert_eq!(
                next["state"], "unknown",
                "uncertain A remains ordered; no advance to B"
            );
            let blocked = client
                .get(format!("{endpoint}/request-B?hostId=fixture-host"))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_ne!(blocked["state"], "actionable");
            assert!(blocked.get("detailHash").is_none() && blocked.get("detail").is_none());
            assert_eq!(
                answer("request-B", "allow", &b_hash).await["state"],
                "not_attempted"
            );
            assert_eq!(next["pendingCount"], 3);
            assert_eq!(next["permissionId"], "");
            assert!(next.get("detail").is_none());
            assert_eq!(
                answer("request-A", "allow", &hash).await["state"],
                "unknown"
            );
            assert_eq!(
                answer("request-A", "deny", &hash).await["state"],
                "not_attempted"
            );
        }
        let posts = fs::read_to_string(root.path().join("synthetic_respond_marker")).unwrap();
        let ids: Vec<String> = posts
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["permissionId"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            ids,
            if scenario == "multi_gone" {
                vec!["request-A", "request-B"]
            } else {
                vec!["request-A"]
            }
        );
        return;
    }
    if scenario == "unsupported" {
        assert_eq!(action["state"], "unsupported");
        assert_eq!(action["permissionId"], "");
        let refused = client
            .post(format!("{endpoint}/synthetic-pending"))
            .json(&json!({"hostId":"fixture-host","response":choice,"remember":false}))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(refused["state"], "unsupported");
        assert!(!root.path().join("synthetic_respond_marker").exists());
        return;
    }
    assert_eq!(action["state"], "actionable");
    assert_eq!(action["permissionId"], "synthetic-pending");
    assert_eq!(
        action["detail"],
        json!({"toolName":"Synthetic tool","reason":"Synthetic reason","command":"printf fixture"}),
        "exact owner actionability must show the actual synthetic request before Allow"
    );
    let detail_hash = action["detailHash"]
        .as_str()
        .expect("exact detail binding")
        .to_owned();
    let targeted = client
        .get(format!("{endpoint}/synthetic-pending?hostId=fixture-host"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(targeted["state"], "actionable");
    for mode in ["multiple", "foreign"] {
        fs::write(root.path().join("mode"), mode).unwrap();
        let action = client
            .get(&discovery)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        if mode == "multiple" {
            assert_eq!(action["state"], "actionable");
            assert_eq!(action["permissionId"], "synthetic-pending");
            assert_eq!(action["pendingCount"], 2);
            assert_eq!(action["position"], 1);
        } else {
            assert_ne!(action["state"], "actionable");
            assert_eq!(action["permissionId"], "");
        }
    }
    fs::write(root.path().join("mode"), "no_detail").unwrap();
    let hidden = client
        .get(&discovery)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_ne!(hidden["state"], "actionable");
    let unbound = client
        .post(format!("{endpoint}/synthetic-pending"))
        .json(&json!({"hostId":"fixture-host","response":choice,"remember":false}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(unbound["state"], "not_attempted");
    assert!(!root.path().join("synthetic_respond_marker").exists());
    fs::write(root.path().join("mode"), "changed").unwrap();
    let refused=client.post(format!("{endpoint}/synthetic-pending")).json(&json!({"hostId":"fixture-host","response":choice,"remember":false,"detailHash":detail_hash})).send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(refused["state"], "detail_changed");
    assert!(!root.path().join("synthetic_respond_marker").exists());
    fs::remove_file(root.path().join("mode")).unwrap();
    let foreign = client
        .post(format!("{endpoint}/synthetic-pending"))
        .json(&json!({"hostId":"foreign","response":choice,"remember":false,"detailHash":detail_hash}))
        .send()
        .await
        .unwrap();
    assert!(!foreign.status().is_success());
    let absent = client
        .post(format!("{endpoint}/foreign-request"))
        .json(&json!({"hostId":"fixture-host","response":choice,"remember":false,"detailHash":detail_hash}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(absent["state"], "not_attempted");
    assert!(!root.path().join("synthetic_respond_marker").exists());
    for remember in [json!(true), json!("false"), Value::Null] {
        let refused = client
            .post(format!("{endpoint}/synthetic-pending"))
            .json(&json!({"hostId":"fixture-host","response":choice,"remember":remember,"detailHash":detail_hash}))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::BAD_REQUEST);
    }
    assert!(!root.path().join("synthetic_respond_marker").exists());
    let response = client
        .post(format!("{endpoint}/synthetic-pending"))
        .json(&json!({"hostId":"fixture-host","response":choice,"remember":false,"detailHash":detail_hash}))
        .send()
        .await
        .unwrap();
    let code = response.status();
    let body = response.json::<Value>().await.unwrap();
    let reached = root.path().join("synthetic_respond_marker").exists();
    eprintln!(
        "actual owner POST status={code} body={body} synthetic_adapter_respond_reached={reached}"
    );
    let expected = if scenario == "gone" || scenario == "deny" {
        "request_gone"
    } else {
        "unknown"
    };
    assert!(
        code.is_success() && body["state"] == expected && reached,
        "declared synthetic pending request did not reach actual owner: {body}, reached={reached}"
    );
    let same = client
        .post(format!("{endpoint}/synthetic-pending"))
        .json(&json!({"hostId":"fixture-host","response":choice,"remember":false,"detailHash":detail_hash}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(same["state"], expected);
    let opposite = client
        .post(format!("{endpoint}/synthetic-pending"))
        .json(&json!({"hostId":"fixture-host","response":other,"remember":false,"detailHash":detail_hash}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(opposite["state"], "not_attempted");
    let read = client
        .get(format!("{endpoint}?hostId=fixture-host"))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        read["permissionState"]["pendingCount"],
        if scenario == "gone" || scenario == "deny" {
            0
        } else {
            1
        }
    );
    let action = client
        .get(&discovery)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_ne!(action["state"], "actionable");
    assert_eq!(
        fs::read_to_string(root.path().join("synthetic_respond_marker"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    if scenario == "unknown" {
        drop(server);
        let (_restarted, addr) = launch(root.path(), &profile);
        let endpoint = format!(
            "http://{addr}/api/sessions/chatgpt/http-session/permissions/synthetic-pending"
        );
        for (choice, expected) in [(choice, "unknown"), (other, "not_attempted")] {
            let body = client
                .post(&endpoint)
                .json(&json!({"hostId":"fixture-host","response":choice,"remember":false,"detailHash":detail_hash}))
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(body["state"], expected);
        }
        assert_eq!(
            fs::read_to_string(root.path().join("synthetic_respond_marker"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn explicit_permission_button_reaches_registered_declared_ahap_owner() {
    run_case("gone").await;
}
#[tokio::test]
async fn unknown_is_never_replayed_or_changed() {
    run_case("unknown").await;
}
#[tokio::test]
async fn without_declared_capability_no_id_or_native_reply() {
    run_case("unsupported").await;
}

#[tokio::test]
async fn explicit_deny_is_also_exact_and_nonremembered() {
    run_case("deny").await;
}

#[tokio::test]
async fn slow_discovery_does_not_hold_the_authority_write_gate() {
    run_case("read_gate").await;
}

#[tokio::test]
async fn a_hold_created_during_discovery_prevents_disclosure() {
    run_case("read_hold").await;
}

#[tokio::test]
async fn several_pending_requests_are_answered_in_native_order_one_at_a_time() {
    run_case("multi_gone").await;
}
#[tokio::test]
async fn unknown_first_request_does_not_advance_to_next_or_replay() {
    run_case("multi_unknown").await;
}

#[path = "fixtures/session_rename_cases.rs"]
mod session_rename_cases;
