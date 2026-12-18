//! Darwin launchctl control: bounded child waits, domain selection, and label/pid helpers.

use std::{
    io,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

pub(super) fn label(execution_ref: &str) -> String {
    format!("com.agentherder.process.{execution_ref}")
}
pub(super) fn valid_domain(value: &str) -> bool {
    let uid = unsafe { libc::geteuid() };
    value == format!("gui/{uid}") || value == format!("user/{uid}")
}
pub(super) fn launchctl(args: &[&str]) -> io::Result<Output> {
    let child = Command::new("/bin/launchctl")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    wait_control(child)
}
pub(super) fn wait_control(mut child: Child) -> io::Result<Output> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if child.try_wait()?.is_some() {
            return child.wait_with_output();
        }
        if Instant::now() >= deadline {
            // This unreaped direct child cannot have its PID reused.
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "launchd control timed out",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}
pub(super) fn selected_domain() -> io::Result<String> {
    let uid = unsafe { libc::geteuid() };
    for domain in [format!("gui/{uid}"), format!("user/{uid}")] {
        // Avoid piping the whole domain's potentially large, unrelated listing.
        let child = Command::new("/bin/launchctl")
            .args(["print", &domain])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if wait_control(child)?.status.success() {
            return Ok(domain);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "owned launchd domain unavailable",
    ))
}
pub(super) fn output_pid(output: &[u8]) -> Option<u32> {
    std::str::from_utf8(output)
        .ok()?
        .lines()
        .find_map(|l| l.trim().strip_prefix("pid = ")?.trim().parse().ok())
}
