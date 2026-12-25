use super::{AhapClient, State, replace_decide::retired};
use std::{io, sync::mpsc, thread, time::Duration, time::Instant};

impl State {
    /// EOF for the runner needs every writer gone: the connection's own and the side's.
    pub(super) fn close_input(&mut self) {
        self.writer = mpsc::channel().0;
        self.side.close();
    }
}

/// Polls `done` every 10 ms until it holds or `limit` passes; the bound, not the poll, is the contract.
pub(super) fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

impl AhapClient {
    #[cfg(unix)]
    pub fn stop_verified(self) -> io::Result<()> {
        let mut state = self
            .state
            .into_inner()
            .map_err(|_| io::Error::other("poisoned AHAP"))?
            .ok_or_else(|| io::Error::other("busy AHAP"))?;
        let group = state
            .process_group
            .ok_or_else(|| io::Error::other("unknown AHAP group"))?;
        // EOF lets the adapter reap native children before the group is checked.
        state.close_input();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if state.child.try_wait()?.is_some() {
                state.process_group = None; // Never signal a reaped leader's recycled PID.
                break;
            }
            if std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(state);
        if unsafe { libc::kill(-group, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            Ok(())
        } else {
            Err(io::Error::other("AHAP group exit unconfirmed"))
        }
    }
}

/// Retires a runner: EOF on its stdin, a bounded wait for its exit, then whatever is left of its own
/// process group is killed. Ok only when the group is provably gone. The state is unusable afterwards.
#[cfg(unix)]
pub(super) fn retire(state: &mut State, grace: Duration) -> Result<(), String> {
    state.usable = false;
    let group = state
        .process_group
        .ok_or_else(|| "runner has no process group".to_owned())?;
    state.close_input();
    let exited = wait_until(grace, || state.child.try_wait().is_ok_and(|status| status.is_some()));
    if !exited {
        // The unreaped leader keeps its PID, so its group cannot be a recycled one here.
        kill_group(group);
        let _ = state.child.kill();
    }
    let _ = state.child.wait(); // Reaps the leader; a no-op when it was reaped above.
    // Descendants may outlive the leader. Once the leader is reaped, its group id is only
    // reusable when the group is empty, which group_alive checks first.
    if group_alive(group) {
        kill_group(group);
    }
    let gone = wait_until(Duration::from_secs(2), || !group_alive(group));
    state.process_group = None;
    retired(gone)
}

#[cfg(not(unix))]
pub(super) fn retire(state: &mut State, grace: Duration) -> Result<(), String> {
    state.usable = false;
    state.close_input();
    let _ = wait_until(grace, || state.child.try_wait().is_ok_and(|status| status.is_some()));
    let _ = state.child.kill();
    let _ = state.child.wait();
    Ok(())
}

#[cfg(unix)]
fn kill_group(group: i32) {
    unsafe {
        libc::kill(-group, libc::SIGKILL);
    }
}

/// True unless the group is provably absent: a permission refusal still means something is there.
#[cfg(unix)]
fn group_alive(group: i32) -> bool {
    let probe = unsafe { libc::kill(-group, 0) };
    probe == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}
