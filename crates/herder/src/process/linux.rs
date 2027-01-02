use super::{ProcessIdentity, ProcessObservation};
use std::{
    collections::BTreeSet,
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

struct ProcStat {
    start_ticks: u64,
    state: char,
    parent_pid: u32,
}
fn boot_id() -> io::Result<String> {
    let v = fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_owned();
    if v.is_empty() {
        return Err(io::Error::other("kernel boot identity unavailable"));
    }
    Ok(v)
}
fn proc_stat(pid: u32) -> io::Result<ProcStat> {
    if pid == 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid pid"));
    }
    parse_proc_stat(&fs::read(format!("/proc/{pid}/stat")).map_err(vanished_as_not_found)?)
}
/// Reading /proc/<pid>/stat of a process that exits mid-read fails with ESRCH,
/// which std reports as Uncategorized; a gone process is simply NotFound.
fn vanished_as_not_found(error: io::Error) -> io::Error {
    if error.raw_os_error() == Some(3) {
        io::Error::new(io::ErrorKind::NotFound, error)
    } else {
        error
    }
}
fn parse_proc_stat(raw: &[u8]) -> io::Result<ProcStat> {
    // comm is arbitrary kernel bytes, including ')' and invalid UTF-8. Only
    // the fields after its final delimiter form the ASCII identity snapshot.
    let end = raw.windows(2).rposition(|pair| pair == b") ")
        .ok_or_else(|| io::Error::other("invalid proc stat"))?;
    let tail = std::str::from_utf8(&raw[end + 2..]).map_err(io::Error::other)?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let state = fields
        .first()
        .and_then(|v| v.chars().next())
        .ok_or_else(|| io::Error::other("missing process state"))?;
    let start_ticks = fields
        .get(19)
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| io::Error::other("missing process birth identity"))?;
    let parent_pid = fields
        .get(1)
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| io::Error::other("missing process parent identity"))?;
    Ok(ProcStat {
        state,
        start_ticks,
        parent_pid,
    })
}

#[cfg(test)]
mod proc_stat_tests {
    use super::*;

    #[test]
    fn review_proc_stat_accepts_non_utf8_comm_and_checks_identity_fields() {
        for comm in [b"normal".as_slice(), b"bad\xff) embedded (name"] {
            let mut raw = b"7 (".to_vec();
            raw.extend_from_slice(comm);
            raw.extend_from_slice(b") S 42 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 123\n");
            let stat = parse_proc_stat(&raw).expect("comm is arbitrary kernel bytes");
            assert_eq!((stat.state, stat.parent_pid, stat.start_ticks), ('S', 42, 123));
        }
        for raw in [b"7 invalid".as_slice(), b"7 (name) S invalid", b"7 (name) S 42"] {
            assert!(parse_proc_stat(raw).is_err());
        }
    }
}
pub fn capture_process(pid: u32, node_ref: &str) -> io::Result<ProcessIdentity> {
    let boot = boot_id()?;
    let stat = proc_stat(pid)?;
    Ok(ProcessIdentity {
        node_ref: node_ref.into(),
        boot_id: boot,
        pid,
        start_ticks: stat.start_ticks,
    })
}
pub fn observe_process(expected: &ProcessIdentity) -> ProcessObservation {
    match boot_id() {
        Ok(boot) if boot != expected.boot_id => return ProcessObservation::Gone,
        Err(_) => return ProcessObservation::Unknown,
        _ => (),
    }
    match proc_stat(expected.pid) {
        Ok(stat)
            if stat.start_ticks != expected.start_ticks
                || matches!(stat.state, 'Z' | 'X' | 'x') =>
        {
            ProcessObservation::Gone
        }
        Ok(_) => ProcessObservation::Alive,
        Err(e) if e.kind() == io::ErrorKind::NotFound => ProcessObservation::Gone,
        Err(_) => ProcessObservation::Unknown,
    }
}
pub(crate) fn initialize_supervision(_scope: Option<&super::ProcessTreeScope>) -> io::Result<()> {
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn direct_children(pid: u32) -> io::Result<Vec<u32>> {
    let raw = match fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")) {
        Ok(raw) => raw,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return children_from_proc_scan(pid);
        }
        Err(error) => return Err(error),
    };
    raw.split_whitespace()
        .map(|v| v.parse::<u32>().map_err(io::Error::other))
        .collect()
}

/// Some Linux execution environments expose proc stat but omit task/children.
/// Enumeration is only used to find candidates: pidfds still pin every signal,
/// and subreaper ECHILD remains the decisive proof that the tree has stopped.
pub(super) fn children_from_proc_scan(pid: u32) -> io::Result<Vec<u32>> {
    let parent = proc_stat(pid)?;
    let mut children = Vec::new();
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(child) = entry
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        match proc_stat(child) {
            Ok(stat) if stat.parent_pid == pid => children.push(child),
            Ok(_) => (),
            // Unknown candidate processes are not proof of our tree's state.
            // Permission-denied candidates may belong to another UID under hidepid.
            // The owned subreaper's ECHILD remains the final tree-empty proof.
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => (),
            Err(error) => return Err(error),
        }
    }
    let current = proc_stat(pid)?;
    if current.start_ticks != parent.start_ticks || matches!(current.state, 'Z' | 'X' | 'x') {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "enumerated process identity disappeared",
        ));
    }
    children.sort_unstable();
    Ok(children)
}
pub(crate) fn descendants(worker_pid: u32, node_ref: &str) -> io::Result<Vec<ProcessIdentity>> {
    let mut pending = vec![capture_process(worker_pid, node_ref)?];
    let mut seen = BTreeSet::from([worker_pid]);
    let mut result = Vec::new();
    while let Some(parent) = pending.pop() {
        // A queued PID may have exited and been reused since it was captured.
        // Never traverse a new process that happens to have the same number.
        match capture_process(parent.pid, node_ref) {
            Ok(actual) if actual == parent => (),
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound && parent.pid != worker_pid => {
                continue;
            }
            Err(error) => return Err(error),
        }
        let children = match direct_children(parent.pid) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound && parent.pid != worker_pid => continue,
            Err(e) => return Err(e),
        };
        for pid in children {
            if seen.contains(&pid) {
                continue;
            }
            let child = match proc_stat(pid) {
                Ok(stat) => stat,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            let current_parent = match capture_process(parent.pid, node_ref) {
                Ok(identity) => identity,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if let Some(identity) = child_from_snapshot(&parent, &current_parent, pid, &child) {
                seen.insert(pid);
                result.push(identity.clone());
                pending.push(identity);
            }
        }
    }
    Ok(result)
}

/// PPID and child birth must come from the same kernel snapshot, bracketed by
/// exact parent-generation checks. Final signalling separately pins a pidfd.
fn child_from_snapshot(
    expected_parent: &ProcessIdentity,
    current_parent: &ProcessIdentity,
    child_pid: u32,
    child: &ProcStat,
) -> Option<ProcessIdentity> {
    if expected_parent != current_parent
        || child.parent_pid != expected_parent.pid
        || matches!(child.state, 'Z' | 'X' | 'x')
    {
        return None;
    }
    Some(ProcessIdentity {
        node_ref: expected_parent.node_ref.clone(),
        boot_id: expected_parent.boot_id.clone(),
        pid: child_pid,
        start_ticks: child.start_ticks,
    })
}
/// Linux pidfds close the PID-reuse race between identity validation and signal.
pub(super) fn signal_identity(expected: &ProcessIdentity, signal: i32) -> io::Result<()> {
    if observe_process(expected) == ProcessObservation::Gone {
        return Ok(());
    }
    let raw_fd = unsafe { libc::syscall(libc::SYS_pidfd_open, expected.pid as libc::pid_t, 0) };
    if raw_fd == -1 {
        let e = io::Error::last_os_error();
        return if e.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(e)
        };
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd as i32) };
    let actual = match capture_process(expected.pid, &expected.node_ref) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if actual != *expected {
        return Err(io::Error::other("process identity changed before signal"));
    }
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if rc == -1 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ESRCH) {
            return Err(e);
        }
    }
    Ok(())
}
/// Only descendants of this dedicated worker are ever signalled.
pub(crate) fn signal_tree(worker_pid: u32, node_ref: &str, signal: i32) -> io::Result<()> {
    let members = descendants(worker_pid, node_ref)?;
    for member in members.iter().rev() {
        signal_identity(member, signal)?;
    }
    Ok(())
}
/// Call only after the original Child handle recorded its own exit status.
pub(crate) struct ReapedChildren {
    pub failed: bool,
    pub none_remaining: bool,
}
pub(crate) fn reap_adopted(_scope: Option<&super::ProcessTreeScope>) -> io::Result<ReapedChildren> {
    let mut failed = false;
    loop {
        let mut status = 0;
        let result = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        if result > 0 {
            failed |= !libc::WIFEXITED(status) || libc::WEXITSTATUS(status) != 0;
        } else if result == 0 {
            return Ok(ReapedChildren {
                failed,
                none_remaining: false,
            });
        } else {
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::ECHILD) => {
                    return Ok(ReapedChildren {
                        failed,
                        none_remaining: true,
                    });
                }
                Some(libc::EINTR) => continue,
                _ => return Err(e),
            }
        }
    }
}

pub(crate) fn boot_changed(expected: &str) -> bool {
    boot_id().is_ok_and(|current| current != expected)
}
/// Accept only the private transient unit named for this execution, never the
/// control-plane service's shared cgroup.
pub(crate) fn capture_owned_scope(
    execution_ref: &str,
) -> io::Result<Option<super::ProcessTreeScope>> {
    use std::os::unix::fs::MetadataExt;
    let unit = format!("herder-process-{execution_ref}.service");
    let contents = fs::read_to_string("/proc/self/cgroup")?;
    let Some(relative) = contents.lines().find_map(|v| v.strip_prefix("0::")) else {
        return Ok(None);
    };
    let relative = std::path::Path::new(relative);
    if relative.file_name().and_then(|v| v.to_str()) != Some(unit.as_str()) {
        return Ok(None);
    }
    if !relative.is_absolute()
        || relative
            .components()
            .any(|v| matches!(v, std::path::Component::ParentDir))
    {
        return Err(io::Error::other("invalid kernel cgroup path"));
    }
    let path = std::path::Path::new("/sys/fs/cgroup")
        .join(relative.strip_prefix("/").map_err(io::Error::other)?);
    let m = fs::metadata(&path)?;
    if !m.is_dir() {
        return Err(io::Error::other("execution cgroup is not a directory"));
    }
    Ok(Some(super::ProcessTreeScope::LinuxCgroup(
        super::LinuxCgroupScope {
            cgroup_path: path,
            device: m.dev(),
            inode: m.ino(),
            boot_id: boot_id()?,
        },
    )))
}
pub(crate) fn scope_proven_empty(scope: &super::ProcessTreeScope) -> bool {
    use std::os::unix::fs::MetadataExt;
    let super::ProcessTreeScope::LinuxCgroup(scope) = scope else {
        return false;
    };
    if boot_changed(&scope.boot_id) {
        return true;
    }
    if !scope.cgroup_path.starts_with("/sys/fs/cgroup")
        || !fs::metadata("/sys/fs/cgroup").is_ok_and(|m| m.dev() == scope.device)
        || !std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").is_file()
    {
        return false;
    }
    match fs::metadata(&scope.cgroup_path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Ok(m) if m.dev() == scope.device && m.ino() == scope.inode => {
            fs::read_to_string(scope.cgroup_path.join("cgroup.events")).is_ok_and(|s| {
                s.lines()
                    .any(|line| line.split_whitespace().collect::<Vec<_>>() == ["populated", "0"])
            })
        }
        _ => false,
    }
}

pub(crate) fn completion_evidence() -> &'static str {
    "herder_worker_waitpid_subreaper"
}
pub(crate) fn empty_scope_evidence() -> &'static str {
    "owned_cgroup_empty"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_reuse_snapshot_rejects_replaced_parent_and_foreign_child() {
        let parent = ProcessIdentity {
            node_ref: "node".into(),
            boot_id: "boot".into(),
            pid: 40,
            start_ticks: 100,
        };
        let child = ProcStat {
            parent_pid: 40,
            start_ticks: 200,
            state: 'S',
        };
        let mut reused = parent.clone();
        reused.start_ticks += 1;
        assert!(child_from_snapshot(&parent, &reused, 41, &child).is_none());
        let foreign = ProcStat {
            parent_pid: 99,
            ..child
        };
        assert!(child_from_snapshot(&parent, &parent, 41, &foreign).is_none());
        let accepted = child_from_snapshot(&parent, &parent, 41, &child).unwrap();
        assert_eq!((accepted.pid, accepted.start_ticks), (41, 200));
    }

    #[test]
    fn vanished_process_error_becomes_not_found_and_others_pass_through() {
        let gone = vanished_as_not_found(io::Error::from_raw_os_error(3));
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        let denied = vanished_as_not_found(io::Error::from_raw_os_error(13));
        assert_eq!(denied.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn proc_scan_fallback_finds_only_direct_children_and_refuses_a_gone_parent() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let child_pid = child.id();
        let observed = children_from_proc_scan(std::process::id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(observed.unwrap().contains(&child_pid));
        assert_eq!(
            children_from_proc_scan(child_pid).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
