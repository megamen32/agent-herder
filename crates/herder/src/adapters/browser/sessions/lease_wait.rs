//! Parallel first sends into one profile queue on the home-send lease instead
//! of failing: a busy lease is waited for, any other error ends the wait.
use std::{io, time::Duration};
use tokio::time::{Instant, sleep};

/// Longest a queued first send waits for the sender ahead of it.
pub(in crate::adapters::browser) const QUEUE_WAIT: Duration = Duration::from_secs(20);
const STEP: Duration = Duration::from_millis(250);

/// Poll `try_acquire` until it yields, the lease turns out to be broken, or `until` passes.
pub(in crate::adapters::browser) async fn acquire<T>(
    until: Instant,
    mut try_acquire: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    loop {
        match try_acquire() {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock && Instant::now() + STEP < until => {
                sleep(STEP).await
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn busy() -> io::Error {
        io::Error::from(io::ErrorKind::WouldBlock)
    }

    #[tokio::test]
    async fn table_waits_for_a_busy_lease_and_stops_on_other_errors_or_the_deadline() {
        // (failures before success, error kind of the failures, wait seconds, expect acquired)
        for (busy_rounds, kind, wait, acquired) in [
            (0, io::ErrorKind::WouldBlock, 5, true),
            (3, io::ErrorKind::WouldBlock, 5, true),
            (3, io::ErrorKind::PermissionDenied, 5, false),
            (u32::MAX, io::ErrorKind::WouldBlock, 1, false),
        ] {
            let calls = Cell::new(0u32);
            let got = acquire(Instant::now() + Duration::from_secs(wait), || {
                calls.set(calls.get() + 1);
                if calls.get() <= busy_rounds { Err(io::Error::from(kind)) } else { Ok(()) }
            })
            .await;
            assert_eq!(got.is_ok(), acquired, "{busy_rounds} {kind:?} {wait}");
        }
        assert_eq!(busy().kind(), io::ErrorKind::WouldBlock);
    }
}
