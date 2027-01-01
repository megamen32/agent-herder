#![cfg_attr(windows, windows_subsystem = "windows")]

mod git;
mod plan;

use git::{Destination, Repo};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    thread,
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Once,
    Watch,
    Central,
}

fn mode(args: &[OsString]) -> Option<Mode> {
    match args {
        [verb] if verb == "once" => Some(Mode::Once),
        [verb] if verb == "watch" => Some(Mode::Watch),
        [verb, flag] if verb == "watch" && flag == "--central" => Some(Mode::Central),
        _ => None,
    }
}

fn private_checkout(path: &Path) -> io::Result<()> {
    for directory in [path.to_path_buf(), path.join(".git")] {
        if !fs::symlink_metadata(&directory)?.file_type().is_dir() {
            return Err(io::Error::other(
                "memory needs a real directory and a dedicated Git checkout",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

fn tick(root: &Path, destination: Destination<'_>) -> io::Result<()> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(".git/herder-memory.lock"))?;
    lock.lock()?;
    Repo(root).reconcile(destination)
}

type Stamp = BTreeMap<PathBuf, (u64, Option<SystemTime>)>;

fn remember(entry: &fs::DirEntry, root: &Path, stamp: &mut Stamp) -> io::Result<()> {
    let path = entry.path();
    let Ok(relative) = path.strip_prefix(root) else {
        return Ok(());
    };
    let portable = relative
        .iter()
        .map(OsStr::to_str)
        .collect::<Option<Vec<_>>>();
    if portable
        .as_ref()
        .and_then(|parts| plan::kind(&parts.join("/")))
        .is_some()
        && entry.file_type()?.is_file()
    {
        let metadata = entry.metadata()?;
        stamp.insert(path, (metadata.len(), metadata.modified().ok()));
    }
    Ok(())
}

fn stamp(root: &Path) -> io::Result<Stamp> {
    let mut stamp = Stamp::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name() == ".git" {
            continue;
        }
        remember(&entry, root, &mut stamp)?;
        if entry.file_type()?.is_dir() {
            for file in fs::read_dir(entry.path())? {
                remember(&file?, root, &mut stamp)?;
            }
        }
    }
    Ok(stamp)
}

fn due(elapsed: Duration, changed: bool) -> bool {
    changed || elapsed >= Duration::from_secs(120)
}

fn report(root: &Path, result: &io::Result<()>) {
    let message = match result {
        Ok(()) => "Shared memory sync succeeded".to_owned(),
        Err(error) => format!("Shared memory sync: {error}"),
    };
    if result.is_err() {
        eprintln!("{message}");
    }
    // A windowless scheduled process still leaves an operator-readable receipt.
    if let Err(error) = fs::write(
        root.join(".git/herder-memory.status"),
        format!("{message}\n"),
    ) {
        eprintln!("Cannot record sync status: {error}");
    }
}

fn memory_root(home: Option<&Path>, configured: Option<OsString>) -> Option<PathBuf> {
    configured
        .map(PathBuf::from)
        .or_else(|| home.map(|path| path.join("memory")))
        .filter(|path| !path.as_os_str().is_empty())
}

fn serve(configured_root: &Path, home: Option<&Path>, mode: Mode) -> io::Result<()> {
    // Check the configured path before resolving it, so it cannot be a replica symlink.
    private_checkout(configured_root)?;
    let root = configured_root.canonicalize()?;
    let hub;

    let destination = if mode == Mode::Central {
        hub = home
            .ok_or_else(|| io::Error::other("home for the central hub is not configured"))?
            .join(".local/share/herder-memory.git");
        Destination::PrivateLocal(&hub)
    } else {
        Destination::Origin
    };
    if mode == Mode::Once {
        let result = tick(&root, destination);
        report(&root, &result);
        return result;
    }
    loop {
        // Take the stamp before sync so a write during the operation schedules
        // another pass, even if it wasn't in the committed snapshot.
        let observed = stamp(&root).ok();
        let start = Instant::now();
        report(&root, &tick(&root, destination));
        loop {
            thread::sleep(Duration::from_secs(2));
            if due(start.elapsed(), stamp(&root).ok() != observed) {
                break;
            }
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let result = mode(&args)
        .ok_or_else(|| io::Error::other("usage: herder-memory-sync once | watch [--central]"))
        .and_then(|mode| {
            let home = std::env::home_dir();
            let root = memory_root(home.as_deref(), std::env::var_os("AGENT_HERDER_MEMORY_DIR"))
                .ok_or_else(|| io::Error::other("shared memory path is not configured"))?;
            serve(&root, home.as_deref(), mode)
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_explicit_central_mode_uses_the_local_hub() {
        assert!(mode(&["watch".into(), "--central".into()]) == Some(Mode::Central));
        assert!(mode(&["watch".into()]) == Some(Mode::Watch));
        assert!(mode(&["once".into()]) == Some(Mode::Once));
        assert!(mode(&["watch".into(), "--url".into()]).is_none());
    }

    #[test]
    fn uses_the_same_memory_root_as_herder() {
        let home = Path::new("home");
        assert_eq!(memory_root(Some(home), None), Some(home.join("memory")));
        assert_eq!(
            memory_root(None, Some("replica".into())),
            Some(PathBuf::from("replica"))
        );
        assert!(memory_root(Some(home), Some(OsString::new())).is_none());
        assert!(memory_root(None, None).is_none());
    }

    #[test]
    fn writes_wake_sync_before_the_periodic_pull() {
        assert!(!due(Duration::from_secs(119), false));
        assert!(due(Duration::from_secs(120), false));
        assert!(due(Duration::ZERO, true));
    }
}
