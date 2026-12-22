//! A log line must never hold a lock. `eprintln!` blocks when the sink is slow (the service's stderr is the journal,
//! which sits on a disk that other jobs saturate), and a stall-watchdog check that prints while it holds the authority
//! writer kept every other writer waiting for as long as the journal did (~180 s). Lines go through a bounded queue to
//! one writer thread instead; a full queue drops the line rather than waiting.
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU64, Ordering},
    mpsc::{SyncSender, TrySendError, sync_channel},
};

const CAPACITY: usize = 1024;

/// The sending side: `offer` never waits.
pub struct Queue {
    tx: SyncSender<String>,
    dropped: Arc<AtomicU64>,
}

impl Queue {
    /// Start a writer thread that calls `write` for every queued line, in order.
    pub fn start(capacity: usize, mut write: impl FnMut(String) + Send + 'static) -> Self {
        let (tx, rx) = sync_channel::<String>(capacity);
        let _ = std::thread::Builder::new().name("log-queue".into()).spawn(move || {
            for line in rx {
                write(line);
            }
        });
        Self { tx, dropped: Arc::new(AtomicU64::new(0)) }
    }

    /// Queue one line; `false` when it was dropped because the queue is full.
    pub fn offer(&self, line: String) -> bool {
        match self.tx.try_send(line) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Write one line to stderr without ever waiting for it.
pub fn line(text: impl Into<String>) {
    static QUEUE: OnceLock<Queue> = OnceLock::new();
    QUEUE.get_or_init(|| Queue::start(CAPACITY, |line| eprintln!("{line}"))).offer(text.into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::{Duration, Instant}};

    #[test]
    fn a_sink_that_never_answers_does_not_hold_the_caller() {
        let (stuck_tx, stuck_rx) = mpsc::channel::<()>();
        let queue = Queue::start(8, move |_| {
            let _ = stuck_rx.recv();
        });
        let started = Instant::now();
        let accepted = (0..1000).filter(|n| queue.offer(format!("line {n}"))).count();
        assert!(started.elapsed() < Duration::from_secs(1), "the caller waited for the sink");
        // One line is in the writer's hands, the queue holds the next 8; every other line is dropped.
        assert!((8..=10).contains(&accepted), "{accepted}");
        assert_eq!(queue.dropped(), 1000 - accepted as u64);
        drop(stuck_tx);
    }

    #[test]
    fn lines_reach_the_sink_in_order() {
        let (tx, rx) = mpsc::channel();
        let queue = Queue::start(8, move |line| tx.send(line).unwrap());
        for n in 0..5 {
            assert!(queue.offer(format!("line {n}")));
        }
        let got: Vec<String> = (0..5).map(|_| rx.recv_timeout(Duration::from_secs(2)).unwrap()).collect();
        assert_eq!(got, ["line 0", "line 1", "line 2", "line 3", "line 4"]);
        assert_eq!(queue.dropped(), 0);
    }
}
