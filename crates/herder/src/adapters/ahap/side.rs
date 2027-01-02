//! Reads that overtake a long call on the same AHAP connection. The client hands its connection to
//! one call at a time, so a create that waits minutes for its receipt used to make every read of
//! that owner wait in the queue and then time out. A runner that advertises
//! `capabilities.concurrentReads` answers reads while a call is in flight (the browser runner does,
//! from #804), so such a read is written to the same child at once under an id of its own range and
//! its answer is routed back by id; nothing else about the connection changes, and a read that
//! times out never takes the connection down with it.
use super::{AhapError, MAX_FRAME, ReadFailure};
use crate::adapters::ahap_contract::mcp::Wire;
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Ids of side reads start here, far above the ids of the connection's own calls.
pub(super) const BASE: u64 = 1 << 48;

/// Methods that may be answered while another call is in flight (what the runner answers early).
pub(super) fn overtakes(method: &str) -> bool {
    matches!(method, "listSessions" | "getSession" | "getSessionMessages" | "getArchiveObservation" | "watchdogObserve")
}

use super::writer::{Failure, Order, Writer};

pub(super) struct Side {
    pub(super) wire: Wire,
    // Cleared by `close`: the runner then sees EOF once the connection's own writer is gone too.
    writer: Mutex<Option<Writer>>,
    // None once the runner has closed its output: no answer can come any more.
    waiters: Mutex<Option<HashMap<u64, mpsc::SyncSender<Value>>>>,
    next: AtomicU64,
    // Keep the exact outstanding public list ID until its reply or the runner deadline.
    list_pending: Mutex<Option<(u64, Instant)>>,
    list_available: Condvar,
    instance: String,
    // Set once herder has ended the runner itself.
    ended: AtomicBool,
    // Side reads started and not yet finished; a runner swap waits for this to drain.
    active: AtomicUsize,
}

/// Counts one side read in flight for as long as it lives.
pub(super) struct InFlight(Arc<Side>);

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Side {
    pub(super) fn new(writer: Writer, instance: &str, wire: Wire) -> Arc<Self> {
        Arc::new(Self {
            wire,
            writer: Mutex::new(Some(writer)),
            waiters: Mutex::new(Some(HashMap::new())),
            next: AtomicU64::new(BASE),
            list_pending: Mutex::new(None),
            list_available: Condvar::new(),
            instance: instance.to_owned(),
            ended: AtomicBool::new(false),
            active: AtomicUsize::new(0),
        })
    }

    /// Registers a side read before the caller checks the swap flag, so a swap that starts
    /// afterwards sees it and waits. None once the side is closed.
    pub(super) fn begin(self: &Arc<Self>) -> Option<InFlight> {
        self.active.fetch_add(1, Ordering::SeqCst);
        let guard = InFlight(self.clone());
        self.is_open().then_some(guard)
    }

    pub(super) fn in_flight(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    pub(super) fn is_open(&self) -> bool {
        self.writer.lock().is_ok_and(|writer| writer.is_some())
    }

    pub(super) fn close(&self) {
        if let Ok(mut writer) = self.writer.lock() {
            *writer = None;
        }
    }

    pub(super) fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
    }

    pub(super) fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// Closes the runner's stdin after what was already queued, whoever else still holds a writer: also while a call is in
    /// flight, which the runner finishes first.
    pub(super) fn hang_up(&self) {
        if let Ok(writer) = self.writer() {
            let _ = writer.send(Order::HangUp);
        }
        self.close();
    }

    fn writer(&self) -> Result<Writer, AhapError> {
        self.writer
            .lock()
            .ok()
            .and_then(|writer| writer.clone())
            .ok_or(AhapError::Read(ReadFailure::Unavailable))
    }

    /// Called by the frame pump: whether the frame answers a side read (then it is not the
    /// connection's own to see). A late answer to a read that gave up is dropped here.
    pub(super) fn routes(&self, frame: &Value) -> bool {
        let Some(id) = frame.get("id").and_then(Value::as_u64).filter(|id| *id >= BASE) else { return false };
        self.release_list(id);
        if let Some(waiter) = self.waiters.lock().ok().and_then(|mut waiters| waiters.as_mut()?.remove(&id)) {
            let _ = waiter.try_send(frame.clone());
        }
        true
    }

    /// Called when the frame pump ends: every read still waiting ends now, not at its own deadline.
    pub(super) fn output_ended(&self) {
        if let Ok(mut waiters) = self.waiters.lock() {
            *waiters = None;
        }
        if let Ok(mut pending) = self.list_pending.lock() {
            *pending = None;
            self.list_available.notify_all();
        }
    }

    fn release_list(&self, id: u64) {
        if let Ok(mut pending) = self.list_pending.lock() {
            if pending.is_some_and(|(current, _)| current == id) {
                *pending = None;
                self.list_available.notify_all();
            }
        }
    }

    fn claim_list(&self, id: u64, deadline: Instant, ttl: Duration) -> Result<(), AhapError> {
        let unavailable = || AhapError::Read(ReadFailure::Unavailable);
        let mut pending = self.list_pending.lock().map_err(|_| unavailable())?;
        loop {
            let now = Instant::now();
            match list_admission(*pending, now, deadline) {
                ListAdmission::Claim => { *pending = Some((id, now + ttl)); return Ok(()); }
                ListAdmission::Wait(wait) => {
                    (pending, _) = self.list_available.wait_timeout(pending, wait).map_err(|_| unavailable())?;
                }
                ListAdmission::Deadline => return Err(AhapError::Read(ReadFailure::QueueTimeout)),
            }
        }
    }

    pub(super) fn read(&self, method: &str, params: Value, timeout: Duration, list_ttl: Option<Duration>) -> Result<Value, AhapError> {
        if list_ttl.is_some() && timeout.is_zero() { return Err(AhapError::Read(ReadFailure::QueueTimeout)); }
        let deadline = Instant::now() + timeout;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let request = self.wire.request(id, method, &params).ok_or(AhapError::Unsupported)?;
        let mut data = serde_json::to_vec(&request)
            .map_err(|_| AhapError::Read(ReadFailure::Unavailable))?;
        data.push(b'\n');
        if data.len() as u64 > MAX_FRAME {
            return Err(AhapError::Read(ReadFailure::Unavailable));
        }
        if let Some(ttl) = list_ttl.filter(|_| method == "listSessions") {
            self.claim_list(id, deadline, ttl)?;
        }
        let (answer, answered) = mpsc::sync_channel(1);
        let waits = self.waiters.lock().is_ok_and(|mut waiters| waiters.as_mut().map(|w| w.insert(id, answer)).is_some());
        if !waits {
            self.release_list(id);
            return Err(AhapError::Read(ReadFailure::Unavailable));
        }
        let who = super::read_failure::subject(&self.instance, &params);
        let mut enqueued = false;
        let result = self.exchange(data, &answered, deadline, method, &who, &mut enqueued);
        if !enqueued { self.release_list(id); }
        if let Ok(mut waiters) = self.waiters.lock() && let Some(waiters) = waiters.as_mut() {
            waiters.remove(&id);
        }
        result
    }

    fn exchange(&self, data: Vec<u8>, answered: &mpsc::Receiver<Value>, deadline: Instant, method: &str, who: &str, enqueued: &mut bool) -> Result<Value, AhapError> {
        let unavailable = || AhapError::Read(ReadFailure::Unavailable);
        let (ack, acked) = mpsc::sync_channel(1);
        self.writer()?.send(Order::Write(data, ack)).map_err(|_| unavailable())?;
        *enqueued = true;
        match acked.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(())) => (),
            Ok(Err(Failure::NotWritten)) => { *enqueued = false; return Err(unavailable()); },
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(AhapError::Read(ReadFailure::RpcTimeout)),
            _ => return Err(unavailable()),
        }
        let frame = answered
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| AhapError::Read(match error {
                mpsc::RecvTimeoutError::Timeout => ReadFailure::RpcTimeout,
                mpsc::RecvTimeoutError::Disconnected => ReadFailure::Unavailable,
            }))?;
        if frame["jsonrpc"] != "2.0" {
            return Err(unavailable());
        }
        let frame = self.wire.reply(frame).ok_or_else(unavailable)?;
        match (frame.get("result"), frame.get("error")) {
            (Some(result), None) => Ok(result.clone()),
            (None, Some(error)) if error.get("code").and_then(Value::as_i64).is_some() => {
                Err(AhapError::Read(ReadFailure::remote_of(error, method, who)))
            }
            _ => Err(unavailable()),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ListAdmission {
    Claim,
    Wait(Duration),
    Deadline,
}

fn list_admission(pending: Option<(u64, Instant)>, now: Instant, deadline: Instant) -> ListAdmission {
    if now >= deadline {
        return ListAdmission::Deadline;
    }
    match pending {
        Some((_, expires)) if expires > now => ListAdmission::Wait(expires.min(deadline) - now),
        _ => ListAdmission::Claim,
    }
}

#[test]
fn list_admission_waits_only_until_the_earliest_deadline() {
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    for (pending, now, deadline, expected) in [
        (None, 0, 3, ListAdmission::Claim),
        (Some((7, at(12))), 1, 4, ListAdmission::Wait(Duration::from_secs(3))),
        (Some((7, at(4))), 3, 6, ListAdmission::Wait(Duration::from_secs(1))),
        (Some((7, at(4))), 4, 6, ListAdmission::Claim),
        (Some((7, at(4))), 4, 4, ListAdmission::Deadline),
        (None, 3, 3, ListAdmission::Deadline),
    ] {
        assert_eq!(list_admission(pending, at(now), at(deadline)), expected);
    }
}
