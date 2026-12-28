use std::{ffi::OsString, path::PathBuf};

#[derive(Default)]
pub(super) struct Snapshot {
    pub home: Option<OsString>,
    pub cwd: Option<PathBuf>,
    pub receipts_dir: Option<OsString>,
}

impl Snapshot {
    pub fn read() -> Self {
        Self {
            home: std::env::var_os("HOME"),
            cwd: std::env::current_dir().ok(),
            receipts_dir: std::env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR"),
        }
    }
}

pub(super) struct Config {
    pub home: PathBuf,
    pub receipts: PathBuf,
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
        let receipts =
            path(snapshot.receipts_dir, root.join("autopilot-live")).join("receipts.json");
        Some(Self { home, receipts })
    }
}
