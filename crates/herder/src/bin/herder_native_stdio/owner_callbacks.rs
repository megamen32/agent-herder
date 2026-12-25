//! Parent completion delivery runs independently of both the create request and child turn.
use super::{
    owner_multi::roster::{Roster, snapshot},
    owner_opencode::BoundOwner,
    owner_reads::{IndexEnrichment, authorize_reference, read_store},
};
#[path = "owner_callbacks/retry.rs"]
mod retry;
#[path = "owner_callbacks/readiness.rs"]
mod readiness;
#[path = "owner_callbacks/startup.rs"]
mod startup;
#[path = "owner_callbacks/events.rs"]
mod events;
#[path = "owner_callbacks/tree.rs"]
mod tree;
#[path = "owner_callbacks/select.rs"]
mod select;
#[path = "owner_callbacks/scan_pass.rs"]
mod scan_pass;
#[path = "owner_callbacks/read_backoff.rs"]
mod read_backoff;
#[path = "owner_callbacks/stopping.rs"]
pub(super) mod stopping;
#[path = "owner_callbacks/delivery.rs"]
mod delivery;
#[path = "owner_callbacks/spool.rs"]
mod spool;
use events::*;
use tree::*;
use select::*;
use scan_pass::*;
use delivery::*;
use spool::*;
#[cfg(test)]
#[path = "owner_callbacks/callback_tests.rs"]
mod callback_tests;
#[cfg(test)]
#[path = "owner_callbacks/reportable_tests.rs"]
mod reportable_tests;
#[cfg(test)]
#[path = "owner_callbacks/tests.rs"]
mod tests;
use retry::{CallbackStamp, busy_stamp, callback_stamp, unchanged};
use herder::{
    application::{
        claude_web_parent::{ClaudeWebParent, CloudCompletion, cloud_wait_session, is_claude_web},
        completion::{
            self, CompletionCore, OutboxItem, ParentSink, ParentSinkError, harness_serves,
        },
        completion_message::render,
        scoped_stop::ScopedAuthority,
    },
    domain::{
        address::{InstanceRef, SessionAddress},
        completion::ChildCompletion,
    },
    mcp::catalog::DeliveryPeer,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Weak,
    time::Duration,
};

type DirtySession = (InstanceRef, String);

#[derive(Default)]
struct DirtySessions(HashSet<DirtySession>);

impl DirtySessions {
    fn mark(&mut self, instance: &InstanceRef, session: &str) {
        self.0.insert((instance.clone(), session.to_owned()));
    }

    fn take(&mut self) -> HashSet<DirtySession> {
        std::mem::take(&mut self.0)
    }
}

pub(super) fn now() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

use super::owner_enroll::profiles;

/// A chat parent hears only the newest outcome of a child. Every message lands
/// in a person's chat, so turns a newer turn already superseded are history:
/// a restart forgets which children it has read and would otherwise replay
/// each old failure as a fresh message.
fn reportable<T>(turns: impl Iterator<Item = T>, chat_parent: bool) -> Vec<T> {
    if chat_parent {
        turns.last().into_iter().collect()
    } else {
        turns.collect()
    }
}

/// Full thread reads are the expensive part of a tick. A start or a restart
/// spreads its first pass over several ticks instead of holding one tick for
/// every child.
const FULL_READ_BUDGET: usize = 8;

fn callback_recorded(binding: &BoundOwner, child: &str, turn: &str) -> bool {
    let Ok(db) = read_store(&binding.policy) else {
        return false;
    };
    callback_recorded_in(&db, child, turn)
}

pub(super) fn callback_recorded_in(db: &rusqlite::Connection, child: &str, turn: &str) -> bool {
    let key = completion::outbox_key(child, turn);
    completion::outbox_status(db, &key).is_some()
}

fn skip_recorded_before_native_read(native_opencode: bool, recorded: bool) -> bool {
    native_opencode && recorded
}

/// Lets an owner that joins the running process get its event watcher and WAL,
/// the same as the owners at start.
#[derive(Clone)]
pub(super) struct CallbackWaker {
    wake: tokio::sync::mpsc::UnboundedSender<CallbackWake>,
}

impl CallbackWaker {
    pub(super) fn admit(&self, owner: &BoundOwner) {
        startup::enable_wal(std::iter::once(owner));
        watch_owner(owner, &self.wake);
    }
}

/// Spawns the event watcher of one owner, when it has an event connection.
fn watch_owner(owner: &BoundOwner, wake: &tokio::sync::mpsc::UnboundedSender<CallbackWake>) {
    if !owner.adapter_available {
        return;
    }
    let Some(connection) = owner.callback_events.clone() else {
        return;
    };
    tokio::spawn(watch_opencode_events(
        owner.instance.clone(),
        connection,
        wake.clone(),
    ));
}

pub(super) fn start(bindings: Weak<Roster<BoundOwner>>) -> CallbackWaker {
    startup::start(&bindings);
    let lease_bindings = bindings.clone();
    let lease_runtime = tokio::runtime::Handle::current();
    let live_leases = std::sync::Arc::new(std::sync::Mutex::default());
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Some(owners) = snapshot(&lease_bindings) else {
                break;
            };
            let runtime = lease_runtime.clone();
            let live = live_leases.clone();
            let _ = tokio::task::spawn_blocking(move || scan_leases(&owners, &runtime, &live)).await;
        }
    });
    // Claude Web enrollments the local daemon spooled on this host.
    let spool_bindings = bindings.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(owners) = snapshot(&spool_bindings) else {
                break;
            };
            ingest_spool(&owners).await;
        }
    });
    let (wake_tx, mut wake_rx) = tokio::sync::mpsc::unbounded_channel();
    if let Some(owners) = snapshot(&bindings) {
        for owner in owners.iter() {
            watch_owner(owner, &wake_tx);
        }
    }
    let waker = CallbackWaker {
        wake: wake_tx.clone(),
    };
    let scan_bindings = bindings.clone();
    let seen = std::sync::Arc::new(std::sync::Mutex::new((HashMap::new(), VecDeque::new())));
    let mut tick = 0u32;
    tokio::spawn(async move {
        // Timer-only owners have no watcher clone, so retain the sender here.
        let _wake_guard = wake_tx;
        let mut legacy = tokio::time::interval(Duration::from_secs(2));
        let mut polling = tokio::time::interval(Duration::from_secs(45));
        polling.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        polling.reset();
        let mut fallback = tokio::time::interval(Duration::from_secs(5 * 60));
        loop {
            let kind = tokio::select! {
                _ = legacy.tick() => ScanKind::Legacy,
                _ = polling.tick() => ScanKind::InputPolling,
                _ = fallback.tick() => ScanKind::Full,
                wake = wake_rx.recv() => match wake {
                    Some(CallbackWake::Full) => ScanKind::Full,
                    Some(CallbackWake::Dirty(first)) => {
                        super::outboxes::SESSION_CHANGED.notify_one();
                        let mut dirty = DirtySessions(HashSet::from([first]));
                        let mut force_full = false;
                        while let Ok(wake) = wake_rx.try_recv() {
                            match wake {
                                CallbackWake::Full => force_full = true,
                                CallbackWake::Dirty((instance, session)) => {
                                    dirty.mark(&instance, &session)
                                }
                            }
                        }
                        let dirty = dirty.take();
                        // The set must live through the synchronous scan below.
                        let Some(owners) = snapshot(&scan_bindings) else { break };
                        let seen = seen.clone();
                        let result = tokio::task::spawn_blocking(move || {
                            let started = std::time::Instant::now();
                            let Ok(mut seen) = seen.lock() else {
                                return (0usize, 0usize, Duration::ZERO);
                            };
                            let (seen, cursor) = &mut *seen;
                            let kind = if force_full {
                                ScanKind::Full
                            } else {
                                ScanKind::Reactive(&dirty)
                            };
                            let (tracked, full_reads) = scan(&owners, seen, cursor, kind);
                            (tracked, full_reads, started.elapsed())
                        }).await;
                        if let Ok((tracked, full_reads, elapsed)) = result
                            && tracked > 0
                        {
                            herder::application::log_queue::line(format!(
                                "parent callback event: children={tracked} thread_reads={full_reads} elapsed_ms={}",
                                elapsed.as_millis()
                            ));
                        }
                        continue;
                    }
                    None => break,
                },
            };
            let Some(owners) = snapshot(&scan_bindings) else {
                break;
            };
            let seen = seen.clone();
            tick += 1;
            let Ok((tracked, full_reads, elapsed)) = tokio::task::spawn_blocking(move || {
                let started = std::time::Instant::now();
                let Ok(mut seen) = seen.lock() else {
                    return (0usize, 0usize, Duration::ZERO);
                };
                let (seen, cursor) = &mut *seen;
                let (tracked, full_reads) = scan(&owners, seen, cursor, kind);
                (tracked, full_reads, started.elapsed())
            })
            .await
            else {
                continue;
            };
            // Half a minute per line, plus every tick that read a thread or
            // ran long: a slow scan starves the owner's other reads.
            if tracked > 0
                && (elapsed >= Duration::from_millis(500)
                    || full_reads > 0
                    || tick.is_multiple_of(15))
            {
                herder::application::log_queue::line(format!(
                    "parent callback scan: children={tracked} thread_reads={full_reads} elapsed_ms={}",
                    elapsed.as_millis()
                ));
            }
        }
    });
    let delivery_bindings = bindings;
    let runtime = tokio::runtime::Handle::current();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(owners) = snapshot(&delivery_bindings) else {
                break;
            };
            let runtime = runtime.clone();
            let _ = tokio::task::spawn_blocking(move || deliver_pending(&owners, &runtime)).await;
        }
    });
    waker
}
