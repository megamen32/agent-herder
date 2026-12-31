//! Claude Web completion routing uses Claude Code 2.1.333 or newer with an
//! isolated claude.ai CLI profile. Older builds without `--cloud` cannot send.
mod busy_spawn;
use super::completion::{OutboxItem, ParentSink, ParentSinkError};
use crate::{
    domain::address::SessionRef,
    mcp::catalog::DeliveryPeer,
    store::{Writer, intents::SettingAdmission},
};
use serde_json::Value;
use std::{
    collections::HashMap,
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const CLOUD_SESSION_NOT_FOUND: &str = "cloud_session_not_found";
const CLOUD_SESSION_ARCHIVED: &str = "cloud_session_archived";
const CLOUD_SESSION_LOCKED: &str = "cloud_session_needs_trusted_device";
const CLOUD_PROFILE_UNAUTHENTICATED: &str = "cloud_profile_unauthenticated";
pub const CLOUD_MESSAGE_NOT_ACCEPTED: &str = "cloud_message_not_accepted";
static SESSION_PROFILE_CACHE: OnceLock<Mutex<HashMap<(String, String), PathBuf>>> = OnceLock::new();

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn config_dirs_from_env(value: Option<&OsStr>, fallback: &Path) -> Vec<PathBuf> {
    let configured = value
        .map(|raw| {
            raw.to_string_lossy()
                .split(':')
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from)
                .collect::<Vec<_>>()
        })
        .filter(|dirs| !dirs.is_empty());
    configured.unwrap_or_else(|| vec![fallback.to_path_buf()])
}

/// claude.ai answered that it did not take the message, so nothing arrived and
/// the same session will not take a repeat either.
pub fn session_refused(code: &str) -> bool {
    matches!(code, CLOUD_SESSION_NOT_FOUND | CLOUD_SESSION_ARCHIVED | CLOUD_SESSION_LOCKED)
}

/// The refusal in the words the CLI prints; any other text leaves it unknown
/// whether the message arrived.
fn cli_refusal(stderr: &str) -> Option<&'static str> {
    [
        (
            "Claude can't run in this project on the current plan. (HTTP 400)",
            CLOUD_MESSAGE_NOT_ACCEPTED,
        ),
        (
            "OAuth access token has been revoked. (HTTP 401)",
            CLOUD_PROFILE_UNAUTHENTICATED,
        ),
        ("is archived and cannot accept new messages", CLOUD_SESSION_ARCHIVED),
        ("elevated session requires a trusted device", CLOUD_SESSION_LOCKED),
    ]
    .into_iter()
    .find_map(|(words, code)| stderr.contains(words).then_some(code))
}

#[derive(Debug, PartialEq, Eq)]
enum CliReceipt {
    Ok,
    SessionNotFound,
    ProfileUnauthenticated,
    Other,
}

fn classify_cli_receipt(session: &str, output: &[u8]) -> CliReceipt {
    let receipt: Value = match serde_json::from_slice(output) {
        Ok(value) => value,
        Err(_) => {
            return if String::from_utf8_lossy(output)
                .contains("Cloud sessions need a claude.ai sign-in")
            {
                CliReceipt::ProfileUnauthenticated
            } else {
                CliReceipt::Other
            };
        }
    };
    if receipt["session_id"]
        .as_str()
        .is_some_and(|id| id != session)
    {
        return CliReceipt::Other;
    }
    if receipt["ok"] == true && receipt["session_id"] == session {
        return CliReceipt::Ok;
    }
    let error = receipt["error"].as_str().unwrap_or("");
    if receipt["ok"] == false && error.contains("Cloud sessions need a claude.ai sign-in") {
        CliReceipt::ProfileUnauthenticated
    } else if receipt["ok"] == false
        && receipt["session_id"] == session
        && (error == "Request not allowed" || error == format!("Session not found: {session}"))
    {
        CliReceipt::SessionNotFound
    } else {
        CliReceipt::Other
    }
}

pub fn parse_usage_reset(message: &str) -> Option<u64> {
    let lower = message.to_ascii_lowercase();
    if !["usage limit", "rate limit", "ratelimit", "quota"]
        .iter()
        .any(|marker| lower.contains(marker))
    {
        return None;
    }
    if let Some(seconds) = lower
        .split("retry-after:")
        .nth(1)
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok())
    {
        return Some(
            now_ms()
                .saturating_add(seconds.saturating_mul(1_000))
                .saturating_add(3_000),
        );
    }
    for marker in [
        "anthropic-ratelimit-requests-reset:",
        "anthropic-ratelimit-tokens-reset:",
    ] {
        if let Some(value) = lower
            .split(marker)
            .nth(1)
            .and_then(|value| value.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
        {
            return Some(
                if value < 10_000_000_000 {
                    value.saturating_mul(1_000)
                } else {
                    value
                }
                .saturating_add(3_000),
            );
        }
    }
    let after = lower.split("resets at").nth(1)?;
    let candidate = after.split(" UTC").next().unwrap_or(after).trim();
    chrono::DateTime::parse_from_rfc3339(candidate)
        .ok()
        .map(|value| value.timestamp_millis().max(0) as u64 + 3_000)
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CloudCompletion {
    pub sender: DeliveryPeer,
    pub turn_id: String,
    pub name: Option<String>,
}
pub fn owns_cloud_host(harness: &str, host: &str) -> bool {
    crate::adapters::ahap_dispatch::manifest::caps(harness).cloud_parent_host.as_deref() == Some(host)
}
pub fn is_claude_web(peer: &DeliveryPeer) -> bool {
    owns_cloud_host(&peer.harness, &peer.host_id) && valid_session(&peer.native_session_id)
}
pub fn cloud_wait_session(reference: &str) -> Option<&str> {
    reference
        .strip_prefix("claude-web:")
        .filter(|session| valid_session(session))
}

/// A channel, or a message in one: an address that outlives the session that
/// answers there. Its owner knows which session that is now.
pub fn cloud_channel(reference: &str) -> Option<&str> {
    let id = reference.strip_prefix("claude-web:")?;
    ["chan_", "cmsg_"]
        .iter()
        .find_map(|kind| id.strip_prefix(kind))
        .filter(|rest| !rest.is_empty() && rest.len() < 128)
        .filter(|rest| rest.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(|_| id)
}

pub fn valid_session(session: &str) -> bool {
    session
        .strip_prefix("session_")
        .or_else(|| session.strip_prefix("cse_"))
        .is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix.len() < 128
                && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

impl CloudCompletion {
    pub fn enroll(&self, writer: &mut Writer, child: &SessionRef, now: &str) -> Result<(), ()> {
        if !is_claude_web(&self.sender) || self.turn_id.is_empty() || self.turn_id.len() > 512 {
            return Err(());
        }
        let scope = serde_json::json!(["cloud-completion", child.0]).to_string();
        let value = serde_json::to_string(self).map_err(|_| ())?;
        match writer
            .put_setting_once(&scope, &self.turn_id, &value, now)
            .map_err(|_| ())?
        {
            SettingAdmission::Stored | SettingAdmission::Existing => Ok(()),
            SettingAdmission::Conflict => Err(()),
        }
    }
}

pub trait CloudSessionSender {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        input_id: &str,
    ) -> Result<Value, ParentSinkError>;
}

/// Sends a follow-up through the locally authenticated Claude Code client.
/// The CLI owns credentials and endpoint selection, so they never enter the
/// Herder process or its logs.
pub struct ClaudeCliCloudSessionSender {
    pub executable: String,
    pub config_dir: PathBuf,
}

impl CloudSessionSender for ClaudeCliCloudSessionSender {
    fn send_message(
        &self,
        session: &str,
        message: &str,
        _input_id: &str,
    ) -> Result<Value, ParentSinkError> {
        let profiles = self.profile_dirs();
        self.send_message_with_profiles(session, message, &profiles, Duration::from_secs(45))
    }
}

impl Default for ClaudeCliCloudSessionSender {
    fn default() -> Self {
        let home = std::env::home_dir().unwrap_or_default();
        Self {
            executable: std::env::var("HERDER_CLAUDE_WEB_CLI").unwrap_or_else(|_| {
                home.join(".local/bin/claude").to_string_lossy().into_owned()
            }),
            config_dir: std::env::var_os("HERDER_CLAUDE_WEB_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".claude-web")),
        }
    }
}

impl ClaudeCliCloudSessionSender {
    fn profile_dirs(&self) -> Vec<PathBuf> {
        config_dirs_from_env(
            std::env::var_os("HERDER_CLAUDE_WEB_CONFIG_DIRS").as_deref(),
            &self.config_dir,
        )
    }

    fn send_message_with_profiles(
        &self,
        session: &str,
        message: &str,
        profiles: &[PathBuf],
        timeout: Duration,
    ) -> Result<Value, ParentSinkError> {
        let cache_key = (self.executable.clone(), session.to_owned());
        let cached = SESSION_PROFILE_CACHE
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&cache_key)
            .cloned()
            .filter(|profile| profiles.iter().any(|candidate| candidate == profile));
        let mut ordered = Vec::with_capacity(profiles.len());
        if let Some(profile) = cached.as_ref() {
            ordered.push(profile.clone());
        }
        for profile in profiles {
            if !ordered.iter().any(|candidate| candidate == profile) {
                ordered.push(profile.clone());
            }
        }

        let mut missing = None;
        for profile in ordered {
            match self.send_with_timeout_in_config(session, message, profile.as_path(), timeout) {
                Ok(receipt) => {
                    if receipt["ok"] == true && receipt["session_id"] == session {
                        SESSION_PROFILE_CACHE
                            .get_or_init(|| Mutex::new(HashMap::new()))
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .insert(cache_key.clone(), profile);
                    }
                    return Ok(receipt);
                }
                Err(error)
                    if error.code == CLOUD_SESSION_NOT_FOUND
                        || error.code == CLOUD_PROFILE_UNAUTHENTICATED =>
                {
                    missing = Some(error)
                }
                Err(error) => return Err(error),
            }
        }
        Err(missing.unwrap_or_else(|| ParentSinkError::unknown("cloud_sender_unreachable")))
    }

    #[cfg(test)]
    fn send_with_timeout(
        &self,
        session: &str,
        message: &str,
        timeout: Duration,
    ) -> Result<Value, ParentSinkError> {
        self.send_with_timeout_in_config(session, message, &self.config_dir, timeout)
    }

    fn send_with_timeout_in_config(
        &self,
        session: &str,
        message: &str,
        config_dir: &Path,
        timeout: Duration,
    ) -> Result<Value, ParentSinkError> {
        let mut command = Command::new(&self.executable);
        crate::child_env::strip_owner_credentials(&mut command);
        command
            .args(["-p", "--cloud", session, "--output-format", "json", message])
            .current_dir(std::env::temp_dir())
            .env_remove("ANTHROPIC_BASE_URL")
            .env_remove("ANTHROPIC_AUTH_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .env("CLAUDE_CONFIG_DIR", config_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = busy_spawn::spawn_retrying_busy(&mut command)
            .map_err(|_| ParentSinkError::unknown("cloud_sender_unreachable"))?;
        let (send, receive) = std::sync::mpsc::channel();
        let mut stdout = child.stdout.take().expect("piped stdout");
        std::thread::spawn(move || {
            let mut output = Vec::new();
            let result = stdout.read_to_end(&mut output).map(|_| output);
            let _ = send.send(result);
        });
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match child.try_wait() {
                Ok(Some(status)) if !status.success() => {
                    if let Ok(Ok(output)) = receive.recv_timeout(remaining) {
                        match classify_cli_receipt(session, &output) {
                            CliReceipt::SessionNotFound => {
                                return Err(ParentSinkError::unknown(CLOUD_SESSION_NOT_FOUND));
                            }
                            CliReceipt::ProfileUnauthenticated => {
                                return Err(ParentSinkError::unknown(
                                    CLOUD_PROFILE_UNAUTHENTICATED,
                                ));
                            }
                            _ => {}
                        }
                    }
                    let message = child
                        .stderr
                        .take()
                        .and_then(|mut stderr| {
                            let mut value = String::new();
                            stderr.read_to_string(&mut value).ok().map(|_| value)
                        })
                        .unwrap_or_default();
                    return Err(ParentSinkError {
                        code: cli_refusal(&message).unwrap_or("cloud_send_failed"),
                        retry_at: parse_usage_reset(&message),
                        retry_after_ms: None,
                        message,
                    });
                }
                Ok(Some(_)) => match receive.recv_timeout(remaining) {
                    Ok(Ok(output)) => {
                        match classify_cli_receipt(session, &output) {
                            CliReceipt::SessionNotFound => {
                                return Err(ParentSinkError::unknown(CLOUD_SESSION_NOT_FOUND));
                            }
                            CliReceipt::ProfileUnauthenticated => {
                                return Err(ParentSinkError::unknown(
                                    CLOUD_PROFILE_UNAUTHENTICATED,
                                ));
                            }
                            _ => {}
                        }
                        return serde_json::from_slice(&output)
                            .map_err(|_| ParentSinkError::unknown("cloud_send_invalid_receipt"));
                    }
                    Ok(Err(_)) => return Err(ParentSinkError::unknown("cloud_send_failed")),
                    Err(_) => break,
                },
                Ok(None) if !remaining.is_zero() => {
                    std::thread::sleep(remaining.min(Duration::from_millis(20)))
                }
                _ => break,
            }
        }
        #[cfg(unix)]
        // Also close any inherited pipes held by CLI helpers.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
        Err(ParentSinkError::unknown("cloud_send_timeout"))
    }
}

pub struct ClaudeWebParent<'a, S> {
    pub session_id: &'a str,
    pub sender: &'a S,
}

impl<S: CloudSessionSender> ParentSink for ClaudeWebParent<'_, S> {
    fn send(&self, item: &OutboxItem) -> Result<Option<Value>, ParentSinkError> {
        let message = item.payload["message"]
            .as_str()
            .ok_or(ParentSinkError::unknown("invalid_callback"))?;
        let message = if message.starts_with("[herder callback]") {
            message.to_owned()
        } else {
            format!("[herder callback] {message}")
        };
        self.send_message(&message, &item.request_key).map(Some)
    }
}

impl<S: CloudSessionSender> ClaudeWebParent<'_, S> {
    pub fn send_message(&self, message: &str, request_key: &str) -> Result<Value, ParentSinkError> {
        if !valid_session(self.session_id) {
            return Err(ParentSinkError::unknown("invalid_cloud_session"));
        }
        let receipt = self
            .sender
            .send_message(self.session_id, message, request_key)?;
        if receipt["ok"] == true && receipt["session_id"] == self.session_id {
            Ok(receipt)
        } else {
            Err(ParentSinkError::unknown("cloud_send_unconfirmed"))
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod channel_tests {
    #[test]
    fn a_channel_address_is_not_a_session_address() {
        for (reference, channel) in [
            ("claude-web:chan_01A", Some("chan_01A")),
            ("claude-web:cmsg_01A", Some("cmsg_01A")),
            ("claude-web:session_01A", None),
            ("claude-web:chan_", None),
            ("claude-web:chan_a/b", None),
            ("chan_01A", None),
        ] {
            assert_eq!(super::cloud_channel(reference), channel, "{reference}");
        }
    }
}
