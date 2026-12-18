//! Boot clock and cgroup capability probes.

use super::*;

pub(crate) fn boot_millis() -> io::Result<u64> {
    #[cfg(target_os = "linux")]
    {
        let mut now: libc::timespec = unsafe { std::mem::zeroed() };
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if now.tv_sec < 0 || now.tv_nsec < 0 {
            return Err(invalid("remote_clock_invalid"));
        }
        Ok(now.tv_sec as u64 * 1000 + now.tv_nsec as u64 / 1_000_000)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(unsupported("remote_independent_deadline_unavailable"))
    }
}

pub(crate) fn check_capability(config: &RemoteEndpointConfig) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let runtime = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        if config.deadline_capability != RemoteDeadlineCapability::LinuxBootWatchdogV1
            || !std::path::Path::new("/usr/bin/systemd-run").is_file()
            || !runtime.join("bus").exists()
            || !fs::metadata(&runtime).is_ok_and(|m| m.uid() == unsafe { libc::geteuid() })
            || !std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").is_file()
        {
            return Err(unsupported("remote_independent_deadline_unavailable"));
        }
        boot_millis()?;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = config;
        Err(unsupported("remote_independent_deadline_unavailable"))
    }
}
