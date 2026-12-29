//! Delivery-key lock policy shared by all supported platforms. No access grant:
//! callers still must obtain and verify an exact private file handle.
//! Native standalone proof on Windows or Unix: rustc --test file_lock.rs -o lock-tests
//! and run lock-tests (lock-tests.exe on Windows).
use std::{fs::File,io,thread,time::{Duration,Instant}};

/// Rust 1.96 uses flock on Unix and immediate exclusive LockFileEx on Windows.
/// Preserve the native WouldBlock classification, and keep the held file alive.
pub(crate) fn try_exclusive(file:&File)->io::Result<()>{
    file.try_lock().map_err(io::Error::from)
}

pub(crate) const INIT_LOCK_TIMEOUT: Duration = Duration::from_secs(3);
const INIT_LOCK_RETRY: Duration = Duration::from_millis(10);

#[derive(Debug, PartialEq, Eq)]
enum InitializationRetry {
    Retry(Duration),
    TimedOut,
    ReturnError,
}

fn initialization_retry(kind: io::ErrorKind, remaining: Duration) -> InitializationRetry {
    if !matches!(kind, io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) {
        InitializationRetry::ReturnError
    } else if remaining.is_zero() {
        InitializationRetry::TimedOut
    } else {
        InitializationRetry::Retry(remaining.min(INIT_LOCK_RETRY))
    }
}

fn initialization_timeout() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "delivery key initialization lock timed out",
    )
}

// Independent owners bootstrap the same resource registry concurrently.
// Only initialization waits: per-key delivery reservations remain fail-closed
// and nonblocking. Bound the wait so a genuinely stuck owner cannot stall
// service startup indefinitely.
pub(crate) fn lock_initialization(
    file: &File,
    timeout: Duration,
    mut on_retry: impl FnMut(io::ErrorKind),
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        // File::try_lock uses native flock on Unix and immediate exclusive
        // LockFileEx on Windows. The lock remains tied to this exact handle.
        let error = match try_exclusive(file) {
            Ok(()) => return Ok(()),
            Err(error) => error,
        };
        let remaining = deadline.saturating_duration_since(Instant::now());
        match initialization_retry(error.kind(), remaining) {
            InitializationRetry::ReturnError => return Err(error),
            InitializationRetry::TimedOut => return Err(initialization_timeout()),
            InitializationRetry::Retry(delay) => {
                on_retry(error.kind());
                thread::sleep(delay);
                if Instant::now() >= deadline {
                    return Err(initialization_timeout());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {fn drop(&mut self){let _=std::fs::remove_file(&self.0);}}
    #[test]
    fn native_exclusive_lock_refuses_second_handle_and_releases_on_drop() {
        let path = std::env::temp_dir().join(format!("herder-delivery-lock-{}-{}",std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let _cleanup=Cleanup(path.clone());
        drop(std::fs::File::create_new(&path).unwrap());
        let open = || std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let held = open();
        let contender = open();
        held.try_lock().unwrap();
        assert_eq!(io::Error::from(contender.try_lock().unwrap_err()).kind(), io::ErrorKind::WouldBlock);
        let mut retries=0;
        let error=lock_initialization(&contender,Duration::from_millis(25), |_|retries+=1).unwrap_err();
        assert_eq!(error.kind(),io::ErrorKind::TimedOut);
        assert!(retries>0);
        drop(held);
        lock_initialization(&contender,Duration::from_secs(1), |_|{}).unwrap();
        drop(contender);
    }

    #[test]
    fn initialization_retry_policy_is_bounded_and_only_retries_transient_errors() {
        use io::ErrorKind::*;
        let short = Duration::from_millis(4);
        let long = Duration::from_secs(1);
        for (kind, remaining, expected) in [
            (
                WouldBlock,
                long,
                InitializationRetry::Retry(INIT_LOCK_RETRY),
            ),
            (Interrupted, short, InitializationRetry::Retry(short)),
            (WouldBlock, Duration::ZERO, InitializationRetry::TimedOut),
            (Interrupted, Duration::ZERO, InitializationRetry::TimedOut),
            (PermissionDenied, long, InitializationRetry::ReturnError),
            (
                InvalidInput,
                Duration::ZERO,
                InitializationRetry::ReturnError,
            ),
        ] {
            assert_eq!(initialization_retry(kind, remaining), expected);
        }
    }

}
