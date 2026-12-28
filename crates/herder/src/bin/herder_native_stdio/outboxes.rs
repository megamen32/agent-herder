use super::{owner_multi::roster::Roster, owner_opencode::BoundOwner};
use crate::application::scoped_stop::automation_driver::RECONCILE;
use notify::{EventKind, RecursiveMode, Watcher};
use std::{path::PathBuf, sync::Weak};
use tokio::sync::Notify;
#[path = "outboxes/config.rs"]
mod config;
#[cfg(test)]
#[path = "outboxes/config_tests.rs"]
mod config_tests;
#[path = "outboxes/notices.rs"]
mod notices;

static RECEIPTS_CHANGED: Notify = Notify::const_new();
const BACKSTOP: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wake {
    Automation,
    Receipts,
}

fn reconcile(wake: Wake, now: u64, next: u64) -> (bool, bool, u64) {
    if now >= next {
        return (true, true, now.saturating_add(BACKSTOP));
    }
    (false, wake == Wake::Receipts, next)
}

fn now() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn watch(receipts: PathBuf) -> notify::Result<notify::RecommendedWatcher> {
    let dir = receipts.parent().unwrap_or(&receipts).to_owned();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(e) = event
            && matches!(e.kind, EventKind::Create(_) | EventKind::Modify(_))
            && e.paths.contains(&receipts)
        {
            RECEIPTS_CHANGED.notify_one();
        }
    })?;
    std::fs::create_dir_all(&dir)?;
    watcher.watch(&dir, RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

pub(super) fn start(_bindings: Weak<Roster<BoundOwner>>) {
    let Some(config::Config { home, receipts }) = config::Config::parse(config::Snapshot::read())
    else {
        return;
    };
    tokio::spawn(async move {
        let _watch = watch(receipts.clone()).inspect_err(|_| {
            herder::application::log_queue::line(format!(
                "outbox event source unavailable; using automation ticks"
            ))
        });
        let mut due = 0;
        RECONCILE.notify_one();
        loop {
            let wake = tokio::select! {
                _ = RECONCILE.notified() => Wake::Automation,
                _ = RECEIPTS_CHANGED.notified() => Wake::Receipts,
            };
            let (_messages, notices, next) = reconcile(wake, now(), due);
            due = next;
            if notices && receipts.exists() && notices::drain(&receipts, &home).await.is_err() {
                herder::application::log_queue::line(format!(
                    "completion receipt reconciliation failed"
                ));
            }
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
            (Wake::Receipts, 4, 30001, (false, true, 30001)),
            (Wake::Receipts, 30001, 30001, (true, true, 60001)),
        ] {
            assert_eq!(reconcile(wake, time, due), expected);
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
