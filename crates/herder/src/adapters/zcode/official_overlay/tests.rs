use super::*;
use crate::adapters::zcode::official_running::{Parent, Proof, Task};
use serde_json::json;

const OBSERVED: i64 = 1_790_000_000_000;
const HOST: &str = "node-a";

fn session(id: &str, cwd: &str, status: &str, last: &str) -> AgentSession {
    serde_json::from_value(json!({
        "id": id, "harness": "zcode", "status": status, "title": format!("T-{id}"),
        "cwd": cwd, "hostId": "node-a", "lastActivity": last, "needsPermission": false,
        "meta": {"nativeLastTurn": {"turnId": "t1"}}
    }))
    .unwrap()
}

fn running(entries: Vec<Entry>, expires_in: i64) -> Running {
    Running {
        observed_at_ms: OBSERVED,
        expires_at_ms: OBSERVED + expires_in,
        proof: Proof {
            pid: 7,
            generation: 2,
        },
        entries,
    }
}

fn entry(id: &str, path: &str, identity: Option<&str>, parent: Parent) -> Entry {
    Entry {
        task: Task {
            session_id: id.into(),
            workspace_path: path.into(),
            workspace_identity: identity.map(Into::into),
        },
        parent,
    }
}

#[test]
fn without_a_proven_snapshot_rows_pass_through_unchanged() {
    let rows = vec![session("s1", "/repo", "idle", "2026-01-01T00:00:00Z")];
    assert_eq!(merge(rows.clone(), None, HOST, OBSERVED), rows);
}

#[test]
fn unknown_running_task_gets_a_fresh_running_row_titled_by_its_id() {
    let snapshot = running(
        vec![entry(
            "s9",
            "/work/x/",
            Some("dev:4"),
            Parent::Known(Some("p1".into())),
        )],
        EXPIRY,
    );
    let rows = merge(vec![], Some(&snapshot), HOST, OBSERVED);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    let value = serde_json::to_value(row).unwrap();
    assert_eq!(value["id"], "s9");
    assert_eq!(value["title"], "s9");
    assert_eq!(value["status"], "running");
    assert_eq!(value["needsPermission"], false);
    assert_eq!(value["cwd"], "/work/x");
    assert_eq!(value["hostId"], HOST);
    assert_eq!(value["lastActivity"], rfc3339(OBSERVED).unwrap());
    let meta = &value["meta"];
    assert_eq!(
        meta["activityEvidence"],
        "zcode-official-supervisor-running-tasks"
    );
    assert_eq!(meta["activityObservedAt"], rfc3339(OBSERVED).unwrap());
    assert_eq!(
        meta["activityExpiresAt"],
        rfc3339(OBSERVED + EXPIRY).unwrap()
    );
    assert_eq!(meta["nativeRuntimePid"], 7);
    assert_eq!(meta["nativeRuntimeGeneration"], 2);
    assert_eq!(meta["nativeParentKnown"], true);
    assert_eq!(meta["nativeActivityFresh"], true);
    assert_eq!(meta["nativeExecutor"], "official-server");
    assert_eq!(meta["deliveryRoute"], "official-server-ws");
    assert_eq!(meta["workspaceIdentity"], "dev:4");
    assert_eq!(meta["parentSessionId"], "p1");
}

#[test]
fn existing_row_keeps_its_title_and_metadata_while_status_turns_running() {
    let snapshot = running(vec![entry("s1", "/repo", None, Parent::Unknown)], EXPIRY);
    let rows = merge(
        vec![session("s1", "/repo", "idle", "2026-01-01T00:00:00Z")],
        Some(&snapshot),
        HOST,
        OBSERVED,
    );
    assert_eq!(rows.len(), 1);
    let value = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(value["title"], "T-s1");
    assert_eq!(value["status"], "running");
    assert_eq!(value["lastActivity"], rfc3339(OBSERVED).unwrap());
    assert_eq!(value["meta"]["nativeLastTurn"]["turnId"], "t1");
    assert_eq!(value["meta"]["nativeParentKnown"], false);
    assert!(value["meta"].get("parentSessionId").is_none());
    assert!(value["meta"].get("workspaceIdentity").is_none());
}

#[test]
fn stale_identity_and_parent_are_removed_when_the_snapshot_no_longer_has_them() {
    let mut stale = session("s1", "/repo", "running", "2026-01-01T00:00:00Z");
    stale.meta = Some(BTreeMap::from([
        ("workspaceIdentity".to_string(), json!("old")),
        ("parentSessionId".to_string(), json!("old-parent")),
    ]));
    let snapshot = running(
        vec![entry("s1", "/repo", None, Parent::Known(None))],
        EXPIRY,
    );
    let rows = merge(vec![stale], Some(&snapshot), HOST, OBSERVED);
    let meta = serde_json::to_value(&rows[0]).unwrap()["meta"].clone();
    assert!(meta.get("workspaceIdentity").is_none());
    assert!(meta.get("parentSessionId").is_none());
}

#[test]
fn freshness_follows_the_expiry_against_now() {
    let cases = [(EXPIRY - 1, true), (EXPIRY, false), (EXPIRY + 1, false)];
    for (now_offset, fresh) in cases {
        let snapshot = running(vec![entry("s1", "/repo", None, Parent::Unknown)], EXPIRY);
        let rows = merge(vec![], Some(&snapshot), HOST, OBSERVED + now_offset);
        let value = serde_json::to_value(&rows[0]).unwrap();
        assert_eq!(
            value["meta"]["nativeActivityFresh"], fresh,
            "now+{now_offset}"
        );
    }
}

#[test]
fn scope_filters_by_normalized_cwd_and_sorts_newest_first() {
    let rows = vec![
        session("old", "/repo", "idle", "2026-01-01T00:00:00Z"),
        session("new", "/repo/./", "running", "2026-03-01T00:00:00Z"),
        session("other", "/elsewhere", "idle", "2026-04-01T00:00:00Z"),
    ];
    let ids = |rows: Vec<AgentSession>| rows.into_iter().map(|r| r.id).collect::<Vec<_>>();
    assert_eq!(
        ids(scope(rows.clone(), None, None)),
        ["other", "new", "old"]
    );
    assert_eq!(
        ids(scope(rows.clone(), Some("/repo"), None)),
        ["new", "old"]
    );
    assert_eq!(ids(scope(rows, Some("/repo/x/.."), None)), ["new", "old"]);
}

#[test]
fn limit_applies_after_scope_and_sort_and_zero_means_unlimited() {
    let rows = vec![
        session("persisted", "/repo", "idle", "2026-01-01T00:00:00Z"),
        session("running", "/repo", "running", "2026-03-01T00:00:00Z"),
        session("elsewhere", "/elsewhere", "idle", "2026-04-01T00:00:00Z"),
    ];
    let ids = |rows: Vec<AgentSession>| rows.into_iter().map(|r| r.id).collect::<Vec<_>>();
    assert_eq!(
        ids(scope(rows.clone(), Some("/repo"), Some(1))),
        ["running"]
    );
    assert_eq!(ids(scope(rows.clone(), None, Some(1))), ["elsewhere"]);
    assert_eq!(
        ids(scope(rows.clone(), Some("/repo"), Some(0))),
        ["running", "persisted"]
    );
    assert_eq!(ids(scope(rows, None, Some(5))).len(), 3);
}

const EXPIRY: i64 = crate::adapters::zcode::official_running::EXPIRY_MS;

#[test]
fn running_overlay_keeps_a_positive_permission_signal() {
    let pending: AgentSession = serde_json::from_value(json!({
        "id": "s1", "harness": "zcode", "status": "needs_input", "title": "T",
        "cwd": "/repo", "hostId": "node-a", "lastActivity": "2026-01-01T00:00:00Z",
        "needsPermission": true
    }))
    .unwrap();
    let snapshot = running(vec![entry("s1", "/repo", None, Parent::Unknown)], EXPIRY);
    let rows = merge(vec![pending], Some(&snapshot), HOST, OBSERVED);
    let value = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(value["status"], "running");
    assert_eq!(value["needsPermission"], true);
}
