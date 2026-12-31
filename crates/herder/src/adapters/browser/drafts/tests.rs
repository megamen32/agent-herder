use super::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    os::unix::fs::{PermissionsExt, symlink},
    process::{Command, Stdio},
    sync::{Arc, Barrier},
    thread,
};

const SCOPE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ENDPOINT: &str = "ws://127.0.0.1:9222/devtools/browser/test-browser";
const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";
const MESSAGE: &str = "f0010000-0000-4000-8000-000000000001";
const LEGACY: &str = "draft:d0010000-0000-4000-8000-000000000001";

struct Home(PathBuf);
impl Home {
    fn new() -> Self {
        let path = env::temp_dir().join(format!("herder-browser-drafts-{}", new_uuid().unwrap()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn store(&self, harness: &str) -> DraftStore {
        self.scoped(harness, SCOPE, [ENDPOINT, "node", "instance", "context"])
    }
    fn scoped(&self, harness: &str, scope: &str, cdp: [&str; 4]) -> DraftStore {
        let [endpoint, node, instance, context] = cdp;
        let mut store = DraftStore::new(&self.0, harness, scope, endpoint, node, instance, context);
        // Unit tests use a private home even if a user's root override is set.
        store.root = self.0.join(DEFAULT_ROOT);
        store
    }
    fn dir(&self, harness: &str) -> PathBuf {
        self.0.join(DEFAULT_ROOT).join(harness).join(SCOPE)
    }
    fn disk(&self, harness: &str, id: &str) -> Value {
        serde_json::from_slice(&fs::read(self.dir(harness).join(filename(id).unwrap())).unwrap())
            .unwrap()
    }
    fn legacy(&self, harness: &str, value: &Value) {
        let dir = self.dir(harness);
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)
            .unwrap();
        let id = value["id"].as_str().unwrap();
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(filename(id).unwrap()))
            .unwrap();
        serde_json::to_writer(file, value).unwrap();
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn chatgpt_model_survives_binding_and_runner_restart_without_leaking_to_another_session() {
    let home = Home::new();
    let store = home.store("chatgpt");
    let id = store.create("chat").unwrap().id;
    let other = store.create("other chat").unwrap().id;
    assert_eq!(store.model_preference(&id, None).unwrap(), None);
    assert_eq!(store.model_preference(&id, Some("6.3 Astra")).unwrap().as_deref(), Some("6.3 Astra"));
    store.begin(&id).unwrap();
    store.bind(&id, REMOTE, MESSAGE, "first-tab").unwrap();
    drop(store);

    let reopened = home.store("chatgpt");
    assert_eq!(reopened.model_preference(&id, None).unwrap().as_deref(), Some("6.3 Astra"));
    assert_eq!(reopened.model_preference(&other, None).unwrap(), None);
    reopened.model_preference(&id, Some("current")).unwrap();
    assert_eq!(home.store("chatgpt").model_preference(&id, None).unwrap().as_deref(), Some("current"));
}

#[test]
fn deepseek_draft_can_be_created_and_read() {
    let home = Home::new();
    let store = home.store("deepseek");
    let draft = store.create("test").unwrap();
    assert_eq!(store.get(&draft.id).unwrap().id, draft.id);
}
#[test]
fn retarget_does_not_wait_for_a_contended_account_lock() {
    let home = Home::new();
    let store = home.store("chatgpt");
    let id = store.create("chat").unwrap().id;
    store.begin(&id).unwrap();
    store.bind(&id, REMOTE, MESSAGE, "original-tab").unwrap();
    let (_, _, guard) = store.directory(false).unwrap();
    guard.lock().unwrap();
    let worker = home.store("chatgpt");
    let worker_id = id.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = thread::spawn(move || {
        let _ = tx.send(worker.retarget(&worker_id, "original-tab", "reopened-tab"));
    });
    let result = rx.recv_timeout(std::time::Duration::from_millis(250));
    drop(guard);
    handle.join().unwrap();
    assert!(result.is_ok(), "retarget blocked the accepted receipt");
    let draft = store.get(&id).unwrap();
    assert_eq!(draft.state, DraftState::Admitted);
    assert_eq!(draft.remote_id.as_deref(), Some(REMOTE));
    assert_eq!(draft.first_message.as_deref(), Some(MESSAGE));
    assert_eq!(draft.target_id.as_deref(), Some("original-tab"));
    assert!(store.begin(&id).is_err());
}

#[test]
fn separate_processes_compete_then_restart_without_replaying() {
    const CHILD_HOME: &str = "HERDER_DRAFT_CAS_TEST_HOME";
    const CHILD_ID: &str = "HERDER_DRAFT_CAS_TEST_ID";
    if let Some(home) = env::var_os(CHILD_HOME) {
        let id = env::var(CHILD_ID).unwrap();
        let store = DraftStore::new(
            Path::new(&home),
            "zai",
            SCOPE,
            ENDPOINT,
            "node",
            "instance",
            "context",
        );
        assert_eq!(store.get(&id).unwrap().state, DraftState::Pending);
        println!("READY");
        io::stdout().flush().unwrap();
        io::stdin().read_exact(&mut [0u8]).unwrap();
        let exit = match store.begin(&id) {
            Ok(()) => 31,
            Err(e) if e.kind() == ErrorKind::AlreadyExists => 32,
            Err(e) => panic!("reserve first send: {e}"),
        };
        // Exit without running destructors or settling the winning reservation.
        std::process::exit(exit);
    }

    let home = Home::new();
    let pending = home.store("zai").create("first message").unwrap();
    let mut children = Vec::new();
    for _ in 0..2 {
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", thread::current().name().unwrap(), "--nocapture"])
            .env_remove("AGENT_HERDER_BROWSER_DRAFT_ROOT")
            .env(CHILD_HOME, &home.0)
            .env(CHILD_ID, &pending.id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        assert!(
            BufReader::new(child.stdout.take().unwrap())
                .lines()
                .any(|s| s.unwrap() == "READY")
        );
        children.push(child);
    }
    for child in &mut children {
        child.stdin.take().unwrap().write_all(b"!").unwrap();
    }
    let mut codes: Vec<_> = children
        .iter_mut()
        .map(|c| c.wait().unwrap().code().unwrap())
        .collect();
    codes.sort();
    assert_eq!(codes, [31, 32]);

    let store = home.store("zai");
    let id = &pending.id;
    assert_eq!(store.get(id).unwrap().state, DraftState::Sending);
    assert!(store.begin(id).is_err());
    assert!(store.reset(id).is_err());
    store.uncertain(id).unwrap();
    let restarted = home.store("zai");
    assert_eq!(restarted.get(id).unwrap().state, DraftState::Uncertain);
    assert!(restarted.begin(id).is_err());
    assert!(restarted.reset(id).is_err());
    restarted.bind(id, REMOTE, MESSAGE, "page-1").unwrap();
    let restored = home.store("zai").get(id).unwrap();
    assert_eq!(restored.state, DraftState::Admitted);
    assert_eq!(restored.remote_id.as_deref(), Some(REMOTE));
    assert_eq!(restored.target_id.as_deref(), Some("page-1"));
    assert_eq!(home.disk("zai", id)["nativeInputMessageId"], MESSAGE);
    assert_eq!(home.disk("zai", id)["remoteId"], format!("route:{REMOTE}"));
    assert!(store.begin(id).is_err());
    assert!(store.uncertain(id).is_err());
}

#[test]
fn only_preclick_owner_can_reset_and_binding_is_scoped_to_the_created_target() {
    let home = Home::new();
    let store = home.store("chatgpt");
    let id = &store.create("  chat  ").unwrap().id;
    let contender = home.store("chatgpt");
    store.begin(id).unwrap();
    assert!(contender.reset(id).is_err());
    store.reset(id).unwrap();
    contender.begin(id).unwrap();
    assert!(store.reset(id).is_err());
    for bad_target in [
        "ws://localhost:9000/devtools/page/a",
        "../tab",
        "x?target=y",
    ] {
        assert!(contender.bind(id, REMOTE, MESSAGE, bad_target).is_err());
    }
    assert!(
        contender
            .bind(id, &format!("route:{REMOTE}"), MESSAGE, "tab")
            .is_err()
    );
    assert_eq!(store.get(id).unwrap().state, DraftState::Sending);
    contender.bind(id, REMOTE, "message-7", "new-tab").unwrap();
    let disk = home.disk("chatgpt", id);
    assert_eq!(disk["remoteId"], REMOTE);
    assert_eq!(disk["nativeMessageId"], "message-7");
    assert!(disk.get("nativeInputMessageId").is_none());
    assert_eq!(store.get(id).unwrap().target_id.as_deref(), Some("new-tab"));
    for changed in [
        [
            "ws://127.0.0.1:9333/devtools/browser/other",
            "node",
            "instance",
            "context",
        ],
        [ENDPOINT, "other-node", "instance", "context"],
        [ENDPOINT, "node", "other-instance", "context"],
        [ENDPOINT, "node", "instance", "other-context"],
    ] {
        let other = home.scoped("chatgpt", SCOPE, changed);
        let draft = other.get(id).unwrap();
        assert_eq!(draft.remote_id.as_deref(), Some(REMOTE));
        assert_eq!(draft.target_id, None);
        assert_eq!(other.list().unwrap(), [draft]);
    }
    assert!(home.store("zai").list().unwrap().is_empty());
    assert_eq!(
        home.store("zai").get(id).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert!(
        home.scoped(
            "chatgpt",
            &"b".repeat(64),
            [ENDPOINT, "node", "instance", "context"]
        )
        .list()
        .unwrap()
        .is_empty()
    );
    assert!(contender.bind(id, MESSAGE, REMOTE, "other-page").is_err());
    assert_eq!(home.disk("chatgpt", id), disk);
    assert!(contender.retarget(id, "new-tab", "../tab").is_err());
    loop {
        match contender.retarget(id, "new-tab", "reopened-tab") {
            Ok(()) => break,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                let (_, _, guard) = contender.directory(false).unwrap();
                guard.lock().unwrap();
            }
            Err(e) => panic!("retarget failed: {e}"),
        }
    }
    assert!(contender.retarget(id, "new-tab", "stale-tab").is_err());
    let moved = store.get(id).unwrap();
    assert_eq!(moved.state, DraftState::Admitted);
    assert_eq!(moved.remote_id.as_deref(), Some(REMOTE));
    assert_eq!(moved.target_id.as_deref(), Some("reopened-tab"));
}

#[test]
fn zai_first_ticket_is_bound_to_one_reservation_key_and_target() {
    let home = Home::new();
    let store = home.store("zai");
    let other = home.store("zai");
    let id = store.create("private first tab").unwrap().id;
    let ticket = new_uuid().unwrap();
    let key = "a".repeat(4096);
    store.begin(&id).unwrap();
    assert!(other.arm_zai(&id, &key, "tab", &ticket).is_err());
    store.arm_zai(&id, &key, "tab", &ticket).unwrap();
    assert!(
        store
            .arm_zai(&id, "another-key", "other-tab", &ticket)
            .is_err()
    );
    let attempt = other.get(&id).unwrap().zai_attempt.unwrap();
    assert!(attempt.matches(&key));
    assert!(!attempt.matches("another-key"));
    assert_eq!(attempt.ticket, ticket);
    let elsewhere = home.scoped("zai", SCOPE, [ENDPOINT, "other", "instance", "context"]);
    assert!(elsewhere.get(&id).unwrap().zai_attempt.is_none());
    store.reset(&id).unwrap();
    assert!(other.get(&id).unwrap().zai_attempt.is_none());
    store.begin(&id).unwrap();
    store
        .arm_zai(&id, &key, "new-tab", &new_uuid().unwrap())
        .unwrap();
    store.uncertain(&id).unwrap();
    assert!(other.bind(&id, REMOTE, MESSAGE, "tab").is_err());
    other.bind(&id, REMOTE, MESSAGE, "new-tab").unwrap();
    store.bind(&id, REMOTE, MESSAGE, "new-tab").unwrap();
    assert!(store.bind(&id, REMOTE, "other-user", "new-tab").is_err());
    assert!(other.get(&id).unwrap().zai_attempt.unwrap().matches(&key));
    let legacy = store.create("older unbound send").unwrap();
    store.begin(&legacy.id).unwrap();
    assert!(other.get(&legacy.id).unwrap().zai_attempt.is_none());
}

#[test]
fn chatgpt_attempt_survives_uncertain_transition_and_restart() {
    let home = Home::new();
    let store = home.store("chatgpt");
    let id = store.create("persistent attempt").unwrap().id;
    store.begin(&id).unwrap();
    store
        .arm_chatgpt(
            &id,
            "input-1",
            "same text",
            "ticket-1",
            "tab-1",
            vec!["before-message".into()],
        )
        .unwrap();
    store.uncertain_chatgpt(&id, REMOTE).unwrap();

    let restarted = home.store("chatgpt");
    let attempt = restarted.get(&id).unwrap().chatgpt_attempt.unwrap();
    assert_eq!(attempt.input, "input-1");
    assert_eq!(attempt.text, "same text");
    assert_eq!(attempt.remote.as_deref(), Some(REMOTE));
    assert_eq!(attempt.target, "tab-1");
    assert_eq!(attempt.boundary, ["before-message"]);
    assert_eq!(restarted.get(&id).unwrap().state, DraftState::Uncertain);
    assert_eq!(
        home.disk("chatgpt", &id)["chatgptAttempt"]["remote"],
        REMOTE
    );
}

#[test]
fn chatgpt_bind_is_idempotent_after_reconciliation() {
    let home = Home::new();
    let store = home.store("chatgpt");
    let id = store.create("repeat receipt").unwrap().id;
    store.begin(&id).unwrap();
    store
        .arm_chatgpt(&id, "input-1", "same text", "ticket-1", "tab-1", vec![])
        .unwrap();
    store.uncertain(&id).unwrap();
    store.uncertain_chatgpt(&id, REMOTE).unwrap();
    store.bind(&id, REMOTE, "chatgpt-message", "tab-1").unwrap();
    store.bind(&id, REMOTE, "chatgpt-message", "tab-1").unwrap();
    assert_eq!(store.get(&id).unwrap().state, DraftState::Admitted);
    assert_eq!(
        home.disk("chatgpt", &id)["nativeMessageId"],
        "chatgpt-message"
    );
    let other = store.create("approval").unwrap().id;
    store.begin(&other).unwrap();
    store
        .arm_chatgpt(&other, "input-2", "text", "ticket-2", "tab-2", vec![])
        .unwrap();
    store.uncertain(&other).unwrap();
    approval::check_restart(&home.store("chatgpt"), &other, REMOTE);
}

#[test]
fn migrated_binding_keeps_legacy_target_and_zai_attempt_readable() {
    let home = Home::new();
    let old = home.store("zai");
    let id = old.create("migrate me").unwrap().id;
    let key = "original-key";
    old.begin(&id).unwrap();
    old.arm_zai(&id, key, "tab", &new_uuid().unwrap()).unwrap();
    old.bind(&id, REMOTE, MESSAGE, "tab").unwrap();

    let migrated = home
        .scoped(
            "zai",
            SCOPE,
            ["canonical-namespace", "node", "instance", "context"],
        )
        .with_legacy_target_binding(&old.target_binding);
    let restored = migrated.get(&id).unwrap();
    assert_eq!(restored.target_id.as_deref(), Some("tab"));
    assert!(restored.zai_attempt.unwrap().matches(key));

    let recovery = old.create("recover me").unwrap().id;
    old.begin(&recovery).unwrap();
    old.arm_zai(&recovery, key, "tab", &new_uuid().unwrap())
        .unwrap();
    old.uncertain(&recovery).unwrap();
    migrated.bind(&recovery, REMOTE, MESSAGE, "tab").unwrap();
    assert_eq!(migrated.get(&recovery).unwrap().state, DraftState::Admitted);

    let without_legacy = home.scoped(
        "zai",
        SCOPE,
        ["canonical-namespace", "node", "instance", "context"],
    );
    let unbound = without_legacy.get(&id).unwrap();
    assert_eq!(unbound.target_id, None);
    assert_eq!(unbound.zai_attempt, None);
}

#[test]
fn reads_typescript_records_and_preserves_legacy_recovery_fields() {
    let home = Home::new();
    for harness in ["chatgpt", "zai"] {
        let stored_remote = if harness == "zai" {
            format!("route:{REMOTE}")
        } else {
            REMOTE.to_owned()
        };
        home.legacy(
            harness,
            &json!({"id": LEGACY, "title": "TS", "state": "admitted",
            "createdAt": "2026-11-01T10:00:00.000Z", "remoteId": stored_remote}),
        );
        let store = home.store(harness);
        let restored = store.get(LEGACY).unwrap();
        assert_eq!(restored.remote_id.as_deref(), Some(REMOTE));
        assert_eq!(restored.target_id, None);
        assert_eq!(store.list().unwrap(), [restored]);
        assert!(store.begin(LEGACY).is_err());
        let uncertain = format!("draft:{}", new_uuid().unwrap());
        let digest = "e".repeat(64);
        home.legacy(
            harness,
            &json!({"id":uncertain,"title":"awaiting receipt","state":"uncertain",
            "createdAt":"2026-11-01T10:00:00.001Z","commandId":"original:1","inputDigest":digest}),
        );
        assert!(store.begin(&uncertain).is_err());
        store.bind(&uncertain, REMOTE, MESSAGE, "tab-2").unwrap();
        let disk = home.disk(harness, &uncertain);
        assert_eq!(disk["remoteId"], stored_remote);
        assert_eq!(disk["nativeInputMessageId"], MESSAGE);
        assert_eq!(disk["commandId"], "original:1");
        assert_eq!(disk["inputDigest"], digest);
        assert_eq!(store.list().unwrap()[0].id, uncertain);
    }
}

#[test]
fn missing_reads_stay_read_only_and_files_are_private() {
    let home = Home::new();
    let store = home.store("chatgpt");
    assert!(store.list().unwrap().is_empty());
    assert_eq!(store.get(LEGACY).unwrap_err().kind(), ErrorKind::NotFound);
    assert_eq!(fs::read_dir(&home.0).unwrap().count(), 0);
    for (harness, scope) in [("../zai", SCOPE), ("chatgpt", "../another-account")] {
        assert!(
            home.scoped(harness, scope, [ENDPOINT, "node", "instance", "context"])
                .create("bad")
                .is_err()
        );
    }
    let draft = store.create("   ").unwrap();
    assert_eq!(draft.title, "Новый чат ChatGPT");
    let dir = home.dir("chatgpt");
    let path = dir.join(filename(&draft.id).unwrap());
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    symlink(path, dir.join(filename(LEGACY).unwrap())).unwrap();
    fs::write(dir.join(".interrupted.tmp"), b"unfinished").unwrap();
    assert!(store.get(LEGACY).is_err());
    assert!(store.begin(LEGACY).is_err());
    assert!(store.get("../other.json").is_err());
    assert_eq!(store.list().unwrap(), [draft]);
    symlink(&dir, dir.parent().unwrap().join("b".repeat(64))).unwrap();
    let alias = home.scoped(
        "chatgpt",
        &"b".repeat(64),
        [ENDPOINT, "node", "instance", "context"],
    );
    assert!(alias.create("wrong account").is_err());
}

#[test]
fn concurrent_creates_past_many_records_all_land_and_the_list_shows_every_record() {
    const OLD: usize = 1000;
    let home = Home::new();
    let old = |n: usize| format!("draft:d0010000-0000-4000-8000-{n:012}");
    for n in 0..OLD {
        // The oldest record is a first send that an earlier process left in flight.
        let state = if n == 0 { "sending" } else { "pending" };
        home.legacy("zai", &json!({"id":old(n),"title":"old","state":state,"createdAt":format!("2026-01-01T00:00:00.{n:09}Z")}));
    }
    let go = Arc::new(Barrier::new(2));
    let created: Vec<_> = thread::scope(|threads| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let (store, go) = (home.store("zai"), Arc::clone(&go));
                threads.spawn(move || {
                    go.wait();
                    store.create("new").unwrap().id
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let store = home.store("zai");
    let list = store.list().unwrap();
    assert_eq!(list.len(), OLD + 2);
    assert!(list[..2].iter().all(|draft| created.contains(&draft.id)));
    assert_eq!(list.last().unwrap().id, old(0));
    store.recover_orphaned_sends();
    assert_eq!(store.get(&old(0)).unwrap().state, DraftState::Uncertain);
}

#[test]
fn a_send_left_in_flight_by_an_earlier_process_becomes_uncertain_once() {
    let home = Home::new();
    let store = home.store("chatgpt");
    let sending = store.create("sent").unwrap();
    store.begin(&sending.id).unwrap();
    let pending = store.create("not sent").unwrap();
    assert_eq!(store.recover_orphaned_sends(), 1, "the one draft in flight");
    assert_eq!(store.get(&sending.id).unwrap().state, DraftState::Uncertain);
    assert_eq!(store.get(&pending.id).unwrap().state, DraftState::Pending, "an unsent draft stays");
    // A send of this process, after the first look, is its own.
    let mine = store.create("mine").unwrap();
    store.begin(&mine.id).unwrap();
    assert_eq!(store.recover_orphaned_sends(), 0);
    assert_eq!(store.get(&mine.id).unwrap().state, DraftState::Sending);
}

#[test]
fn list_rereads_only_records_whose_file_changed() {
    let home = Home::new();
    let store = home.store("chatgpt");
    let id = store.create("chat").unwrap().id;
    assert_eq!(store.list().unwrap().len(), 1, "fills the cache");
    store.begin(&id).unwrap();
    store.bind(&id, REMOTE, MESSAGE, "tab").unwrap();
    let listed = store.list().unwrap();
    assert_eq!(listed[0].state, DraftState::Admitted, "the changed file is read again");
    assert_eq!(listed[0].remote_id.as_deref(), Some(REMOTE));
    // Another binding shares the cached record and still maps only its own fields.
    let other = home.scoped("chatgpt", SCOPE, [ENDPOINT, "node", "instance", "other"]);
    let other = other.list().unwrap();
    assert_eq!(other[0].state, DraftState::Admitted);
    assert_eq!(other[0].target_id, None);
    // A removed file leaves the list, also on the cached side.
    fs::remove_file(home.dir("chatgpt").join(filename(&id).unwrap())).unwrap();
    assert!(store.list().unwrap().is_empty());
}
