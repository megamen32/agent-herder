//! A hold ends when its reason does, though its holder sleeps: real lease and
//! topic files, only the session and the run are stand-ins.

use herder::application::{
    coordination::channel_store::ChannelStore,
    lease_queue::{self, LiveScan},
};
use herder_http::lease_hold::pass;
use serde_json::json;
use std::{sync::atomic::{AtomicU32, Ordering}, time::Duration};

const NOW: i64 = 1_798_206_298_705;

#[tokio::test(flavor = "multi_thread")]
async fn the_next_in_the_queue_goes_on_when_the_reason_of_the_hold_ends() {
    let dir = tempfile::tempdir().unwrap();
    let (store, leases) = (ChannelStore::new(dir.path().join("mail")), dir.path().join("leases"));
    std::fs::create_dir_all(store.topic_path("t").unwrap().parent().unwrap()).unwrap();
    let item = |state: &str| {
        let line = json!({"type":"task","from":"someone","id":"proof","text":"runs are counted","state":state});
        std::fs::write(store.topic_path("t").unwrap(), format!("{line}\n")).unwrap();
    };
    item("open");
    let seconds = NOW as u64 / 1000;
    let calls = AtomicU32::new(0);
    let acquire = |resource: &str, holder: &str, until: Option<&str>| {
        let op = lease_queue::acquire_op(holder, None, None, until, Duration::new(seconds, calls.fetch_add(1, Ordering::Relaxed)));
        lease_queue::apply(&leases, resource, op, seconds)
    };
    for (resource, until) in [("by-session", "session:worker"), ("by-run", "run:wf-1"), ("by-item", "item:t/proof")] {
        assert_eq!(acquire(resource, "sleeper", Some(until))["status"], "granted");
        assert_eq!(acquire(resource, "next", None)["status"], "queued");
    }
    acquire("plain", "sleeper", None);
    let holder = |resource: &str| lease_queue::peek(&leases, resource, seconds).unwrap()["holder"]["session_id"].clone();
    let holders = || ["by-session", "by-run", "by-item", "plain"].map(holder);

    // Still going on, or not known: nothing changes.
    let busy = |tool, _| async move { (tool == "workflow_status").then(|| json!({"run":{"state":"running"}})) };
    pass(&store, &leases, &mut LiveScan::default(), NOW, busy).await;
    assert_eq!(holders(), ["sleeper"; 4]);

    item("done");
    let ended = |tool, about: String| async move {
        assert!(["worker", "wf-1"].iter().any(|name| about.ends_with(name)), "{about}");
        Some(match tool {
            "workflow_status" => json!({"run":{"state":"completed"}}),
            _ => json!({"status":"idle","lastActivityAt": NOW - 3_600_000}),
        })
    };
    pass(&store, &leases, &mut LiveScan::default(), NOW, ended).await;
    assert_eq!(holders(), ["next", "next", "next", "sleeper"]);
    let posts = store.read(&store.topic_path("agents").unwrap()).unwrap().posts;
    assert_eq!(posts.len(), 3);
    assert!(posts.iter().all(|post| post.to == ["sleeper"] && post.text.contains("herder снял удержание сам")));
}
