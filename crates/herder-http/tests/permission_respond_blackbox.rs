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
                    wait: std::time::Duration::ZERO,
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

#[path = "permission_respond_blackbox/scenario.rs"]
mod scenario;
use scenario::run_case;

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
