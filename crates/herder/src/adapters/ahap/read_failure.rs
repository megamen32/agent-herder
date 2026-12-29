use super::{AhapError, State};
use crate::domain::adapter::ReadError;
#[cfg(unix)]
use crate::adapters::ahap_contract::may_retry;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadFailure {
    QueueTimeout,
    RpcTimeout,
    Closed,
    Protocol,
    Unavailable,
    Unsupported,
    Initialization,
    Remote,
    /// The runner of the owner named why the call was unavailable (`browser::cause`).
    Why(&'static str),
    BusyReadingHistory,
    Identity,
    Missing,
    RateLimited(Option<u64>),
    /// A pause of the owner's own, not a provider's 429: the code it names and the wait in ms.
    Paused(&'static str, Option<u64>),
}

pub(super) fn safe_read(method: &str) -> bool {
    matches!(method, "getSessionMessages" | "listSessions")
}

/// Unix must not reap the leader before group cleanup. Windows already owns
/// the exact process handle; nonblocking try_wait observes that process, not
/// a newly opened PID, and makes no assertion about its descendants.
fn child_exited_before_poison(child: &mut std::process::Child) -> bool {
    #[cfg(unix)]
    {
        crate::process::child_exited_without_reap(child.id()).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        matches!(child.try_wait(), Ok(Some(_)))
    }
}

impl State {
    fn rpc_timeout_state(&mut self, method: &str) -> (AhapError, bool) {
        let exited_before_poison = child_exited_before_poison(&mut self.child);
        #[cfg(test)]
        {
            self.timeout_exited_before_poison = Some(exited_before_poison);
        }
        self.poison();
        #[cfg(unix)]
        {
            let exited = matches!(self.child.try_wait(), Ok(Some(_)));
            self.timeout_reaped = exited && !matches!(method, "initialize" | "init");
            // A read submits nothing, so a write that waited behind it may go to a new runner. After a write that ran out of
            // time the outcome is unknown and only a read may start one.
            self.write_restart_safe = exited && may_retry(method);
        }
        #[cfg(not(unix))]
        {
            // A retained process handle proves only this child exited. Until
            // the owned JobObject supervisor is connected, it cannot certify
            // the whole runner ended or admit a replacement after timeout.
            self.timeout_reaped = false;
            self.write_restart_safe = false;
        }
        let error = if safe_read(method) {
            AhapError::Read(ReadFailure::RpcTimeout)
        } else {
            AhapError::OutcomeUnknown
        };
        (error, exited_before_poison)
    }

    pub(super) fn rpc_timeout(&mut self, method: &str, elapsed: Duration) -> AhapError {
        let (error, exited_before_poison) = self.rpc_timeout_state(method);
        crate::application::log_queue::line(timeout_line(
            method,
            &self.instance,
            self.child.id(),
            exited_before_poison,
            elapsed,
        ));
        error
    }
}

fn timeout_line(method: &str, instance: &str, pid: u32, exited: bool, elapsed: Duration) -> String {
    format!(
        "ahap: rpc_timeout method={method} instance={instance} pid={pid} exited={exited} elapsed_ms={} outcome=unknown",
        elapsed.as_millis()
    )
}

impl From<ReadError> for ReadFailure {
    fn from(_: ReadError) -> Self {
        Self::Unavailable
    }
}

impl From<AhapError> for ReadFailure {
    fn from(error: AhapError) -> Self {
        match error {
            AhapError::Read(reason) => reason,
            AhapError::Initialization { .. } => Self::Initialization,
            AhapError::Protocol => Self::Protocol,
            AhapError::Unsupported => Self::Unsupported,
            AhapError::OutcomeUnknown => Self::Closed,
            AhapError::Remote | AhapError::TurnFailed { .. } => Self::Remote,
            _ => Self::Unavailable,
        }
    }
}

/// Who the failed read was for: the runner instance and the chat (ids only, never text).
pub(super) fn subject(instance: &str, params: &Value) -> String {
    let safe = |v: &str, n: usize| -> String { v.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).take(n).collect() };
    let chat = ["sessionId", "session_id", "chatId", "id"].iter().find_map(|k| params[*k].as_str()).map(|v| safe(v, 64)).unwrap_or_else(|| "-".into());
    format!("instance={} chat={chat}", safe(instance, 64))
}

/// Short codes only (never the message): what the owner process answered to a failed read.
fn remote_line(error: &Value, method: &str, subject: &str) -> String {
    let code = |v: &Value| -> String {
        match v {
            Value::String(s) => s.chars().filter(|c| !c.is_control()).take(60).collect(),
            Value::Number(n) => n.to_string(),
            _ => "-".into(),
        }
    };
    let busy = match error["data"]["busyMethod"].as_str() {
        Some(held) => format!(" held_by={} held_ms={}", held.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect::<String>(), code(&error["data"]["busyForMs"])),
        None => String::new(),
    };
    let method: String = method.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect();
    format!("{subject} method={method} code={} data_error={} stage={}{busy}", code(&error["code"]), code(&error["data"]["error"]), code(&error["data"]["stage"]))
}

#[test]
fn the_remote_line_carries_codes_and_never_the_message() {
    let line = remote_line(&json!({"code": -32000, "message": "private text", "data": {"error": "preflight", "stage": "read\nx"}}), "getSessionMessages", "instance=a chat=b");
    assert_eq!(line, "instance=a chat=b method=getSessionMessages code=-32000 data_error=preflight stage=readx");
    assert_eq!(remote_line(&json!({}), "x y", "i"), "i method=xy code=- data_error=- stage=-");
    let busy = remote_line(&json!({"code": -32000, "data": {"error": "runner_busy_with_a_write", "busyMethod": "createSession", "busyForMs": 8246}}), "getSessionMessages", "s");
    assert!(busy.ends_with("held_by=createSession held_ms=8246"), "{busy}");
}

impl ReadFailure {
    pub(super) fn remote(error: &Value) -> Self {
        Self::remote_of(error, "-", "instance=- chat=-")
    }

    /// The failure a runner answered to the read `method`; the line names the method and, for a busy refusal, the call in flight.
    pub(super) fn remote_of(error: &Value, method: &str, subject: &str) -> Self {
        crate::application::log_queue::line(format!("ahap: remote read error {}", remote_line(error, method, subject)));
        match error["data"]["error"].as_str() {
            Some("runner_busy_with_a_write") if error["data"]["busyMethod"] == "getSessionMessages" => Self::BusyReadingHistory,
            Some("rate_limited") => Self::RateLimited(error["data"]["retry_after_ms"].as_u64()),
            Some(code @ ("draft_stale" | "no_mounted_tab" | "local_read_pause")) => Self::Paused(
                match code { "draft_stale" => "draft_stale", "no_mounted_tab" => "no_mounted_tab", _ => "local_read_pause" },
                error["data"]["retry_after_ms"].as_u64(),
            ),
            Some(code) if crate::adapters::browser::cause::known(code).is_some() => Self::Why(crate::adapters::browser::cause::known(code).unwrap_or("remote_error")),
            Some("identity_mismatch") => Self::Identity,
            Some("not_found") => Self::Missing,
            _ => Self::Remote,
        }
    }

    pub fn diagnostic(self, owner: &str) -> Value {
        let (stage, error, delay) = match self {
            Self::QueueTimeout => ("queue", "timeout", Some(250)),
            Self::RpcTimeout => ("rpc", "timeout", None),
            Self::Closed => ("transport", "closed", None),
            Self::Protocol => ("rpc", "invalid_response", None),
            Self::Unavailable => ("adapter", "unavailable", None),
            Self::Unsupported => ("adapter", "unsupported", None),
            Self::Initialization => ("adapter", "initialization_failed", None),
            Self::Remote => ("adapter", "remote_error", None),
            Self::Why(cause) => ("adapter", cause, None),
            Self::BusyReadingHistory => ("adapter", "runner_busy_with_a_write", None),
            Self::Identity => ("provider", "identity_mismatch", None),
            Self::Missing => ("provider", "not_found", None),
            Self::RateLimited(ms) => ("provider", "rate_limited", ms),
            Self::Paused(code, ms) => ("owner", code, ms),
        };
        let message = if self == Self::BusyReadingHistory {
            format!("Не удалось прочитать данные {owner}: исполнитель занят чтением истории.")
        } else {
            format!("Не удалось прочитать данные {owner}: {stage} / {error}.")
        };
        json!({"code":"source_unavailable","effect":"none","owner":owner,"stage":stage,
            "error":error,"retry_after_ms":delay,"complete":false,
            "message":message,
            "expected":"Проверяемый ответ указанного владельца.",
            "correction":"Продолжайте с доступными источниками. Повторяйте только чтение."})
    }
}

#[test]
fn read_error_table_does_not_echo_remote_text() {
    for (failure, stage, error, retry) in [
        (ReadFailure::QueueTimeout, "queue", "timeout", Some(250)),
        (ReadFailure::RpcTimeout, "rpc", "timeout", None),
        (ReadFailure::Closed, "transport", "closed", None),
        (
            ReadFailure::remote(&json!({"data":{"error":"rate_limited","retry_after_ms":850}})),
            "provider",
            "rate_limited",
            Some(850),
        ),
        (
            ReadFailure::remote(&json!({"message":"private","data":{"error":"private"}})),
            "adapter",
            "remote_error",
            None,
        ),
    ] {
        let d = failure.diagnostic("test-owner");
        assert_eq!(d["owner"], "test-owner");
        assert_eq!(d["stage"], stage);
        assert_eq!(d["error"], error);
        assert_eq!(d["retry_after_ms"], json!(retry));
        assert!(!d.to_string().contains("private"));
    }
}

#[test]
fn an_own_pause_keeps_its_code_and_its_wait_and_is_not_a_rate_limit() {
    for (code, ms) in [("draft_stale", 300_000u64), ("no_mounted_tab", 60_000), ("local_read_pause", 4_000)] {
        let failure = ReadFailure::remote(&json!({"data": {"error": code, "retry_after_ms": ms}}));
        assert!(matches!(failure, ReadFailure::Paused(known, Some(wait)) if known == code && wait == ms), "{failure:?}");
        let d = failure.diagnostic("owner");
        assert_eq!((d["error"].as_str(), d["retry_after_ms"].as_u64(), d["code"].as_str()), (Some(code), Some(ms), Some("source_unavailable")));
    }
    assert!(matches!(ReadFailure::remote(&json!({"data": {"error": "rate_limited", "retry_after_ms": 850}})), ReadFailure::RateLimited(Some(850))));
}

#[test]
fn history_holder_changes_only_the_caller_message() {
    let busy = |holder: &str| ReadFailure::remote(&json!({"data": {
        "error": "runner_busy_with_a_write", "busyMethod": holder
    }})).diagnostic("owner");
    let mut expected = busy("sendMessage");
    assert_eq!(expected["error"], "runner_busy_with_a_write");
    assert!(expected["message"].as_str().unwrap().contains("runner_busy_with_a_write"));
    expected["message"] = json!("Не удалось прочитать данные owner: исполнитель занят чтением истории.");
    assert_eq!(busy("getSessionMessages"), expected);
}

#[test]
fn a_cause_the_runner_named_is_shown_and_any_other_text_is_not() {
    let named = ReadFailure::remote(&json!({"code": -32000, "data": {"error": "draft_limit"}}));
    assert_eq!(named, ReadFailure::Why("draft_limit"));
    assert_eq!(named.diagnostic("o")["error"], "draft_limit");
    assert_eq!(ReadFailure::remote(&json!({"data": {"error": "private text"}})), ReadFailure::Remote);
    assert_eq!(ReadFailure::remote(&json!({"data": {"error": "runner_busy_with_a_write"}})).diagnostic("o")["stage"], "adapter");
}

#[test]
fn the_subject_names_the_instance_and_the_chat_and_nothing_else() {
    assert_eq!(subject("chatgpt-maha-srv", &json!({"sessionId": "6b2d9157-5c74", "text": "private"})), "instance=chatgpt-maha-srv chat=6b2d9157-5c74");
    assert_eq!(subject("x y", &json!({})), "instance=xy chat=-");
}

#[cfg(test)]
mod timeout_tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn retained_child_exit_is_observed_without_pid_lookup() {
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/D","/C","exit","0"]).spawn().unwrap();
        let start = std::time::Instant::now();
        while !child_exited_before_poison(&mut child) {
            if start.elapsed() > Duration::from_secs(5) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("fixture child did not exit");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(child.try_wait().unwrap().is_some());
    }

    #[test]
    fn timeout_line_reports_pre_poison_exit_and_elapsed_time() {
        assert_eq!(
            timeout_line("init", "node/profile", 7, false, Duration::from_millis(20)),
            "ahap: rpc_timeout method=init instance=node/profile pid=7 exited=false elapsed_ms=20 outcome=unknown"
        );
    }
}
