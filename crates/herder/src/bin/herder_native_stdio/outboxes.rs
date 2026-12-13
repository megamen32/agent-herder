use super::{owner_opencode::BoundOwner, owner_reads::authorize_reference};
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

async fn call(owner: &BoundOwner, tool: &str, args: Value) -> Option<Value> {
    let request = catalog::dispatch(tool, args).ok()?;
    owner.server.panel_call(request).await?.structured_content
}

fn target<'a>(owners: &'a [BoundOwner], m: &DeferredMessage) -> Option<(&'a BoundOwner, String)> {
    let mut matched = owners
        .iter()
        .filter(|o| o.adapter_available && Some(&o.harness) == m.harness.as_ref())
        .filter_map(|o| {
            let (reference, address, _) =
                authorize_reference(&o.identity, &o.policy, &o.instance, &m.session_id).ok()?;
            (address.native_session_id == m.session_id).then_some((o, reference.0))
        });
    let first = matched.next()?;
    matched.next().is_none().then_some(first)
}

async fn deliver(
    store: &FileStorage,
    owners: &[BoundOwner],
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
    let Some(snapshot) = call(owner, "session_status", json!({"session_ref":reference})).await
    else {
        return Ok(());
    };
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
    owners: &[BoundOwner],
    cursor: &mut usize,
    policy: &Policy,
) -> io::Result<()> {
    let (_, inbox) = store.load()?;
    let (rows, next) = candidates(&inbox, policy, now(), *cursor);
    *cursor = next;
    for m in rows {
        deliver(store, owners, m, policy.grace).await?;
    }
    Ok(())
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

pub(super) fn start(bindings: Weak<Vec<BoundOwner>>) {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return;
    };
    let root = home.join(".local/state/agent-herder");
    let path = |key, default| {
        std::env::var_os(key)
            .filter(|v| !v.is_empty())
            .and_then(|v| std::path::absolute(v).ok())
            .unwrap_or(default)
    };
    let inbox = path(
        "AGENT_HERDER_DEFERRED_MESSAGES",
        root.join("deferred-messages.json"),
    );
    let receipts = path(
        "AGENT_HERDER_AUTOPILOT_STATE_DIR",
        root.join("autopilot-live"),
    )
    .join("receipts.json");
    let grace = std::env::var("AGENT_HERDER_DEFERRED_SWEEP_IDLE_GRACE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60_000);
    let budget = std::env::var("AGENT_HERDER_DEFERRED_SWEEP_SESSIONS_PER_CYCLE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let enabled = std::env::var("AGENT_HERDER_DEFERRED_SWEEP_HARNESSES")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| "codex,opencode".into())
        .split(',')
        .map(|s| s.trim().to_owned())
        .collect();
    let policy = Policy {
        grace,
        budget,
        enabled,
    };
    tokio::spawn(async move {
        let _watch = watch(inbox.clone(), receipts.clone())
            .inspect_err(|_| eprintln!("outbox event source unavailable; using automation ticks"));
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
            let Some(owners) = bindings.upgrade() else {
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
                        eprintln!("deferred inbox reconciliation failed");
                    }
                },
                async {
                    if notices
                        && receipts.exists()
                        && notices::drain(&receipts, &home).await.is_err()
                    {
                        eprintln!("completion receipt reconciliation failed");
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
