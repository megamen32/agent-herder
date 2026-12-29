//! Lease queue tests.

use super::apply::*;
use super::queue::OFFER;
use super::storage::*;
use super::types::*;
use crate::domain::lease_holder::{HolderInfo, is_orphan};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

fn acquire(id: &str, ttl: u64, now: u64) -> Operation {
    Operation::Acquire(Entry::new(id.into(), format!("q-{id}"), ttl, now))
}
fn info(host: &str, pid: u32) -> HolderInfo {
    HolderInfo {
        purpose: Some("deploy".into()),
        harness: Some("opencode".into()),
        host: Some(host.into()),
        pid: Some(pid),
    }
}
#[test]
fn orphan_decision_is_pure_and_fails_open() {
    let i = info("h", 7);
    assert!(is_orphan(Some(&i), "h", false));
    assert!(!is_orphan(Some(&i), "h", true));
    assert!(
        !is_orphan(Some(&i), "other", false),
        "remote holder is never reaped"
    );
    assert!(!is_orphan(None, "h", false));
    assert!(!is_orphan(
        Some(&HolderInfo {
            pid: Some(7),
            ..Default::default()
        }),
        "h",
        false
    ));
}
#[test]
fn status_shows_who_holds_and_reap_frees_dead_holder() {
    let mut q = Queue::default();
    let a = Entry::new("a".into(), "q-a".into(), 600, 1).with_info(info("h", 1));
    q.run(Operation::Acquire(a), 1);
    q.run(acquire("b", 600, 2), 2);
    let st = q.run(Operation::Status, 3);
    assert_eq!(st["holder"]["holder_info"]["purpose"], "deploy");
    assert_eq!(st["holder"]["holder_info"]["harness"], "opencode");
    let queued = q.run(acquire("c", 600, 2), 2);
    assert_eq!(queued["held_by"]["holder_info"]["harness"], "opencode");
    let again = q.run(acquire("c", 600, 3), 3);
    assert_eq!(again["held_by"]["holder_info"]["harness"], "opencode");
    let reaped = q.reap(&|e| e.session_id == "a", 4);
    assert_eq!(reaped.len(), 1);
    assert_eq!(reaped[0]["holder_info"]["pid"], 1);
    let st = q.run(Operation::Status, 5);
    assert_eq!(st["holder"]["session_id"], "b");
}
#[test]
fn fifo_release_retries_and_cancel() {
    let mut q = Queue::default();
    for (i, s) in ["a", "b", "c"].into_iter().enumerate() {
        assert_eq!(q.run(acquire(s, 20, 1), 1)["position"], i);
        assert_eq!(q.run(acquire(s, 20, 2), 2)["position"], i);
    }
    q.run(Operation::Cancel("q-c".into()), 3);
    for _ in 0..2 {
        q.run(Operation::Release("a".into()), 4);
    }
    let state = q.run(Operation::Status, 5);
    assert_eq!(state["holder"]["session_id"], "b");
    assert_eq!(state["holder"]["age_seconds"], 1);
    assert_eq!(state["queue"], json!([]));
}
#[test]
fn ttl_heartbeat_and_dead_waiters() {
    let mut q = Queue::default();
    q.run(acquire("a", 10, 0), 0);
    q.run(acquire("b", 3, 0), 0);
    q.run(acquire("c", 12, 0), 0);
    q.run(Operation::Heartbeat("a".into()), 5);
    q.run(Operation::Heartbeat("c".into()), 8);
    assert_eq!(q.run(Operation::Status, 14)["holder"]["session_id"], "a");
    assert_eq!(q.run(Operation::Status, 15)["holder"]["session_id"], "c");
}
/// Seen on 25.12: a waiter that went on to other work, as it is told to, fell
/// out of the queue after its own five minutes and was never woken.
#[test]
fn a_patient_waiter_keeps_its_place_and_then_has_time_to_take_its_turn() {
    let patient = |id: &str, ttl, now| {
        Operation::Acquire(Entry::new(id.into(), format!("q-{id}"), ttl, now).patient())
    };
    let holder = |q: &mut Queue, now| q.run(Operation::Status, now)["holder"].clone();
    let mut q = Queue::default();
    q.run(patient("a", 7200, 0), 0);
    for id in ["b", "gone", "c"] {
        q.run(patient(id, 60, 0), 0);
    }
    q.run(acquire("tool", 60, 0), 0);
    assert_eq!(holder(&mut q, 7199)["session_id"], "a");
    // The holder vanished without a release.
    let turn = holder(&mut q, 7200);
    assert_eq!((&turn["session_id"], &turn["offered"]), (&json!("b"), &json!(true)));
    assert_eq!(turn["expires_at"], 7200 + OFFER);
    // Busy with other work for ten minutes; its TTL starts when it takes the turn.
    let taken = q.run(patient("b", 120, 7800), 7800);
    assert_eq!((&taken["status"], &taken["queue_id"], &taken["expires_at"]), (&json!("granted"), &json!("q-b"), &json!(7920)));
    assert_eq!(q.run(acquire("b", 999, 7810), 7810)["expires_at"], 7920, "a tool that asks again only finds its place");
    q.run(Operation::Release("b".into()), 7900);
    assert_eq!(holder(&mut q, 7900 + OFFER - 1)["session_id"], "gone");
    assert_eq!(holder(&mut q, 7900 + OFFER)["session_id"], "c", "the tool gave up long ago");
    assert_eq!(q.run(Operation::Heartbeat("c".into()), 9000)["expires_at"], 9060);
    // Nobody waits for ever.
    q.run(patient("d", 60, 9000), 9000);
    q.run(Operation::Renew("c".into(), 200_000), 9001);
    assert_eq!(q.run(Operation::Status, 9000 + 86_400)["queue"], json!([]));
}
#[test]
fn an_untold_grant_is_retried_until_it_is_confirmed() {
    let mut q = Queue::default();
    q.run(acquire("a", 1000, 0), 0);
    q.run(acquire("b", 1000, 0), 0);
    q.run(Operation::Release("a".into()), 1);
    for t in [1, 31, 61, 91, 121] {
        assert_eq!(
            q.run(Operation::TakeNotification("q-b".into()), t)["grant"]["queue_id"],
            "q-b"
        );
        assert!(
            q.run(Operation::TakeNotification("q-b".into()), t)
                .is_null()
        );
    }
    q.run(Operation::Confirm("q-b".into()), 121);
    assert!(
        q.run(Operation::TakeNotification("q-b".into()), 151)
            .is_null()
    );
    assert_eq!(q.run(Operation::Status, 151)["holder"]["session_id"], "b");
}
#[test]
fn disk_round_trip_offline_append_and_restart() {
    let dir = std::env::temp_dir().join(format!("lease-file-restart-{}", std::process::id()));
    let run = |op| apply(&dir, "deploy/one", op, 1);
    let paths = run(acquire("alice", 99, 1))["files"].clone();
    let path = Path::new(paths["queue"].as_str().unwrap());
    let entry = Entry::new("bob".into(), "offline".into(), 99, 1);
    let mut append = OpenOptions::new().append(true).open(path).unwrap();
    writeln!(append, "broken").unwrap();
    for _ in 0..2 {
        writeln!(append, "{}", serde_json::to_string(&entry).unwrap()).unwrap();
    }
    let result = run(Operation::Status);
    assert_eq!(result["queue"][0]["position"], 1);
    assert_eq!(result["queue"].as_array().unwrap().len(), 1);
    assert_eq!(result["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(read(path, &mut vec![]).unwrap()[0], entry);
    run(Operation::Release("alice".into()));
    assert_eq!(
        run(Operation::TakeNotification("offline".into()))["grant"]["session_id"],
        "bob"
    );
    run(Operation::Confirm("offline".into()));
    assert_eq!(
        run(Operation::Status)["holder"]["notification_pending"],
        false
    );
    assert_eq!(resources(&dir).unwrap(), vec!["deploy/one"]);
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn busy_lock_returns_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dir.path().join("rollout.lock"))
        .unwrap();
    lock.lock().unwrap();
    assert_eq!(
        apply(dir.path(), "rollout", acquire("one", 100, 0), 0)["lease"],
        "unavailable_proceeding"
    );
}
#[test]
fn concurrent_writers_observe_a_single_holder() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let barrier = std::sync::Barrier::new(8);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let results = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    apply_importing(
                        dir,
                        "rollout",
                        acquire(&i.to_string(), 100, now),
                        now,
                        None,
                        |_| true,
                        true,
                    )
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().unwrap()["position"].as_u64().unwrap())
            .collect::<Vec<_>>()
    });
    let mut positions = results;
    positions.sort_unstable();
    assert_eq!(positions, (0..8).collect::<Vec<_>>());
}
#[test]
fn malformed_holder_is_reported_without_overwriting_it() {
    let dir = std::env::temp_dir().join(format!("lease-corrupt-holder-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("rollout.lease"), "broken").unwrap();
    let result = apply(&dir, "rollout", acquire("one", 100, 1), 1);
    assert_eq!(result["lease"], "unavailable_proceeding");
    assert_eq!(result["files"], files(&dir, "rollout"));
    assert_eq!(result["warnings"].as_array().unwrap().len(), 1);
    assert_eq!(
        fs::read_to_string(dir.join("rollout.lease")).unwrap(),
        "broken"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn store_failure_has_absolute_paths() {
    let dir = std::env::current_exe().unwrap().join("impossible");
    let result = apply(&dir, "deploy", Operation::Status, 1);
    assert_eq!(result["lease"], "unavailable_proceeding");
    assert_eq!(result["files"], files(&dir, "deploy"));
}

#[test]
fn queue_wait_projection_uses_the_enqueue_and_reservation_times_only() {
    for (enqueued, granted, position, now, expected) in [
        (10, None, 1, 10, json!(0)),
        (10, None, 2, 25, json!(15)),
        (10, Some(10), 0, 25, json!(0)),
        (10, Some(20), 0, 20, json!(10)),
        (10, Some(20), 0, 50, json!(10)),
        (10, None, 0, 50, json!(null)), // legacy holder, no grant time
        (10, None, 1, 9, json!(null)), // reversed queue clock
        (10, Some(9), 0, 50, json!(null)), // impossible grant before enqueue
        (10, Some(20), 0, 19, json!(null)), // current clock before grant
        (10, Some(20), 1, 50, json!(null)), // inconsistent queued/granted entry
    ] {
        let mut entry = Entry::new("synthetic".into(), "fixture".into(), 60, enqueued);
        entry.granted_at = granted;
        let view = entry.view(position, now);
        assert_eq!(view.get("queue_wait_seconds"), Some(&expected),
            "queue wait enqueued={enqueued} granted={granted:?} position={position} now={now}");
        assert_eq!(view["age_seconds"], now.saturating_sub(granted.unwrap_or(enqueued)),
            "existing holder age contract");
    }
}

#[test]
fn wait_to_offer_survives_exact_disk_reopen_and_renewal_without_claiming_resume() {
    let dir = tempfile::tempdir().unwrap();
    let run = |op, now| apply(dir.path(), "fixture-wait", op, now);
    let patient = |id: &str, ttl, now| {
        Operation::Acquire(Entry::new(id.into(), format!("q-{id}"), ttl, now).patient())
    };
    let granted = run(patient("holder", 1000, 100), 100);
    let queued = run(patient("waiter", 120, 110), 110);
    let waiting = run(Operation::Status, 130)["queue"][0].clone();
    assert_eq!(queued["status"], "queued");
    assert_eq!(waiting["queue_id"], "q-waiter");
    assert_eq!(waiting["age_seconds"], 20);
    // Release really promotes the next patient waiter into a durable offer.
    assert_eq!(run(Operation::Release("holder".into()), 160)["status"], "released");
    let offered = run(Operation::Status, 160)["holder"].clone();
    assert_eq!(offered["queue_id"], "q-waiter");
    assert_eq!(offered["offered"], true);
    assert_eq!(offered["age_seconds"], 0);
    assert_eq!(offered["expires_at"], 160 + OFFER);

    let lease_path = Path::new(granted["files"]["lease"].as_str().unwrap());
    let queue_path = Path::new(granted["files"]["queue"].as_str().unwrap());
    let prior_lease = fs::read(lease_path).unwrap();
    let prior_queue = fs::read(queue_path).unwrap();
    // An advisory peek is not a wake, a new grant or a storage mutation.
    let advisory = peek(dir.path(), "fixture-wait", 170).unwrap()["holder"].clone();
    assert_eq!(advisory["offered"], true);
    assert_eq!(fs::read(lease_path).unwrap(), prior_lease);
    assert_eq!(fs::read(queue_path).unwrap(), prior_queue);

    // Each apply opens the existing durable files anew; taking an offer and
    // renewing the TTL must not rewrite the historical waiting interval.
    let taken = run(patient("waiter", 120, 180), 180);
    assert_eq!(taken["queue_id"], "q-waiter");
    assert_eq!(taken["offered"], false);
    assert_eq!(taken["age_seconds"], 20);
    assert_eq!(taken["expires_at"], 300);
    let renewed = run(Operation::Renew("waiter".into(), 150), 190);
    assert_eq!(renewed["expires_at"], 340);
    let reopened = run(Operation::Status, 200)["holder"].clone();
    assert_eq!(reopened["age_seconds"], 40);
    let entries = read(lease_path, &mut vec![]).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].enqueued_at, 110);
    assert_eq!(entries[0].granted_at, Some(160));
    assert_eq!(entries[0].heartbeat_at, Some(190));

    // All real authority operations and persisted timestamps are proved
    // above. The new read projection must report the wait to reservation,
    // not the later duration until the waiter took the offer or renewed.
    assert_eq!(granted.get("queue_wait_seconds"), Some(&json!(0)));
    assert_eq!(queued.get("queue_wait_seconds"), Some(&json!(0)));
    assert_eq!(waiting.get("queue_wait_seconds"), Some(&json!(20)));
    for view in [offered, advisory, taken, renewed, reopened] {
        assert_eq!(view.get("queue_wait_seconds"), Some(&json!(50)), "lost durable wait interval: {view}");
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn lease_release_json_checks_the_current_lease_and_preserves_legacy_callers() {
    use crate::{
        application::{process_bindings::ProcessRuntimeConfig, process_resources::ProcessResourceApplication},
        auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
        domain::address::NodeRef,
        mcp::{catalog, transport::ApplicationPort},
        ownership::manifest::{AuthorityRoute, StorageAuthority, StorageId},
    };
    use serde_json::Value;
    use std::time::{SystemTime, UNIX_EPOCH};

    let fixture = tempfile::tempdir().unwrap();
    let resource = format!("lease-release-{}", fixture.path().file_name().unwrap().to_string_lossy());
    let app = ProcessResourceApplication::new(ProcessRuntimeConfig {
        version: 1,
        node_ref: "fixture-node".into(),
        worker: "/fixture/worker".into(),
        execution_root: fixture.path().join("executions"),
        resources: StorageAuthority {
            storage_id: StorageId("fixture-storage".into()),
            authority_node: NodeRef("fixture-node".into()),
            root: fixture.path().join("resources"),
            schema: "v1".into(),
            route: AuthorityRoute::Local,
        },
        administrators: vec!["alice".into()],
        scratch_policy: None,
        remote_executors: Vec::new(),
    }).unwrap();
    let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal {
        id: PrincipalId("alice".into()),
    }), None);
    async fn release(app: &ProcessResourceApplication, identity: &ConnectionIdentity, args: Value) -> Value {
        let request = catalog::dispatch("resource_lease_release", args)
            .expect("resource_lease_release must accept the optional queue_id").request;
        let answer = app.call(identity, request).await.unwrap();
        assert_ne!(answer.is_error, Some(true), "{answer:?}");
        answer.structured_content.unwrap()
    }

    let dir = directory();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let run = |op, time| apply(&dir, &resource, op, time);
    let old = run(Operation::Acquire(Entry::new("alice".into(), "old".into(), 1, now - 2)), now - 2);
    assert_eq!(old["queue_id"], "old");
    let new = run(Operation::Acquire(Entry::new("alice".into(), "new".into(), 3600, now)), now);
    assert_eq!(new["status"], "granted");
    assert_eq!(new["queue_id"], "new");
    assert_eq!(run(acquire("waiter", 3600, now), now)["status"], "queued");

    for (holder, queue_id) in [("alice", "old"), ("other", "new")] {
        let result = release(&app, &identity, json!({"resource_ref":resource,"holder":holder,"queue_id":queue_id})).await;
        let status = run(Operation::Status, now);
        assert_eq!(status["holder"]["queue_id"], "new", "{holder}/{queue_id} must not release the current lease");
        assert_eq!(status["queue"][0]["queue_id"], "q-waiter");
        assert_eq!(result["status"], "absent", "{holder}/{queue_id}: {result}");
    }
    let matched = release(&app, &identity, json!({"resource_ref":resource,"holder":"alice","queue_id":"new"})).await;
    assert_eq!(matched["status"], "released");
    assert_eq!(run(Operation::Status, now)["holder"]["queue_id"], "q-waiter");
    let other = release(&app, &identity, json!({"resource_ref":resource,"holder":"other"})).await;
    assert_eq!(other["status"], "released");
    assert_eq!(run(Operation::Status, now)["holder"]["queue_id"], "q-waiter");
    let legacy = release(&app, &identity, json!({"resource_ref":resource,"holder":"waiter"})).await;
    assert_eq!(legacy["status"], "released");
    assert!(run(Operation::Status, now)["holder"].is_null());
}

#[test]
fn release_decision_matches_both_fields_only_when_queue_id_is_provided() {
    for (holder, id, expected, next) in [
        ("a", Some("old"), "absent", "q-a"),
        ("b", Some("q-a"), "absent", "q-a"),
        ("a", Some("q-a"), "released", "q-b"),
        ("b", Some("old"), "absent", "q-a"),
        ("b", None, "released", "q-a"),
        ("a", None, "released", "q-b"),
    ] {
        let mut q = Queue::default();
        q.run(acquire("a", 60, 1), 1);
        q.run(acquire("b", 60, 1), 1);
        let op = match id {
            Some(id) => Operation::ReleaseExact(holder.into(), id.into()),
            None => Operation::Release(holder.into()),
        };
        assert_eq!(q.run(op, 2)["status"], expected, "{holder}/{id:?}");
        assert_eq!(q.run(Operation::Status, 2)["holder"]["queue_id"], next);
    }
    let mut empty = Queue::default();
    assert_eq!(empty.run(Operation::ReleaseExact("a".into(), "q-a".into()), 1)["status"], "absent");
    assert_eq!(empty.run(Operation::Release("a".into()), 1)["status"], "released");
}
