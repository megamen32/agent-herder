use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct SlowApplication {
    calls: AtomicUsize,
}
impl ApplicationPort for SlowApplication {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        _: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(200));
            Some(CallToolResult::structured(json!({"completed":true})))
        })
    }
}

#[tokio::test]
async fn read_deadline_keeps_both_permits_until_nested_native_work_exits() {
    nested_read_keeps_permits(false).await;
}

#[tokio::test]
async fn disconnected_read_keeps_both_permits_until_native_work_exits() {
    nested_read_keeps_permits(true).await;
}

async fn nested_read_keeps_permits(disconnect: bool) {
    struct NestedRead {
        release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        started: Arc<tokio::sync::Notify>,
    }
    impl ApplicationPort for NestedRead {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            _: catalog::Request,
        ) -> ApplicationFuture<'a> {
            let release = self.release.lock().unwrap().take().unwrap();
            let started = self.started.clone();
            Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    started.notify_one();
                    release.recv_timeout(Duration::from_secs(3)).unwrap();
                })
                .await
                .unwrap();
                Some(CallToolResult::structured(json!({})))
            })
        }
    }
    let (release, held) = std::sync::mpsc::channel();
    let started = Arc::new(tokio::sync::Notify::new());
    let app: Arc<dyn ApplicationPort> = Arc::new(NestedRead {
        release: Mutex::new(Some(held)),
        started: started.clone(),
    });
    let mut server =
        NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
    let isolation = Arc::get_mut(server.isolation.as_mut().unwrap()).unwrap();
    isolation.read_timeout = if disconnect {
        Duration::from_secs(3)
    } else {
        Duration::from_millis(100)
    };
    let owner_slots = isolation.slots.clone();
    let owner_limit = owner_slots.available_permits();
    let node_slots = Arc::new(tokio::sync::Semaphore::new(1));
    server.set_node_slots(node_slots.clone());
    let request = catalog::dispatch("discover_projects", json!({})).unwrap();
    let call =
        tokio::spawn(async move { server.call_application(&app, request).await.unwrap() });
    tokio::time::timeout(Duration::from_secs(2), started.notified())
        .await
        .unwrap();
    if disconnect {
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
    } else {
        let result = call.await.unwrap();
        assert_eq!(
            result.structured_content.unwrap()["code"],
            "owner_read_timeout"
        );
    }
    let early = tokio::time::timeout(Duration::from_millis(60), node_slots.acquire()).await;
    let held_owner = owner_slots.available_permits();
    release.send(()).unwrap();
    assert!(
        early.is_err(),
        "node permit released before the native read exited"
    );
    assert_eq!(held_owner, owner_limit - 1);
    let permit = tokio::time::timeout(Duration::from_secs(2), node_slots.acquire())
        .await
        .unwrap()
        .unwrap();
    drop(permit);
    assert_eq!(owner_slots.available_permits(), owner_limit);
    assert_eq!(node_slots.available_permits(), 1);
}


#[tokio::test]
async fn codex_session_search_deadline_releases_owner_and_node_slots() {
    use crate::adapters::codex::{connection::CodexInstance, control::CodexControl};
    use crate::domain::address::{InstanceRef, NodeRef, SessionAddress};

    struct CodexSearch {
        control: CodexControl,
        target: SessionAddress,
        read_exits: Arc<AtomicUsize>,
    }

    impl ApplicationPort for CodexSearch {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                assert!(matches!(request, catalog::Request::Search(catalog::Search::Search { .. })));
                let budget = crate::application::session_search_budget::current();
                let result = self.control.read_search_thread(&self.target, budget.as_ref());
                assert!(result.is_err(), "the fake Codex server never answers thread/read");
                self.read_exits.fetch_add(1, Ordering::SeqCst);
                Some(CallToolResult::structured(json!({"native_read_exited":true})))
            })
        }
    }

    let fixture = tempfile::tempdir().unwrap();
    let code_home = fixture.path().join("home");
    std::fs::create_dir(&code_home).unwrap();
    std::fs::write(fixture.path().join("app-server"), r#"
import json, os, sys
for line in sys.stdin:
    request = json.loads(line)
    if request["method"] == "initialize":
        result = {"codexHome": os.path.realpath(os.environ["CODEX_HOME"])}
        print(json.dumps({"id": request["id"], "result": result}), flush=True)
    if request["method"] == "thread/read":
        open("thread-read-started", "w").close()
"#).unwrap();
    let instance = InstanceRef {
        node: NodeRef("test-node".into()),
        instance_id: "test-codex".into(),
    };
    let control = CodexControl::open(
        CodexInstance {
            instance_id: instance.instance_id.clone(),
            executable: "/usr/bin/python3".into(),
            code_home,
            cwd: fixture.path().to_path_buf(),
            socket_path: None,
        },
        instance.clone(),
        Duration::from_secs(5),
    )
    .unwrap();
    let read_exits = Arc::new(AtomicUsize::new(0));
    let app: Arc<dyn ApplicationPort> = Arc::new(CodexSearch {
        control,
        target: SessionAddress { instance, native_session_id: "thread-1".into() },
        read_exits: read_exits.clone(),
    });
    let mut server = NativeServer::with_application(Caller::Unknown, app.clone());
    server.set_owner_request_limit(1);
    let isolation = Arc::get_mut(server.isolation.as_mut().unwrap()).unwrap();
    isolation.read_timeout = Duration::from_millis(700);
    let owner = isolation.slots.clone();
    let node = Arc::new(Semaphore::new(1));
    server.set_node_slots(node.clone());

    let request = catalog::dispatch("search_sessions", json!({"query":"needle"})).unwrap();
    let result = server.call_application(&app, request).await.unwrap();
    assert_eq!(result.structured_content.unwrap()["code"], "owner_read_timeout");
    assert!(fixture.path().join("thread-read-started").exists(), "no native read was tested");
    let _permits = tokio::time::timeout(Duration::from_millis(350), async {
        (owner.acquire().await.unwrap(), node.acquire().await.unwrap())
    })
    .await
    .expect("search_sessions kept admission slots after its deadline");
    assert_eq!(read_exits.load(Ordering::SeqCst), 1, "admission ended before the native read");
}

#[tokio::test]
async fn timed_out_owner_read_keeps_capacity_and_mutations_keep_their_outcome() {
    let concrete = Arc::new(SlowApplication {
        calls: AtomicUsize::new(0),
    });
    let app: Arc<dyn ApplicationPort> = concrete.clone();
    let mut server =
        NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
    server.isolation = Some(Arc::new(OwnerIsolation {
        slots: Arc::new(tokio::sync::Semaphore::new(4)),
        active: Mutex::default(),
        retry_after: Default::default(),
        mutation_timeout: Duration::from_secs(135),
        read_timeout: Duration::from_millis(20),
        waiters: Arc::new(Semaphore::new(DEFAULT_OWNER_REQUEST_LIMIT)),
        create_preflights: Arc::new(Semaphore::new(DEFAULT_OWNER_REQUEST_LIMIT)),
        registry_reads: Arc::new(Semaphore::new(2)),
        coordination_reads: Arc::new(Semaphore::new(2)),
        workflow_saves: Arc::new(Semaphore::new(1)),
        workflow_controls: Arc::new(Semaphore::new(4)),
        stop_holds: Arc::new(Semaphore::new(1)),
        queued_creates: Mutex::default(),
    }));
    let read = || catalog::dispatch("discover_projects", json!({})).unwrap();
    let started = std::time::Instant::now();
    let result = server.call_application(&app, read()).await.unwrap();
    let failure = result.structured_content.unwrap();
    assert_eq!(failure["code"], "owner_read_timeout");
    assert_eq!(failure["operation"], "discover_projects");
    assert_eq!(failure["stage"], "owner");
    assert_eq!(failure["retry_after_ms"], 20);
    assert!(started.elapsed() < Duration::from_millis(150));
    assert_eq!(
        server.isolation.as_ref().unwrap().slots.available_permits(),
        3
    );
    let result = server.call_application(&app, read()).await.unwrap();
    let failure = result.structured_content.unwrap();
    assert_eq!(failure["code"], "owner_read_cooling_down");
    assert!((1..=20).contains(&failure["retry_after_ms"].as_u64().unwrap()));
    assert_eq!(concrete.calls.load(Ordering::SeqCst), 1);

    tokio::time::sleep(Duration::from_millis(220)).await;
    let mutation = catalog::dispatch(
        "session_stop",
        json!({"session_ref":"fixture","request_key":"fixture"}),
    )
    .unwrap();
    let result = server.call_application(&app, mutation).await.unwrap();
    assert_eq!(result.structured_content.unwrap()["completed"], true);
    assert_eq!(concrete.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn workflow_control_bypasses_occupied_session_slots() {
    let app: Arc<dyn ApplicationPort> = Arc::new(SlowApplication {
        calls: AtomicUsize::new(0),
    });
    let mut server = NativeServer::with_application(Caller::Unknown, app.clone());
    server.set_owner_request_limit(1);
    let admission = CreateAdmission {
        isolation: server.isolation.clone().unwrap(),
        node_slots: None,
        read_slots: None,
        label: AdmissionLabel {
            owner: None,
            caller: None,
            method: "session_deliver".into(),
        },
    };
    let _held = admission.acquire().await;
    let read = catalog::dispatch("discover_projects", json!({})).unwrap();
    let refused = server
        .call_application(&app, read)
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(refused["code"], "owner_busy");
    assert!(refused["retry_after_ms"].as_u64().unwrap() > 0);
    assert_eq!(refused["holders"][0]["method"], "session_deliver");

    for request in [
        catalog::dispatch("workflow_status", json!({"run_id":"run"})).unwrap(),
        catalog::dispatch(
            "workflow_save",
            json!({"name":"fixture","source":"export default async function main() {}"}),
        )
        .unwrap(),
    ] {
        let reply = tokio::time::timeout(
            Duration::from_secs(2),
            server.call_application(&app, request),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(reply.structured_content.unwrap()["completed"], true);
    }
}

#[tokio::test]
async fn workflow_control_deadlines_and_save_backpressure() {
    struct BlockedSave {
        release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        started: tokio::sync::Notify,
    }
    impl ApplicationPort for BlockedSave {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if matches!(
                    request,
                    catalog::Request::Workflow(catalog::Workflow::Save { .. })
                ) {
                    let release = self.release.lock().unwrap().take().unwrap();
                    self.started.notify_one();
                    let _ = release.recv_timeout(Duration::from_secs(3));
                } else {
                    std::thread::sleep(Duration::from_millis(200));
                }
                Some(CallToolResult::structured(json!({"completed":true})))
            })
        }
    }
    let (release, receiver) = std::sync::mpsc::channel();
    let worker = Arc::new(BlockedSave {
        release: Mutex::new(Some(receiver)),
        started: tokio::sync::Notify::new(),
    });
    let app: Arc<dyn ApplicationPort> = worker.clone();
    let mut server = NativeServer::with_application(Caller::Unknown, app.clone());
    server.set_owner_request_limit(1);
    let isolation = Arc::get_mut(server.isolation.as_mut().unwrap()).unwrap();
    isolation.read_timeout = Duration::from_millis(20);
    isolation.mutation_timeout = Duration::from_millis(100);
    let save = || {
        catalog::dispatch(
            "workflow_save",
            json!({"name":"fixture","source":"fixture"}),
        )
        .unwrap()
    };
    let status = || catalog::dispatch("workflow_status", json!({"run_id":"run"})).unwrap();
    let first = server.call_application(&app, save());
    let (first, started) = tokio::join!(
        first,
        tokio::time::timeout(Duration::from_secs(1), worker.started.notified())
    );
    started.unwrap();
    let first = first.unwrap().structured_content.unwrap();
    assert_eq!(first["code"], "owner_response_timeout");
    assert_eq!(first["effect"], "unknown");
    for (request, code, effect) in [
        (save(), "workflow_save_busy", "none"),
        (status(), "owner_read_timeout", "none"),
    ] {
        let result = server
            .call_application(&app, request)
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(result["code"], code);
        assert_eq!(result["effect"], effect);
    }
    let controls = &server.isolation.as_ref().unwrap().workflow_controls;
    drop(release);
    let _saturated = controls.acquire_many(4).await.unwrap();
    let result = server.call_application(&app, status()).await.unwrap();
    assert_eq!(
        result.structured_content.unwrap()["code"],
        "workflow_control_busy"
    );
}
#[tokio::test]
async fn workflow_wait_deadline_includes_status_probe() {
    let app: Arc<dyn ApplicationPort> = Arc::new(SlowApplication {
        calls: AtomicUsize::new(0),
    });
    let server =
        NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
    let target = catalog::AwaitKind::WorkflowRun {
        run_id: "run".into(),
        instance_ref: None,
    };
    let result = tokio::time::timeout(
        Duration::from_millis(100),
        server.await_target(&app, &target, Some(10), std::future::pending()),
    )
    .await
    .unwrap();
    assert_eq!(result.structured_content.unwrap()["status"], "timeout");
    let result = tokio::time::timeout(
        Duration::from_millis(100),
        server.await_target(
            &app,
            &target,
            Some(1_000),
            tokio::time::sleep(Duration::from_millis(10)),
        ),
    )
    .await
    .unwrap();
    assert_eq!(result.structured_content.unwrap()["code"], "cancelled");
}
#[tokio::test]
async fn concurrent_session_creates_make_one_session_and_busy_is_retryable() {
    struct CreateOnce {
        calls: AtomicUsize,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }
    impl ApplicationPort for CreateOnce {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if !matches!(request, catalog::Request::Create(_)) {
                    return None;
                }
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.entered.notify_one();
                self.release.notified().await;
                Some(CallToolResult::structured(json!({
                    "create": {"effect": "confirmed", "session_ref": "session:one"}
                })))
            })
        }
    }

    let concrete = Arc::new(CreateOnce {
        calls: AtomicUsize::new(0),
        entered: Arc::new(tokio::sync::Notify::new()),
        release: Arc::new(tokio::sync::Notify::new()),
    });
    let app: Arc<dyn ApplicationPort> = concrete.clone();
    let mut server =
        NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
    server.set_node_slots(Arc::new(tokio::sync::Semaphore::new(1)));
    let request = || {
        catalog::dispatch(
            "session_create",
            json!({"instance_ref":"fixture","prompt":"make one","request_key":"same-key"}),
        )
        .unwrap()
    };

    let first = server.call_application(&app, request());
    tokio::pin!(first);
    tokio::select! {
        _ = concrete.entered.notified() => {}
        _ = &mut first => panic!("the first create finished before admission was tested"),
    }

    let busy = server
        .call_application(&app, request())
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(busy["code"], "node_busy");
    assert_eq!(busy["effect"], "none");
    assert!(
        busy["retry_after_ms"].as_u64().unwrap_or_default() > 0,
        "a busy connection must tell the caller when to retry: {busy}"
    );
    assert_eq!(concrete.calls.load(Ordering::SeqCst), 1);

    concrete.release.notify_one();
    let created = first.await.unwrap().structured_content.unwrap();
    assert_eq!(created["create"]["session_ref"], "session:one");
    assert_eq!(concrete.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mutation_deadline_keeps_node_slot_until_worker_finishes() {
    let concrete = Arc::new(SlowApplication {
        calls: AtomicUsize::new(0),
    });
    let app: Arc<dyn ApplicationPort> = concrete.clone();
    let mut owner =
        NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
    let node = Arc::new(tokio::sync::Semaphore::new(1));
    owner.set_node_slots(node.clone());
    Arc::get_mut(owner.isolation.as_mut().unwrap())
        .unwrap()
        .mutation_timeout = Duration::from_millis(60);
    let mut sibling =
        NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
    sibling.set_node_slots(node.clone());
    let mutation = catalog::dispatch(
        "session_stop",
        json!({"session_ref":"fixture","request_key":"fixture"}),
    )
    .unwrap();
    let result = owner.call_application(&app, mutation).await.unwrap();
    assert_eq!(result.structured_content.unwrap()["retry"], "read_receipt");
    let read = catalog::dispatch("discover_projects", json!({})).unwrap();
    let result = sibling.call_application(&app, read).await.unwrap();
    assert_eq!(result.structured_content.unwrap()["code"], "node_busy");
    // The worker returns the slot when the submitted operation finishes.
    let _permit = tokio::time::timeout(Duration::from_secs(2), node.acquire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(concrete.calls.load(Ordering::SeqCst), 1);
}

/// Live 30.12: three searches of 270 s and a few other reads held every slot of
/// the node, and each delivery of a letter was refused with `node_busy`.
#[tokio::test]
async fn slow_reads_leave_a_node_slot_for_a_write() {
    let app: Arc<dyn ApplicationPort> = Arc::new(SlowApplication { calls: AtomicUsize::new(0) });
    let (node, reads) = (Arc::new(tokio::sync::Semaphore::new(2)), Arc::new(tokio::sync::Semaphore::new(1)));
    let owner = || {
        let mut owner = NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
        owner.set_node_slots(node.clone());
        owner.set_node_read_slots(reads.clone());
        Arc::get_mut(owner.isolation.as_mut().unwrap()).unwrap().read_timeout = Duration::from_millis(30);
        owner
    };
    let read = || catalog::dispatch("discover_projects", json!({})).unwrap();
    let code = |result: CallToolResult| result.structured_content.unwrap()["code"].clone();
    // Both reads outlive their callers; the second must not take the last slot.
    owner().call_application(&app, read()).await.unwrap();
    assert_eq!(code(owner().call_application(&app, read()).await.unwrap()), "node_busy");
    let write = catalog::dispatch("session_stop", json!({"session_ref":"fixture","request_key":"fixture"})).unwrap();
    let written = owner().call_application(&app, write).await.unwrap();
    assert_eq!(written.structured_content.unwrap()["completed"], true);
}

#[tokio::test(flavor = "current_thread")]
async fn shared_node_wakes_waiting_owner_without_permit_livelock() {
    let server = NativeServer::with_application(
        Caller::Unknown,
        Arc::new(SlowApplication {
            calls: AtomicUsize::new(0),
        }),
    )
    .with_owner_isolation();
    let node = Arc::new(tokio::sync::Semaphore::new(8));
    let held = node.clone().acquire_many_owned(8).await.unwrap();
    let admission = CreateAdmission {
        isolation: server.isolation.unwrap(),
        node_slots: Some(node),
        read_slots: None,
        label: AdmissionLabel {
            owner: None,
            caller: None,
            method: "create".into(),
        },
    };
    let release = Arc::new(tokio::sync::Notify::new());
    let (ready, mut arrivals) = tokio::sync::mpsc::channel(9);
    for _ in 0..9 {
        let admission = admission.clone();
        let ready = ready.clone();
        let release = release.clone();
        tokio::spawn(async move {
            let active = admission.acquire().await;
            ready.send(()).await.unwrap();
            release.notified().await;
            drop(active);
        });
    }
    drop(held);
    for _ in 0..8 {
        tokio::time::timeout(Duration::from_secs(2), arrivals.recv())
            .await
            .unwrap()
            .unwrap();
    }
    release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(2), arrivals.recv())
        .await
        .unwrap()
        .unwrap();
    release.notify_waiters();
}


struct SlowCoordinationRead;
impl ApplicationPort for SlowCoordinationRead {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match request {
                catalog::Request::Coordination {
                    name: "goal_list", ..
                } => std::thread::sleep(Duration::from_secs(5)),
                catalog::Request::Discover(catalog::Discover::Projects { .. }) => {
                    std::thread::sleep(Duration::from_millis(200))
                }
                _ => {}
            }
            Some(CallToolResult::structured(json!({"completed":true})))
        })
    }
}

#[tokio::test]
async fn adapter_read_cooldown_does_not_refuse_coordination_reads() {
    let app: Arc<dyn ApplicationPort> = Arc::new(SlowCoordinationRead);
    let mut server =
        NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
    Arc::get_mut(server.isolation.as_mut().unwrap())
        .unwrap()
        .read_timeout = Duration::from_millis(20);

    let timed_out = server
        .call_application(
            &app,
            catalog::dispatch("discover_projects", json!({})).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        timed_out.structured_content.unwrap()["code"],
        "owner_read_timeout"
    );
    let still_cooling = server
        .call_application(
            &app,
            catalog::dispatch("discover_projects", json!({})).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        still_cooling.structured_content.unwrap()["code"],
        "owner_read_cooling_down"
    );

    let started = std::time::Instant::now();
    for request in [
        catalog::dispatch("goal_list", json!({})).unwrap(),
        catalog::dispatch("mailbox_read", json!({"topic":"fixture","limit":10})).unwrap(),
    ] {
        let result = server.call_application(&app, request).await.unwrap();
        assert_ne!(
            result.structured_content.as_ref().and_then(|value| value["code"].as_str()),
            Some("owner_read_cooling_down")
        );
        assert_eq!(result.is_error, Some(false));
    }
    assert!(started.elapsed() >= Duration::from_secs(5));
}
