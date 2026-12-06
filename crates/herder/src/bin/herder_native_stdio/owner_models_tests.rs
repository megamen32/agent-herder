//! `discover models` must not depend on the shared message reader.
use super::*;
use crate::{
    adapters::codex::{connection::CodexInstance, read::CodexReader},
    auth::identity::{PrincipalId, VerifiedPrincipal},
    domain::address::{InstanceRef, NodeRef},
};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

const FAKE: &str = r#"
import json, os, sys
for line in sys.stdin:
    request = json.loads(line)
    if "id" not in request:
        continue
    method = request["method"]
    if method == "initialize":
        result = {"codexHome": os.path.realpath(os.environ["CODEX_HOME"])}
    elif method == "model/list":
        case = os.path.join(os.environ["CODEX_HOME"], "case")
        if os.path.exists(case):
            if open(case).read() == "timeout":
                open(os.path.join(os.environ["CODEX_HOME"], "refresh-started"), "w").close()
                continue
            print(json.dumps({"id": request["id"], "error": {"code": -32000, "message": "catalog offline"}}), flush=True)
            continue
        # Same wire shape as the live daemon: a page plus a cursor as a string.
        cursor = int(request["params"].get("cursor") or 0)
        rows = [{"model": "gpt-6.2-astra", "isDefault": cursor == 0},
                {"model": "gpt-6.2-sol"}, {"model": "gpt-6.1-terra"}]
        result = {"data": rows, "nextCursor": "100" if cursor == 0 else None}
    else:
        result = {}
    print(json.dumps({"id": request["id"], "result": result}), flush=True)
"#;

fn fixture() -> (CodexInstance, OwnerPolicy, PathBuf) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp")
        .join(format!(
            "herder-model-catalog-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
    let home = root.join("home");
    std::fs::create_dir_all(&home).unwrap();
    // The reader starts `<executable> app-server --stdio` in `cwd`; the script lives there.
    std::fs::write(
        root.join("app-server"),
        format!("#!/usr/bin/python3\n{FAKE}"),
    )
    .unwrap();
    let instance = InstanceRef {
        node: NodeRef("catalog-node".into()),
        instance_id: "codex-local".into(),
    };
    let process = CodexInstance {
        instance_id: instance.instance_id.clone(),
        executable: PathBuf::from("/usr/bin/python3"),
        code_home: home,
        cwd: root.clone(),
        socket_path: None,
    };
    let policy = OwnerPolicy {
        existing_sessions: Vec::new(),
        principal: PrincipalId("local-owner".into()),
        harness: "codex".into(),
        instance,
        generation: "generation".into(),
        db: root.join("state.db"),
        gate: root.join("gate"),
    };
    (process, policy, root)
}

async fn discover(models: &Reader, policy: &OwnerPolicy) -> Value {
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: policy.principal.clone(),
        }),
        None,
    );
    let request = Request::Discover(Discover::Models {
        instance_ref: policy.instance.instance_id.clone(),
    });
    models
        .call(&identity, &request, policy)
        .await
        .unwrap()
        .structured_content
        .unwrap()
}

#[tokio::test]
async fn discover_models_does_not_wait_for_the_shared_message_reader() {
    let (instance, policy, root) = fixture();
    // The message reader, held by a long read the way the callback scanner keeps it.
    let messages = Mutex::new(CodexReader::open(instance.clone(), Duration::from_secs(5)).unwrap());
    let (release, held) = std::sync::mpsc::channel::<()>();
    let holder = std::thread::spawn(move || {
        let _busy = messages.lock().unwrap();
        let _ = held.recv();
    });
    let models = Reader::Codex(Arc::new(CodexModelCatalog::new(
        instance,
        Duration::from_secs(20),
    )));

    let began = Instant::now();
    let value = tokio::time::timeout(Duration::from_secs(10), discover(&models, &policy))
        .await
        .expect("the catalog read must not wait for the message reader");
    let elapsed = began.elapsed();
    drop(release);
    holder.join().unwrap();
    let retry = discover(&models, &policy).await;
    let _ = std::fs::remove_dir_all(&root);
    eprintln!("while the message reader was busy ({elapsed:?}): {value}\nafter release: {retry}");
    assert_eq!(
        value["source"], "live",
        "catalog hidden behind a busy message reader: {value}"
    );
    assert_eq!(
        value["models"],
        json!(["gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.1-terra"])
    );
    assert_eq!(value["defaultModel"], "gpt-6.2-astra");
    assert_eq!(
        retry["models"], value["models"],
        "a healthy reader returns the same model IDs on the next call"
    );
}

#[tokio::test]
async fn an_unreadable_catalog_is_reported_with_its_reason() {
    let (mut instance, policy, root) = fixture();
    instance.code_home = root.join("missing");
    let models = Reader::Codex(Arc::new(CodexModelCatalog::new(
        instance,
        Duration::from_secs(20),
    )));
    let value = discover(&models, &policy).await;
    let _ = std::fs::remove_dir_all(&root);
    eprintln!("unreadable: {value}");
    assert_eq!(value["source"], "unavailable");
    assert_eq!(value["models"], json!([]));
    assert_ne!(
        value["error"], "No current model catalog available",
        "{value}"
    );
}

#[tokio::test]
async fn discover_returns_the_same_snapshot_after_failure_and_timeout() {
    let (instance, policy, root) = fixture();
    let models = Reader::Codex(Arc::new(CodexModelCatalog::new(
        instance,
        Duration::from_secs(20),
    )));
    let live = discover(&models, &policy).await;
    assert_eq!(live["source"], "live");
    assert_eq!(live["defaultModel"], "gpt-6.2-astra");

    for case in ["error", "timeout"] {
        std::fs::write(root.join("home/case"), case).unwrap();
        let cached = discover(&models, &policy).await;
        eprintln!(
            "{case} after catalog success -> source={}, models={}",
            cached["source"], cached["models"]
        );
        let mut expected = live.clone();
        expected["source"] = json!("cached");
        assert_eq!(cached, expected);
    }
    drop(models);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn queued_discovery_returns_snapshot_at_outer_deadline() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (instance, policy, root) = fixture();
    let models = Reader::Codex(Arc::new(CodexModelCatalog::new(
        instance,
        Duration::from_secs(20),
    )));

    let (elapsed, result) = runtime.block_on(async {
        assert_eq!(discover(&models, &policy).await["source"], "live");
        let (started, occupied) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || {
            started.send(()).unwrap();
            let _ = held.recv();
        });
        occupied.await.unwrap();

        let began = Instant::now();
        let result =
            tokio::time::timeout(Duration::from_millis(2750), discover(&models, &policy)).await;
        let elapsed = began.elapsed();
        drop(release);
        blocker.await.unwrap();
        (elapsed, result)
    });
    drop(runtime);
    drop(models);
    std::fs::remove_dir_all(&root).unwrap();

    eprintln!("warm discovery with a saturated pool -> {result:?} after {elapsed:?}");
    let result = result.expect("discovery must answer on its own 2.5-second deadline");
    assert_eq!(result["source"], "cached");
    assert_eq!(result["defaultModel"], "gpt-6.2-astra");
}

#[tokio::test]
async fn running_discovery_returns_snapshot_at_outer_deadline() {
    let (instance, policy, root) = fixture();
    let catalog = Arc::new(CodexModelCatalog::new(instance, Duration::from_secs(20)));
    let models = Reader::Codex(Arc::clone(&catalog));
    let mut expected = discover(&models, &policy).await;
    assert_eq!(expected["source"], "live");
    expected["source"] = json!("cached");
    catalog.age_snapshot(Duration::from_secs(300));
    std::fs::write(root.join("home/case"), "timeout").unwrap();

    let reader = Arc::clone(&catalog);
    let marker = root.join("home/refresh-started");
    let (release, held) = std::sync::mpsc::channel::<()>();
    let stalled = std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(2);
        while !marker.exists() {
            assert!(Instant::now() < until, "the running reader must refresh");
            std::thread::sleep(Duration::from_millis(5));
        }
        reader.with_refresh_outcome_locked(|| {
            let _ = held.recv_timeout(Duration::from_secs(4));
        });
    });

    let began = Instant::now();
    let actual =
        tokio::time::timeout(Duration::from_millis(2900), discover(&models, &policy)).await;
    let elapsed = began.elapsed();
    drop(release);
    stalled.join().unwrap();
    std::fs::remove_dir_all(&root).unwrap();

    let actual = actual.expect("discovery must answer while the worker is still stalled");
    eprintln!(
        "silent catalog at {elapsed:?} -> source={}, models={}",
        actual["source"], actual["models"]
    );
    assert!(elapsed >= models::MODEL_TIMEOUT);
    assert_eq!(actual, expected);
}
