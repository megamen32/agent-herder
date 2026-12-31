//! Codex owns credential loading, refresh, and environment discovery for each profile.
use serde::Deserialize;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::fd::FromRawFd,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::{Duration, Instant},
};

pub(super) const DEFAULT: &str = "default";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Account {
    pub name: String,
    pub codex_home: PathBuf,
}

pub(super) fn default_home() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(".codex"))
}

pub(super) fn accounts() -> Option<Vec<Account>> {
    let codex_home = default_home()?;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| codex_home.with_file_name(".config"))
        .join("agent-herder/codex-cloud-accounts.json");
    let extra: Vec<Account> = match fs::read(config) {
        Ok(raw) => serde_json::from_slice(&raw).ok()?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(_) => return None,
    };
    let mut names = std::collections::HashSet::from([DEFAULT]);
    let mut homes = std::collections::HashSet::from([codex_home.as_path()]);
    if !extra.iter().all(|account| {
        !account.name.is_empty()
            && account
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            && account.codex_home.is_absolute()
            && names.insert(&account.name)
            && homes.insert(&account.codex_home)
    }) {
        return None;
    }
    let mut accounts = vec![Account {
        name: DEFAULT.into(),
        codex_home,
    }];
    accounts.extend(extra);
    Some(accounts)
}

fn command(home: &Path, cwd: &Path) -> tokio::process::Command {
    let executable = std::env::var_os("HERDER_CODEX_CLOUD_CLI")
        .or_else(|| {
            std::env::var_os("HOME").map(|home| {
                PathBuf::from(home)
                    .join(".local/bin/codex")
                    .into_os_string()
            })
        })
        .unwrap_or_else(|| "codex".into());
    let mut cmd = tokio::process::Command::new(executable);
    cmd.arg("cloud")
        .env("CODEX_HOME", home)
        .env("NO_COLOR", "1")
        .env_remove("FORCE_COLOR")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_API_KEY")
        .env_remove("CODEX_ACCESS_TOKEN")
        .current_dir(cwd)
        .kill_on_drop(true);
    cmd
}

fn git_origin(cmd: &mut tokio::process::Command, repo: Option<&str>) {
    cmd.env("GIT_CONFIG_COUNT", if repo.is_some() { "1" } else { "0" })
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    if let Some(repo) = repo {
        cmd.env("GIT_CONFIG_KEY_0", "remote.origin.url")
            .env("GIT_CONFIG_VALUE_0", format!("https://github.com/{repo}"));
    }
}

pub(super) async fn cli(home: &Path, repo: Option<&str>, args: &[&str]) -> Option<Output> {
    let cwd = tempfile::tempdir().ok()?;
    let mut cmd = command(home, cwd.path());
    git_origin(&mut cmd, repo);
    tokio::time::timeout(
        Duration::from_secs(30),
        cmd.args(args).stdin(Stdio::null()).output(),
    )
    .await
    .ok()?
    .ok()
}

#[derive(Default)]
pub(super) struct Inventory {
    pub account_id_prefix: Option<String>,
    pub count: Option<usize>,
    pub repo_count: Option<usize>,
    pub repo_id: Option<String>,
}

fn inventory(trace: &str, log: &str, repo: Option<&str>) -> Inventory {
    let account_id_prefix = log
        .lines()
        .find_map(|line| line.split_once("auth: mode=ChatGPT account_id="))
        .and_then(|(_, id)| id.get(..8))
        .filter(|id| id.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned);
    let count = trace.lines().find_map(|line| {
        let (_, value) = line.split_once("env_tui: global list -> ")?;
        value.strip_suffix(" envs")?.parse().ok()
    });
    let repo_count: Option<usize> = repo.and_then(|repo| {
        log.lines().find_map(|line| {
            let (_, value) = line.split_once("env: by-repo returned ")?;
            let (count, target) = value.split_once(" env(s) for ")?;
            (target == repo).then(|| count.parse().ok()).flatten()
        })
    });
    let repo_id = repo_count.filter(|count| *count > 0).and_then(|_| {
        log.lines().find_map(|line| {
            let (_, remaining) = line.split_once("env.select: autodetected id=")?;
            let (id, _) = remaining.split_once(" label=")?;
            (!id.is_empty()).then(|| id.to_owned())
        })
    });
    Inventory {
        account_id_prefix,
        count,
        repo_count,
        repo_id,
    }
}

// The 0.170 CLI lists environments only in the Cloud browser. Give it a
// private terminal and work directory, then consume its discovery diagnostics.
fn terminal() -> io::Result<(File, File)> {
    let (mut master, mut slave) = (-1, -1);
    let size = libc::winsize {
        ws_row: 32,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // openpty initializes both descriptors on success.
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &size as *const libc::winsize as *mut libc::winsize,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    let (master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    use std::os::fd::AsRawFd;
    for file in [&master, &slave] {
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if unsafe { libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((master, slave))
}

pub(super) async fn discover(home: &Path, repo: Option<&str>) -> Inventory {
    discover_inner(home, repo).await.unwrap_or_default()
}

async fn discover_inner(home: &Path, repo: Option<&str>) -> Option<Inventory> {
    let cwd = tempfile::tempdir().ok()?;
    let trace = cwd.path().join("discovery.log");
    let log = cwd.path().join("error.log");
    let (mut master, slave) = terminal().ok()?;
    let mut cmd = command(home, cwd.path());
    git_origin(&mut cmd, repo);
    cmd.env("TERM", "xterm")
        .env("RUST_LOG", "codex_cloud_tasks::env_detect=info")
        .stdin(slave.try_clone().ok()?)
        .stdout(slave)
        .stderr(File::create(&trace).ok()?);
    // crossterm requires a controlling terminal for its cursor query.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().ok()?;
    drop(cmd);

    let deadline = Instant::now() + Duration::from_secs(8);
    let mut screen = Vec::new();
    let result = loop {
        let mut buf = [0; 8192];
        if let Ok(count) = master.read(&mut buf) {
            screen.extend_from_slice(&buf[..count]);
            if screen.windows(4).any(|bytes| bytes == b"\x1b[6n") {
                let _ = master.write_all(b"\x1b[1;1R");
            }
            let keep = screen.len().saturating_sub(3);
            screen.drain(..keep);
        }
        let result = inventory(
            &fs::read_to_string(&trace).unwrap_or_default(),
            &fs::read_to_string(&log).unwrap_or_default(),
            repo,
        );
        let complete = match repo {
            Some(_) => result.repo_count == Some(0) || result.repo_id.is_some(),
            None => result.count.is_some(),
        };
        if complete || Instant::now() >= deadline || child.try_wait().ok().flatten().is_some() {
            break result;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    };
    let _ = child.kill().await;
    Some(result)
}

pub(super) enum Match {
    Found(String),
    Missing,
    Unknown,
}

pub(super) async fn lookup(account: &Account, repo: Option<&str>, target: &str) -> Match {
    if let Some(repo) = repo {
        let result = discover(&account.codex_home, Some(repo)).await;
        return match (result.repo_id, result.repo_count) {
            (Some(id), _) => Match::Found(id),
            (_, Some(0)) => Match::Missing,
            _ => Match::Unknown,
        };
    }
    let filter = format!("--env={target}");
    let Some(output) = cli(
        &account.codex_home,
        None,
        &["list", "--json", "--limit=1", &filter],
    )
    .await
    else {
        return Match::Unknown;
    };
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        Match::Found(target.to_owned())
    } else if stderr.contains("no cloud environments are available")
        || stderr.contains(&format!("environment '{target}' not found"))
    {
        Match::Missing
    } else {
        Match::Unknown
    }
}
