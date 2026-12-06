//! The instance catalog gates native create: an id it does not list is refused
//! before `thread/start`; a listed one starts the thread as before.
use super::*;
use crate::domain::{address::NodeRef, turn_settings::TurnSettings};
use std::path::Path;

const FAKE: &str = r#"
import json, os, sys, time
from pathlib import Path

home = Path(os.environ["CODEX_HOME"])
pages = {
    None: [{"model": "gpt-6.2-astra", "isDefault": True}, {"model": "gpt-6.2-sol"},
           {"model": "gpt-5.6-luna", "hidden": True}],
    "p2": [{"model": "gpt-6.1-terra"}],
}
started = 0
thread_reads = 0
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method, params = request["method"], request["params"]
    with (home / "journal").open("a") as journal:
        print("rpc " + method, file=journal)
    if method == "initialize":
        result = {"codexHome": os.path.realpath(str(home))}
    elif method == "model/list":
        case = (home / "case").read_text() if (home / "case").exists() else "ok"
        if case == "unreadable":
            print(json.dumps({"id": request["id"], "error": {"code": -32000, "message": "catalog offline"}}), flush=True)
            continue
        cursor = params.get("cursor")
        if case == "timeout":
            (home / "refresh-started").touch()
            continue
        if case == "slow" and cursor is None:
            time.sleep(3)
        if case == "enabled-paused":
            (home / "refresh-started").touch()
            until = time.monotonic() + 2
            while not (home / "refresh-release").exists() and time.monotonic() < until:
                time.sleep(0.005)
        if case in ("enabled", "enabled-paused"):
            result = {"data": [{"model": "newly-enabled"}], "nextCursor": None}
        elif case in ("empty", "all-hidden"):
            rows = [{"model": "hidden", "hidden": True}] if case == "all-hidden" else []
            result = {"data": rows, "nextCursor": None}
        elif case in ("effort-enabled", "tier-enabled"):
            row = {"model": "gpt-6.1-terra"}
            if case == "effort-enabled":
                row["supportedReasoningEfforts"] = [{"reasoningEffort": "high"}]
            else:
                row["serviceTiers"] = [{"id": "priority"}]
            result = {"data": [row], "nextCursor": None}
        elif case == "malformed" and cursor == "p2":
            result = {"data": [{"model": ""}], "nextCursor": None}
        elif case == "partial":
            result = {"data": pages[None], "nextCursor": ""}
        elif case == "missing-cursor":
            result = {"data": pages[None]}
        else:
            result = {"data": pages.get(cursor, []), "nextCursor": "p2" if cursor is None else None}
    elif method == "thread/read":
        thread_reads += 1
        if thread_reads == 2 and (home / "hang-second-read").exists():
            (home / "second-read-started").touch()
            continue
        result = {"thread": {"id": params["threadId"], "model": "gpt-6.1-terra"}}
    elif method == "thread/settings/update":
        settings = {"model": "gpt-6.1-terra", **params}
        print(json.dumps({"method": "thread/settings/updated", "params": {
            "threadId": params["threadId"], "threadSettings": settings}}), flush=True)
        result = {}
    elif method == "thread/start":
        started += 1
        with (home / "journal").open("a") as journal:
            print("thread/start %s" % params.get("model"), file=journal)
        result = {"thread": {"id": "t%d" % started, "model": params.get("model")},
                  "model": params.get("model"), "reasoningEffort": None, "serviceTier": None}
    else:
        raise RuntimeError("unexpected method " + method)
    print(json.dumps({"id": request["id"], "result": result}), flush=True)
"#;

pub(crate) fn control(case: Option<&str>) -> (CodexControl, PathBuf) {
    control_with_timeout(case, Duration::from_secs(5))
}

pub(crate) fn control_with_timeout(
    case: Option<&str>,
    timeout: Duration,
) -> (CodexControl, PathBuf) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp")
        .join(format!(
            "herder-catalog-gate-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("app-server"),
        format!("#!/usr/bin/python3\n{FAKE}"),
    )
    .unwrap();
    if let Some(case) = case {
        fs::write(home.join("case"), case).unwrap();
    }
    let instance = InstanceRef {
        node: NodeRef("catalog-gate-node".into()),
        instance_id: "catalog-gate".into(),
    };
    let control = CodexControl::open(
        CodexInstance {
            instance_id: instance.instance_id.clone(),
            executable: PathBuf::from("/usr/bin/python3"),
            code_home: home.clone(),
            cwd: home.clone(),
            socket_path: None,
        },
        instance,
        timeout,
    )
    .unwrap();
    (control, root)
}

fn create(
    control: &CodexControl,
    root: &Path,
    model: Option<&str>,
) -> Result<SessionAddress, SubmitError> {
    control.start_thread_with_options(
        root.to_str().unwrap(),
        &crate::application::scoped_stop::CodexCreateOptions {
            model: model.map(str::to_owned),
            ..Default::default()
        },
        true,
    )
}

fn journal(root: &Path) -> Vec<String> {
    fs::read_to_string(root.join("home/journal"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn create_with_unknown_model_is_refused_before_thread_start() {
    let (control, root) = control(None);
    let result = create(&control, &root, Some("gpt-9-nope"));
    let log = journal(&root);
    drop(control);
    let _ = fs::remove_dir_all(&root);
    eprintln!("unknown model -> {result:?}; journal: {log:?}");
    let Err(SubmitError::DefinitelyNotSent { reason }) = &result else {
        panic!("unknown model id must be a clear pre-start refusal, got {result:?}")
    };
    assert!(reason.contains("unsupported_model"), "{reason}");
    assert!(
        !log.iter().any(|line| line.starts_with("thread/start")),
        "thread/start must not be sent for an unknown model: {log:?}"
    );
}

#[test]
fn hidden_model_is_refused_and_a_listed_one_on_a_later_page_starts() {
    let (control, root) = control(None);
    let hidden = create(&control, &root, Some("gpt-5.6-luna"));
    assert!(matches!(
        hidden,
        Err(SubmitError::DefinitelyNotSent { reason }) if reason.contains("unsupported_model")
    ));
    let listed = create(&control, &root, Some("gpt-6.1-terra")).unwrap();
    assert_eq!(listed.native_session_id, "t1");
    let default = create(&control, &root, None).unwrap();
    assert_eq!(default.native_session_id, "t2");
    let log = journal(&root);
    drop(control);
    let _ = fs::remove_dir_all(&root);
    assert_eq!(
        log.iter()
            .filter(|line| line.starts_with("thread/start"))
            .collect::<Vec<_>>(),
        ["thread/start gpt-6.1-terra", "thread/start None"]
    );
    assert_eq!(
        log.iter()
            .filter(|line| line.as_str() == "rpc model/list")
            .count(),
        2,
        "explicit models share the two-page snapshot: {log:?}"
    );
}

#[test]
fn unreadable_catalog_refuses_before_thread_start() {
    let (control, root) = control(Some("unreadable"));
    let result = create(&control, &root, Some("gpt-6.2-astra"));
    let log = journal(&root);
    drop(control);
    let _ = fs::remove_dir_all(&root);
    eprintln!("unreadable catalog -> {result:?}; journal: {log:?}");
    let Err(SubmitError::DefinitelyNotSent { reason }) = &result else {
        panic!("an unreadable catalog must not pass a model through, got {result:?}")
    };
    assert!(reason.contains("model_catalog_unavailable"), "{reason}");
    assert!(!log.iter().any(|line| line.starts_with("thread/start")));
}

#[test]
fn model_in_catalog_reads_the_same_pages() {
    let (control, root) = control(None);
    assert_eq!(control.model_in_catalog("gpt-6.2-astra"), Ok(true));
    assert_eq!(control.model_in_catalog("gpt-6.1-terra"), Ok(true));
    assert_eq!(control.model_in_catalog("gpt-5.6-luna"), Ok(false));
    assert_eq!(control.model_in_catalog("gpt-9-nope"), Ok(false));
    drop(control);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn create_uses_last_good_catalog_after_read_failure() {
    let (control, root) = control(None);
    assert_eq!(control.model_in_catalog("gpt-6.1-terra"), Ok(true));
    control.catalog.age_snapshot(Duration::from_secs(60));
    fs::write(root.join("home/case"), "unreadable").unwrap();
    let listed = create(&control, &root, Some("gpt-6.1-terra"));
    let missing = create(&control, &root, Some("gpt-9-nope"));
    let log = journal(&root);
    drop(control);
    fs::remove_dir_all(&root).unwrap();

    eprintln!("known model after catalog failure -> {listed:?}");
    eprintln!("missing model after catalog failure -> {missing:?}");
    assert_eq!(listed.unwrap().native_session_id, "t1");
    assert!(matches!(
        missing,
        Err(SubmitError::DefinitelyNotSent { reason }) if reason.contains("model_catalog_unavailable")
    ));
    assert_eq!(
        log.iter()
            .filter(|line| line.starts_with("thread/start"))
            .collect::<Vec<_>>(),
        ["thread/start gpt-6.1-terra"]
    );
}

#[test]
fn catalog_review_settings_timeout_is_not_sent_and_control_survives() {
    let (control, root) = control_with_timeout(None, Duration::from_millis(500));
    assert_eq!(control.model_in_catalog("gpt-6.1-terra"), Ok(true));
    control.catalog.age_snapshot(Duration::from_secs(60));
    fs::write(root.join("home/case"), "timeout").unwrap();

    let (effect, lock_free) = std::thread::scope(|scope| {
        let update = scope.spawn(|| {
            control.update_defaults(
                "t1",
                &TurnSettings {
                    model: Some("gpt-6.1-terra".into()),
                    ..Default::default()
                },
            )
        });
        let until = Instant::now() + Duration::from_secs(2);
        while journal(&root)
            .iter()
            .filter(|line| *line == "rpc model/list")
            .count()
            < 3
        {
            assert!(
                Instant::now() < until,
                "the refresh never reached the fake catalog"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let lock_free = control.state.try_lock().is_ok();
        (update.join().unwrap().unwrap_err(), lock_free)
    });
    let target = SessionAddress {
        instance: control.instance().clone(),
        native_session_id: "t1".into(),
    };
    let readback = control.current_settings(&target);
    let log = journal(&root);
    drop(control);
    fs::remove_dir_all(&root).unwrap();

    assert_eq!(effect["effect"], "none", "{effect}");
    assert!(lock_free, "catalog refresh held the control lock");
    assert_eq!(readback.unwrap().model.as_deref(), Some("gpt-6.1-terra"));
    assert!(!log.iter().any(|line| line == "rpc thread/settings/update"));
}

#[test]
fn catalog_review_invalid_pages_preserve_the_last_good_snapshot() {
    let (control, root) = control(None);
    let original = control.catalog.discover("codex");
    control.catalog.age_snapshot(Duration::from_secs(60));
    let results: Vec<_> = ["malformed", "partial", "missing-cursor"]
        .into_iter()
        .map(|case| {
            fs::write(root.join("home/case"), case).unwrap();
            (case, control.catalog.discover("codex"))
        })
        .collect();
    let log = journal(&root);
    drop(control);
    fs::remove_dir_all(&root).unwrap();

    for (case, result) in results {
        let mut expected = original.clone();
        expected["source"] = json!("cached");
        assert_eq!(result, expected, "{case}");
    }
    assert_eq!(
        log.iter().filter(|line| *line == "rpc model/list").count(),
        6
    );
}

#[test]
fn second_review_newly_enabled_model_starts_on_first_request() {
    let (control, root) = control(None);
    assert_eq!(control.catalog.discover("codex")["source"], "live");
    fs::write(root.join("home/case"), "enabled").unwrap();
    let result = create(&control, &root, Some("newly-enabled"));
    let log = journal(&root);
    drop(control);
    fs::remove_dir_all(&root).unwrap();

    eprintln!("newly enabled -> {result:?}");
    assert_eq!(result.unwrap().native_session_id, "t1");
    assert_eq!(
        log.iter().filter(|line| *line == "rpc model/list").count(),
        3
    );
}

#[test]
fn second_review_missing_model_is_refused_after_a_live_read() {
    let (control, root) = control(None);
    assert_eq!(control.catalog.discover("codex")["source"], "live");
    fs::write(root.join("home/case"), "enabled").unwrap();
    let result = create(&control, &root, Some("still-absent"));
    let log = journal(&root);
    drop(control);
    fs::remove_dir_all(&root).unwrap();

    let Err(SubmitError::DefinitelyNotSent { reason }) = result else {
        panic!("missing model must be refused before start: {result:?}");
    };
    assert!(reason.contains("unsupported_model"), "{reason}");
    let reads = log.iter().filter(|line| *line == "rpc model/list").count() - 2;
    eprintln!("still absent -> unsupported_model, additional live reads={reads}");
    assert_eq!(reads, 1);
    assert!(!log.iter().any(|line| line.starts_with("thread/start")));
}

fn concurrent_discovery(expired: bool) {
    use std::sync::mpsc::{self, RecvTimeoutError};

    let (control, root) = control(None);
    if expired {
        assert_eq!(control.catalog.discover("codex")["source"], "live");
        control.catalog.age_snapshot(Duration::from_secs(3599));
    }
    fs::write(root.join("home/case"), "enabled-paused").unwrap();
    let (first, second, early) = std::thread::scope(|scope| {
        let first = scope.spawn(|| control.catalog.discover("codex"));
        let until = Instant::now() + Duration::from_secs(2);
        while !root.join("home/refresh-started").exists() {
            assert!(Instant::now() < until, "the fake refresh never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (result_tx, result_rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let follower = &control;
        scope.spawn(move || {
            started_tx.send(()).unwrap();
            result_tx.send(follower.catalog.discover("codex")).unwrap();
        });
        started_rx.recv().unwrap();
        let early = result_rx.recv_timeout(Duration::from_millis(150));
        fs::write(root.join("home/refresh-release"), "").unwrap();
        let (second, early) = match early {
            Ok(result) => (result, true),
            Err(RecvTimeoutError::Timeout) => (result_rx.recv().unwrap(), false),
            Err(error) => panic!("follower disconnected: {error}"),
        };
        (first.join().unwrap(), second, early)
    });
    let log = journal(&root);
    drop(control);
    fs::remove_dir_all(&root).unwrap();

    let reads =
        log.iter().filter(|line| *line == "rpc model/list").count() - if expired { 2 } else { 0 };
    eprintln!(
        "expired={expired} -> refresh reads={reads}, follower returned early={early}, follower source={}",
        second["source"]
    );
    assert!(
        !early,
        "follower returned before refresh completed: {second}"
    );
    assert_eq!(first["source"], "live");
    assert_eq!(second, first);
    assert_eq!(reads, 1);
}

#[test]
fn second_review_concurrent_cold_reads_share_one_refresh() {
    concurrent_discovery(false);
}

#[test]
fn second_review_expired_snapshot_waits_for_refresh() {
    concurrent_discovery(true);
}

#[test]
fn third_review_settings_wait_for_a_three_second_cold_catalog() {
    let (control, root) = control_with_timeout(Some("slow"), Duration::from_secs(20));
    let settings = TurnSettings {
        model: Some("gpt-6.1-terra".into()),
        ..Default::default()
    };
    let result = control.update_defaults("t1", &settings);
    drop(control);
    fs::remove_dir_all(&root).unwrap();

    eprintln!("three-second cold catalog -> {result:?}");
    assert_eq!(result, Ok(settings));
}

#[test]
fn third_review_settings_refresh_before_refusing_new_options() {
    let results = [
        (
            "effort-enabled",
            TurnSettings {
                reasoning_effort: Some("high".into()),
                ..Default::default()
            },
        ),
        (
            "tier-enabled",
            TurnSettings {
                service_tier: Some("fast".into()),
                ..Default::default()
            },
        ),
    ]
    .map(|(case, requested)| {
        let (control, root) = control(None);
        assert!(control.model_in_catalog("gpt-6.1-terra").unwrap());
        fs::write(root.join("home/case"), case).unwrap();
        let observed = control.update_defaults("t1", &requested);
        drop(control);
        fs::remove_dir_all(&root).unwrap();
        (case, requested, observed)
    });
    for (case, requested, observed) in results {
        eprintln!("{case} after snapshot -> {observed:?}");
        let observed = observed.unwrap();
        assert_eq!(observed.overlay(&requested), observed);
    }
}

#[test]
fn third_review_empty_and_all_hidden_reads_preserve_the_snapshot() {
    let results = ["empty", "all-hidden"].map(|case| {
        let (control, root) = control(None);
        let mut expected = control.catalog.discover("codex");
        assert_eq!(expected["source"], "live");
        expected["source"] = json!("cached");
        control.catalog.age_snapshot(Duration::from_secs(60));
        fs::write(root.join("home/case"), case).unwrap();
        let observed = control.catalog.discover("codex");
        drop(control);
        fs::remove_dir_all(&root).unwrap();
        (case, expected, observed)
    });
    for (case, expected, observed) in results {
        eprintln!("{case} after snapshot -> source={}", observed["source"]);
        assert_eq!(observed, expected, "{case}");
    }
}

#[test]
fn third_review_refresh_outlives_the_initiators_deadline() {
    let (control, root) = control(Some("enabled-paused"));
    let (initiator, follower) = std::thread::scope(|scope| {
        let initiator = scope.spawn(|| {
            control
                .catalog
                .listed_model("newly-enabled", Instant::now() + Duration::from_millis(500))
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !root.join("home/refresh-started").exists() {
            assert!(Instant::now() < until, "the fake refresh never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        let follower = scope.spawn(|| control.catalog.discover("codex"));
        let initiator = initiator.join().unwrap();
        fs::write(root.join("home/refresh-release"), "").unwrap();
        (initiator, follower.join().unwrap())
    });
    let reads = journal(&root)
        .iter()
        .filter(|line| *line == "rpc model/list")
        .count();
    drop(control);
    fs::remove_dir_all(&root).unwrap();

    eprintln!(
        "initiator={initiator:?}, follower source={}, reads={reads}",
        follower["source"]
    );
    assert!(initiator.is_err());
    assert_eq!(follower["source"], "live");
    assert_eq!(follower["models"], json!(["newly-enabled"]));
    assert_eq!(reads, 1);
}
