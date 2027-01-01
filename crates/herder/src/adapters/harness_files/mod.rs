//! MCP servers and skills of harnesses that keep them only in their own files: Codex and ZCode.
//!
//! The files stay the only list: herder reads them for `extension_list` and edits them for
//! `extension_set`. Decisions are pure functions over text (`codex_toml`, `zcode_json`,
//! `plan`); `apply` is the one place that reads and writes the disk.
pub mod apply;
mod codex_scope;
pub mod codex_skills;
pub mod codex_toml;
pub mod plan;
pub mod zcode_json;

use reqwest::Url;
use serde_json::{json, Value};
use std::path::PathBuf;

const TEXT_LIMIT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Harness {
    /// Codex 0.170: `$CODEX_HOME/config.toml`, `<project>/.codex/config.toml`.
    Codex,
    /// ZCode 4.2: `~/.zcode/cli/config.json`, `<project>/.zcode/config.json`.
    Zcode,
}

/// Where one instance keeps its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHarness {
    pub harness: Harness,
    /// The person's home folder: shared `.agents/skills` and herder's backups live there.
    pub home: PathBuf,
    /// `CODEX_HOME` of a Codex instance; the home folder of a ZCode instance.
    pub config_home: PathBuf,
}

impl FileHarness {
    pub fn codex(code_home: PathBuf, home: PathBuf) -> Self {
        Self {
            harness: Harness::Codex,
            home,
            config_home: code_home,
        }
    }

    pub fn zcode(home: PathBuf) -> Self {
        Self {
            harness: Harness::Zcode,
            home: home.clone(),
            config_home: home,
        }
    }
}

/// What the owner declares in `capabilities.extensions` for this harness.
pub fn capabilities(harness: Harness) -> Value {
    let transports = match harness {
        Harness::Codex | Harness::Zcode => json!(["stdio", "http"]),
    };
    let skill_actions = match harness {
        Harness::Codex => json!(["list", "add", "remove", "enable", "disable", "project_only"]),
        Harness::Zcode => json!(["list", "add", "remove"]),
    };
    json!({"extensions":{
        "mcp":{"scopes":["global","project"],"transports":transports,
            "actions":["list","add","remove","enable","disable"]},
        "skill":{"scopes":["global","project"],"actions":skill_actions}}})
}

/// One declared server as anyone may see it: never arguments, headers, environment or a path of a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    pub name: String,
    pub transport: &'static str,
    /// A program name or an origin.
    pub target: Option<String>,
    pub enabled: bool,
}

fn clipped(text: &str) -> String {
    text.chars().take(TEXT_LIMIT).collect()
}

fn origin(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

/// The visible part of a server: an origin of a URL, or the last step of a program path.
pub(crate) fn shape(name: &str, url: Option<&str>, command: Option<&str>) -> Server {
    let (transport, target) = match (url, command) {
        (Some(url), _) => ("http", origin(url)),
        (None, Some(program)) => (
            "stdio",
            program
                .split_whitespace()
                .next()
                .and_then(|p| p.rsplit('/').next())
                .map(clipped),
        ),
        (None, None) => ("unknown", None),
    };
    Server {
        name: name.to_owned(),
        transport,
        target,
        enabled: true,
    }
}

/// `{env:NAME}`: take the value from the harness's environment.
pub(crate) fn env_reference(value: &str) -> Option<&str> {
    let name = value.strip_prefix("{env:")?.strip_suffix('}')?;
    let plain = !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    plain.then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_never_carries_a_path_query_or_argument() {
        let remote = shape(
            "a",
            Some("https://u:p@mcp.example:8443/secret/path?token=1"),
            None,
        );
        assert_eq!(remote.target.as_deref(), Some("https://mcp.example:8443"));
        let local = shape("b", None, Some("/opt/bin/server --token=abc"));
        assert_eq!(
            (local.transport, local.target.as_deref()),
            ("stdio", Some("server"))
        );
        assert_eq!(shape("c", Some("not a url"), None).target, None);
    }

    #[test]
    fn only_plain_variable_names_are_references() {
        assert_eq!(env_reference("{env:MCP_TOKEN}"), Some("MCP_TOKEN"));
        for not in [
            "MCP_TOKEN",
            "{env:}",
            "{env:1A}",
            "{env:A-B}",
            "x{env:A}",
            "{env:A} ",
        ] {
            assert_eq!(env_reference(not), None, "{not}");
        }
    }

    #[test]
    fn both_harnesses_declare_every_action_for_servers_and_files_for_skills() {
        use crate::domain::extensions::{ExtensionCaps, ExtensionKind};
        for harness in [Harness::Codex, Harness::Zcode] {
            let caps = ExtensionCaps::declared(&capabilities(harness));
            let mcp = caps.kind(ExtensionKind::Mcp).unwrap();
            assert_eq!(mcp.actions, ["list", "add", "remove", "enable", "disable"]);
            assert_eq!(
                caps.kind(ExtensionKind::Skill).unwrap().scopes,
                ["global", "project"]
            );
        }
    }
}
