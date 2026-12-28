//! Installing, starting and stopping the watch with systemd or launchd.

use std::io::{self, Error};
use std::process::{Command, Stdio};

/// Runs as the owner of the files. The two capabilities let it read the counters
/// of other users' processes; it can stop or change nothing.
pub fn systemd_unit(user: &str, exe: &str, state: &str) -> String {
    format!(
        "[Unit]
Description=loadwatch: who loads this machine

[Service]
User={user}
ExecStart={exe} run
Environment=LOADWATCH_STATE={state}
Restart=always
RestartSec=30
Nice=10
CPUQuota=30%
MemoryMax=300M
AmbientCapabilities=CAP_SYS_PTRACE CAP_DAC_READ_SEARCH
CapabilityBoundingSet=CAP_SYS_PTRACE CAP_DAC_READ_SEARCH
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths={state}

[Install]
WantedBy=multi-user.target
"
    )
}

pub fn launchd_plist(exe: &str, state: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>com.bezrabotnyi.loadwatch</string>
<key>ProgramArguments</key><array><string>{exe}</string><string>run</string></array>
<key>EnvironmentVariables</key><dict><key>LOADWATCH_STATE</key><string>{state}</string></dict>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><true/>
<key>ProcessType</key><string>Background</string>
<key>StandardErrorPath</key><string>{state}/error.log</string>
</dict></plist>
"#
    )
}

fn call(program: &str, args: &[&str]) -> io::Result<()> {
    let status = Command::new(program).args(args).stdin(Stdio::null()).status()?;
    if status.success() { Ok(()) } else { Err(Error::other(format!("{program} {}: {status}", args.join(" ")))) }
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;
    use std::io::Write;

    pub fn install(exe: &str, state: &str) -> io::Result<()> {
        let user = std::env::var("USER").map_err(Error::other)?;
        let mut tee = Command::new("sudo")
            .args(["-n", "tee", "/etc/systemd/system/loadwatch.service"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        tee.stdin.take().expect("piped").write_all(systemd_unit(&user, exe, state).as_bytes())?;
        if !tee.wait()?.success() {
            return Err(Error::other("не записал юнит systemd"));
        }
        call("sudo", &["-n", "systemctl", "daemon-reload"])?;
        call("sudo", &["-n", "systemctl", "enable", "loadwatch.service"])?;
        call("sudo", &["-n", "systemctl", "restart", "loadwatch.service"])
    }

    pub fn start() -> io::Result<()> {
        call("sudo", &["-n", "systemctl", "enable", "--now", "loadwatch.service"])
    }

    pub fn stop() -> io::Result<()> {
        call("sudo", &["-n", "systemctl", "disable", "--now", "loadwatch.service"])
    }

    pub fn running() -> bool {
        call("systemctl", &["is-active", "--quiet", "loadwatch.service"]).is_ok()
    }
}

#[cfg(target_os = "macos")]
mod os {
    use super::*;

    const LABEL: &str = "com.bezrabotnyi.loadwatch";

    fn plist() -> String {
        format!("{}/Library/LaunchAgents/{LABEL}.plist", std::env::var("HOME").unwrap_or_default())
    }

    /// Agents of a logged-in user live in his desktop domain, also when asked over ssh.
    fn domain() -> String {
        // SAFETY: getuid has no preconditions.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    pub fn install(exe: &str, state: &str) -> io::Result<()> {
        std::fs::write(plist(), launchd_plist(exe, state))?;
        if running() {
            stop()?;
        }
        start()
    }

    pub fn start() -> io::Result<()> {
        if running() {
            return Ok(());
        }
        call("launchctl", &["enable", &format!("{}/{LABEL}", domain())])?;
        call("launchctl", &["bootstrap", &domain(), &plist()])
    }

    pub fn stop() -> io::Result<()> {
        if running() {
            call("launchctl", &["bootout", &format!("{}/{LABEL}", domain())])?;
        }
        call("launchctl", &["disable", &format!("{}/{LABEL}", domain())])
    }

    pub fn running() -> bool {
        let target = format!("{}/{LABEL}", domain());
        let out = Command::new("launchctl").args(["print", &target]).output();
        out.is_ok_and(|o| o.status.success())
    }
}

pub use os::{install, running, start, stop};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_services_keep_their_files_where_the_commands_look_for_them() {
        assert!(systemd_unit("u", "/x", "/st").contains("Environment=LOADWATCH_STATE=/st\n"));
        assert!(launchd_plist("/x", "/st").contains("<key>LOADWATCH_STATE</key><string>/st</string>"));
    }
}
