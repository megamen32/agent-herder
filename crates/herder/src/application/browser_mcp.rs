//! Shared owner-side construction for the bezbrowser MCP transport.
//!
//! The callback parent keeps its existing short-lived stdio client. The native
//! browser owner uses the persistent client below so one owner process keeps
//! one authenticated MCP child and can distinguish an uncertain write from a
//! clean pre-call restart.

use super::browser_chat_parent::{
    AnyBrowserMcp, BrowserMcp, ChatRoute, HttpBrowserMcp, parse_tool_response,
};
use crate::application::completion::ParentSinkError;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(not(unix))]
use std::io::Write;
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader},
    net::IpAddr,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

const CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    #[serde(default)]
    browser_id: Option<String>,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    token_file: Option<PathBuf>,
    #[serde(default)]
    stdio_command: Option<Vec<String>>,
    #[serde(default = "default_client_id")]
    client_id: String,
    #[serde(default)]
    routes: Option<BTreeMap<String, ChatRoute>>,
}

fn default_client_id() -> String {
    "herder-browser".into()
}

pub(crate) struct Binding {
    pub browser_id: String,
    pub namespace: String,
    pub legacy_namespace: String,
    pub mcp: Arc<dyn BrowserMcp + Send + Sync>,
}

pub(crate) fn load(path: &Path) -> Result<Binding, String> {
    trusted_config_file(path)?;
    let raw =
        std::fs::read_to_string(path).map_err(|_| "bezbrowser config is unreadable".to_owned())?;
    let config: ConfigFile =
        serde_json::from_str(&raw).map_err(|_| "bezbrowser config is invalid".to_owned())?;
    let browser_id = configured_browser_id(&config)?;
    if !valid_label(&browser_id) || !valid_label(&config.client_id) {
        return Err("bezbrowser config has an invalid browser or client id".into());
    }
    let namespace = namespace(&browser_id, &config);
    let legacy_namespace = legacy_namespace(&raw);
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
        browser_id,
        namespace,
        legacy_namespace,
        mcp,
    })
}

fn configured_browser_id(config: &ConfigFile) -> Result<String, String> {
    let route_browser_id = config
        .routes
        .as_ref()
        .and_then(|routes| routes.get("*"))
        .map(|route| route.browser_id.as_str());
    match (config.browser_id.as_deref(), route_browser_id) {
        (Some(browser_id), Some(route_browser_id)) if browser_id != route_browser_id => {
            Err("bezbrowser config has conflicting browser ids".into())
        }
        (Some(browser_id), _) | (None, Some(browser_id)) => Ok(browser_id.into()),
        (None, None) => Err("bezbrowser config has no browser id".into()),
    }
}

fn namespace(browser_id: &str, config: &ConfigFile) -> String {
    let values = (
        browser_id,
        &config.endpoint,
        &config.token_file,
        &config.stdio_command,
        &config.client_id,
    );
    stable_namespace(
        &serde_json::to_vec(&values).expect("bezbrowser namespace values are serializable"),
    )
}

fn legacy_namespace(raw: &str) -> String {
    stable_namespace(raw.as_bytes())
}

fn stable_namespace(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn trusted_config_file(path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
        || path
            .canonicalize()
            .map_err(|_| "bezbrowser config is untrusted")?
            != path
    {
        return Err("bezbrowser config is untrusted".into());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "bezbrowser config is untrusted")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = unsafe { libc::geteuid() };
        if !metadata.is_file()
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
            || path
                .ancestors()
                .skip(1)
                .any(|parent| match std::fs::symlink_metadata(parent) {
                    Ok(meta) => {
                        !meta.is_dir()
                            || (meta.uid() != uid && meta.uid() != 0)
                            || meta.mode() & 0o022 != 0
                    }
                    Err(_) => true,
                })
        {
            return Err("bezbrowser config is untrusted".into());
        }
    }
    #[cfg(not(unix))]
    if !metadata.is_file() {
        return Err("bezbrowser config is untrusted".into());
    }
    Ok(())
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
        (url.scheme() == "https"
            || (url.scheme() == "http"
                && url.host_str().is_some_and(|host| {
                    host.trim_matches(['[', ']'])
                        .parse::<IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
                })))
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
        let deadline = Instant::now() + CALL_TIMEOUT;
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
            deadline,
        )?;
        let response = receive_response(&session.responses, 1, deadline)?;
        if response.get("error").is_some() || response.get("result").is_none() {
            return Err(ParentSinkError::unknown("browser_chat_unreachable"));
        }
        write_json(
            &mut session.stdin,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            deadline,
        )?;
        Ok(session)
    }
}

impl BrowserMcp for PersistentStdioBrowserMcp {
    fn supports_parallel_calls(&self) -> bool {
        // A tools/call holds the persistent session mutex until its response.
        // Optional long polls must not delay native status or STOP on it.
        false
    }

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
        let deadline = Instant::now() + CALL_TIMEOUT;
        if write_json(&mut session.stdin, &request, deadline).is_err() {
            guard.take();
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        let response = match receive_response(&session.responses, id, deadline) {
            Ok(response) => response,
            Err(error) => {
                guard.take();
                return Err(error);
            }
        };
        let result = resolve_stdio_task(session, response, deadline);
        if result.as_ref().is_err_and(should_drop_stdio_session) {
            guard.take();
        }
        result
    }
}

fn should_drop_stdio_session(error: &ParentSinkError) -> bool {
    error.code == "browser_chat_transport_unknown"
}

fn resolve_stdio_task(
    session: &mut StdioSession,
    response: Value,
    deadline: Instant,
) -> Result<Value, ParentSinkError> {
    let Some(task_id) = response["result"]["taskId"].as_str() else {
        return parse_tool_response(&response.to_string());
    };
    loop {
        if Instant::now() >= deadline {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        std::thread::sleep(Duration::from_millis(100));
        let id = session.next_id;
        session.next_id = session
            .next_id
            .checked_add(1)
            .ok_or(ParentSinkError::unknown("browser_chat_unreachable"))?;
        write_json(
            &mut session.stdin,
            &json!({"jsonrpc":"2.0","id":id,"method":"tasks/get","params":{"taskId":task_id}}),
            deadline,
        )?;
        let poll = receive_response(&session.responses, id, deadline)?;
        if poll.get("error").is_some() {
            return parse_tool_response(&poll.to_string());
        }
        match poll["result"]["status"].as_str() {
            Some("completed") => {
                let result = poll["result"]["result"].clone();
                return parse_tool_response(
                    &json!({"jsonrpc":"2.0","id":id,"result":result}).to_string(),
                );
            }
            Some("failed" | "cancelled") => {
                return Err(ParentSinkError::unknown("browser_chat_tool_error"));
            }
            _ => {}
        }
    }
}

fn write_json(
    stdin: &mut ChildStdin,
    value: &Value,
    deadline: Instant,
) -> Result<(), ParentSinkError> {
    let bytes = format!("{value}\n").into_bytes();
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = stdin.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        let mut offset = 0;
        let result = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            let timeout = remaining.as_millis().min(i32::MAX as u128) as i32;
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            let polled = unsafe { libc::poll(&mut poll, 1, timeout) };
            if polled == 0 {
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            if polled < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
            let written =
                unsafe { libc::write(fd, bytes[offset..].as_ptr().cast(), bytes.len() - offset) };
            if written > 0 {
                offset += written as usize;
                if offset == bytes.len() {
                    break Ok(());
                }
            } else if written < 0 {
                let error = std::io::Error::last_os_error();
                if matches!(error.raw_os_error(), Some(errno) if errno == libc::EAGAIN || errno == libc::EWOULDBLOCK)
                {
                    continue;
                }
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            } else {
                break Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
            }
        };
        let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
        result
    }
    #[cfg(not(unix))]
    {
        let _ = deadline;
        stdin
            .write_all(&bytes)
            .and_then(|_| stdin.flush())
            .map_err(|_| ParentSinkError::unknown("browser_chat_transport_unknown"))
    }
}

fn receive_response(
    responses: &mpsc::Receiver<Value>,
    expected_id: u64,
    deadline: Instant,
) -> Result<Value, ParentSinkError> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ParentSinkError::unknown("browser_chat_transport_unknown"));
        }
        let value = responses
            .recv_timeout(remaining)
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
    fn persistent_stdio_disables_optional_answer_observers() {
        let mcp = PersistentStdioBrowserMcp::new(Vec::new(), "fixture".into());
        assert!(!mcp.supports_parallel_calls());
        assert!(mcp.session.lock().unwrap().is_none(), "capability must not start a child");
    }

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

    #[test]
    fn persistent_stdio_reads_a_browser_task_before_returning() {
        let script = std::env::temp_dir().join(format!(
            "herder-bezbrowser-task-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let source = r#"import json, sys
for line in sys.stdin:
    value = json.loads(line)
    method = value.get("method")
    if method == "initialize":
        result = {"protocolVersion": "2025-06-18"}
    elif method == "tools/call":
        result = {"resultType": "task", "taskId": "task-1", "status": "working"}
    elif method == "tasks/get":
        result = {"resultType": "complete", "status": "completed", "result": {"structuredContent": {"ok": True}}}
    else:
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": value["id"], "result": result}), flush=True)
"#;
        std::fs::write(&script, source).unwrap();
        let mcp = PersistentStdioBrowserMcp::new(
            vec!["python3".into(), "-c".into(), source.into()],
            "test-client".into(),
        );
        assert_eq!(mcp.call("task-tool", json!({})).unwrap()["ok"], true);
        let _ = std::fs::remove_file(script);
    }

    #[test]
    fn persistent_stdio_returns_task_rpc_errors_without_dropping_the_session() {
        let source = r#"import json, sys
failed = False
for line in sys.stdin:
    value = json.loads(line)
    method = value.get("method")
    if method == "initialize":
        response = {"jsonrpc":"2.0", "id":value["id"], "result":{"protocolVersion":"2025-06-18"}}
    elif method == "tools/call":
        response = {"jsonrpc":"2.0", "id":value["id"], "result":{"taskId":"task-1"}}
    elif method == "tasks/get" and not failed:
        failed = True
        response = {"jsonrpc":"2.0", "id":value["id"], "error":{"code":-32000,"message":"unsupported tasks"}}
    elif method == "tasks/get":
        response = {"jsonrpc":"2.0", "id":value["id"], "result":{"status":"completed","result":{"structuredContent":{"ok":True}}}}
    else:
        continue
    print(json.dumps(response), flush=True)
"#;
        let mcp = PersistentStdioBrowserMcp::new(
            vec!["python3".into(), "-c".into(), source.into()],
            "test-client".into(),
        );

        let error = mcp.call("task-tool", json!({})).unwrap_err();
        assert_eq!(error.code, "browser_chat_rpc_error");
        assert_eq!(error.message, "unsupported tasks");
        assert_eq!(mcp.call("task-tool", json!({})).unwrap()["ok"], true);
        assert!(!should_drop_stdio_session(&error));
    }

    #[test]
    fn polling_transport_errors_mark_the_stdio_session_for_drop() {
        assert!(should_drop_stdio_session(&ParentSinkError::unknown(
            "browser_chat_transport_unknown"
        )));
        assert!(!should_drop_stdio_session(&ParentSinkError::unknown(
            "browser_chat_rpc_error"
        )));
    }

    #[test]
    fn failed_initialize_does_not_receive_initialized_notification() {
        let root = std::env::temp_dir().join(format!(
            "herder-bezbrowser-init-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let script = root.join("server.sh");
        let marker = root.join("initialized");
        let source = "while IFS= read -r line; do case \"$line\" in *'\"method\":\"initialize\"'*) printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-1,\"message\":\"rejected\"}}' ;; *'\"method\":\"notifications/initialized\"'*) printf initialized > '".to_owned()
            + &marker.to_string_lossy()
            + "' ;; esac; done\n";
        std::fs::write(&script, source).unwrap();
        let mcp = PersistentStdioBrowserMcp::new(
            vec!["sh".into(), script.to_string_lossy().into_owned()],
            "test-client".into(),
        );

        assert_eq!(
            mcp.call("never", json!({})).unwrap_err().code,
            "browser_chat_unreachable"
        );
        assert!(!marker.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn response_notifications_do_not_extend_the_call_deadline() {
        let (send, receive) = mpsc::channel();
        for id in 0..100_000 {
            send.send(json!({"id": id})).unwrap();
        }
        let started = Instant::now();
        let error =
            receive_response(&receive, u64::MAX, started + Duration::from_millis(20)).unwrap_err();
        assert_eq!(error.code, "browser_chat_transport_unknown");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[cfg(unix)]
    #[test]
    fn blocked_stdin_write_has_a_deadline() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "sleep 2"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let started = Instant::now();
        let error = write_json(
            &mut stdin,
            &json!({"payload": "x".repeat(8 * 1024 * 1024)}),
            started + Duration::from_millis(20),
        )
        .unwrap_err();
        assert_eq!(error.code, "browser_chat_transport_unknown");
        assert!(started.elapsed() < Duration::from_secs(1));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[cfg(unix)]
    #[test]
    fn loader_rejects_a_config_that_is_readable_by_other_users() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("bezbrowser.json");
        std::fs::write(
            &path,
            r#"{"browser_id":"browser","stdio_command":["true"]}"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            load(&path),
            Err(error) if error == "bezbrowser config is untrusted"
        ));
    }

    #[test]
    fn endpoint_requires_tls_except_for_literal_loopback() {
        assert!(valid_endpoint("https://remote.example/mcp"));
        assert!(!valid_endpoint("http://remote.example/mcp"));
        assert!(valid_endpoint("http://127.0.0.1:8080/mcp"));
        assert!(valid_endpoint("http://[::1]:8080/mcp"));
    }

    #[test]
    fn config_formatting_does_not_change_the_bezbrowser_namespace() {
        let compact: ConfigFile = serde_json::from_str(
            r#"{"browser_id":"browser","endpoint":"https://one","client_id":"herder-browser"}"#,
        )
        .unwrap();
        let formatted: ConfigFile = serde_json::from_str(
            r#"{
                "client_id": "herder-browser",
                "endpoint": "https://one",
                "browser_id": "browser"
            }"#,
        )
        .unwrap();
        assert_eq!(
            namespace(&configured_browser_id(&compact).unwrap(), &compact),
            namespace(&configured_browser_id(&formatted).unwrap(), &formatted)
        );
        let other_endpoint: ConfigFile = serde_json::from_str(
            r#"{"browser_id":"browser","endpoint":"https://two","client_id":"herder-browser"}"#,
        )
        .unwrap();
        assert_ne!(
            namespace(&configured_browser_id(&compact).unwrap(), &compact),
            namespace(
                &configured_browser_id(&other_endpoint).unwrap(),
                &other_endpoint
            )
        );
    }

    #[test]
    fn callback_route_config_supplies_the_owner_browser_id() {
        let config: ConfigFile = serde_json::from_str(
            r#"{
                "stdio_command":["ssh","macm1"],
                "client_id":"herder-server-100",
                "routes":{"*":{
                    "browser_id":"browser",
                    "url_prefix":"https://claude.ai/project",
                    "composer_label":"Write your prompt"
                }}
            }"#,
        )
        .unwrap();
        assert_eq!(configured_browser_id(&config).unwrap(), "browser");

        let conflicting: ConfigFile = serde_json::from_str(
            r#"{
                "browser_id":"other",
                "routes":{"*":{
                    "browser_id":"browser",
                    "url_prefix":"https://claude.ai/project",
                    "composer_label":"Write your prompt"
                }}
            }"#,
        )
        .unwrap();
        assert_eq!(
            configured_browser_id(&conflicting),
            Err("bezbrowser config has conflicting browser ids".into())
        );
    }
}
