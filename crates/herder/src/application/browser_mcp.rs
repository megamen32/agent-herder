//! Shared owner-side construction for the bezbrowser MCP transport.
//!
//! The callback parent keeps its existing short-lived stdio client. The native
//! browser owner uses the persistent client below so one owner process keeps
//! one authenticated MCP child and can distinguish an uncertain write from a
//! clean pre-call restart.

use super::browser_chat_parent::{AnyBrowserMcp, BrowserMcp, HttpBrowserMcp, parse_tool_response};
use crate::application::completion::ParentSinkError;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

const CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    browser_id: String,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    token_file: Option<PathBuf>,
    #[serde(default)]
    stdio_command: Option<Vec<String>>,
    #[serde(default = "default_client_id")]
    client_id: String,
}

fn default_client_id() -> String {
    "herder-browser".into()
}

pub(crate) struct Binding {
    pub browser_id: String,
    pub mcp: Arc<dyn BrowserMcp + Send + Sync>,
}

pub(crate) fn load(path: &Path) -> Result<Binding, String> {
    let raw =
        std::fs::read_to_string(path).map_err(|_| "bezbrowser config is unreadable".to_owned())?;
    let config: ConfigFile =
        serde_json::from_str(&raw).map_err(|_| "bezbrowser config is invalid".to_owned())?;
    if !valid_label(&config.browser_id) || !valid_label(&config.client_id) {
        return Err("bezbrowser config has an invalid browser or client id".into());
    }
    let mcp = match (config.stdio_command, config.endpoint, config.token_file) {
        (Some(command), None, None)
            if !command.is_empty() && command.iter().all(|v| valid_label(v)) =>
        {
            Arc::new(PersistentStdioBrowserMcp::new(command, config.client_id))
                as Arc<dyn BrowserMcp + Send + Sync>
        }
        (None, Some(endpoint), Some(token_file))
            if valid_endpoint(&endpoint) && valid_path(&token_file) =>
        {
            Arc::new(AnyBrowserMcp::Http(HttpBrowserMcp {
                endpoint,
                token_file,
                client_id: config.client_id,
            })) as Arc<dyn BrowserMcp + Send + Sync>
        }
        _ => {
            return Err(
                "bezbrowser config needs stdio_command, or endpoint with token_file".into(),
            );
        }
    };
    Ok(Binding {
        browser_id: config.browser_id,
        mcp,
    })
}

fn valid_label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
}

fn valid_path(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|component| component == std::path::Component::ParentDir)
}

fn valid_endpoint(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

struct StdioSession {
    stdin: ChildStdin,
    responses: mpsc::Receiver<Value>,
    child: Child,
    next_id: u64,
    eof: Arc<AtomicBool>,
}

impl Drop for StdioSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) struct PersistentStdioBrowserMcp {
    command: Vec<String>,
    client_id: String,
    session: Mutex<Option<StdioSession>>,
}

impl PersistentStdioBrowserMcp {
    fn new(command: Vec<String>, client_id: String) -> Self {
        Self {
            command,
            client_id,
            session: Mutex::new(None),
        }
    }

    fn start(&self) -> Result<StdioSession, ParentSinkError> {
        let (program, rest) = self
            .command
            .split_first()
            .ok_or(ParentSinkError::unknown("browser_chat_unreachable"))?;
        let mut child = Command::new(program)
            .args(rest)
            .args(["--client-id", &self.client_id])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ParentSinkError::unknown("browser_chat_unreachable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ParentSinkError::unknown("browser_chat_unreachable"))?;
        let (send, receive) = mpsc::channel();
        let eof = Arc::new(AtomicBool::new(false));
        let reader_eof = eof.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if send.send(value).is_err() {
                    break;
                }
            }
            reader_eof.store(true, Ordering::Release);
        });
        let mut session = StdioSession {
            stdin,
            responses: receive,
            child,
            next_id: 2,
            eof,
        };
        write_json(
            &mut session.stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "herder", "version": env!("CARGO_PKG_VERSION")}
                }
            }),
        )?;
        write_json(
            &mut session.stdin,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )?;
        let response = receive_response(&session.responses, 1)?;
        if response.get("error").is_some() || response.get("result").is_none() {
            return Err(ParentSinkError::unknown("browser_chat_unreachable"));
        }
        Ok(session)
    }
}

impl BrowserMcp for PersistentStdioBrowserMcp {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let mut guard = self
            .session
            .lock()
            .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
        if guard
            .as_ref()
            .is_some_and(|session| session.eof.load(Ordering::Acquire))
        {
            guard.take();
        }
        if guard.is_none() {
            *guard = Some(self.start()?);
        }
        let session = guard.as_mut().expect("session initialized");
        let id = session.next_id;
        session.next_id = session
            .next_id
            .checked_add(1)
            .ok_or(ParentSinkError::unknown("browser_chat_unreachable"))?;
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {"name": tool, "arguments": args}
        });
        if write_json(&mut session.stdin, &request).is_err() {
            guard.take();
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        let response = match receive_response(&session.responses, id) {
            Ok(response) => response,
            Err(error) => {
                guard.take();
                return Err(error);
            }
        };
        parse_tool_response(&response.to_string())
    }
}

fn write_json(stdin: &mut ChildStdin, value: &Value) -> Result<(), ParentSinkError> {
    writeln!(stdin, "{value}")
        .and_then(|_| stdin.flush())
        .map_err(|_| ParentSinkError::unknown("browser_chat_transport_unknown"))
}

fn receive_response(
    responses: &mpsc::Receiver<Value>,
    expected_id: u64,
) -> Result<Value, ParentSinkError> {
    loop {
        let value = responses
            .recv_timeout(CALL_TIMEOUT)
            .map_err(|_| ParentSinkError::unknown("browser_chat_transport_unknown"))?;
        if value["id"].as_u64() == Some(expected_id) {
            return Ok(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_stdio_restarts_after_eof_without_replaying_a_call() {
        let script = std::env::temp_dir().join(format!(
            "herder-bezbrowser-stdio-{}-{}.sh",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = "while IFS= read -r line; do id=$(printf '%s' \"$line\" | sed -n 's/.*\\\"id\\\":[[:space:]]*\\([0-9][0-9]*\\).*/\\1/p'); if [ -n \"$id\" ]; then echo \"{\\\"jsonrpc\\\":\\\"2.0\\\",\\\"id\\\":$id,\\\"result\\\":{\\\"structuredContent\\\":{\\\"ok\\\":true}}}\"; case \"$line\" in *'\\\"method\\\":\\\"tools/call\\\"'*) exit 0;; esac; fi; done\n";
        std::fs::write(&script, source).unwrap();
        let mcp = PersistentStdioBrowserMcp::new(
            vec!["sh".into(), script.to_string_lossy().into_owned()],
            "test-client".into(),
        );
        assert_eq!(mcp.call("first", json!({})).unwrap()["ok"], true);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(mcp.call("second", json!({})).unwrap()["ok"], true);
        let _ = std::fs::remove_file(script);
    }
}
