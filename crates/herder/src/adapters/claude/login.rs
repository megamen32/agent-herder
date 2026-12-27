//! Keeps the claude.ai logins of the configured accounts alive.
//!
//! An access token lives for hours and only the Claude CLI may renew it: the
//! refresh token rotates, so a second client would log the CLI out. An account
//! nobody runs the CLI on therefore expires, and its sessions stop being read.
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::{process::Command, sync::Mutex, time::Instant};

/// Renew a little early, so a read that starts now does not expire midway.
const MARGIN_MS: i64 = 60_000;
/// The CLI renews first and then goes on; reads wait only for the renewal.
const WAIT: Duration = Duration::from_secs(8);
const CLI_LIMIT: Duration = Duration::from_secs(60);
/// A login that cannot be renewed must not slow down every later read.
const PAUSE: Duration = Duration::from_secs(600);

/// The last attempt of each account. Every account has its own lock, so one
/// stalled renewal does not hold up another.
type Attempt = Arc<Mutex<Option<Instant>>>;
static ATTEMPTS: LazyLock<std::sync::Mutex<HashMap<PathBuf, Attempt>>> = LazyLock::new(Default::default);

/// A login without a known expiry is left alone.
fn expired(credentials: &Value, now_ms: i64) -> bool {
    credentials["claudeAiOauth"]["expiresAt"].as_i64().is_some_and(|at| at <= now_ms + MARGIN_MS)
}

fn may_try(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|last| now.duration_since(last) >= PAUSE)
}

async fn stale(dir: &Path) -> bool {
    let Ok(bytes) = tokio::fs::read(dir.join(".credentials.json")).await else { return false };
    serde_json::from_slice(&bytes)
        .is_ok_and(|value| expired(&value, chrono::Utc::now().timestamp_millis()))
}

/// Lets the CLI renew an expired login. Failure is not reported here: the read
/// that follows answers for the account.
pub(crate) async fn renew(cli: &Path, dir: &Path) {
    if !stale(dir).await {
        return;
    }
    let account = {
        let mut accounts = ATTEMPTS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        accounts.entry(dir.to_owned()).or_default().clone()
    };
    let mut attempt = account.lock().await;
    let now = Instant::now();
    // A parallel read may have renewed it while this one waited for the lock.
    if !stale(dir).await || !may_try(*attempt, now) {
        return;
    }
    *attempt = Some(now);
    // `mcp list` contacts claude.ai without a model turn, so it costs no quota.
    let mut command = Command::new(cli);
    crate::child_env::strip_owner_credentials(command.as_std_mut());
    let child = command
        .args(["mcp", "list"])
        .current_dir(std::env::temp_dir())
        .env("CLAUDE_CONFIG_DIR", dir)
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("ANTHROPIC_API_KEY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let Ok(mut child) = child else { return };
    let run = tokio::spawn(async move { tokio::time::timeout(CLI_LIMIT, child.wait()).await.is_ok() });
    while !run.is_finished() && now.elapsed() < WAIT && stale(dir).await {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_a_known_past_or_near_expiry_is_renewed() {
        let at = |ms: i64| json!({"claudeAiOauth":{"expiresAt":ms}});
        assert!(expired(&at(1_000_000), 2_000_000));
        assert!(expired(&at(2_030_000), 2_000_000));
        assert!(!expired(&at(3_000_000), 2_000_000));
        assert!(!expired(&json!({"claudeAiOauth":{}}), 2_000_000));
    }

    #[tokio::test]
    async fn a_failed_renewal_is_not_repeated_at_once() {
        let now = Instant::now();
        assert!(may_try(None, now));
        assert!(!may_try(Some(now), now + PAUSE / 2));
        assert!(may_try(Some(now), now + PAUSE));
    }

    /// The live failure: an account nobody ran the CLI on for a day.
    #[tokio::test]
    async fn the_cli_renews_an_expired_login_once() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("account");
        std::fs::create_dir(&dir).unwrap();
        let credentials = dir.join(".credentials.json");
        std::fs::write(&credentials, r#"{"claudeAiOauth":{"accessToken":"old","expiresAt":1}}"#).unwrap();
        let cli = root.path().join("claude");
        std::fs::write(
            &cli,
            "#!/bin/sh\necho \"$*\" >> \"$CLAUDE_CONFIG_DIR/calls\"\n\
             echo '{\"claudeAiOauth\":{\"accessToken\":\"new\",\"expiresAt\":99999999999999}}' > \"$CLAUDE_CONFIG_DIR/.credentials.json\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        tokio::join!(renew(&cli, &dir), renew(&cli, &dir));
        let now: Value = serde_json::from_slice(&std::fs::read(&credentials).unwrap()).unwrap();
        assert_eq!(now["claudeAiOauth"]["accessToken"], "new");
        assert_eq!(std::fs::read_to_string(dir.join("calls")).unwrap(), "mcp list\n");
    }

    /// Two accounts expired at once and the CLI renews neither: reads wait
    /// for one run of it, not for two in a row and not longer than it runs.
    #[tokio::test]
    async fn accounts_do_not_wait_for_each_other() {
        let root = tempfile::tempdir().unwrap();
        let cli = root.path().join("claude");
        std::fs::write(&cli, "#!/bin/sh\nexec sleep 2\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let dirs = ["one", "two"].map(|name| root.path().join(name));
        for dir in &dirs {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join(".credentials.json"), r#"{"claudeAiOauth":{"expiresAt":1}}"#).unwrap();
        }
        let began = Instant::now();
        tokio::join!(renew(&cli, &dirs[0]), renew(&cli, &dirs[1]));
        assert!(began.elapsed() < Duration::from_millis(3500), "{:?}", began.elapsed());
    }
}
