//! A silence budget, not a wall-clock limit for the turn.
use super::Outcome;
use std::{
    env, io,
    path::Path,
    process::{Child, ExitStatus},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

const DEFAULT_IDLE_SECS: u64 = 3600;
const POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Copy)]
pub(in crate::adapters) struct IdleLimit(Duration);

impl IdleLimit {
    pub(in crate::adapters) fn configured() -> Self {
        Self::from_setting(
            env::var("HERDER_DURABLE_WORKER_IDLE_TIMEOUT_SECS")
                .ok()
                .as_deref(),
        )
    }

    fn from_setting(value: Option<&str>) -> Self {
        Self(Duration::from_secs(
            value
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|seconds| *seconds > 0)
                .unwrap_or(DEFAULT_IDLE_SECS),
        ))
    }

    pub(in crate::adapters) fn failure(self) -> Outcome {
        Outcome::Failed(format!(
            "Durable worker timed out: no CLI activity for {} seconds",
            self.0.as_secs(),
        ))
    }
}

fn expired(last: &mut Instant, now: Instant, progressed: bool, limit: IdleLimit) -> bool {
    if progressed {
        *last = now;
    }
    now.duration_since(*last) >= limit.0
}

#[derive(Clone, Default)]
pub(super) struct OutputPulse(Arc<AtomicBool>);

impl OutputPulse {
    pub(super) fn take(&self) -> bool {
        self.0.swap(false, Relaxed)
    }

    pub(super) fn reader<R: io::Read>(&self, input: R) -> impl io::Read + use<R> {
        let pulse = self.clone();
        // Count bytes, not just complete JSON frames.
        struct Reader<R>(R, OutputPulse);
        impl<R: io::Read> io::Read for Reader<R> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let read = self.0.read(buf)?;
                if read != 0 {
                    self.1.0.store(true, Relaxed);
                }
                Ok(read)
            }
        }
        Reader(input, pulse)
    }
}

pub(in crate::adapters) enum CliExit {
    Exited(ExitStatus),
    Stopped,
    Idle,
}

pub(in crate::adapters) fn supervise(
    child: &mut Child,
    stop: &Path,
    limit: IdleLimit,
    progressed: impl FnMut() -> bool,
) -> io::Result<CliExit> {
    supervise_until(child, || stop.exists(), limit, progressed)
}

pub(super) fn supervise_until(
    child: &mut Child,
    mut stopped: impl FnMut() -> bool,
    limit: IdleLimit,
    mut progressed: impl FnMut() -> bool,
) -> io::Result<CliExit> {
    let mut last = Instant::now();
    let cause = loop {
        if stopped() {
            break Ok(Some(CliExit::Stopped));
        }
        match crate::process::child_exited_without_reap(child.id()) {
            Ok(true) => break Ok(None),
            Err(error) => break Err(error),
            Ok(false) => {}
        }
        if expired(&mut last, Instant::now(), progressed(), limit) {
            break Ok(Some(CliExit::Idle));
        }
        thread::sleep(POLL);
    };
    // Reap only after targeting the group, while the child's PID is still ours.
    unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
    let status = child.wait();
    Ok(cause?.unwrap_or(CliExit::Exited(status?)))
}

#[test]
fn idle_setting_and_failure_reason() {
    for value in [None, Some("0"), Some("not a number")] {
        assert_eq!(
            IdleLimit::from_setting(value).0.as_secs(),
            DEFAULT_IDLE_SECS
        );
    }
    assert_eq!(
        IdleLimit::from_setting(Some("3")).failure(),
        Outcome::Failed("Durable worker timed out: no CLI activity for 3 seconds".into()),
    );
}

#[test]
fn activity_resets_the_full_silence_budget() {
    let start = Instant::now();
    let mut last = start;
    let limit = IdleLimit::from_setting(Some("3"));
    let at = |seconds| start + Duration::from_secs(seconds);
    assert!(!expired(&mut last, at(2), true, limit));
    assert!(!expired(&mut last, at(4), true, limit));
    assert!(!expired(&mut last, at(6), false, limit));
    assert!(expired(&mut last, at(7), false, limit));
}
