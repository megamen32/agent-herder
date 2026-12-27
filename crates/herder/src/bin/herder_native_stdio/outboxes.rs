use std::sync::Arc;
use super::{
    owner_multi::roster::{Roster, snapshot},
    owner_opencode::BoundOwner,
    owner_reads::authorize_reference,
};
use crate::{
    application::{
        deferred::*, deferred_storage::FileStorage, scoped_stop::automation_driver::RECONCILE,
    },
    domain::{adapter::SessionActivity, turn_settings::TurnSettings},
    mcp::catalog,
};
use notify::{EventKind, RecursiveMode, Watcher};
use serde_json::{Value, json};
use std::{io, path::PathBuf, sync::Weak};
use tokio::sync::Notify;
#[path = "outboxes/notices.rs"]
mod notices;
#[path = "outboxes/config.rs"]
mod config;
#[cfg(test)]
#[path = "outboxes/config_tests.rs"]
mod config_tests;

pub(super) static SESSION_CHANGED: Notify = Notify::const_new();
static RECEIPTS_CHANGED: Notify = Notify::const_new();
const BACKSTOP: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    Automation,
    Session,
    Receipts,
}

fn reconcile(wake: Wake, now: u64, next: u64) -> (bool, bool, u64) {
    if now >= next {
        return (true, true, now.saturating_add(BACKSTOP));
    }
    (wake == Wake::Session, wake == Wake::Receipts, next)
}

fn now() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn eligible(m: &DeferredMessage, snapshot: &Value, blocked: bool, now: u64, grace: u64) -> bool {
    // The watch display folds permission prompts into idle. Use the native status.
    let status = snapshot.get("runtimeStatus").unwrap_or(&snapshot["status"]);
    let last = ["lastActivityAt", "runtimeUpdatedAt"]
        .iter()
        .filter_map(|k| snapshot[*k].as_u64())
        .max();
    let Some(last) = last else { return false };
    if snapshot
        .get("native_session_id")
        .is_some_and(|id| id != &m.session_id)
        || snapshot["complete"] == false
    {
        return false;
    }
    let observed = SessionState {
        session_id: &m.session_id,
        harness: m.harness.as_deref().unwrap_or_default(),
        enabled: true,
        activity: if status == "idle" {
            SessionActivity::Idle
        } else {
            SessionActivity::Unknown
        },
        needs_input: snapshot["needsInput"] == true,
        needs_permission: snapshot["needsPermission"] == true,
        held: blocked,
        last_activity: Some(last.max(m.created_at)),
        idle_grace: grace,
    };
    decide(now, m, &observed) == Decision::Deliver
}

fn after_delivery(value: &Value, now: u64) -> State {
    if value["outcome"] == "confirmed"
        || (value["found"] == true
            && matches!(value["state"].as_str(), Some("admitted" | "confirmed")))
    {
        State::Admitted
    } else if value["effect"] == "none" {
        State::RetryAt(now.saturating_add(BACKSTOP))
    } else {
        State::Unknown
    }
}

fn replace(store: &FileStorage, m: &DeferredMessage, state: State) -> io::Result<bool> {
    loop {
        let (revision, mut inbox) = store.load()?;
        let Some(index) = inbox.messages.iter().position(|row| row == m) else {
            return Ok(false);
        };
        if state == State::Admitted {
            inbox.messages.remove(index);
        } else {
            inbox.messages[index].state = state;
        }
        if store.compare_exchange(revision, &inbox)? {
            return Ok(true);
        }
    }
}

async fn call(owner: &BoundOwner, tool: &str, args: Value) -> Option<rmcp::model::CallToolResult> {
    let request = catalog::dispatch(tool, args).ok()?;
    owner.server.panel_call(request).await
}

fn target<'a>(owners: &'a [Arc<BoundOwner>], m: &DeferredMessage) -> Option<(&'a BoundOwner, String)> {
    let mut matched = owners
        .iter()
        .filter(|o| o.adapter_available && Some(&o.harness) == m.harness.as_ref())
        .filter_map(|o| {
            let (reference, address, _) =
                authorize_reference(&o.identity, &o.policy, &o.instance, &m.session_id).ok()?;
            (address.native_session_id == m.session_id).then_some((o.as_ref(), reference.0))
        });
    let first = matched.next()?;
    matched.next().is_none().then_some(first)
}

// The status observation and its durable disposition are shared by the real
// deferred pass and its synthetic status fixture.
fn status_retry_at(created_at: u64, at: u64) -> u64 {
    at.saturating_add(at.saturating_sub(created_at).clamp(60_000, 3_600_000))
}

fn failed_status(snapshot: Option<&Value>) -> bool {
    snapshot.is_none_or(|value| value.get("code").and_then(Value::as_str).is_some())
}

fn observed_status(store: &FileStorage, row: &DeferredMessage, snapshot: Option<Value>, at: u64) -> io::Result<Option<Value>> {
    if failed_status(snapshot.as_ref()) {
        replace(store, row, State::RetryAt(status_retry_at(row.created_at, at)))?;
        return Ok(None);
    }
    Ok(snapshot)
}

async fn deliver(
    store: &FileStorage,
    owners: &[Arc<BoundOwner>],
    m: &DeferredMessage,
    grace: u64,
) -> io::Result<()> {
    let Some((owner, reference)) = target(owners, m) else {
        return Ok(());
    };
    let key = m.input_id().0;
    if matches!(m.state, State::Sending | State::Unknown) {
        let receipt = call(
            owner,
            "deliver_receipt",
            json!({"session_ref":reference,"request_key":key}),
        )
        .await
        .and_then(|reply| reply.structured_content)
        .unwrap_or_default();
        if after_delivery(&receipt, now()) == State::Admitted {
            replace(store, m, State::Admitted)?;
        }
        return Ok(());
    }
    let Some(mode) = owner.callback_mode.clone() else {
        return Ok(());
    };
    if owner
        .waits
        .require_automatic_continuation(&reference)
        .await
        .is_err()
    {
        return Ok(());
    }
    let snapshot = call(owner, "session_status", json!({"session_ref":reference})).await
        .filter(|reply| reply.is_error != Some(true)).and_then(|reply| reply.structured_content);
    let Some(snapshot) = observed_status(store, m, snapshot, now())? else { return Ok(()); };
    let allowed = owner
        .waits
        .wait_status_current(&owner.identity, &m.session_id, Some(&owner.instance.node.0))
        .is_ok_and(|v| v["blocked"] == false && v["sessionRefs"] == json!([reference]));
    if !eligible(m, &snapshot, !allowed, now(), grace) {
        return Ok(());
    }
    let settings = m
        .task_options
        .as_ref()
        .map(|options| TurnSettings {
            reasoning_effort: options
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .map(str::to_owned),
            service_tier: options
                .get("serviceTier")
                .and_then(Value::as_str)
                .map(str::to_owned),
            ..Default::default()
        })
        .filter(|settings| settings != &TurnSettings::default());
    let request = catalog::Dispatched {
        access: catalog::Access::Mutate,
        request: catalog::Request::Deliver(catalog::Deliver::Session {
            settings,
            session_ref: reference,
            message: m.message.clone(),
            attachments: None,
            mode,
            request_key: key,
            sender: None,
            expected_turn: None,
        }),
    };
    if !replace(store, m, State::Sending)? {
        return Ok(());
    }
    let result = owner
        .server
        .panel_call(request)
        .await
        .and_then(|r| r.structured_content)
        .unwrap_or_default();
    let mut claimed = m.clone();
    claimed.state = State::Sending;
    replace(store, &claimed, after_delivery(&result, now()))?;
    Ok(())
}

struct Policy {
    grace: u64,
    budget: usize,
    enabled: Vec<String>,
}

fn candidates<'a>(
    inbox: &'a Inbox,
    policy: &Policy,
    time: u64,
    cursor: usize,
) -> (Vec<&'a DeferredMessage>, usize) {
    let mut seen = std::collections::HashSet::new();
    let mut rows: Vec<_> = inbox
        .messages
        .iter()
        .filter(|m| {
            m.harness
                .as_ref()
                .is_some_and(|h| policy.enabled.contains(h))
                && m.state != State::Admitted
        })
        .collect();
    rows.sort_by_key(|m| m.created_at);
    // Keep an unresolved first attempt ahead of later messages for this session.
    rows.retain(|m| {
        seen.insert((&m.harness, &m.session_id)) && !matches!(m.state,State::RetryAt(at) if time<at)
    });
    if rows.is_empty() {
        return (rows, 0);
    }
    let start = cursor % rows.len();
    rows.rotate_left(start);
    rows.truncate(policy.budget);
    let next = start + rows.len();
    (rows, next)
}

async fn deferred(
    store: &FileStorage,
    owners: &[Arc<BoundOwner>],
    cursor: &mut usize,
    policy: &Policy,
) -> io::Result<()> {
    for row in deferred_batch(store, cursor, policy, now())? {
        deliver(store, owners, &row, policy.grace).await?;
    }
    Ok(())
}

fn deferred_batch(store: &FileStorage, cursor: &mut usize, policy: &Policy, at: u64) -> io::Result<Vec<DeferredMessage>> {
    let (_, inbox) = store.load()?;
    let (rows, next) = candidates(&inbox, policy, at, *cursor);
    *cursor = next;
    Ok(rows.into_iter().cloned().collect())
}

fn watch(inbox: PathBuf, receipts: PathBuf) -> notify::Result<notify::RecommendedWatcher> {
    let dirs = [&inbox, &receipts].map(|p| p.parent().unwrap_or(p).to_owned());
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(e) = event
            && matches!(e.kind, EventKind::Create(_) | EventKind::Modify(_))
        {
            if e.paths.contains(&inbox) {
                SESSION_CHANGED.notify_one();
            }
            if e.paths.contains(&receipts) {
                RECEIPTS_CHANGED.notify_one();
            }
        }
    })?;
    for dir in dirs {
        std::fs::create_dir_all(&dir)?;
        watcher.watch(&dir, RecursiveMode::NonRecursive)?;
    }
    Ok(watcher)
}

pub(super) fn start(bindings: Weak<Roster<BoundOwner>>) {
    let Some(config::Config { home, inbox, receipts, policy }) = config::Config::parse(config::Snapshot::read()) else {
        return;
    };
    tokio::spawn(async move {
        let _watch = watch(inbox.clone(), receipts.clone())
            .inspect_err(|_| herder::application::log_queue::line(format!("outbox event source unavailable; using automation ticks")));
        let store = FileStorage::new(&inbox);
        let mut cursor = 0;
        let mut due = 0;
        RECONCILE.notify_one();
        loop {
            let wake = tokio::select! {
                _ = RECONCILE.notified() => Wake::Automation,
                _ = SESSION_CHANGED.notified() => Wake::Session,
                _ = RECEIPTS_CHANGED.notified() => Wake::Receipts,
            };
            let (messages, notices, next) = reconcile(wake, now(), due);
            due = next;
            let Some(owners) = snapshot(&bindings) else {
                break;
            };
            tokio::join!(
                async {
                    if messages
                        && inbox.exists()
                        && deferred(&store, &owners, &mut cursor, &policy)
                            .await
                            .is_err()
                    {
                        herder::application::log_queue::line(format!("deferred inbox reconciliation failed"));
                    }
                },
                async {
                    if notices
                        && receipts.exists()
                        && notices::drain(&receipts, &home).await.is_err()
                    {
                        herder::application::log_queue::line(format!("completion receipt reconciliation failed"));
                    }
                }
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn events_do_not_postpone_the_shared_backstop() {
        for (wake, time, due, expected) in [
            (Wake::Automation, 1, 0, (true, true, 30001)),
            (Wake::Automation, 2, 30001, (false, false, 30001)),
            (Wake::Session, 3, 30001, (true, false, 30001)),
            (Wake::Receipts, 4, 30001, (false, true, 30001)),
            (Wake::Receipts, 30001, 30001, (true, true, 60001)),
        ] {
            assert_eq!(reconcile(wake, time, due), expected);
        }
    }

    #[test]
    fn rotate_the_budget_without_overtaking_a_retry() {
        let mut inbox = Inbox::default();
        for (id, session_id, state) in [
            ("a", "s", State::RetryAt(10)),
            ("b", "s", State::Pending),
            ("c", "other", State::Unknown),
        ] {
            inbox.messages.push(DeferredMessage {
                id: id.into(),
                session_id: session_id.into(),
                state,
                ..parked()
            });
        }
        let policy = Policy {
            grace: 0,
            budget: 1,
            enabled: vec!["codex".into()],
        };
        for (time, cursor, id) in [(9, 0, "c"), (10, 0, "a"), (10, 1, "c")] {
            assert_eq!(candidates(&inbox, &policy, time, cursor).0[0].id, id);
        }
    }

    #[test]
    fn only_a_fresh_idle_proof_after_grace_can_send() {
        for (status, blocked, now, expected) in [
            ("idle", false, 60009, false),
            ("idle", false, 60010, true),
            ("idle", true, 70000, false),
            ("running", false, 70000, false),
            ("needs_input", false, 70000, false),
            ("unknown", false, 70000, false),
        ] {
            let snapshot = json!({"runtimeStatus":status,"status":"idle","lastActivityAt":10});
            assert_eq!(
                eligible(&parked(), &snapshot, blocked, now, 60000),
                expected
            );
        }
        assert!(!eligible(
            &parked(),
            &json!({"status":"idle","needsPermission":true,"lastActivityAt":1}),
            false,
            70000,
            60000
        ));
        assert!(!eligible(
            &parked(),
            &json!({"status":"idle"}),
            false,
            70000,
            60000
        ));
    }

    fn parked() -> DeferredMessage {
        DeferredMessage {
            id: "id".into(),
            session_id: "s".into(),
            harness: Some("codex".into()),
            message: "text".into(),
            created_at: 0,
            task_options: None,
            state: State::Pending,
        }
    }

    #[test]
    fn status_retry_is_bounded_by_row_age_not_failure_count() {
        for (created, at, delay) in [(0,0,60_000),(50,1,60_000),(0,60_001,60_001),
            (0,3_600_000,3_600_000),(0,86_400_000,3_600_000)] {
            assert_eq!(status_retry_at(created, at), at + delay);
        }
        assert_eq!(status_retry_at(0, u64::MAX), u64::MAX);
        for (reply, failed) in [(None,true),(Some(json!({"code":"rollout_unavailable"})),true),
            (Some(json!({"status":"unknown"})),false),(Some(json!({"status":"idle"})),false)] {
            assert_eq!(failed_status(reply.as_ref()),failed);
        }
    }

    #[test]
    fn missing_status_is_not_read_again_until_its_age_based_retry() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStorage::new(dir.path().join("inbox.json"));
        let now = 4 * 3600 * 1000;
        let mut inbox = Inbox::default();
        for (id, session, created_at) in [("old", "old-session", 0), ("old-later", "old-session", 1), ("fresh", "fresh-session", now)] {
            inbox.messages.push(DeferredMessage { id:id.into(), session_id:session.into(), created_at, ..parked() });
        }
        assert!(store.compare_exchange(0, &inbox).unwrap());
        let policy = Policy {grace:0,budget:8,enabled:vec!["codex".into()]};
        let mut cursor = 0;
        let mut looked = Vec::new();
        let mut delivered = Vec::new();
        for (at, reachable, wanted) in [(now, false, 2), (now+30_000, false, 2), (now+60_000, true, 3)] {
            for row in deferred_batch(&store, &mut cursor, &policy, at).unwrap() {
                looked.push(row.id.clone());
                let response = if reachable { json!({"status":"idle","lastActivityAt":at}) } else { json!({"code":"rollout_unavailable"}) };
                if let Some(snapshot) = observed_status(&store, &row, Some(response), at).unwrap()
                    && eligible(&row, &snapshot, false, at, policy.grace) {
                    delivered.push(row.id.clone());
                    replace(&store, &row, State::Admitted).unwrap();
                }
            }
            assert_eq!(looked.len(), wanted, "a failed snapshot is not requested before its retry");
        }
        assert_eq!(delivered, ["fresh"]);
        let (_, after) = store.load().unwrap();
        assert_eq!(after.messages.len(), 2);
        assert_eq!(after.messages[0].state, State::RetryAt(now + 3_600_000));
        assert_eq!(after.messages[1].state, State::Pending, "a later row cannot overtake its own session");
        assert!(!looked.iter().any(|id| id=="old-later"));
    }

    #[test]
    fn uncertainty_is_read_only() {
        for (reply, expected) in [
            (json!({"effect":"none"}), State::RetryAt(30001)),
            (json!({"outcome":"confirmed"}), State::Admitted),
            (json!({"state":"admitted","found":true}), State::Admitted),
            (json!({"found":false}), State::Unknown),
            (json!(null), State::Unknown),
        ] {
            assert_eq!(after_delivery(&reply, 1), expected);
        }
    }

    #[test]
    fn clear_only_the_exact_successful_field() {
        let mut receipts = json!({"a":{"pendingQuestion":{"v":1},"pendingNotice":{"v":2},"pendingIncidentUpdate":{"v":3},"kind":"done"}});
        let work = notices::pending(&receipts);
        assert_eq!(work.len(), 3);
        receipts["a"]["pendingQuestion"] = json!({"v":4});
        assert!(notices::clear(&mut receipts, &work[..2]));
        assert_eq!(
            receipts,
            json!({"a":{"pendingQuestion":{"v":4},"pendingNotice":{"v":2},"kind":"done"}})
        );
        assert!(!notices::clear(&mut receipts, &work[..2]));
    }
}
