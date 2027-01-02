//! The parent callback of an OpenCode child, end to end over a fake OpenCode:
//! the real native owner reads the fake's HTTP history, the real planner and
//! worker admit callbacks into the real store, and the real delivery takes them.
//! An "event" is what the OpenCode event watcher hands the planner; a "tick"
//! is the two-second timer pass. Every history read is counted by the fake.
use super::*;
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
use std::{
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
};

const NATIVE: &str = "ses_CallbackChild";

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

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
}

struct Stand {
    owners: Vec<Arc<BoundOwner>>,
    authority: ScopedAuthority,
    reference: String,
    grant: Grant,
    root: PathBuf,
    state: ScanState,
    _server: Server,
    _runtime: tokio::runtime::Runtime,
    _temp: tempfile::TempDir,
}

fn store(root: &Path) -> (PathBuf, PathBuf) {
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
    (db, gate)
}

fn fake_opencode(root: &Path) -> (Server, u16) {
    let mut child = Command::new("/usr/bin/python3")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/opencode_recovery_listing.py"))
        .env("HERDER_FAKE_SESSION_ID", NATIVE)
        .current_dir(root)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut port).unwrap();
    (Server(child), port.trim().parse().unwrap())
}

fn stand() -> Stand {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let (db, gate) = store(&root);
    // The child is working on its first turn when the owner starts.
    write_turns(&root, &[user("u1", 0)], true);
    let (server, port) = fake_opencode(&root);
    let profile = serde_json::from_value(json!({
        "kind":"opencode","principal":"owner","node":"node","instance":"instance",
        "executable":fs::canonicalize("/usr/bin/python3").unwrap(),
        "code_home":root,"cwd":root,
        "ahap_base_url":format!("http://127.0.0.1:{port}"),
        "ahap_env":{"AHAP_OPENCODE_PASSWORD":"fixture-only"}
    })).unwrap();
    let authority = ScopedAuthority::new(db.clone(), gate.clone(), "generation".into()).unwrap();
    let opened = super::super::scoped_profile::OpenedOwner {
        authority:authority.clone(), owner:profile, database:db, gate,
        codex_http_start: None,
        generation:"generation".into(), legacy_workflow_owner:false, owner_host_exec:false, adapter_startup:None, local_cabinet:false, fingerprint:None, profile_path:None,
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let owner = runtime
        .block_on(super::super::owner_native_opencode::build(opened, Arc::new(DependencyRegistry::new())))
        .unwrap();
    assert!(owner.callback_events.is_some(), "the native OpenCode owner has an event feed");
    let grant = Grant {
        principal:owner.policy.principal.clone(),
        resource:PrivateResource::Resource(format!("instance:{}", serde_json::to_string(&owner.instance).unwrap())),
        action:Action::Write,
    };
    let row = authority.register_existing(&owner.identity, std::slice::from_ref(&grant), &Probe(owner.instance.clone()),
        RegistrationRequest {native_session_id:NATIVE, workspace:None, request_key:"child", now:"now", wait:std::time::Duration::ZERO}).unwrap();
    // Created by a ZCode session: an ordinary (not claude.ai) parent.
    let record = herder::application::scoped_stop::attribution::AttributionRecord {
        created_by_session: Some(DeliveryPeer { host_id:"node".into(), harness:"zcode".into(), native_session_id:"parent".into() }),
        ..Default::default()
    };
    authority.callback_store(|w| {
        w.connection().execute(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES(?1,'created_by',?2,1,'now')",
            rusqlite::params![json!(["attribution", row.session_ref]).to_string(), serde_json::to_string(&record).unwrap()],
        ).unwrap();
    }).unwrap();
    let owners = vec![Arc::new(owner)];
    assert_eq!(tracked_children(&owners[0]).unwrap().len(), 1);
    Stand {
        owners, authority, reference:row.session_ref, grant, root, state:ScanState::default(),
        _server:server, _runtime:runtime, _temp:temp,
    }
}

/// OpenCode clocks are milliseconds; the turns are placed just before now.
fn at(offset: u64) -> u64 { now().saturating_sub(60_000) + offset }

fn user(id: &str, offset: u64) -> Value {
    json!({"type":"user","id":id,"text":"work","time":{"created":at(offset)}})
}

/// A reply to `parent`: open (`None`), ended, or ended with `error`.
fn reply(id: &str, parent: &str, offset: u64, ended: Option<u64>, error: Option<Value>) -> Value {
    let mut time = json!({"created":at(offset)});
    if let Some(ended) = ended { time["completed"] = json!(at(ended)); }
    json!({"type":"assistant","id":id,"parentID":parent,"time":time,
        "content":[{"type":"text","text":format!("answer {parent}")}],
        "finish":(ended.is_some() && error.is_none()).then_some("stop"),"error":error})
}

fn write_turns(root: &Path, messages: &[Value], busy: bool) {
    let time = if busy {
        json!({"created":at(0),"updated":at(50_000),"busy":at(50_000)})
    } else {
        json!({"created":at(0),"updated":at(50_000),"busy":at(1),"idle":at(50_000)})
    };
    // Newest first, as OpenCode pages its history.
    let messages: Vec<_> = messages.iter().rev().cloned().collect();
    fs::write(root.join("turns.json"), json!({"time":time,"messages":messages}).to_string()).unwrap();
}

impl Stand {
    fn turns(&self, messages: &[Value], busy: bool) { write_turns(&self.root, messages, busy); }
    fn reads(&self) -> usize {
        fs::read_to_string(self.root.join("message-reads")).map(|reads| reads.lines().count()).unwrap_or(0)
    }
    fn pass(&mut self, kind: ScanKind<'_>) { let _ = scan_state(&self.owners, &mut self.state, kind); }
    /// The watcher saw `session.execution.succeeded` (or `.interrupted`).
    fn event(&mut self) {
        let dirty = HashSet::from([(self.owners[0].instance.clone(), NATIVE.to_owned())]);
        self.pass(ScanKind::Reactive(&dirty));
    }
    fn ticks(&mut self, count: usize) { for _ in 0..count { self.pass(ScanKind::Legacy); } }
    fn full(&mut self) { self.pass(ScanKind::Full); }
    /// What reached the parent since the last call, in order.
    fn delivered(&self) -> Vec<String> {
        let mut sent = Vec::new();
        completion::deliver_due(&self.authority, now, |item| {
            sent.push(format!("{} {}", item.event_id, item.payload["message"].as_str().unwrap_or_default()));
            Ok(Some(json!({"outcome":"delivered"})))
        }, |_| {});
        sent
    }
    fn turn_ids(&self) -> Vec<String> {
        self.delivered().iter().map(|line| line.split_whitespace().next().unwrap_or_default().to_owned()).collect()
    }
    /// The safety net and the timer find nothing more to say.
    fn assert_quiet(&mut self) {
        self.ticks(3);
        self.full();
        self.event();
        self.ticks(3);
        assert_eq!(self.delivered(), Vec::<String>::new(), "a turn was reported twice");
    }
}

fn wait_for_follow_up() {
    std::thread::sleep(Duration::from_millis(turn_end::FOLLOW_UP_INTERVAL_MS + 50));
}

#[test]
fn end_of_turn_is_read_on_the_event_and_reported_once() {
    let _guard = stopping::test_guard();
    let mut stand = stand();
    stand.turns(&[user("u1", 0), reply("a1", "u1", 10, None, None)], true);
    // The event comes a moment before the store shows the end.
    stand.event();
    assert_eq!(stand.reads(), 1, "the event is read at once");
    assert_eq!(stand.turn_ids(), Vec::<String>::new());
    stand.pass(ScanKind::Store);
    assert_eq!(stand.reads(), 1, "a store wake must not consume the timed follow-up");
    stand.turns(&[user("u1", 0), reply("a1", "u1", 10, Some(20), None)], false);
    wait_for_follow_up();
    stand.ticks(1);
    assert_eq!(stand.turn_ids(), ["u1"], "the end is read on the next tick, not by the five-minute pass");
    assert!(stand.reads() <= 2, "reads: {}", stand.reads());
    let before = stand.reads();
    stand.assert_quiet();
    assert!(stand.reads() - before <= 2, "an ended turn costs at most one more read: {}", stand.reads() - before);
}

#[test]
fn a_message_to_an_idle_worker_is_read_on_the_event_and_reported_once() {
    let _guard = stopping::test_guard();
    let mut stand = stand();
    let first = [user("u1", 0), reply("a1", "u1", 10, Some(20), None)];
    stand.turns(&first, false);
    stand.full();
    assert_eq!(stand.turn_ids(), ["u1"]);
    stand.full();
    // A message to the idle worker (MCP deliver_message): a new turn runs.
    let mut second = first.to_vec();
    second.extend([user("u2", 30_000), reply("a2", "u2", 30_010, None, None)]);
    stand.turns(&second, true);
    stand.event();
    second[3] = reply("a2", "u2", 30_010, Some(30_020), None);
    stand.turns(&second, false);
    wait_for_follow_up();
    stand.ticks(1);
    assert_eq!(stand.turn_ids(), ["u2"], "the idle turn is reported within a tick of its end");
    stand.assert_quiet();
}

#[test]
fn two_turns_in_a_row_are_both_reported_once() {
    let _guard = stopping::test_guard();
    let mut stand = stand();
    // The first turn ended and the next one started before the read.
    let mut messages = vec![user("u1", 0), reply("a1", "u1", 10, Some(20), None), user("u2", 25), reply("a2", "u2", 30, None, None)];
    stand.turns(&messages, true);
    stand.event();
    assert_eq!(stand.turn_ids(), ["u1"], "the first turn is not lost behind the running one");
    messages[3] = reply("a2", "u2", 30, Some(40), None);
    stand.turns(&messages, false);
    wait_for_follow_up();
    stand.ticks(1);
    assert_eq!(stand.turn_ids(), ["u2"]);
    stand.assert_quiet();
}

#[test]
fn a_stop_reports_stopped_once_and_the_stopped_session_can_be_archived() {
    let _guard = stopping::test_guard();
    let mut stand = stand();
    stand.turns(&[user("u1", 0), reply("a1", "u1", 10, None, None)], true);
    stand.full();
    assert_eq!(stand.turn_ids(), Vec::<String>::new());
    let stop = Grant {
        principal: stand.grant.principal.clone(),
        resource: PrivateResource::Resource("humanstop:global".into()),
        action: Action::Write,
    };
    stand.authority.stop(&stand.owners[0].identity, &[stop], "global", "test stop", "now").unwrap();
    let aborted = json!({"type":"aborted","message":"Step interrupted"});
    stand.turns(&[user("u1", 0), reply("a1", "u1", 10, Some(15), Some(aborted))], false);
    stand.event();
    let sent = stand.delivered();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with("u1 ") && sent[0].contains("finished this turn: stopped"), "{sent:?}");
    stand.assert_quiet();
    // Archiving is a write on the session itself, not on its instance.
    let session = Grant {
        principal: stand.grant.principal.clone(),
        resource: PrivateResource::Session(SessionRef(stand.reference.clone())),
        action: Action::Write,
    };
    let archived = stand.authority.archive_session(
        &stand.owners[0].identity, &[session], &SessionRef(stand.reference.clone()),
        &stand.owners[0].instance, "archive-stopped", |id| Ok(json!({"ok":true,"sessionId":id})),
    ).unwrap();
    assert_eq!(archived["effect"], "confirmed", "{archived}");
    let db = read_store(&stand.owners[0].policy).unwrap();
    let held: i64 = db.query_row("SELECT COUNT(*) FROM humanstop_holds WHERE released_at IS NULL", [], |row| row.get(0)).unwrap();
    assert!(held > 0, "the stop still holds against automatic continuing");
}
