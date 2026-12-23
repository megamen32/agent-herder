use super::*;


/// Streamable HTTP client. Each call runs on its own thread and runtime, so
/// it is safe from synchronous code and from inside a Tokio worker alike.
pub struct HttpBrowserMcp {
    pub endpoint: String,
    pub token_file: PathBuf,
    pub client_id: String,
}

pub(super) fn read_token(path: &Path) -> Result<String, ParentSinkError> {
    std::fs::read_to_string(path)
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
        .ok_or(ParentSinkError::unknown("browser_chat_token_unreadable"))
}

impl BrowserMcp for HttpBrowserMcp {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let token = read_token(&self.token_file)?;
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                          "params": {"name": tool, "arguments": args}});
        let endpoint = self.endpoint.clone();
        let client_id = self.client_id.clone();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|_| ParentSinkError::unknown("browser_chat_runtime"))?;
            runtime.block_on(async move {
                let response = reqwest::Client::builder()
                    .timeout(CALL_TIMEOUT)
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?
                    .post(&endpoint)
                    .bearer_auth(token)
                    .header("accept", "application/json, text/event-stream")
                    .header("mcp-protocol-version", "2025-06-18")
                    .header("x-bezbrowser-client-id", &client_id)
                    .header("x-bezbrowser-session-id", &client_id)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
                let status = response.status();
                let text = response
                    .text()
                    .await
                    .map_err(|_| ParentSinkError::unknown("browser_chat_transport_unknown"))?;
                if !status.is_success() {
                    return Err(ParentSinkError {
                        code: "browser_chat_http_error",
                        retry_at: None,
                        retry_after_ms: None,
                        message: format!("bezbrowser answered HTTP {}", status.as_u16()),
                    });
                }
                parse_tool_response(&text)
            })
        })
        .join()
        .unwrap_or_else(|_| Err(ParentSinkError::unknown("browser_chat_panicked")))
    }
}

/// bezbrowser's own stdio client, one short process per call. The client
/// reads its credential itself; Herder only sees tool results.
pub struct StdioBrowserMcp {
    pub command: Vec<String>,
    pub client_id: String,
}

/// The JSON-RPC lines one stdio call writes: handshake, then the call as id 2.
pub fn stdio_script(tool: &str, args: &Value) -> String {
    [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
               "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                          "clientInfo": {"name": "herder", "version": env!("CARGO_PKG_VERSION")}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
               "params": {"name": tool, "arguments": args}}),
    ]
    .iter()
    .map(|message| format!("{message}\n"))
    .collect()
}

/// The response to the call among the stdio output lines.
pub fn stdio_response(line: &str) -> Option<&str> {
    serde_json::from_str::<Value>(line)
        .ok()
        .filter(|message| message["id"] == 2)
        .map(|_| line)
}

impl BrowserMcp for StdioBrowserMcp {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Command, Stdio};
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
        // stdin stays open until the answer arrives: closing it ends the client.
        let mut stdin = child.stdin.take().expect("piped stdin");
        stdin
            .write_all(stdio_script(tool, &args).as_bytes())
            .map_err(|_| ParentSinkError::unknown("browser_chat_unreachable"))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let answer = BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
                .find_map(|line| stdio_response(&line).map(str::to_owned));
            let _ = send.send(answer);
        });
        let answer = receive.recv_timeout(CALL_TIMEOUT);
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
        match answer {
            Ok(Some(line)) => parse_tool_response(&line),
            Ok(None) => Err(ParentSinkError::unknown("browser_chat_invalid_response")),
            Err(_) => Err(ParentSinkError::unknown("browser_chat_timeout")),
        }
    }
}

pub enum AnyBrowserMcp {
    Http(HttpBrowserMcp),
    Stdio(StdioBrowserMcp),
}

impl BrowserMcp for AnyBrowserMcp {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        match self {
            Self::Http(mcp) => mcp.call(tool, args),
            Self::Stdio(mcp) => mcp.call(tool, args),
        }
    }
}

pub fn transport(config: BrowserChatConfig) -> BrowserChatSender<AnyBrowserMcp> {
    let mut routes = config.routes;
    if routes.remove(WILDCARD).is_some() && !WILDCARD_WARNING_EMITTED.swap(true, Ordering::Relaxed)
    {
        crate::qlog!(
            "herder: browser chat wildcard route is deprecated and ignored; configure an exact session or project route"
        );
    }
    let tab_file = config.tab_state_file.clone();
    let mcp = match (config.stdio_command, config.endpoint, config.token_file) {
        (Some(command), _, _) => AnyBrowserMcp::Stdio(StdioBrowserMcp {
            command,
            client_id: config.client_id,
        }),
        (None, endpoint, token_file) => AnyBrowserMcp::Http(HttpBrowserMcp {
            endpoint: endpoint.unwrap_or_default(),
            token_file: token_file.unwrap_or_default(),
            client_id: config.client_id,
        }),
    };
    BrowserChatSender {
        mcp,
        routes,
        tab_file,
    }
}
