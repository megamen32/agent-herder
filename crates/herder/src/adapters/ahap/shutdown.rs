use super::AhapClient;
use std::io;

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
        state.writer = std::sync::mpsc::sync_channel(0).0;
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
