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
    use serde_json::json;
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
