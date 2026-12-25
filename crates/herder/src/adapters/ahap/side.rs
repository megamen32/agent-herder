//! Reads that overtake a long call on the same AHAP connection. The client hands its connection to
//! one call at a time, so a create that waits minutes for its receipt used to make every read of
//! that owner wait in the queue and then time out. A runner that advertises
//! `capabilities.concurrentReads` answers reads while a call is in flight (the browser runner does,
//! from #804), so such a read is written to the same child at once under an id of its own range and
//! its answer is routed back by id; nothing else about the connection changes, and a read that
//! times out never takes the connection down with it.
use super::{AhapError, MAX_FRAME, ReadFailure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

/// Ids of side reads start here, far above the ids of the connection's own calls.
pub(super) const BASE: u64 = 1 << 48;

/// Methods that may be answered while another call is in flight (what the runner answers early).
pub(super) fn overtakes(method: &str) -> bool {
    matches!(method, "listSessions" | "getSession" | "getSessionMessages" | "watchdogObserve")
}

type Writer = mpsc::Sender<(Vec<u8>, mpsc::SyncSender<Result<(), ()>>)>;

pub(super) struct Side {
    writer: Writer,
    waiters: Mutex<HashMap<u64, mpsc::SyncSender<Value>>>,
    next: AtomicU64,
    instance: String,
}

impl Side {
    pub(super) fn new(writer: Writer, instance: &str) -> Arc<Self> {
        Arc::new(Self { writer, waiters: Mutex::new(HashMap::new()), next: AtomicU64::new(BASE), instance: instance.to_owned() })
    }

    /// Called by the frame pump: whether the frame answers a side read (then it is not the
    /// connection's own to see). A late answer to a read that gave up is dropped here.
    pub(super) fn routes(&self, frame: &Value) -> bool {
        let Some(id) = frame.get("id").and_then(Value::as_u64).filter(|id| *id >= BASE) else { return false };
        if let Some(waiter) = self.waiters.lock().ok().and_then(|mut waiters| waiters.remove(&id)) {
            let _ = waiter.try_send(frame.clone());
        }
        true
    }

    pub(super) fn read(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, AhapError> {
        let deadline = Instant::now() + timeout;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut data = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .map_err(|_| AhapError::Read(ReadFailure::Unavailable))?;
        data.push(b'\n');
        if data.len() as u64 > MAX_FRAME {
            return Err(AhapError::Read(ReadFailure::Unavailable));
        }
        let (answer, answered) = mpsc::sync_channel(1);
        self.waiters.lock().map_err(|_| AhapError::Read(ReadFailure::Unavailable))?.insert(id, answer);
        let who = super::read_failure::subject(&self.instance, &params);
        let result = self.exchange(data, &answered, deadline, method, &who);
        if let Ok(mut waiters) = self.waiters.lock() {
            waiters.remove(&id);
        }
        result
    }

    fn exchange(&self, data: Vec<u8>, answered: &mpsc::Receiver<Value>, deadline: Instant, method: &str, who: &str) -> Result<Value, AhapError> {
        let unavailable = || AhapError::Read(ReadFailure::Unavailable);
        let (ack, acked) = mpsc::sync_channel(1);
        self.writer.send((data, ack)).map_err(|_| unavailable())?;
        match acked.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(())) => (),
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(AhapError::Read(ReadFailure::RpcTimeout)),
            _ => return Err(unavailable()),
        }
        let frame = answered
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| AhapError::Read(ReadFailure::RpcTimeout))?;
        match (frame.get("result"), frame.get("error")) {
            (Some(result), None) => Ok(result.clone()),
            (None, Some(error)) if error.get("code").and_then(Value::as_i64).is_some() => {
                Err(AhapError::Read(ReadFailure::remote_of(error, method, who)))
            }
            _ => Err(unavailable()),
        }
    }
}
