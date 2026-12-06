//! RED tests for contour B "admission" (step 1: diagnosis only, not fix code).
//! Mounted in the SCRATCH copy only: `#[cfg(test)] #[path = "admission_red.rs"] mod admission_red;`
//! inside crates/herder/src/adapters/codex/control.rs, right after `mod recovery;`.
//!
//! Entry points under test are the ones the real handlers call:
//!   create            -> BoundedFreshRootCreate::create_root_with_options -> start_thread_with_options
//!                        + BoundedNativeHandoff::submit_bounded_payload -> submit_input ("turn/start")
//!   auto-continuation -> SessionRecovery -> RecoveryControl::submit ("thread/resume" + "turn/start")
//! The fake app-server stands in for the provider limit the owner described:
//! gpt-6.2-astra holds 4 streams; a 5th concurrent stream is recorded as a breach (= 429).
use super::*;
use crate::application::scoped_stop::CodexCreateOptions;
use crate::domain::address::NodeRef;
use crate::domain::recovery::{RecoveryControl, RecoveryPermit, RecoveryRoute};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const FAKE: &str = r#"
import json, os, sys, threading, time
from pathlib import Path
home = Path(os.environ["CODEX_HOME"])
LIMIT = 4
CATALOG = ["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.1-terra"]
threads = {}
active = {}
peak = {}
active_threads = {}
inflight = []
lock = threading.Lock()
turn_n = 0
resumed = False

def journal(line):
    with (home / "journal").open("a") as f:
        f.write(line + "\n")

def releaser():
    seen = 0
    while True:
        try:
            lines = (home / "release").read_text().splitlines()
        except OSError:
            lines = []
        while seen < len(lines) and inflight:
            with lock:
                model, tid = inflight.pop(0)
                active[model] -= 1
                active_threads.pop(tid, None)
                journal("complete %s" % model)
            seen += 1
        time.sleep(0.05)
threading.Thread(target=releaser, daemon=True).start()

for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method, params = request["method"], request["params"]
    journal("rpc " + method)
    saved = {"id": "saved-thread", "source": "appServer", "cwd": str(home),
             "modelProvider": "pinned", "model": "gpt-6.2-astra",
             "status": {"type": "idle" if resumed else "notLoaded"}}
    if method == "initialize":
        result = {"codexHome": os.path.realpath(str(home))}
    elif method == "model/list":
        result = {"data": [{"model": m} for m in CATALOG], "nextCursor": None}
    elif method == "thread/start":
        model = params.get("model") or "gpt-6.1-terra"
        tid = "t%d" % (len(threads) + 1)
        threads[tid] = {"model": model, "cwd": params["cwd"]}
        journal("thread/start %s %s" % (tid, model))
        result = {"thread": {"id": tid, "model": model, "modelProvider":"pinned", "cwd": params["cwd"]},
                  "model": model, "reasoningEffort": None, "serviceTier": None}
    elif method == "thread/read":
        tid = params["threadId"]
        if tid == "saved-thread":
            result = {"thread": saved}
        else:
            t = threads[tid]
            result = {"thread": dict(saved, id=tid, model=t["model"], cwd=t["cwd"], status={"type": "inProgress" if tid in active_threads else "idle"})}
    elif method == "thread/list":
        result = {"data": [saved], "nextCursor": None}
    elif method == "thread/loaded/list":
        with lock:
            result = {"data": list(active_threads), "nextCursor": None}
    elif method == "thread/turns/list":
        result = {"data": [{"id": "old-turn", "status": "failed", "startedAt": 100, "completedAt": 101,
                            "itemsView": "summary",
                            "error": {"message": "provider rejected this request with HTTP 400"},
                            "items": [{"type": "userMessage", "id": "user-item"}]}],
                  "nextCursor": None, "backwardsCursor": None}
    elif method == "thread/items/list":
        result = {"data": [{"turnId": "old-turn", "item": {"id": "user-item", "type": "userMessage"}}],
                  "nextCursor": None}
    elif method == "thread/queue/list":
        result = {"data": [], "nextCursor": None}
    elif method == "config/read":
        result = {"config": {"model_provider":"pinned", "model":"gpt-6.2-astra", "model_providers": {"pinned": {"wire_api": "responses"}}}}
    elif method == "thread/resume":
        resumed = True
        saved["status"] = {"type": "idle"}
        result = {"thread": dict(saved, model=params.get("model") or "gpt-6.2-astra"),
                  "model": params.get("model") or "gpt-6.2-astra", "modelProvider": "pinned", "cwd": str(home)}
    elif method == "turn/start":
        tid = params["threadId"]
        model = params.get("model") or ("gpt-6.2-astra" if tid == "saved-thread" else threads[tid]["model"])
        with lock:
            turn_n += 1
            active[model] = active.get(model, 0) + 1
            peak[model] = max(peak.get(model, 0), active[model])
            active_threads[tid] = True
            inflight.append((model, tid))
            journal("turn/start %s %s active=%d" % (tid, model, active[model]))
            if active[model] > LIMIT:
                journal("BREACH 429 %s %s active=%d" % (model, tid, active[model]))
        result = {"turn": {"id": "turn-%d" % turn_n, "status": "inProgress"}}
    else:
        raise RuntimeError("unexpected method " + method)
    print(json.dumps({"id": request["id"], "result": result}), flush=True)
"#;

static NEXT: AtomicU64 = AtomicU64::new(1);

fn fake() -> (Arc<CodexControl>, PathBuf) {
    fake_with_limit(4)
}

fn fake_with_limit(max_concurrent: usize) -> (Arc<CodexControl>, PathBuf) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp")
        .join(format!(
            "herder-admission-red-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
    let home = root.join("home");
    let cwd = root.join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    let settings = home.join(".local/state/agent-herder/settings");
    fs::create_dir_all(&settings).unwrap();
    fs::write(
        settings.join("model-admission.json"),
        format!(
            r#"[{{"provider":"pinned","model":"gpt-6.2-astra","maxConcurrent":{max_concurrent},"ttlSeconds":180}}]"#
        ),
    )
    .unwrap();
    let executable = root.join("fake-codex");
    let staged = root.join("fake-codex.tmp");
    fs::write(&staged, format!("#!/usr/bin/python3\n{FAKE}")).unwrap();
    fs::rename(&staged, &executable).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let instance = InstanceRef {
        node: NodeRef("admission-red-node".into()),
        instance_id: "admission-red".into(),
    };
    let control = CodexControl::open_with_settings_home(
        CodexInstance {
            instance_id: instance.instance_id.clone(),
            executable,
            code_home: home.clone(),
            cwd: cwd.clone(),
            socket_path: None,
        },
        instance,
        Duration::from_secs(20),
        &home,
    )
    .unwrap();
    (Arc::new(control), root)
}

fn astra() -> CodexCreateOptions {
    CodexCreateOptions {
        model: Some("gpt-6.2-astra".into()),
        ..Default::default()
    }
}

fn start(control: &CodexControl, root: &Path) -> SessionAddress {
    control
        .start_thread_with_options(root.to_str().unwrap(), &astra())
        .unwrap()
}

fn plan(address: &SessionAddress) -> DispatchPlan {
    DispatchPlan {
        target: address.clone(),
        mode: SendMode::Start,
        expected_turn: None,
    }
}

fn journal(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("home/journal"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Four astra streams are busy. A fifth create and the auto-continuation of a dead
/// astra thread must wait for a slot instead of starting a fifth/sixth stream.
#[test]
fn fifth_create_and_auto_continuation_wait_for_a_slot_instead_of_exceeding_the_limit() {
    let (control, root) = fake();
    for index in 0..4 {
        let address = start(&control, &root);
        control
            .submit_bounded(plan(&address), "busy", &RequestKey(format!("busy-{index}")))
            .unwrap();
    }
    assert_eq!(
        journal(&root)
            .iter()
            .filter(|l| l.starts_with("turn/start"))
            .count(),
        4
    );

    // create #5: today this sends "turn/start" at once.
    let fifth = start(&control, &root);
    let writer = control.clone();
    let fifth_key = RequestKey("fifth-create".into());
    let create =
        std::thread::spawn(move || writer.submit_bounded(plan(&fifth), "fifth", &fifth_key));
    std::thread::sleep(Duration::from_millis(800));

    // auto-continuation: exactly what SessionRecovery::recover hands to the adapter.
    let target = SessionAddress {
        instance: control.instance().clone(),
        native_session_id: "saved-thread".into(),
    };
    let boundary = (0..20)
        .find_map(|_| match control.read_boundary(&target) {
            Ok(boundary) => boundary,
            Err(_) => {
                std::thread::sleep(Duration::from_millis(25));
                None
            }
        })
        .expect("fake recovery boundary should become readable");
    let route = RecoveryRoute {
        provider: boundary.provider.clone(),
        model: boundary.model.clone(),
    };
    let recovery_key = RequestKey("codex-recovery:red".into());
    let recovery = std::thread::spawn(move || {
        RecoveryControl::submit(
            &*control,
            &target,
            &boundary,
            &route,
            RecoveryPermit {
                reserve: 0,
                quota_proof: None,
                still_allowed: &|| true,
            },
            "Продолжай прерванную задачу с места остановки.",
            &recovery_key,
        )
    });
    std::thread::sleep(Duration::from_millis(800));

    // Free the four busy streams one by one: a queued implementation can proceed now.
    let mut release = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("home/release"))
        .unwrap();
    for _ in 0..4 {
        writeln!(release, "1").unwrap();
        std::thread::sleep(Duration::from_millis(400));
    }
    drop(release);
    let create = create.join().unwrap();
    let recovery = recovery.join().unwrap();
    std::thread::sleep(Duration::from_millis(500));

    let log = journal(&root);
    let breaches: Vec<_> = log
        .iter()
        .filter(|l| l.contains("BREACH"))
        .cloned()
        .collect();
    let starts: Vec<_> = log
        .iter()
        .filter(|l| l.starts_with("turn/start"))
        .cloned()
        .collect();
    eprintln!("JOURNAL\n{}", log.join("\n"));
    eprintln!("create#5 -> {create:?}\nauto-continuation -> {recovery:?}");
    let _ = fs::remove_dir_all(&root);
    assert!(
        breaches.is_empty(),
        "streams started beyond the provider limit (these die with 429 in production): {breaches:?}; starts: {starts:?}"
    );
    assert!(
        create.is_ok(),
        "queued create did not start after release: {create:?}"
    );
    assert!(
        recovery.is_ok(),
        "queued auto-continuation did not start after release: {recovery:?}"
    );
    assert_eq!(
        starts.len(),
        6,
        "both queued operations must eventually start: {starts:?}"
    );
}

/// A create that cannot get a slot is acknowledged as queued before the
/// native thread is created. The parent contour can attach its durable job to
/// this response without leaving a native thread behind.
#[test]
fn queued_create_is_refused_before_native_thread_start() {
    let (control, root) = fake();
    for index in 0..4 {
        let address = start(&control, &root);
        control
            .submit_bounded(plan(&address), "busy", &RequestKey(format!("busy-{index}")))
            .unwrap();
    }
    let before = journal(&root)
        .iter()
        .filter(|line| line.starts_with("thread/start"))
        .count();
    let result = control.admit_create(
        root.to_str().unwrap(),
        Some("gpt-6.2-astra"),
        "mcp-create:queued",
    );
    let after = journal(&root)
        .iter()
        .filter(|line| line.starts_with("thread/start"))
        .count();
    let _ = fs::remove_dir_all(&root);
    assert_eq!(
        result,
        crate::application::model_admission::Admission::Queued { position: 1 }
    );
    assert_eq!(after, before, "queued create must not call thread/start");
}

/// A promoted create keeps its reserved model slot until its first turn is
/// admitted, so the next queued create cannot overtake it between thread/start
/// and turn/start.
#[test]
fn promoted_create_reserves_the_slot_until_turn_start() {
    let (control, root) = fake_with_limit(1);
    let first = start(&control, &root);
    control
        .submit_bounded(plan(&first), "busy", &RequestKey("first".into()))
        .unwrap();
    assert_eq!(
        control.admit_create(root.to_str().unwrap(), Some("gpt-6.2-astra"), "second"),
        crate::application::model_admission::Admission::Queued { position: 1 }
    );
    fs::write(root.join("home/release"), "1\n").unwrap();
    let promoted = (0..30).find_map(|_| {
        let decision = control.admit_create(
            root.to_str().unwrap(),
            Some("gpt-6.2-astra"),
            "second",
        );
        if decision == crate::application::model_admission::Admission::Proceed {
            Some(decision)
        } else {
            std::thread::sleep(Duration::from_millis(50));
            None
        }
    });
    assert_eq!(
        promoted,
        Some(crate::application::model_admission::Admission::Proceed)
    );
    start(&control, &root);
    assert_eq!(
        control.admit_create(root.to_str().unwrap(), Some("gpt-6.2-astra"), "third"),
        crate::application::model_admission::Admission::Queued { position: 1 }
    );
    let _ = fs::remove_dir_all(&root);
}

/// create with a model id that is not in the instance catalog must be refused
/// before any native thread exists.
#[test]
fn create_with_unknown_model_is_refused_before_thread_start() {
    let (control, root) = fake();
    let result = control.start_thread_with_options(
        root.to_str().unwrap(),
        &CodexCreateOptions {
            model: Some("gpt-9-nope".into()),
            ..Default::default()
        },
    );
    let log = journal(&root);
    let _ = fs::remove_dir_all(&root);
    eprintln!("unknown model -> {result:?}; journal: {log:?}");
    assert!(
        matches!(&result, Err(SubmitError::DefinitelyNotSent { .. })),
        "unknown model id must be a clear pre-start refusal, got {result:?}"
    );
    assert!(
        !log.iter().any(|l| l.starts_with("thread/start")),
        "thread/start must not be sent for an unknown model: {log:?}"
    );
}
