use super::Policy;
use std::{ffi::OsString, path::PathBuf};

#[derive(Default)]
pub(super) struct Snapshot {
    pub home: Option<OsString>,
    pub cwd: Option<PathBuf>,
    pub inbox: Option<OsString>,
    pub receipts_dir: Option<OsString>,
    pub grace: Option<String>,
    pub budget: Option<String>,
    pub harnesses: Option<String>,
}

impl Snapshot {
    pub fn read() -> Self {
        Self {
            home: std::env::var_os("HOME"),
            cwd: std::env::current_dir().ok(),
            inbox: std::env::var_os("AGENT_HERDER_DEFERRED_MESSAGES"),
            receipts_dir: std::env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR"),
            grace: std::env::var("AGENT_HERDER_DEFERRED_SWEEP_IDLE_GRACE_MS").ok(),
            budget: std::env::var("AGENT_HERDER_DEFERRED_SWEEP_SESSIONS_PER_CYCLE").ok(),
            harnesses: std::env::var("AGENT_HERDER_DEFERRED_SWEEP_HARNESSES").ok(),
        }
    }
}

pub(super) struct Config {
    pub home: PathBuf,
    pub inbox: PathBuf,
    pub receipts: PathBuf,
    pub policy: Policy,
}

impl Config {
    pub fn parse(snapshot: Snapshot) -> Option<Self> {
        let home = PathBuf::from(snapshot.home?);
        let root = home.join(".local/state/agent-herder");
        let path = |value: Option<OsString>, default: PathBuf| {
            value
                .filter(|v| !v.is_empty())
                .and_then(|v| {
                let path = PathBuf::from(v);
                let bytes = path.as_os_str().as_encoded_bytes();
                let mut components = path.strip_prefix(".").unwrap_or(&path).components();
                let mut result = if path.is_absolute() {
                    if bytes.starts_with(b"//") && !bytes.starts_with(b"///") {
                        components.next();
                        PathBuf::from("//")
                    } else {
                        PathBuf::new()
                    }
                } else {
                    snapshot.cwd.clone()?
                };
                result.extend(components);
                if bytes.ends_with(b"/") {
                    result.push("");
                }
                Some(result)
                })
                .unwrap_or(default)
        };
        let inbox = path(snapshot.inbox, root.join("deferred-messages.json"));
        let receipts =
            path(snapshot.receipts_dir, root.join("autopilot-live")).join("receipts.json");
        let policy = Policy {
            grace: snapshot
                .grace
                .and_then(|v| v.parse().ok())
                .unwrap_or(60_000),
            budget: snapshot.budget.and_then(|v| v.parse().ok()).unwrap_or(8),
            enabled: snapshot
                .harnesses
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| "codex,opencode".into())
                .split(',')
                .map(|s| s.trim().to_owned())
                .collect(),
        };
        Some(Self {
            home,
            inbox,
            receipts,
            policy,
        })
    }
}
