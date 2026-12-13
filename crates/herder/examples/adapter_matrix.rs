//! Standalone account-free checks. A Rust-only read is not a backend round trip.
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Write},
    net::TcpListener,
    process::Command,
};

fn main() -> io::Result<()> {
    let exe = env::current_exe()?;
    let bin = exe.parent().unwrap().parent().unwrap();
    let fixture = bin.join("examples/adapter_fixture");
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(&stream);
            let mut request = String::new();
            if reader.read_line(&mut request).is_err() {
                continue;
            }
            let body=if request.starts_with("POST /v1/agent-resume/task "){
                json!({"ok":true,"session":{"id":"agent:a","harness":"hermes","title":"fixture","cwd":"/","status":"idle","lastActivity":"","needsPermission":false}})
            }else if request.contains("turn-continuation"){json!({"state":2})}
            else{json!({"session":{"session_id":"live","title":"fixture"}})}.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        }
    });
    for (kind, name, id, args) in [
        ("zcode", "examples/adapter_fixture", "task", json!(["zcode"])),
        ("qoder", "herder_qoder_ahap", "qs_test", json!([])),
        ("hermes", "herder_hermes_ahap", "agent:a", json!([])),
        ("minimax-code", "herder_ahap_minimax", "live", json!([])),
        (
            "acp",
            "herder_acp_ahap",
            "acp:test:a",
            json!(["acp", "test", fixture]),
        ),
        ("claude", "herder_claude_ahap", "session_A", json!([])),
        ("chatgpt", "herder-browser", "a", json!([])),
        ("zai", "herder-browser", "a", json!([])),
    ] {
        let state = tempfile::tempdir()?;
        let root = state.path();
        let projects = root.join("projects/test");
        fs::create_dir_all(&projects)?;
        fs::write(
            projects.join("qs_test.jsonl"),
            r#"{"type":"user","timestamp":"2026-07-19T00:00:00Z","cwd":"/work","message":{"role":"user","content":"Inspect"}}"#,
        )?;
        let manifest = root.join("manifest.json");
        fs::write(&manifest, json!({"port":port}).to_string())?;
        let env = json!({"HOME":root,"CODEX_HOME":root,"QODER_DIR":root,"QODER_BIN":"/usr/bin/echo","CLAUDE_BIN":"/usr/bin/echo","ENABLE_CLAUDE_SDK":"false","HERDER_CLAUDE_WEB_CONFIG_DIR":root,"HERMES_AHAP_STATE":root,"HERMES_AHAP_MODE":"gateway","AGENT_RESUME_HERMES_ENDPOINT":format!("http://127.0.0.1:{port}"),"AGENT_RESUME_HERMES_TOKEN":"fixture","MINIMAX_CODE_CONTROL_MANIFEST":manifest,"AHAP_BROWSER_TRANSPORT":"bezbrowser"});
        let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dist/ahap-browser-runner.js");
        let backend = if matches!(kind, "chatgpt" | "zai") {
            "ts"
        } else {
            "rust"
        };
        let profile = json!({"host":"local","instance":"isolated","state":root,"session":id,"harness":kind,"adapter_backend":backend,
            "ts":{"harness":kind,"command":env::var("NODE_BINARY").unwrap(),"args":[script],"env":env},
            "rust":{"harness":kind,"command":bin.join(name),"args":args,"env":env}});
        let file = root.join("profile.json");
        fs::write(&file, profile.to_string())?;
        let out = Command::new(bin.join("herder_adapter_profile"))
            .arg(file)
            .output()?;
        if out.status.success() {
            let value: Value = serde_json::from_slice(&out.stdout)?;
            assert_eq!(value["session"]["id"], id);
            println!("{kind} {backend} exact read");
        } else {
            println!("{kind} {backend} {}", String::from_utf8_lossy(&out.stderr).trim())
        }
    }
    Ok(())
}
