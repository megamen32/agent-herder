//! A call that outlives the 3 s of one meshd exchange keeps running on the
//! receiving side: a write is never cut off half way, and the answer of a slow
//! read waits for the caller, who asks the same question again.
use super::{service::{Dispatch, Reply}, wire::MeshdFailure};
use serde_json::Value;
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::watch;

type Answer = Option<Result<Value, &'static str>>;

/// An answer nobody came back for is dropped after this.
const KEEP: Duration = Duration::from_secs(10);
/// How long the asking side repeats one slow read.
const PATIENCE: Duration = Duration::from_secs(28);
pub(super) const PAUSE: Duration = Duration::from_millis(200);

/// Reads that open a chat in a browser or a cloud, or wait for every harness
/// of the machine, and may take tens of seconds.
fn is_slow_read(tool: &str) -> bool {
    matches!(tool, "session_list" | "session_messages" | "session_context" | "session_last_assistant")
}

/// The peer said that this slow read is still running, and there is time to ask again.
pub(super) fn ask_again(tool: &str, failure: MeshdFailure, elapsed: Duration) -> bool {
    is_slow_read(tool) && failure == MeshdFailure::Refused("fleet_read_deadline") && elapsed < PATIENCE
}

#[derive(Default)]
pub(super) struct LongCalls(Mutex<HashMap<String, (watch::Receiver<Answer>, Instant)>>);

fn key(peer: &str, tool: &str, args: &Value) -> Option<String> {
    is_slow_read(tool).then(|| format!("{peer} {tool} {args}"))
}

fn start(work: Reply) -> watch::Receiver<Answer> {
    let (tx, rx) = watch::channel(None);
    tokio::spawn(async move {
        let answer = work.await;
        tx.send_replace(Some(answer));
    });
    rx
}

impl LongCalls {
    /// Runs the call, or joins the same read already running for this peer.
    pub(super) async fn answer(
        &self,
        peer: &str,
        tool: String,
        args: Value,
        dispatch: &Dispatch,
        deadline: Duration,
    ) -> Result<Value, &'static str> {
        let key = key(peer, &tool, &args);
        let mut rx = match &key {
            None => start(dispatch(tool, args)),
            Some(key) => {
                let mut calls = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                calls.retain(|_, (rx, asked)| rx.borrow().is_none() && rx.has_changed().is_ok() || asked.elapsed() < KEEP);
                let entry = calls
                    .entry(key.clone())
                    .or_insert_with(|| (start(dispatch(tool, args)), Instant::now()));
                entry.1 = Instant::now();
                entry.0.clone()
            }
        };
        let wait: Pin<Box<dyn Future<Output = _> + Send>> = Box::pin(async move {
            rx.wait_for(Option::is_some).await.ok().and_then(|answer| answer.clone())
        });
        // A lost worker leaves the outcome unknown, exactly like a missed deadline.
        let answer = tokio::time::timeout(deadline, wait).await.ok().flatten().ok_or("owner_deadline")?;
        if let Some(key) = key {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
        }
        answer
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn slow(done: Arc<AtomicUsize>, started: Arc<AtomicUsize>) -> Dispatch {
        Arc::new(move |tool, _| {
            let done = done.clone();
            started.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                tokio::time::sleep(Duration::from_secs(4)).await;
                done.fetch_add(1, Ordering::SeqCst);
                Ok(json!(tool))
            })
        })
    }

    #[test]
    fn only_a_running_slow_read_is_asked_again() {
        let running = MeshdFailure::Refused("fleet_read_deadline");
        for (tool, failure, elapsed, expected) in [
            ("session_messages", running, Duration::ZERO, true),
            ("session_messages", running, PATIENCE, false),
            ("session_messages", MeshdFailure::SendFailed, Duration::ZERO, false),
            ("session_messages", MeshdFailure::Refused("unsupported"), Duration::ZERO, false),
            ("deliver_message", running, Duration::ZERO, false),
            ("session_list", running, Duration::ZERO, true),
            ("discover_instances", running, Duration::ZERO, false),
        ] {
            assert_eq!(ask_again(tool, failure, elapsed), expected, "{tool} {failure:?} {elapsed:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_read_is_answered_on_the_next_question_without_a_second_run() {
        let (done, started) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (calls, dispatch) = (LongCalls::default(), slow(done, started.clone()));
        let ask = || calls.answer("p", "session_messages".into(), json!({"session_ref":"s"}), &dispatch, Duration::from_secs(2));
        assert_eq!(ask().await, Err("owner_deadline"));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(ask().await, Ok(json!("session_messages")));
        assert_eq!(started.load(Ordering::SeqCst), 1);
        assert_eq!(ask().await, Err("owner_deadline"), "a delivered answer is not served twice");
        assert_eq!(started.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_finishes_after_its_deadline() {
        let (done, started) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (calls, dispatch) = (LongCalls::default(), slow(done.clone(), started));
        let sent = calls.answer("p", "deliver_message".into(), json!({}), &dispatch, Duration::from_secs(2)).await;
        assert_eq!((sent, done.load(Ordering::SeqCst)), (Err("owner_deadline"), 0));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(done.load(Ordering::SeqCst), 1);
    }
}
