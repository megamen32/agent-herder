//! The lists of the local harnesses for a blocking caller. They are read when somebody
//! asks and kept for a short time; nothing sweeps in the background.
use super::{Source, local};
use crate::domain::unfinished::{Good, Listing, Unfinished, newest_first, settle};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock, PoisonError, mpsc,
    },
    time::{Duration, Instant},
};

const FRESH: Duration = Duration::from_secs(60);
const READ_LIMIT: Duration = Duration::from_secs(5);

type Reads = Vec<(&'static str, Result<Vec<Unfinished>, &'static str>)>;

struct Reader {
    source: Arc<Source>,
    /// Set while a read runs, also after its caller gave up: a hung disk holds one thread.
    running: Arc<AtomicBool>,
}

struct Shelf {
    sources: Vec<Reader>,
    seen: Mutex<(Good, Option<(Instant, Listing)>)>,
}

/// The unfinished work of the harnesses of this user on this machine.
pub fn here() -> Listing {
    static HERE: OnceLock<Shelf> = OnceLock::new();
    HERE.get_or_init(|| Shelf::new(std::env::home_dir().map(|home| local(&home)).unwrap_or_default()))
        .look(FRESH, READ_LIMIT)
}

impl Shelf {
    fn new(sources: Vec<Source>) -> Self {
        Self { sources: sources.into_iter().map(|source| Reader { source: Arc::new(source), running: Arc::default() }).collect(), seen: Mutex::default() }
    }

    fn look(&self, fresh: Duration, limit: Duration) -> Listing {
        // Callers that arrive during a read wait for it instead of starting their own.
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let (good, last) = &mut *seen;
        let asked = Instant::now();
        if let Some(listing) = still_fresh(last.as_ref(), asked, fresh) {
            return listing.clone();
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let failed = settle(good, read_all(&self.sources, limit), now_ms);
        let rows = good.values().flat_map(|(_, rows)| rows.iter().cloned()).collect();
        let listing = Listing { rows: newest_first(rows), failed };
        *last = Some((asked, listing.clone()));
        listing
    }
}

/// The last answer while it is younger than `fresh`.
fn still_fresh(last: Option<&(Instant, Listing)>, now: Instant, fresh: Duration) -> Option<&Listing> {
    last.filter(|(at, _)| now.saturating_duration_since(*at) < fresh).map(|(_, listing)| listing)
}

/// Frees the harness for the next read, also after a panic.
struct Running(Arc<AtomicBool>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Reads all harnesses at once; a slow one is given up at the limit and hides no other.
fn read_all(sources: &[Reader], limit: Duration) -> Reads {
    let until = Instant::now() + limit;
    let running: Vec<_> = sources
        .iter()
        .map(|Reader { source, running }| {
            let (answer, read) = mpsc::channel();
            let harness = source.harness;
            if running.swap(true, Ordering::SeqCst) {
                let _ = answer.send(Err("still_reading"));
                return (harness, read);
            }
            let (source, running) = (source.clone(), Running(running.clone()));
            std::thread::spawn(move || {
                let read = source.read();
                drop(running);
                answer.send(read)
            });
            (harness, read)
        })
        .collect();
    running
        .into_iter()
        .map(|(harness, read)| {
            let read = match read.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(read) => read,
                Err(mpsc::RecvTimeoutError::Timeout) => Err("timeout"),
                Err(mpsc::RecvTimeoutError::Disconnected) => Err("worker_failed"),
            };
            (harness, read)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::unfinished::{Evidence, State};
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn an_answer_is_reused_until_it_is_old() {
        let at = Instant::now();
        let last = (at, Listing::default());
        let reused = |age| still_fresh(Some(&last), at + Duration::from_secs(age), FRESH).is_some();
        assert_eq!([reused(0), reused(59), reused(60)], [true, true, false]);
        assert!(still_fresh(None, at, FRESH).is_none());
    }

    #[test]
    fn a_harness_that_fails_or_hangs_keeps_its_last_rows() {
        let reads = Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        let goal = |id: &str| Evidence {
            id: id.into(),
            goal: Some(("g".into(), State::Active)),
            ..Evidence::default()
        };
        let shelf = Shelf::new(vec![
            Source::new("flaky", move || match count.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(vec![goal("a")]),
                _ => Err("store_unreadable"),
            }),
            Source::new("slow", || {
                std::thread::sleep(Duration::from_secs(2));
                Ok(vec![])
            }),
            Source::new("broken", || panic!("a reader fails")),
        ]);
        let limit = Duration::from_millis(200);
        let first = shelf.look(Duration::ZERO, limit);
        assert_eq!(first.rows.len(), 1);
        let errors = |listing: &Listing| -> Vec<_> {
            listing.failed.iter().map(|f| (f.harness, f.error, f.last_read_at_ms.is_some())).collect()
        };
        assert_eq!(errors(&first), [("slow", "timeout", false), ("broken", "worker_failed", false)]);
        assert_eq!(shelf.look(FRESH, limit), first, "a fresh answer is not read again");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        let second = shelf.look(Duration::ZERO, limit);
        assert_eq!(second.rows, first.rows);
        assert_eq!(
            errors(&second),
            [
                ("flaky", "store_unreadable", true),
                ("slow", "still_reading", false),
                ("broken", "worker_failed", false),
            ]
        );
    }
}
