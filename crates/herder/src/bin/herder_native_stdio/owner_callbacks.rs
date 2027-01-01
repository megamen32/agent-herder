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
#[path = "owner_callbacks/evidence.rs"]
mod evidence;
#[path = "owner_callbacks/schedule.rs"]
mod schedule;
#[path = "owner_callbacks/read_backoff.rs"]
mod read_backoff;
#[path = "owner_callbacks/turn_end.rs"]
mod turn_end;
#[path = "owner_callbacks/stopping.rs"]
pub(super) mod stopping;
#[path = "owner_callbacks/delivery.rs"]
mod delivery;
#[path = "owner_callbacks/store_loops.rs"]
mod store_loops;
#[path = "owner_callbacks/store_cache.rs"]
pub(super) mod store_cache;
#[path = "owner_callbacks/spool.rs"]
mod spool;
#[path = "owner_callbacks/route_pick.rs"]
mod route_pick;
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
#[cfg(test)]
#[path = "owner_callbacks/scan_outer_tests.rs"]
mod scan_outer_tests;
#[cfg(test)]
#[path = "owner_callbacks/turn_end_outer_tests.rs"]
mod turn_end_outer_tests;
use retry::{CallbackStamp, busy_stamp, callback_stamp, unchanged};
use herder::{
    application::{
        claude_web_parent::{ClaudeWebParent, CloudCompletion, cloud_wait_session, is_claude_web, session_refused},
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
#[cfg(test)]
const FULL_READ_BUDGET: usize = 8;

fn callback_recorded(binding: &BoundOwner, child: &str, turn: &str) -> bool {
    let Ok(db) = read_store(&binding.policy) else {
        return false;
    };
    callback_recorded_in(&db, child, turn)
}

pub(super) fn callback_recorded_in(db: &rusqlite::Connection, child: &str, turn: &str) -> bool {
    let key = completion::outbox_key(child, turn);
    completion::recorded_key(db,&key)
}

fn skip_recorded_before_native_read(native_opencode: bool, recorded: bool) -> bool {
    native_opencode && recorded
}

/// Lets an owner that joins the running process get its event watcher and WAL,
/// the same as the owners at start.
#[derive(Clone)]
pub(super) struct CallbackWaker {
    wake: tokio::sync::mpsc::UnboundedSender<CallbackWake>,
    store_signals: [std::sync::Arc<herder::store::change_signal::Signal>; 2],
    full_interval: Duration,
}

impl CallbackWaker {
    pub(super) fn admit(&self, owner: &BoundOwner) {
        self.watch_store(owner);
        startup::enable_wal(std::iter::once(owner));
        watch_owner(owner, &self.wake);
    }

    fn watch_store(&self, owner: &BoundOwner) {
        owner.policy.callback_cache.attach(&self.store_signals[0], self.full_interval);
    }

    pub(super) fn roster_changed(&self) {
        for signal in &self.store_signals {
            signal.roster_changed();
        }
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
    // create asks the owners whether delivery can route a named parent.
    let probe_bindings = bindings.clone();
    herder::application::completion::configure_parent_probe(std::sync::Arc::new(move |peer: &herder::mcp::catalog::DeliveryPeer| {
        snapshot(&probe_bindings).map_or(Ok(()), |owners| parent_promise(&owners, peer))
    }));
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
    use herder::store::change_signal::{Signal, Topic};
    let topics = [Topic::Callbacks, Topic::CodexCloud];
    let store_signals = topics.map(|topic| std::sync::Arc::new(Signal::new(topic)));
    let full_interval = Duration::from_millis(store_loops::configured_interval());
    let store_wake = std::sync::Arc::new(tokio::sync::Notify::new());
    let waker = CallbackWaker {
        wake: wake_tx.clone(),
        store_signals: store_signals.clone(),
        full_interval,
    };
    if let Some(owners) = snapshot(&bindings) {
        for owner in owners.iter() {
            waker.watch_store(owner);
            watch_owner(owner, &wake_tx);
        }
    }
    let scan_wake = store_wake.clone();
    let scan_bindings = bindings.clone();
    let state = std::sync::Arc::new(std::sync::Mutex::new(ScanState::default()));
    let mut tick = 0u32;
    enum Request { Legacy, InputPolling, Full, Store, Reactive(HashSet<DirtySession>) }
    tokio::spawn(async move {
        // Timer-only owners have no watcher clone, so retain the sender here.
        let _wake_guard = wake_tx;
        let mut session_copies = super::session_copies::Worker::default();
        let mut legacy = tokio::time::interval(Duration::from_secs(2));
        legacy.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        legacy.reset();
        let mut polling = tokio::time::interval(Duration::from_secs(45));
        polling.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        polling.reset();
        let mut fallback = tokio::time::interval(full_interval);
        fallback.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let (request,event) = tokio::select! {
                _ = legacy.tick() => (Request::Legacy,false),
                _ = polling.tick() => (Request::InputPolling,false),
                _ = fallback.tick() => (Request::Full,false),
                _ = scan_wake.notified() => (Request::Store,false),
                wake = wake_rx.recv() => match wake {
                    Some(CallbackWake::Full) => (Request::Full,true),
                    Some(CallbackWake::Dirty(first)) => {
                        let mut dirty = DirtySessions(HashSet::from([first]));
                        let mut force_full = false;
                        while let Ok(wake) = wake_rx.try_recv() {
                            match wake {
                                CallbackWake::Full => force_full = true,
                                CallbackWake::Dirty((instance,session)) => dirty.mark(&instance,&session),
                            }
                        }
                        (if force_full { Request::Full } else { Request::Reactive(dirty.take()) },true)
                    }
                    None => break,
                },
            };
            let Some(owners) = snapshot(&scan_bindings) else { break };
            if !event && matches!(&request, Request::Full | Request::InputPolling) {
                session_copies.kick(owners.clone()).await;
            }
            let planner = state.clone();
            tick += 1;
            // Only the ledger/index selection is awaited. A slow AHAP history
            // read never holds the pass or the selection mutex.
            let Ok((owners,plan,elapsed)) = tokio::task::spawn_blocking(move || {
                let started = std::time::Instant::now();
                let kind = match &request {
                    Request::Legacy => ScanKind::Legacy,
                    Request::InputPolling => ScanKind::InputPolling,
                    Request::Full => ScanKind::Full,
                    Request::Store => ScanKind::Store,
                    Request::Reactive(dirty) => ScanKind::Reactive(dirty),
                };
                let plan = plan_scan_shared(&owners,&planner,kind);
                (owners,plan,started.elapsed())
            }).await else { continue };
            let (registered,pending,scheduled)=(plan.registered,plan.pending,plan.scheduled_reads());
            dispatch_plan(owners,state.clone(),plan);
            if registered > 0 && (event || elapsed >= Duration::from_millis(500) || scheduled > 0 || tick.is_multiple_of(15)) {
                let kind = if event { "event" } else { "scan" };
                herder::application::log_queue::line(format!(
                    "parent callback {kind}: children={pending} registered={registered} scheduled_reads={scheduled} elapsed_ms={}",
                    elapsed.as_millis()
                ));
            }
        }
    });
    for (topic, signal) in topics.into_iter().zip(store_signals) {
        let discovery = (topic == Topic::Callbacks).then(|| store_wake.clone());
        store_loops::start(bindings.clone(), topic, signal, discovery, full_interval);
    }
    waker
}
