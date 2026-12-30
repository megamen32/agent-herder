//! Runs Claude Code's own `claude auth login` for one profile folder and
//! passes the code the person pasted to it. Nothing here writes a log: the
//! output, the code and the credentials stay in memory and in the CLI.
use super::decide::{Outcome, Phase, Seen, Standing, clean_code, next_phase, standing};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    sync::Notify,
    task::JoinHandle,
    time::Instant,
};

/// Output beyond this is dropped: the link and the answer come first.
const OUTPUT_LIMIT: usize = 64 * 1024;
const TICK: Duration = Duration::from_millis(150);

#[derive(Clone, Debug)]
pub struct Settings {
    pub cli: PathBuf,
    /// The whole attempt ends by itself after this.
    pub total: Duration,
    /// How long the CLI may take to answer a code.
    pub after_code: Duration,
}

impl Settings {
    pub fn from_env() -> Self {
        Self {
            cli: crate::adapters::limit_resets::logins::claude_cli(),
            total: Duration::from_secs(10 * 60),
            after_code: Duration::from_secs(90),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    /// This profile already has a sign-in going.
    Busy,
    /// The CLI could not be started.
    Spawn,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CodeError {
    NotWaiting,
    BadCode,
}

struct Inner {
    phase: Phase,
    output: String,
    /// Where the output stood when the code was sent.
    code_at: Option<(usize, Instant)>,
    exited: Option<bool>,
}

struct Attempt {
    inner: Mutex<Inner>,
    stdin: tokio::sync::Mutex<Option<ChildStdin>>,
    stop: Notify,
    driver: Mutex<Option<JoinHandle<()>>>,
}

impl Attempt {
    fn phase(&self) -> Phase {
        self.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).phase.clone()
    }
}

/// One sign-in per profile folder at a time. Dropping it kills every CLI it
/// started; the CLI also dies with the herder process (Linux).
pub struct Signins {
    settings: Settings,
    attempts: Mutex<HashMap<PathBuf, Arc<Attempt>>>,
}

impl Drop for Signins {
    fn drop(&mut self) {
        let attempts = self.attempts.get_mut().unwrap_or_else(|poisoned| poisoned.into_inner());
        for attempt in attempts.values() {
            if let Some(driver) = attempt.driver.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take() {
                driver.abort();
            }
        }
    }
}

/// A fingerprint of the credentials file, so that "a new sign-in landed" can
/// be told without keeping the file. Never shown anywhere.
fn fingerprint(dir: &Path) -> Option<Vec<u8>> {
    std::fs::read(dir.join(".credentials.json")).ok().map(|bytes| Sha256::digest(bytes).to_vec())
}

/// The profile's credentials file; kept in memory only for the decision.
pub fn read_credentials(dir: &Path) -> Option<serde_json::Value> {
    std::fs::read(dir.join(".credentials.json")).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

/// The profile's state, read from its credentials file.
pub fn read_standing(dir: &Path, now_ms: i64) -> Standing {
    standing(read_credentials(dir).as_ref(), now_ms)
}

fn command(cli: &Path, dir: &Path) -> Command {
    let mut command = Command::new(cli);
    crate::child_env::strip_owner_credentials(command.as_std_mut());
    command
        .args(["auth", "login", "--claudeai"])
        .current_dir(std::env::temp_dir())
        .env("CLAUDE_CONFIG_DIR", dir)
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("ANTHROPIC_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(target_os = "linux")]
    // SAFETY: prctl is async-signal-safe and touches only the child.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command
}

impl Signins {
    pub fn new(settings: Settings) -> Arc<Self> {
        Arc::new(Self { settings, attempts: Mutex::default() })
    }

    fn get(&self, dir: &Path) -> Option<Arc<Attempt>> {
        self.attempts.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(dir).cloned()
    }

    /// The phase of the latest attempt of this profile, if any.
    pub fn phase(&self, dir: &Path) -> Option<Phase> {
        self.get(dir).map(|attempt| attempt.phase())
    }

    pub fn start(&self, dir: &Path) -> Result<(), StartError> {
        let mut attempts = self.attempts.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if attempts.get(dir).is_some_and(|attempt| !matches!(attempt.phase(), Phase::Done { .. })) {
            return Err(StartError::Busy);
        }
        let mut child = command(&self.settings.cli, dir).spawn().map_err(|_| StartError::Spawn)?;
        let stdin = child.stdin.take();
        let attempt = Arc::new(Attempt {
            inner: Mutex::new(Inner { phase: Phase::Starting, output: String::new(), code_at: None, exited: None }),
            stdin: tokio::sync::Mutex::new(stdin),
            stop: Notify::new(),
            driver: Mutex::new(None),
        });
        let driver = tokio::spawn(drive(child, attempt.clone(), self.settings.clone(), dir.to_owned()));
        *attempt.driver.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(driver);
        attempts.insert(dir.to_owned(), attempt);
        Ok(())
    }

    /// Types the code into the waiting CLI, followed by Enter.
    pub async fn send_code(&self, dir: &Path, code: &str) -> Result<(), CodeError> {
        let code = clean_code(code).ok_or(CodeError::BadCode)?;
        let attempt = self.get(dir).ok_or(CodeError::NotWaiting)?;
        let mut stdin = attempt.stdin.lock().await;
        {
            let mut inner = attempt.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !matches!(inner.phase, Phase::WaitingForCode { .. }) || inner.code_at.is_some() {
                return Err(CodeError::NotWaiting);
            }
            inner.code_at = Some((inner.output.len(), Instant::now()));
            inner.phase = Phase::Checking;
        }
        let line = format!("{code}\n");
        let written = match stdin.as_mut() {
            Some(pipe) => pipe.write_all(line.as_bytes()).await.and(pipe.flush().await).is_ok(),
            None => false,
        };
        if !written {
            attempt.stop.notify_one();
        }
        Ok(())
    }

    pub fn cancel(&self, dir: &Path) {
        if let Some(attempt) = self.get(dir) {
            let mut inner = attempt.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !matches!(inner.phase, Phase::Done { .. }) {
                inner.phase = Phase::Done { outcome: Outcome::Cancelled };
            }
            drop(inner);
            attempt.stop.notify_one();
        }
    }
}

fn push(inner: &mut Inner, bytes: &[u8]) {
    if inner.output.len() < OUTPUT_LIMIT {
        inner.output.push_str(&String::from_utf8_lossy(bytes));
    }
}

/// Owns the CLI process until the attempt is done, then kills it.
async fn drive(mut child: Child, attempt: Arc<Attempt>, settings: Settings, dir: PathBuf) {
    let before = fingerprint(&dir);
    let started = Instant::now();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let (mut out_buf, mut err_buf) = ([0u8; 4096], [0u8; 4096]);
    loop {
        tokio::select! {
            read = async { stdout.as_mut().unwrap().read(&mut out_buf).await }, if stdout.is_some() => match read {
                Ok(n) if n > 0 => push(&mut attempt.inner.lock().unwrap_or_else(|p| p.into_inner()), &out_buf[..n]),
                _ => stdout = None,
            },
            read = async { stderr.as_mut().unwrap().read(&mut err_buf).await }, if stderr.is_some() => match read {
                Ok(n) if n > 0 => push(&mut attempt.inner.lock().unwrap_or_else(|p| p.into_inner()), &err_buf[..n]),
                _ => stderr = None,
            },
            status = child.wait(), if attempt.inner.lock().unwrap_or_else(|p| p.into_inner()).exited.is_none() => {
                let success = status.is_ok_and(|status| status.success());
                attempt.inner.lock().unwrap_or_else(|p| p.into_inner()).exited = Some(success);
            },
            _ = attempt.stop.notified() => {},
            _ = tokio::time::sleep(TICK) => {},
        }
        let mut inner = attempt.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if matches!(inner.phase, Phase::Done { .. }) {
            break;
        }
        let code_at = inner.code_at;
        // Output still in the pipes is read before an ended process is judged.
        let draining = inner.exited.is_some() && (stdout.is_some() || stderr.is_some());
        if draining && started.elapsed() < settings.total {
            continue;
        }
        let signed_in = code_at.is_some()
            && fingerprint(&dir) != before
            && matches!(read_standing(&dir, chrono::Utc::now().timestamp_millis()), Standing::SignedIn { .. });
        let out_of_time = started.elapsed() >= settings.total
            || code_at.is_some_and(|(_, at)| at.elapsed() >= settings.after_code);
        let seen = Seen {
            output: &inner.output,
            after_code: code_at.map(|(offset, _)| &inner.output[offset..]),
            exited: inner.exited,
            signed_in,
            out_of_time,
        };
        let next = next_phase(&inner.phase, seen);
        let done = matches!(next, Phase::Done { .. });
        inner.phase = next;
        if done {
            break;
        }
    }
    // Forget what the CLI printed; only the phase is kept for the page.
    attempt.inner.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).output = String::new();
    *attempt.stdin.lock().await = None;
    let _ = child.start_kill();
    let _ = child.wait().await;
}
