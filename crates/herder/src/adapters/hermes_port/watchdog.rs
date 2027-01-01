use std::time::Duration;

pub(super) struct Policy {
    pub wall: Duration,
    pub silence: Duration,
}

pub(super) const POLICY: Policy = Policy {
    wall: Duration::from_secs(1200),
    silence: Duration::from_secs(120),
};

#[derive(Debug)]
pub(super) enum Event { Cancel, Wall, Silence, ReadError, Line, Closed, Exited(bool) }

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Next { Continue, Kill(&'static str), Finish(&'static str) }

pub(super) fn transition(event: Event) -> Next {
    match event {
        Event::Cancel => Next::Kill("cancelled"),
        Event::Wall => Next::Kill("timeout"),
        Event::Silence => Next::Kill("stalled"),
        Event::ReadError => Next::Kill("error"),
        Event::Line | Event::Closed => Next::Continue,
        Event::Exited(true) => Next::Finish("completed"),
        Event::Exited(false) => Next::Finish("error"),
    }
}

pub(super) fn ready_to_wait(stdout: bool, stderr: bool) -> bool { !stdout && !stderr }

pub(super) fn process_group(pid: Option<u32>) -> Option<i32> { pid.map(|pid| -(pid as i32)) }

pub(super) fn after_reap(
    status: Option<(bool, Option<i32>)>,
    signalled: bool,
    reason: &'static str,
) -> &'static str {
    match status {
        Some((_, Some(libc::SIGKILL))) if signalled => reason,
        Some((true, _)) => "completed",
        _ => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn monitor_event_decisions() {
        use Event::*;
        use Next::*;
        for (event, expected) in [
            (Cancel, Kill("cancelled")),
            (Wall, Kill("timeout")),
            (Silence, Kill("stalled")),
            (ReadError, Kill("error")),
            (Line, Continue),
            (Closed, Continue),
            (Exited(true), Finish("completed")),
            (Exited(false), Finish("error")),
        ] {
            assert_eq!(transition(event), expected);
        }
    }

    #[test]
    fn wait_only_after_both_pipes_are_drained() {
        for (stdout, stderr, expected) in [
            (true, true, false), (true, false, false),
            (false, true, false), (false, false, true),
        ] {
            assert_eq!(ready_to_wait(stdout, stderr), expected);
        }
    }

    #[test]
    fn termination_reaps_even_without_a_group() {
        for (pid, expected) in [(Some(123), Some(-123)), (None, None)] {
            assert_eq!(process_group(pid), expected);
        }
        let killed = Some((false, Some(libc::SIGKILL)));
        assert_eq!(after_reap(killed, true, "cancelled"), "cancelled");
        assert_eq!(after_reap(killed, true, "timeout"), "timeout");
        assert_eq!(after_reap(killed, false, "cancelled"), "error");
        assert_eq!(after_reap(Some((true, None)), true, "cancelled"), "completed");
        assert_eq!(after_reap(None, true, "cancelled"), "error");
    }

    #[test]
    fn progress_preview_boundaries() {
        use super::super::job::preview;
        for (line, expected) in [
            ("", None),
            ("Initializing agent", None),
            ("session: abc", None),
            (" -_== ", None),
            (" token=abc ", Some("[redacted]")),
            (" working ", Some("working")),
        ] {
            assert_eq!(preview(line).as_deref(), expected, "{line:?}");
        }
        assert_eq!(preview(&"x".repeat(501)).unwrap().len(), 500);
    }

    #[test]
    fn timeouts_remain_unchanged() {
        for (actual, seconds) in [(POLICY.wall, 1200), (POLICY.silence, 120)] {
            assert_eq!(actual, Duration::from_secs(seconds));
        }
    }
}
