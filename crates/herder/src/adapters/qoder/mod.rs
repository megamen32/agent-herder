//! Reads the selected Qoder profile's native projects/<project>/<id>.jsonl.
use herder::domain::address::{InstanceRef, SessionAddress};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use herder::application::scoped_stop::mcp_read::ScopedMessageReader;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader},
    path::PathBuf,
};

pub struct QoderReader {
    pub instance: InstanceRef,
    /// The Qoder profile directory containing projects/.
    pub profile: PathBuf,
}

impl QoderReader {
    /// Archive parser for a preselected profile; the POSIX owner adapter's
    /// scoped authorization remains in its separate trait implementation.
    pub fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        if address.instance != self.instance || address.native_session_id.is_empty() {
            return Err(());
        }
        let filename = format!("{}.jsonl", address.native_session_id);
        let mut source = None;
        let mut partial = false;
        for project in fs::read_dir(self.profile.join("projects")).map_err(|_| ())? {
            let project = project.map_err(|_| ())?;
            if !project.file_type().map_err(|_| ())?.is_dir() {
                continue;
            }
            let Ok(files) = fs::read_dir(project.path()) else {
                partial = true;
                continue;
            };
            for file in files {
                let file = file.map_err(|_| ())?;
                if file.file_name() == OsStr::new(&filename)
                    && file.file_type().map_err(|_| ())?.is_file()
                    && source.replace(file.path()).is_some()
                {
                    return Err(());
                }
            }
        }
        let file = fs::File::open(source.ok_or(())?).map_err(|_| ())?;
        let mut messages = Vec::new();
        for (index, line) in BufReader::new(file).lines().enumerate() {
            let line = line.map_err(|_| ())?;
            if line.is_empty() {
                continue;
            }
            let Ok(row) = serde_json::from_str::<Value>(&line) else {
                partial = true;
                continue;
            };
            if let Some(msg) = Self::message(&row, &address.native_session_id, index) {
                messages.push(msg);
            }
        }
        Ok(
            json!({"messages": messages, "partial":partial, "next_cursor": null, "backwards_cursor":null}),
        )
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl ScopedMessageReader for QoderReader {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        QoderReader::read_messages(self, address)
    }
}

impl QoderReader {
    pub(crate) fn message(row: &Value, session: &str, index: usize) -> Option<Value> {
        let message = &row["message"];
        let role = message["role"].as_str().or_else(|| row["type"].as_str());
        if !matches!(role, Some("user" | "assistant")) {
            return None;
        }
        let content = &message["content"];
        let text = match content {
            Value::String(text) => text.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join(" "),
            _ => return None,
        };
        (!text.is_empty()).then(|| {
            let id = row["uuid"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{}:{}", session, index + 1));
            json!({"id":id, "role":role,"text":text})
        })
    }
}
