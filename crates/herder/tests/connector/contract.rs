use super::{Fixture, codex_fixture_profile};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

struct Client {
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    id: u32,
    transcript: Option<File>,
}

impl Client {
    fn open(f: &Fixture, transcript: Option<File>) -> Self {
        Self::open_with_peers(f, transcript, None)
    }
    fn open_with_peers(f: &Fixture, transcript: Option<File>, peers: Option<Value>) -> Self {
        Self::open_configured(f, transcript, peers, None)
    }
    fn open_configured(
        f: &Fixture,
        transcript: Option<File>,
        peers: Option<Value>,
        quota_proxy: Option<std::net::SocketAddr>,
    ) -> Self {
        let mut command = Command::new("timeout");
        command
            .args(["--kill-after=2", "45"])
            .arg(std::env::var_os("HERDER_COMPAT_BINARY").expect("build herder-compat first"))
            .arg("--trusted-owner-profile")
            .arg(&f.profile)
            .env_clear()
            .env("HOME", &f.root)
            .env("PATH", "/usr/bin:/bin")
            .env(
                "HERDER_NATIVE_COMMAND",
                env!("CARGO_BIN_EXE_herder_native_stdio"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        if let Some(cache) = std::env::var_os("HERDER_WATCH_EXAMPLE_OCX_HOME") {
            command.env("OPENCODEX_HOME", cache);
        }
        if let Some(proxy) = quota_proxy {
            assert!(proxy.ip().is_loopback());
            command
                .env("HTTPS_PROXY", format!("http://{proxy}"))
                .env("MINIMAX_API_KEY", "synthetic-fixture");
        }
        if let Some(peers) = peers {
            command.env("HERDER_EXPORT_PEERS", peers.to_string());
        }
        let mut child = command.spawn().unwrap();
        let mut client = Self {
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
            transcript,
            id: 0,
        };
        let info = client.request(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{"roots":{},"elicitation":{}},
                "clientInfo":{"name":"connector-contract","version":"1"}
            }),
        );
        assert_eq!(info["protocolVersion"], "2025-06-18");
        assert!(info["capabilities"]["tools"].is_object());
        client.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        client
    }

    fn send(&mut self, msg: &Value) {
        if let Some(log) = &mut self.transcript {
            writeln!(log, "> {msg}").unwrap();
        }
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{msg}").unwrap();
        input.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(&json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}));
        let mut line = String::new();
        assert!(
            self.output.read_line(&mut line).unwrap() > 0,
            "{method}: unexpected EOF"
        );
        if let Some(log) = &mut self.transcript {
            write!(log, "< {line}").unwrap();
        }
        let msg: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(msg["id"], self.id, "{msg}");
        assert!(msg.get("error").is_none(), "{msg}");
        msg["result"].clone()
    }

    fn call(&mut self, name: &str, args: Value, error: bool) -> Value {
        let result = self.request("tools/call", json!({"name":name,"arguments":args}));
        assert_eq!(
            result["isError"].as_bool().unwrap_or(false),
            error,
            "{result}"
        );
        assert!(
            result["content"].is_array() && result["structuredContent"].is_object(),
            "{result}"
        );
        result["structuredContent"].clone()
    }

    fn create(&mut self, instance: &str, key: &str) -> String {
        let accepted = self.call(
            "session_create",
            json!({"instance_ref":instance,
            "prompt":"unique test prompt","settings":{"reasoningEffort":"low"},"request_key":key}),
            false,
        );
        assert_eq!(accepted["native_task"], true);
        assert_eq!(accepted["status"], "working");
        let task_ref = accepted["task_ref"].as_str().unwrap();
        let task = self.call(
            "compat_task",
            json!({"action":"get","task_ref":task_ref}),
            false,
        );
        assert_eq!(task["taskId"], task_ref);
        assert_eq!(task["status"], "completed", "{task}");
        let done = &task["result"];
        assert_eq!(done["isError"], false, "{done}");
        assert_eq!(done["structuredContent"]["prompt"]["outcome"], "confirmed");
        done["structuredContent"]["create"]["session_ref"]
            .as_str()
            .unwrap()
            .into()
    }

    fn messages(&mut self, session: &str, error: bool) -> Value {
        self.call("session_messages", json!({"session_ref":session}), error)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // EOF lets the edge shut down its native child before timeout exits.
        drop(self.input.take());
        let _ = self.child.wait();
    }
}

// Keep exact connector_contract:: test filters stable across the split.
include!("contract/sessions.rs");
include!("contract/transcript_export.rs");
include!("contract/watchlist.rs");
