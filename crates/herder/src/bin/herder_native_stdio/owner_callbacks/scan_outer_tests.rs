use super::*;
#[path = "../../../../tests/support/read_census_fixture.rs"]
mod read_census_fixture;
use herder::{
    application::{
        scoped_stop::{registration::{BoundedSessionProbe, RegistrationRequest}, wait_automation::DependencyRegistry},
        target_gate::acquire_pinned,
    },
    auth::identity::{Action, Grant, PrivateResource},
    domain::{adapter::{SessionActivity, SessionSnapshot}, address::SessionRef},
    store::Writer,
};
use rusqlite::functions::FunctionFlags;
use std::{fs, os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt}, path::Path, sync::Arc};

struct Probe(InstanceRef);
impl BoundedSessionProbe for Probe {
    fn instance(&self) -> &InstanceRef { &self.0 }
    fn harness(&self) -> &str { "opencode" }
    fn probe_session(&self, id: &str) -> Result<SessionSnapshot, ()> {
        Ok(SessionSnapshot {
            address: SessionAddress { instance: self.0.clone(), native_session_id: id.into() },
            human_stop: false, activity: SessionActivity::Idle, capabilities: vec![],
        })
    }
}

fn owner(root: &Path) -> (BoundOwner, ScopedAuthority) {
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let db = root.join("state.db");
    let gate = root.join("gate");
    drop(Writer::create_file(&db).unwrap());
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, |_| Ok(1)).unwrap();
    conn.execute_batch(include_str!("../../../store/migration_v1_v2.sql")).unwrap();
    conn.execute_batch(include_str!("../../../store/migration_v2_v3.sql")).unwrap();
    drop(conn);
    let file = fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&gate).unwrap();
    let meta = file.metadata().unwrap();
    let guard = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    assert!(writer.initialize_fresh_stop_authority(&guard, "generation", "now").unwrap());
    writer.migrate_search_v4(&guard).unwrap();
    Writer::open_file(&db).unwrap().migrate_search_v5(&guard).unwrap();
    drop(guard);

    let script = root.join("runner.py");
    fs::write(&script, r#"import json,os,sys,time
for line in sys.stdin:
 r=json.loads(line); m=r['method']
 if m=='initialize':
  result={'harness':'opencode','capabilities':{'methods':['init','getSession']}}
 elif m=='init':result=None
 elif m=='getSession':
  child=r['params']['id']
  with open(os.path.join(os.environ['HOME'],'reads'),'a') as f:f.write(child+'\n')
  while os.path.exists(os.path.join(os.environ['HOME'],'pause')) and not os.path.exists(os.path.join(os.environ['HOME'],'release')):time.sleep(.01)
  result={'id':child,'harness':'opencode','status':'idle','meta':{'nativeLastTurn':{'turnId':'turn','status':'completed'}}}
 else:raise Exception('unexpected synthetic call '+m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':result}),flush=True)
"#).unwrap();
    let profile = serde_json::from_value(json!({
        "kind":"opencode","principal":"owner","node":"node","instance":"instance",
        "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":script,
        "code_home":root,"cwd":root
    })).unwrap();
    let authority = ScopedAuthority::new(db.clone(), gate.clone(), "generation".into()).unwrap();
    let opened = super::super::scoped_profile::OpenedOwner {
        authority:authority.clone(), owner:profile, database:db, gate,
        codex_http_start: None,
        generation:"generation".into(), legacy_workflow_owner:false, owner_host_exec:false, fingerprint:None,
    };
    let binding = super::super::owner_opencode::build_with_registry(opened, Arc::new(DependencyRegistry::new())).unwrap();
    assert!(binding.adapter_available);
    (binding, authority)
}

fn register(owner: &BoundOwner, authority: &ScopedAuthority, count: usize) {
    let grant = Grant {
        principal:owner.policy.principal.clone(),
        resource:PrivateResource::Resource(format!("instance:{}", serde_json::to_string(&owner.instance).unwrap())),
        action:Action::Write,
    };
    let probe = Probe(owner.instance.clone());
    let callback = CloudCompletion {
        sender: DeliveryPeer { host_id:"claude-web".into(), harness:"claude".into(), native_session_id:"session_fixture".into() },
        turn_id:"turn".into(),name:None,
    };
    assert!(is_claude_web(&callback.sender));
    for i in 0..count {
        let id = format!("child{i:04}");
        let row = authority.register_existing(&owner.identity, std::slice::from_ref(&grant), &probe,
            RegistrationRequest {native_session_id:&id, workspace:None, request_key:&id, now:"now", wait: std::time::Duration::ZERO }).unwrap();
        authority.callback_store(|mut w| callback.enroll(&mut w, &SessionRef(row.session_ref), "now")).unwrap().unwrap();
    }
}

#[test]
fn first_outer_pass_finds_the_only_pending_callback_behind_630_registered_children() {
    if read_census_fixture::parent(module_path!(), "first_outer_pass_finds_the_only_pending_callback_behind_630_registered_children") { return; }
    let _guard=stopping::test_guard();
    let temp = tempfile::tempdir().unwrap();
    let (owner, authority) = owner(temp.path());
    register(&owner, &authority, 630);
    let children = tracked_children(&owner).unwrap();
    assert_eq!(children.len(), 630);
    let pending_child = children.last().unwrap().reference.clone();
    let pending_native = children.last().unwrap().target.native_session_id.clone();
    // Real durable completed outbox rows, not an in-memory seen cache.
    for child in &children[..children.len()-1] {
        let event = ChildCompletion {
            event_id:"turn".into(), child:SessionRef(child.reference.clone()),
            parent:Some(SessionRef("claude-web:session_fixture".into())), confirmed:true,parent_stopped:false,
        };
        authority.callback_store(|w| {
            let mut core = CompletionCore::new(w, || 1);
            core.accept_payload(&event, json!({"message":"synthetic settled"})).unwrap();
            let lease = core.acquire_lease(&event, 100).unwrap();
            assert!(core.complete(&event, lease, Some(json!({"outcome":"delivered"}))).unwrap());
        }).unwrap();
    }
    let owners = [Arc::new(owner)];
    let mut seen = HashMap::new();
    let mut pending = VecDeque::new();
    let (_, reads) = scan(&owners, &mut seen, &mut pending, ScanKind::Full);
    assert!(reads <= 1, "settled callbacks must not consume native reads: {reads}");
    let mut delivered = Vec::new();
    let sent = completion::deliver_due(&authority, || now(), |item| {
        delivered.push(item.child.0.clone());
        Ok(Some(json!({"outcome":"delivered"})))
    }, |_| {});
    assert_eq!(sent, 1, "the only pending callback must be delivered in the first pass");
    assert_eq!(delivered, [pending_child.clone()]);
    assert_eq!(fs::read_to_string(temp.path().join("reads")).unwrap().lines().collect::<Vec<_>>(), [pending_native.as_str()]);
    let _ = scan(&owners, &mut seen, &mut pending, ScanKind::Full);
    assert_eq!(completion::deliver_due(&authority, || now(), |_| panic!("callback replay"), |_| {}), 0);
    let db = read_store(&owners[0].policy).unwrap();
    let recorded = completion::outbox_status(&db, &completion::outbox_key(&pending_child, "turn")).unwrap();
    assert_eq!(recorded["state"], "acked");
    assert_eq!(fs::read_to_string(temp.path().join("reads")).unwrap().lines().count(),1);
    read_census_fixture::finish(&[("callback:history", 1), ("callback:running", 0)]);
}

/// Release the synthetic runner even when a test assertion fails.
struct Release(std::path::PathBuf);
impl Drop for Release {
    fn drop(&mut self) { let _ = fs::write(&self.0, "release"); }
}

async fn until(label:&str,mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(5),async {
        while !ready() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap_or_else(|_|panic!("synthetic observation did not reach boundary: {label}"));
}

#[tokio::test]
async fn blocked_native_read_does_not_hold_the_next_pass_or_another_owner() {
    let _guard=stopping::test_guard();
    let slow_dir = tempfile::tempdir().unwrap();
    let fast_dir = tempfile::tempdir().unwrap();
    let (slow, slow_authority) = owner(slow_dir.path());
    let (fast, fast_authority) = owner(fast_dir.path());
    register(&slow,&slow_authority,1);
    register(&fast,&fast_authority,1);
    let slow_ref = tracked_children(&slow).unwrap()[0].reference.clone();
    let fast_children=tracked_children(&fast).unwrap();
    let fast_ref=fast_children[0].reference.clone();
    let fast_key=registration_key(&fast.policy.db,&fast.policy.generation,&fast.policy.principal.0,&fast_children[0]);
    fs::write(slow_dir.path().join("pause"),"pause").unwrap();
    let release = Release(slow_dir.path().join("release"));
    let owners = Arc::new(vec![Arc::new(slow),Arc::new(fast)]);
    let state = Arc::new(std::sync::Mutex::new(ScanState::default()));
    let plan = plan_scan_shared(&owners,&state,ScanKind::Full);
    assert_eq!(plan.scheduled_reads(),2);
    dispatch_plan(owners.clone(),state.clone(),plan);
    // Wait for actual fake runner receipt before examining concurrency.
    until("slow AHAP read entered",||slow_dir.path().join("reads").exists()).await;
    // Do not poll a SQLite read transaction while the fast worker commits:
    // the synthetic store uses the default journal and its writer timeout
    // is the same five seconds as our failure guard.
    until("fast owner slot released",||!state.lock().unwrap().owner_busy(1)).await;
    assert!(state.lock().unwrap().owner_busy(0),"slow owner must still be in flight");
    let mut fast_reads=1;
    let recorded=callback_recorded_in(&read_store(&owners[1].policy).unwrap(),&fast_ref,"turn");
    if !recorded {
        // A retry is permitted here only when the worker's actual local
        // admission-error result queued this exact key. A missing callback
        // without this evidence or a stuck slot is a failure, not tolerated.
        assert!(state.lock().unwrap().queued(&fast_key),"fast owner finished without receipt or local admission retry");
        let retry=plan_scan_shared(&owners,&state,ScanKind::Full);
        assert_eq!(retry.scheduled_reads(),1,"only the proved local admission retry may run");
        dispatch_plan(owners.clone(),state.clone(),retry);
        until("fast local retry slot released",||!state.lock().unwrap().owner_busy(1)).await;
        fast_reads=2;
    }
    assert!(callback_recorded_in(&read_store(&owners[1].policy).unwrap(),&fast_ref,"turn"));
    assert!(state.lock().unwrap().owner_busy(0));
    assert!(!callback_recorded_in(&read_store(&owners[0].policy).unwrap(),&slow_ref,"turn"));
    // The slow worker is still blocked; planning another pass completes
    // without waiting for it, and cannot enqueue another read for that owner.
    let next = tokio::time::timeout(Duration::from_secs(2), tokio::task::spawn_blocking({
        let owners=owners.clone();let state=state.clone();
        move ||plan_scan_shared(&owners,&state,ScanKind::Full).scheduled_reads()
    })).await.expect("scan waited for the blocked native read").unwrap();
    assert_eq!(next,0);
    drop(release);
    until("slow owner slot released",||state.lock().unwrap().busy_count()==0).await;
    assert!(callback_recorded_in(&read_store(&owners[0].policy).unwrap(),&slow_ref,"turn"));
    for authority in [&slow_authority,&fast_authority] {
        assert_eq!(completion::deliver_due(authority,now,|_|Ok(Some(json!({"outcome":"delivered"}))),|_|{}),1);
        assert_eq!(completion::deliver_due(authority,now,|_|panic!("callback replay"),|_|{}),0);
    }
    assert_eq!(fs::read_to_string(slow_dir.path().join("reads")).unwrap().lines().count(),1);
    assert_eq!(fs::read_to_string(fast_dir.path().join("reads")).unwrap().lines().count(),fast_reads);
}

#[test]
fn mismatched_receipt_remains_unresolved_at_the_real_discovery_and_delivery_edge() {
    let _guard=stopping::test_guard();
    let temp=tempfile::tempdir().unwrap();
    let (owner,authority)=owner(temp.path());
    register(&owner,&authority,1);
    let reference=tracked_children(&owner).unwrap()[0].reference.clone();
    let key=completion::outbox_key(&reference,"turn");
    // Syntactically valid record at the requested key, but the item proves
    // another child and turn. It is neither admission nor permission to send.
    let raw=json!({"item":{"child":"different-child","parent":"claude-web:session_fixture",
        "event_id":"other-turn","request_key":key,"payload":{}},"created_at":0,
        "attempts":1,"ready_at":0,"finished":false,"receipt":null}).to_string();
    authority.callback_store(|mut w|w.put_setting_once("completion-outbox-v1",&key,&raw,"now")).unwrap().unwrap();
    let owners=[Arc::new(owner)];
    let (_,reads)=scan(&owners,&mut HashMap::new(),&mut VecDeque::new(),ScanKind::Full);
    assert_eq!(reads,1,"planner found missing exact evidence; the edge must not skip it based on a mismatched receipt");
    {
        let db=read_store(&owners[0].policy).unwrap();
        assert!(!callback_recorded_in(&db,&reference,"turn"));
        let status=completion::outbox_status(&db,&key).unwrap();
        assert_eq!(status["state"],"unknown");
        assert_eq!(status["last_error"],"callback_identity_mismatch");
        assert_eq!(status["finished"],false);
        assert!(status.get("child").is_none(),"do not attribute another child's receipt");
        let unchanged:String=db.query_row("SELECT value_json FROM settings WHERE scope='completion-outbox-v1' AND setting_key=?1",[&key],|r|r.get(0)).unwrap();
        assert_eq!(unchanged,raw,"unresolved evidence must not be overwritten");
    }
    assert_eq!(completion::deliver_due(&authority,now,|_|panic!("mismatched receipt must not send even an overdue notice"),|_|{}),0);
}

#[test]
fn confirmed_opencode_input_without_watchdog_readiness_retries_once() {
    let _guard = stopping::test_guard();
    let temp = tempfile::tempdir().unwrap();
    let (owner, authority) = owner(temp.path());
    register(&owner, &authority, 1);
    let child = tracked_children(&owner).unwrap().remove(0).reference;
    let db = rusqlite::Connection::open(&owner.policy.db).unwrap();
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    db.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, move |_| Ok(version)).unwrap();
    db.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('t','owner','prepared','n','n')", []).unwrap();
    db.execute("INSERT INTO intents(intent_id,task_id,principal,target,request_key,payload_hash,state,native_receipt,created_at,updated_at,retain_until)
                VALUES ('input','t','owner',?1,'key','sha','confirmed',?2,'n','n','9999')",
                rusqlite::params![child, json!({"native_id":"turn"}).to_string()]).unwrap();
    let status = || completion::session_callbacks(&db, &child).unwrap();
    assert_eq!(status()[0]["state"], "waiting");
    let owners = [Arc::new(owner)];
    let mut seen = HashMap::new();
    let mut pending = VecDeque::new();
    let _ = scan(&owners, &mut seen, &mut pending, ScanKind::Full);
    let at = now();
    let retry = at + 1000;
    assert_eq!(completion::deliver_due(&authority, || at, |item| {
        assert_eq!(item.event_id, "input");
        Err(ParentSinkError { retry_at: Some(retry), ..ParentSinkError::unknown("offline") })
    }, |_| {}), 0);
    assert_eq!(status()[0]["state"], "retrying");
    assert_eq!(completion::deliver_due(&authority, || retry, |_| Ok(Some(json!({"outcome":"confirmed"}))), |_| {}), 1);
    let _ = scan(&owners, &mut seen, &mut pending, ScanKind::Full);
    let rows = status();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["state"], "delivered");
    assert_eq!(rows[0]["attempts"], 2);
}

#[test]
fn confirmed_opencode_input_and_watchdog_readiness_tell_the_parent_once() {
    let _guard = stopping::test_guard();
    let temp = tempfile::tempdir().unwrap();
    let (owner, authority) = owner(temp.path());
    register(&owner, &authority, 1);
    let child = tracked_children(&owner).unwrap().remove(0).reference;
    let db = rusqlite::Connection::open(&owner.policy.db).unwrap();
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    db.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, move |_| Ok(version)).unwrap();
    db.execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('t','owner','prepared','n','n')", []).unwrap();
    db.execute("INSERT INTO intents(intent_id,task_id,principal,target,request_key,payload_hash,state,native_receipt,created_at,updated_at,retain_until)
                VALUES ('input','t','owner',?1,'key','sha','confirmed',?2,'n','n','9999')",
                rusqlite::params![child, json!({"native_id":"turn"}).to_string()]).unwrap();
    // The watchdog settled the same run under its own continuation intent.
    db.execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES(?1,'watchdog',?2,1,'now')",
                rusqlite::params![json!(["stall-readiness", child]).to_string(), json!({"plan":"stop","detail":"done"}).to_string()]).unwrap();
    let owners = [Arc::new(owner)];
    let mut seen = HashMap::new();
    let mut pending = VecDeque::new();
    // The fixture has no live watchdog; the gate says it continues this child.
    let continued = |owner: &BoundOwner, reference: &str, parent: &DeliveryPeer| {
        let mut gate = super::readiness::gate(owner, reference, parent);
        gate.continuation = true;
        gate
    };
    let _ = scan_gated(&owners, &mut seen, &mut pending, ScanKind::Full, &continued);
    let mut sent = Vec::new();
    completion::deliver_due(&authority, now, |item| {
        sent.push(item.event_id.clone());
        Ok(Some(json!({"outcome":"confirmed"})))
    }, |_| {});
    assert_eq!(sent, ["input"]);
}

#[test]
fn enrolled_cloud_turn_is_not_repeated_by_creator_scan() {
    let _guard = stopping::test_guard();
    let temp = tempfile::tempdir().unwrap();
    let (owner, authority) = owner(temp.path());
    register(&owner, &authority, 1);
    let children = tracked_children(&owner).unwrap();
    assert_eq!(children.len(), 1);
    let child = &children[0];
    let record = herder::application::scoped_stop::attribution::AttributionRecord {
        created_by_session: Some(child.parent.clone()),
        parent_session: Some(child.parent.clone()),
        ..Default::default()
    };
    authority.callback_store(|w| {
        w.connection().execute(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES(?1,'created_by',?2,1,'now')",
            rusqlite::params![json!(["attribution", child.reference]).to_string(), serde_json::to_string(&record).unwrap()],
        ).unwrap();
    }).unwrap();
    let tracked = tracked_children(&owner).unwrap();
    assert_eq!(tracked.len(), 1, "enrolled turn must not also be tracked as a creator callback");
    assert!(tracked[0].completion.is_some());
}
