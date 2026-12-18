//! Offline profile reader: one AHAP process per generation, no mutation or tab ownership.
use herder::{
    adapters::external_registry::{Backend, Registry},
    application::adapter_lease::{Phase, Step, Store},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Error},
    path::PathBuf,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    host: String,
    instance: String,
    harness: String,
    state: PathBuf,
    session: String,
    adapter_backend: Option<Backend>,
    ts: Value,
    rust: Value,
}

fn desired(flag: Option<Backend>, harness: &str) -> Backend {
    flag.unwrap_or_else(|| Backend::default_for(harness))
}
fn exact(row: &Value, id: &str, host: &str, harness: &str) -> bool {
    !id.trim().is_empty() && row["id"] == id && row["hostId"] == host && row["harness"] == harness
}

fn run(p: Profile) -> io::Result<()> {
    let backend = desired(p.adapter_backend, &p.harness);
    let entry = match backend {
        Backend::Ts => p.ts,
        Backend::Rust => p.rust,
    };
    let registry = Registry::parse(Some(&json!([entry]).to_string())).map_err(Error::other)?;
    let candidate = registry
        .candidate(&p.harness, &p.instance, backend, &p.state)
        .map_err(|e| Error::other(format!("resolve: {e:?}")))?;
    let store = Store::new(&p.state, &p.host, &p.instance)?;
    let mut lease = store.load()?;
    if lease.generation == 0 && lease.phase == Phase::Draining {
        lease = store.lifecycle(&lease, || Ok(Step::FreshReader))?;
    }
    let mut client = None;
    lease = store.start(&lease, backend, |_| {
        client = Some(
            candidate
                .open_reader()
                .map_err(|e| Error::other(format!("connect: {e:?}")))?,
        );
        Ok(())
    })?;
    let client = client.ok_or_else(|| Error::other("missing AHAP client"))?;
    let mut row = Value::Null;
    let read = store.lifecycle(&lease, || {
        row = client
            .read(&p.session)
            .map_err(|e| Error::other(format!("getSession: {e:?}")))?;
        if !exact(&row, &p.session, &p.host, &p.harness) {
            return Err(Error::other("native identity mismatch"));
        }
        Ok(Step::ExactRead {
            native: p.session.clone(),
        })
    });
    lease = match read {
        Ok(next) => next,
        Err(error) => {
            store.lifecycle(&lease, || {
                client.stop_verified()?;
                Ok(Step::RejectedReaderExited)
            })?;
            return Err(error);
        }
    };
    lease = store.lifecycle(&lease, || {
        client.stop_verified()?;
        Ok(Step::ReaderExited)
    })?;
    println!(
        "{}",
        json!({"generation":lease.generation,"backend":lease.owner,"session":row})
    );
    Ok(())
}

fn main() -> io::Result<()> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or_else(|| Error::other("expected profile.json"))?;
    run(serde_json::from_reader(fs::File::open(path)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires built Codex runners and native fixture"]
    fn codex_roundtrip() -> io::Result<()> {
        let state = tempfile::tempdir()?;
        let root = state.path();
        let host = std::env::var("TEST_HOST").unwrap();
        let id = "11111111-2222-4333-8444-555555555555";
        let fixture = std::env::var("CODEX_FIXTURE").unwrap();
        let record = json!({"id":id,"thread_name":"fixture","updated_at":"2024-03-09T16:00:00Z"});
        fs::write(root.join("session_index.jsonl"), format!("{record}\n"))?;
        fs::create_dir(root.join("sessions"))?;
        let env = json!({"HOME":root,"CODEX_HOME":root,"AHAP_CODEX_BIN":fixture,"AHAP_CODEX_CWD":root});
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../dist/ahap-codex-runner.js")
            .canonicalize()?;
        for backend in [Some(Backend::Ts), None, Some(Backend::Ts)] {
            run(Profile {
                host: host.clone(),
                instance: "isolated".into(),
                harness: "codex".into(),
                state: root.into(),
                session: id.into(),
                adapter_backend: backend,
                ts: json!({"harness":"codex","command":std::env::var("NODE_BINARY").unwrap(),"args":[script],"env":env}),
                rust: json!({"harness":"codex","command":std::env::var("CODEX_AHAP_BINARY").unwrap(),"args":[fixture,root,root,host,"isolated"],"env":env}),
            })?;
        }
        let j = Store::new(root, &host, "isolated")?.load()?;
        assert_eq!(
            (j.generation, j.owner, j.phase, j.aliases.len()),
            (3, Backend::Ts, Phase::Stopped, 1)
        );
        Ok(())
    }
    #[test]
    #[ignore = "requires built TS and Rust Claude AHAP runners"]
    fn claude_roundtrip() -> io::Result<()> {
        let state = tempfile::tempdir()?;
        let root = state.path();
        let host = std::env::var("TEST_HOST").unwrap();
        let config = root.join(".claude");
        let project = config
            .join("projects")
            .join(root.to_string_lossy().replace(['/', '.'], "-"));
        fs::create_dir_all(&project)?;
        let id = "11111111-2222-4333-8444-555555555555";
        let msg = json!({"type":"user","uuid":"22222222-3333-4444-8555-666666666666","sessionId":id,"cwd":root,"timestamp":"2026-01-01T00:00:00Z","isSidechain":false,"parentUuid":null,"message":{"role":"user","content":"isolated fixture"}});
        fs::write(project.join(format!("{id}.jsonl")), format!("{msg}\n"))?;
        let env = json!({"HOME":root,"CLAUDE_BIN":"/usr/bin/echo","CLAUDE_CONFIG_DIR":config,"HERDER_HOST_ID":host,"ENABLE_CLAUDE_SDK":"false"});
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../dist/ahap-claude-runner.js")
            .canonicalize()?;
        for backend in [Some(Backend::Ts), None, Some(Backend::Ts)] {
            run(Profile {
                host: host.clone(),
                instance: "isolated".into(),
                harness: "claude".into(),
                state: root.into(),
                session: id.into(),
                adapter_backend: backend,
                ts: json!({"harness":"claude","command":std::env::var("NODE_BINARY").unwrap(),"args":[script],"env":env}),
                rust: json!({"harness":"claude","command":std::env::var("CLAUDE_AHAP_BINARY").unwrap(),"env":env}),
            })?;
        }
        let j = Store::new(root, &host, "isolated")?.load()?;
        assert_eq!(
            (j.generation, j.owner, j.phase, j.aliases.len()),
            (3, Backend::Ts, Phase::Stopped, 1)
        );
        Ok(())
    }
    #[test]
    #[ignore = "requires built TS and Rust OpenCode AHAP runners"]
    fn opencode_roundtrip() -> io::Result<()> {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
        };
        let state = tempfile::tempdir()?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}", listener.local_addr()?);
        let path = state.path().to_owned();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut lines = BufReader::new(&stream).lines();
                let Some(Ok(request)) = lines.next() else { continue };
                for line in lines.map_while(Result::ok) {
                    if line.is_empty() {
                        break;
                    }
                }
                assert!(request.starts_with("GET "));
                let body=match request.split_whitespace().nth(1).unwrap().split('?').next().unwrap(){
                    "/openapi.json"=>json!({"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}}),
                    "/api/session/ses_25"=>json!({"id":"ses_25","projectID":"p","title":"fixture","location":{"directory":path},"time":{"created":1710000000000_i64,"updated":1710000000000_i64}}),
                    "/api/session/active"=>json!({"ses_25":{"type":"idle"}}),
                    "/api/session/ses_25/permission"|"/api/permission/request"=>json!([]),
                    "/api/session/ses_25/message"=>json!({"data":[]}),
                    _=>json!({}),
                }.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let runner = std::env::var("OPENCODE_AHAP_BINARY").unwrap();
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../dist/ahap-opencode-runner.js")
            .canonicalize()?;
        let host = std::env::var("TEST_HOST").unwrap();
        let store = Store::new(state.path(), &host, "isolated")?;
        for (generation, backend) in [(1, Some(Backend::Ts)), (2, None), (3, Some(Backend::Ts))] {
            run(Profile {
                host: host.clone(),
                instance: "isolated".into(),
                harness: "opencode".into(),
                state: state.path().into(),
                session: "ses_25".into(),
                adapter_backend: backend,
                ts: json!({"harness":"opencode","command":std::env::var("NODE_BINARY").unwrap(),"args":[script],"env":{"HOME":state.path(),"AHAP_OPENCODE_BASE_URL":url}}),
                rust: json!({"harness":"opencode","command":runner,"env":{"HOME":state.path(),"AHAP_HOST_ID":host,"AHAP_INSTANCE_ID":"isolated","OPENCODE_URL":url}}),
            })?;
            let j = store.load()?;
            assert_eq!(
                (j.generation, j.owner, j.phase, j.aliases.len()),
                (generation, desired(backend, "opencode"), Phase::Stopped, 1)
            );
        }
        Ok(())
    }
    #[test]
    fn legacy_defaults_and_exact_identity() {
        for harness in ["codex", "claude", "opencode", "minimax-code", "fast-agent", "acp"] {
            assert_eq!(desired(None, harness), Backend::Rust, "{harness}");
        }
        for harness in ["zcode", "hermes", "qoder"] {
            assert_eq!(desired(None, harness), Backend::Rust, "{harness}");
        }
        for harness in ["chatgpt", "zai"] {
            assert_eq!(desired(None, harness), Backend::Ts, "{harness}");
        }
        assert_eq!(desired(Some(Backend::Ts), "codex"), Backend::Ts);
        assert_eq!(desired(Some(Backend::Rust), "zcode"), Backend::Rust);
        let row = json!({"id":"a","hostId":"h","harness":"x"});
        for (id, host, kind, ok) in [
            ("a", "h", "x", true),
            ("ab", "h", "x", false),
            ("a", "b", "x", false),
            ("a", "h", "y", false),
        ] {
            assert_eq!(exact(&row, id, host, kind), ok);
        }
    }
}
