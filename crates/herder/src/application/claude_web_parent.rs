//! Claude Web completion routing uses Claude Code 2.1.333 or newer with an
//! isolated claude.ai CLI profile. Older builds without `--cloud` cannot send.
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
const CLOUD_PROFILE_UNAUTHENTICATED: &str = "cloud_profile_unauthenticated";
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

pub fn is_claude_web(peer: &DeliveryPeer) -> bool {
    crate::adapters::ahap_dispatch::manifest::caps(&peer.harness).cloud_parent_host.as_deref() == Some(peer.host_id.as_str())
        && valid_session(&peer.native_session_id)
}

pub fn cloud_wait_session(reference: &str) -> Option<&str> {
    reference
        .strip_prefix("claude-web:")
        .filter(|session| valid_session(session))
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
        Self {
            executable: std::env::var("HERDER_CLAUDE_WEB_CLI")
                .unwrap_or_else(|_| "/home/roomhacker/.local/bin/claude".into()),
            config_dir: std::env::var_os("HERDER_CLAUDE_WEB_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| "/home/roomhacker/.claude-web".into()),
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
        let mut child = spawn_retrying_busy(&mut command)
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
                                return Err(ParentSinkError::unknown(CLOUD_PROFILE_UNAUTHENTICATED));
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
                        code: "cloud_send_failed",
                        retry_at: parse_usage_reset(&message),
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
                                return Err(ParentSinkError::unknown(CLOUD_PROFILE_UNAUTHENTICATED));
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

/// A fork in another thread can briefly hold a just-written executable open for
/// writing (ETXTBSY); that is transient, so retry a few times before giving up.
fn spawn_retrying_busy(command: &mut Command) -> std::io::Result<std::process::Child> {
    let mut attempt = 0;
    loop {
        match command.spawn() {
            Err(error) if busy_is_retryable(error.kind(), attempt) => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20 * attempt as u64));
            }
            result => return result,
        }
    }
}

fn busy_is_retryable(kind: std::io::ErrorKind, attempt: u32) -> bool {
    kind == std::io::ErrorKind::ExecutableFileBusy && attempt < 5
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::address::SessionRef;
    use serde_json::json;

    #[test]
    fn cli_receipt_classification_table() {
        for (output, expected) in [
            (r#"{"ok":true,"session_id":"session_test"}"#, CliReceipt::Ok),
            (
                r#"{"ok":false,"session_id":"session_test","error":"Request not allowed"}"#,
                CliReceipt::SessionNotFound,
            ),
            (
                r#"{"ok":false,"session_id":"session_test","error":"Session not found: session_test"}"#,
                CliReceipt::SessionNotFound,
            ),
            (
                r#"{"ok":false,"session_id":"session_test","error":"Cloud sessions need a claude.ai sign-in to continue"}"#,
                CliReceipt::ProfileUnauthenticated,
            ),
            (
                "Cloud sessions need a claude.ai sign-in to continue",
                CliReceipt::ProfileUnauthenticated,
            ),
            ("garbage", CliReceipt::Other),
            (
                r#"{"ok":false,"session_id":"session_other","error":"Request not allowed"}"#,
                CliReceipt::Other,
            ),
            (
                r#"{"ok":false,"session_id":"session_other","error":"Session not found: session_other"}"#,
                CliReceipt::Other,
            ),
        ] {
            assert_eq!(
                classify_cli_receipt("session_test", output.as_bytes()),
                expected,
                "{output}"
            );
        }
    }

    #[test]
    fn usage_limit_reset_is_scheduled_once_and_unknown_limit_is_not() {
        let reset = parse_usage_reset("429 usage limit; Retry-After: 120").unwrap();
        assert!(reset > now_ms() + 119_000);
        assert!(parse_usage_reset("session unavailable").is_none());
    }

    struct FakeSender;
    impl CloudSessionSender for FakeSender {
        fn send_message(
            &self,
            id: &str,
            message: &str,
            key: &str,
        ) -> Result<Value, ParentSinkError> {
            assert_eq!(
                (id, message, key),
                ("session_01fake", "[herder callback] done", "stable")
            );
            Ok(json!({"ok":true,"session_id":id}))
        }
    }

    #[test]
    fn cloud_adapter_verifies_session_and_uses_stable_delivery_key() {
        let item = OutboxItem {
            parent: SessionRef("parent".into()),
            child: SessionRef("child".into()),
            event_id: "turn".into(),
            request_key: "stable".into(),
            payload: json!({"message":"done"}),
        };
        let send = |id| {
            ClaudeWebParent {
                session_id: id,
                sender: &FakeSender,
            }
            .send(&item)
        };
        assert_eq!(send("session_01fake").unwrap().unwrap()["ok"], true);
        assert_eq!(
            send("cmsg_01fake").unwrap_err().code,
            "invalid_cloud_session"
        );
    }

    #[test]
    fn explicit_target_validation_accepts_only_supported_cloud_ids() {
        assert!(valid_session("session_0163HBuECxj9a9oqnEhpxMyH"));
        assert!(valid_session("cse_01AbC"));
        assert!(!valid_session("session_bad-target"));
        assert!(!valid_session("other_01AbC"));
    }

    #[test]
    fn enrolled_completion_reopens_from_disk_and_retries_the_same_callback() {
        use crate::{
            application::completion::{Admission, CompletionCore},
            domain::completion::ChildCompletion,
        };
        use std::cell::{Cell, RefCell};
        struct Sender(RefCell<Vec<String>>);
        impl CloudSessionSender for Sender {
            fn send_message(
                &self,
                id: &str,
                message: &str,
                key: &str,
            ) -> Result<Value, ParentSinkError> {
                assert_eq!((id, message), ("session_test", "[herder callback] done"));
                let mut keys = self.0.borrow_mut();
                keys.push(key.into());
                if keys.len() == 1 {
                    return Err(ParentSinkError::unknown("cloud_send_timeout"));
                }
                Ok(json!({"ok":true,"session_id":id}))
            }
        }
        let path =
            std::env::temp_dir().join(format!("herder-cloud-outbox-{}.sqlite", std::process::id()));
        let mut writer = Writer::create_file(&path).unwrap();
        let child = SessionRef("child".into());
        let registration = CloudCompletion {
            sender: DeliveryPeer {
                host_id: "claude-web".into(),
                harness: "claude".into(),
                native_session_id: "session_test".into(),
            },
            turn_id: "turn".into(),
            name: Some("hx_cb_test".into()),
        };
        registration.enroll(&mut writer, &child, "0").unwrap();
        drop(writer);
        let writer = Writer::open_file(&path).unwrap();
        let raw = writer
            .get_setting(&json!(["cloud-completion", child.0]).to_string(), "turn")
            .unwrap()
            .unwrap();
        let enrolled: CloudCompletion = serde_json::from_str(&raw).unwrap();
        let event = ChildCompletion {
            event_id: enrolled.turn_id,
            child,
            parent: Some(SessionRef("claude-web:session_test".into())),
            confirmed: true,
            parent_stopped: false,
        };
        let clock = Cell::new(0);
        let sender = Sender(RefCell::new(Vec::new()));
        let sink = ClaudeWebParent {
            session_id: &enrolled.sender.native_session_id,
            sender: &sender,
        };
        let mut core = CompletionCore::new(writer, || clock.get());
        assert_eq!(
            core.accept_payload(&event, json!({"message":"done"}))
                .unwrap(),
            Admission::Accepted
        );
        let attempt = core.acquire_lease(&event, 120_000).unwrap();
        assert_eq!(
            sink.send(&attempt.item).unwrap_err().code,
            "cloud_send_timeout"
        );
        assert!(
            core.release(
                &event,
                attempt,
                &ParentSinkError::unknown("cloud_sender_unreachable")
            )
            .unwrap()
        );
        drop(core);
        let mut core = CompletionCore::new(Writer::open_file(&path).unwrap(), || clock.get());
        assert!(core.acquire_lease(&event, 120_000).is_err());
        clock.set(1000);
        let attempt = core.acquire_lease(&event, 120_000).unwrap();
        let receipt = sink.send(&attempt.item).unwrap();
        assert!(core.complete(&event, attempt, receipt).unwrap());
        assert!(core.acquire_lease(&event, 120_000).is_err());
        assert_eq!(sender.0.borrow()[0], sender.0.borrow()[1]);
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cli_sender_kills_a_stalled_noninteractive_command() {
        use std::os::unix::fs::PermissionsExt;
        let script =
            std::env::temp_dir().join(format!("herder-claude-timeout-{}", std::process::id()));
        std::fs::write(
            &script,
            "#!/bin/sh\nread ignored && exit 42\nexec sleep 10\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let start = Instant::now();
        let result = ClaudeCliCloudSessionSender {
            executable: script.to_string_lossy().into_owned(),
            config_dir: "/tmp".into(),
        }
        .send_with_timeout("session_test", "done", Duration::from_millis(100));
        assert_eq!(result.unwrap_err().code, "cloud_send_timeout");
        assert!(start.elapsed() < Duration::from_secs(2));
        std::fs::remove_file(script).unwrap();
    }

    #[test]
    fn only_a_busy_executable_is_retried_and_only_a_few_times() {
        use std::io::ErrorKind::{ExecutableFileBusy, NotFound};
        assert!(super::busy_is_retryable(ExecutableFileBusy, 0));
        assert!(super::busy_is_retryable(ExecutableFileBusy, 4));
        assert!(!super::busy_is_retryable(ExecutableFileBusy, 5));
        assert!(!super::busy_is_retryable(NotFound, 0));
    }

    #[test]
    fn cli_sender_keeps_the_cloud_command_receipt_as_json() {
        let script =
            std::env::temp_dir().join(format!("herder-claude-sender-{}", std::process::id()));
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '%s' '{\"ok\":true,\"session_id\":\"session_test\"}'\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let receipt = ClaudeCliCloudSessionSender {
            executable: script.to_string_lossy().into_owned(),
            config_dir: std::env::temp_dir(),
        }
        .send_message("session_test", "done", "stable")
        .unwrap();
        assert_eq!(receipt["session_id"], "session_test");
        std::fs::remove_file(script).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cli_sender_falls_back_only_for_a_missing_session_and_caches_the_profile() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let script = home.path().join("sender");
        let log = home.path().join("sender.log");
        let first = home.path().join("one");
        let second = home.path().join("two");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$CLAUDE_CONFIG_DIR\" >> '{}'\nif [ \"$CLAUDE_CONFIG_DIR\" = '{}' ]; then\n  printf '%s' '{{\"ok\":false,\"session_id\":\"session_fallback\",\"error\":\"Request not allowed\"}}'\n  exit 1\nfi\nprintf '%s' '{{\"ok\":true,\"session_id\":\"session_fallback\"}}'\n",
                log.display(),
                first.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sender = ClaudeCliCloudSessionSender {
            executable: script.to_string_lossy().into_owned(),
            config_dir: first.clone(),
        };

        let receipt = sender
            .send_message_with_profiles(
                "session_fallback",
                "done",
                &[first.clone(), second.clone()],
                Duration::from_secs(30),
            )
            .unwrap();
        assert_eq!(receipt["ok"], true);
        sender
            .send_message_with_profiles(
                "session_fallback",
                "done again",
                &[first.clone(), second.clone()],
                Duration::from_secs(30),
            )
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!(
                "{}\n{}\n{}\n",
                first.display(),
                second.display(),
                second.display()
            )
        );
        std::fs::remove_file(script).unwrap();
        std::fs::remove_file(log).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn cli_sender_does_not_fall_back_after_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let suffix = format!("{}-timeout", std::process::id());
        let script = std::env::temp_dir().join(format!("herder-claude-sender-{suffix}"));
        let log = std::env::temp_dir().join(format!("herder-claude-sender-{suffix}.log"));
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$CLAUDE_CONFIG_DIR\" >> '{}'\nsleep 10\n",
                log.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let first = std::env::temp_dir().join(format!("herder-claude-profile-{suffix}-one"));
        let second = std::env::temp_dir().join(format!("herder-claude-profile-{suffix}-two"));
        let sender = ClaudeCliCloudSessionSender {
            executable: script.to_string_lossy().into_owned(),
            config_dir: first.clone(),
        };

        let result = sender.send_message_with_profiles(
            "session_timeout",
            "done",
            &[first, second],
            Duration::from_millis(100),
        );
        assert_eq!(result.unwrap_err().code, "cloud_send_timeout");
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
        std::fs::remove_file(script).unwrap();
        std::fs::remove_file(log).unwrap();
    }

    #[test]
    fn config_dirs_keep_the_legacy_profile_when_the_new_env_is_unset() {
        let legacy = PathBuf::from("/tmp/legacy-claude-web");
        assert_eq!(config_dirs_from_env(None, &legacy), vec![legacy]);
        assert_eq!(
            config_dirs_from_env(
                Some(std::ffi::OsStr::new("/tmp/one:/tmp/two")),
                PathBuf::new().as_path()
            ),
            vec![PathBuf::from("/tmp/one"), PathBuf::from("/tmp/two")]
        );
    }
}
