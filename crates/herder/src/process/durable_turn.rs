//! Process containment for a dedicated FastAgent or Claude turn helper.
//! The long-lived AHAP server must never call these functions: it owns other turns.

use std::{
    io,
    process::{Child, ExitStatus},
};

/// Call in the detached helper before starting its only CLI. On Linux, orphans
/// are reparented here, even if they started another process group or session.
pub(crate) fn initialize() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    super::linux::initialize_supervision(None)?;
    Ok(())
}

pub(crate) fn finish(child: &mut Child) -> io::Result<ExitStatus> {
    #[cfg(target_os = "linux")]
    {
        // Stop the root first. Every descendant of the dead root is either
        // adopted here or still under another process that will be adopted.
        let killed = child.kill();
        let status = child.wait();
        drain()?;
        // A naturally exited child may race with cleanup; its kill(2) returns
        // ESRCH/InvalidInput even though wait() supplied the real status.
        if let Err(error) = killed {
            match error.kind() {
                io::ErrorKind::InvalidInput | io::ErrorKind::NotFound => {}
                _ => return Err(error),
            }
        }
        status
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Keep the existing process-group cleanup on platforms without a
        // subreaper. The unreaped root still holds the group's numeric ID.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        child.wait()
    }
}

#[cfg(target_os = "linux")]
fn drain() -> io::Result<()> {
    // A snapshot isn't proof: a member can fork as it dies. Keep killing
    // newly adopted children until waitpid proves there are no children left.
    while !super::linux::reap_adopted(None)?.none_remaining {
        for pid in direct_children()? {
            kill_owned_child(pid)?;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn direct_children() -> io::Result<Vec<u32>> {
    use std::fs;

    let mut pids = Vec::new();
    for task in fs::read_dir("/proc/self/task")? {
        let path = task?.path();
        let raw = match fs::read_to_string(path.join("children")) {
            Ok(raw) => raw,
            // A thread can exit while being scanned, or the kernel may not
            // expose task/children. The proc scan is only a candidate lookup.
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return super::linux::children_from_proc_scan(std::process::id());
            }
            Err(err) => return Err(err),
        };
        for pid in raw.split_whitespace() {
            pids.push(pid.parse::<u32>().map_err(io::Error::other)?);
        }
    }
    Ok(pids)
}

#[cfg(target_os = "linux")]
fn kill_owned_child(pid: u32) -> io::Result<()> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd == -1 {
        let err = io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(err)
        };
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    // A listed PID could already belong to an unrelated process when opened.
    // Ask the kernel whether this exact pidfd is our child before signalling.
    // WNOWAIT leaves exit statuses for the reaper.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        if unsafe {
            libc::waitid(
                libc::P_PIDFD,
                fd.as_raw_fd() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        } == 0
        {
            break;
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::ECHILD | libc::ESRCH) => return Ok(()),
            Some(libc::EINTR) => continue,
            _ => return Err(err),
        }
    }
    if unsafe { info.si_pid() } != 0 {
        return Ok(());
    }
    if unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    } == -1
    {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ESRCH) {
            return Err(err);
        }
    }
    Ok(())
}
