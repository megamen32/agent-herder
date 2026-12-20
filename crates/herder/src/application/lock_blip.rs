//! Taking an advisory file lock that only *looks* held. A thread of this process that forks a child
//! (a test or a worker starting a command) copies every open descriptor into it until the child
//! `exec`s, and `flock` is held by the open file description, so a lock this thread already dropped
//! stays held by the child for a moment; under load that moment is long. A short bounded wait tells
//! that blip from a real holder, who keeps the lock past it and still gets `WouldBlock`.
use std::{fs::{File, TryLockError}, time::{Duration, Instant}};

const STEP: Duration = Duration::from_millis(5);
const LIMIT: Duration = Duration::from_millis(1000);

/// How long to sleep before looking again after `waited`; `None` once `limit` is spent.
pub fn pause(waited: Duration, limit: Duration) -> Option<Duration> {
    (waited < limit).then_some(STEP)
}

/// `File::try_lock`, waiting up to the usual blip allowance while the lock looks held.
pub fn try_lock(file: &File) -> Result<(), TryLockError> {
    try_lock_within(file, LIMIT)
}

/// The same with a shorter allowance for callers that promise a quick answer.
pub fn try_lock_within(file: &File, limit: Duration) -> Result<(), TryLockError> {
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Err(TryLockError::WouldBlock) => match pause(started.elapsed(), limit) {
                Some(pause) => std::thread::sleep(pause),
                None => return Err(TryLockError::WouldBlock),
            },
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_pause_is_short_and_the_allowance_bounded() {
        for (waited_ms, limit_ms, expected) in [(0, 1000, Some(5)), (999, 1000, Some(5)), (1000, 1000, None), (5000, 1000, None), (249, 250, Some(5)), (250, 250, None)] {
            assert_eq!(pause(Duration::from_millis(waited_ms), Duration::from_millis(limit_ms)), expected.map(Duration::from_millis), "{waited_ms}/{limit_ms}");
        }
    }

    fn lock_file(dir: &std::path::Path) -> File {
        File::options().read(true).write(true).create(true).truncate(false).open(dir.join("lock")).unwrap()
    }

    /// A forked child still holds a copy of the descriptor: the copy keeps the lock after the owner closed its own.
    #[test]
    fn a_copy_of_the_descriptor_held_for_a_moment_does_not_look_like_a_holder() {
        let dir = tempfile::tempdir().unwrap();
        let owner = lock_file(dir.path());
        owner.try_lock().unwrap();
        let copy = owner.try_clone().unwrap();
        drop(owner);
        let contender = lock_file(dir.path());
        assert!(matches!(contender.try_lock(), Err(TryLockError::WouldBlock)), "the copy keeps it held");
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            drop(copy);
        });
        assert!(try_lock(&contender).is_ok());
        release.join().unwrap();
    }

    #[test]
    fn a_holder_that_keeps_the_lock_past_the_allowance_still_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let holder = lock_file(dir.path());
        holder.try_lock().unwrap();
        let contender = lock_file(dir.path());
        let started = Instant::now();
        assert!(matches!(try_lock_within(&contender, Duration::from_millis(300)), Err(TryLockError::WouldBlock)));
        assert!(started.elapsed() >= Duration::from_millis(300), "waited the whole allowance");
        drop(holder);
        assert!(try_lock(&contender).is_ok());
    }
}
