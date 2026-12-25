//! A scan of the parent callbacks reads the thread of every tracked child, one after the other (591 children took
//! 37 s to finish at a shutdown, 22.12): the stop waited for the whole pass. Once the process is asked to stop, the
//! pass takes no further child.
use std::sync::atomic::{AtomicBool, Ordering};

static STOPPING: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static SCAN_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(super) fn test_guard() -> std::sync::MutexGuard<'static,()> {
    SCAN_TESTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}


/// The process was asked to stop: running scans end after the child they are on.
pub(in crate::local_owner) fn request() {
    STOPPING.store(true, Ordering::SeqCst);
}

pub(super) fn requested() -> bool {
    STOPPING.load(Ordering::SeqCst)
}

/// Pure: the items until `stop` says so; the one being worked on when it flips is the last.
pub(super) fn until_stopped<T>(items: impl IntoIterator<Item = T>, stop: impl Fn() -> bool) -> impl Iterator<Item = T> {
    items.into_iter().take_while(move |_| !stop())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn table_a_pass_takes_children_until_the_process_is_asked_to_stop() {
        for (stop_after, expected) in [(None, 5), (Some(0), 0), (Some(2), 2), (Some(9), 5)] {
            let asked = Cell::new(0usize);
            let taken = until_stopped(0..5, || {
                let seen = asked.get();
                asked.set(seen + 1);
                stop_after.is_some_and(|after| seen >= after)
            })
            .count();
            assert_eq!(taken, expected, "{stop_after:?}");
        }
    }

    #[test]
    fn a_stop_request_is_seen_by_every_scan() {
        let _guard=test_guard();
        assert!(!requested());
        request();
        assert!(requested());
        STOPPING.store(false, Ordering::SeqCst);
    }
}
