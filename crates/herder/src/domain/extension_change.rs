//! One change an agent asks for: attach, detach, switch on or off an MCP server or a skill.
//!
//! Everything here is a decision on values; the adapter owns the harness files or pages.
use super::extensions::{valid_project, ExtensionCaps, ExtensionKind, ExtensionScope};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const SKILL_LIMIT: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionAction {
    Add,
    Remove,
    Enable,
    Disable,
    ProjectOnly,
}

impl ExtensionAction {
    pub fn key(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::ProjectOnly => "project_only",
        }
    }
}

/// Either a remote server (`url`) or a local one (`command`).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpServer {
    /// Address of a remote server, http or https.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// HTTP headers of a remote server. Prefer a reference such as `{env:NAME}` to a token itself.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Program and arguments of a local server.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Environment of a local server. Prefer `{env:NAME}` to a secret itself.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub environment: BTreeMap<String, String>,
    /// Working directory of a local server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Headers, environment and arguments may be secret, so logs only see the shape.
impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.url.is_some() {
            "McpServer(http)"
        } else {
            "McpServer(stdio)"
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExtensionChange {
    pub change: ExtensionAction,
    pub kind: ExtensionKind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<McpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default)]
    pub force: bool,
}

impl ExtensionChange {
    pub fn scope(&self) -> ExtensionScope {
        if self.project.is_some() {
            ExtensionScope::Project
        } else {
            ExtensionScope::Global
        }
    }
}

/// Also the name of a directory, so it can never leave the skills folder.
fn valid_name(kind: ExtensionKind, action: ExtensionAction, name: &str) -> bool {
    let letters = |extra: &str| {
        name.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && match kind {
            ExtensionKind::Skill if action == ExtensionAction::ProjectOnly => letters("-_"),
            ExtensionKind::Mcp => letters("-_."),
            ExtensionKind::Skill if action != ExtensionAction::Add => letters("-_:"),
            ExtensionKind::Skill => letters("-_"),
        }
}

fn valid_server(server: &McpServer) -> bool {
    let local = !server.environment.is_empty() || server.cwd.is_some();
    match &server.url {
        Some(url) => {
            (url.starts_with("https://") || url.starts_with("http://"))
                && !url.chars().any(|c| c.is_control() || c.is_whitespace())
                && server.command.is_empty()
                && !local
        }
        None => {
            server.headers.is_empty()
                && server
                    .command
                    .first()
                    .is_some_and(|program| !program.trim().is_empty())
        }
    }
}

/// A skill file opens with a YAML header that carries this very name and a description.
fn valid_skill(name: &str, content: &str) -> bool {
    let header = content
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---"))
        .and_then(|(header, _)| serde_yaml_ng::from_str::<serde_json::Value>(header).ok());
    content.len() <= SKILL_LIMIT
        && header.is_some_and(|header| {
            header["name"] == name
                && header["description"]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
        })
}

/// What the harness declares decides; the code tells the agent what to change in its call.
pub fn plan_change(caps: &ExtensionCaps, change: &ExtensionChange) -> Result<(), &'static str> {
    if change.change == ExtensionAction::ProjectOnly
        && (change.kind != ExtensionKind::Skill || change.project.is_none())
    {
        return Err("skill_and_project_required");
    }
    let Some(support) = caps.kind(change.kind) else {
        return Err("not_declared");
    };
    if !support
        .actions
        .iter()
        .any(|action| action == change.change.key())
    {
        return Err("action_unsupported");
    }
    let (scope, refusal) = match change.project {
        Some(_) => ("project", "only_global_scope_supported"),
        None => ("global", "project_required"),
    };
    if !support.scopes.iter().any(|declared| declared == scope) {
        return Err(refusal);
    }
    if change
        .project
        .as_deref()
        .is_some_and(|project| !valid_project(project))
    {
        return Err("project_must_be_an_absolute_directory");
    }
    // Only an adapter that resolves a saved MCP by display name may accept this form.
    let display_name = support.enable_by_display_name
        && change.kind == ExtensionKind::Mcp
        && change.change == ExtensionAction::Enable;
    let valid = if display_name {
        change.name.len() <= 256
            && !change.name.trim().is_empty()
            && !change.name.chars().any(char::is_control)
    } else {
        valid_name(change.kind, change.change, &change.name)
    };
    if !valid {
        return Err("invalid_name");
    }
    let wanted = match (change.change, change.kind) {
        (ExtensionAction::Add, ExtensionKind::Mcp) => (true, false),
        (ExtensionAction::Add, ExtensionKind::Skill) => (false, true),
        _ => (false, false),
    };
    match (wanted, &change.server, &change.content) {
        ((true, _), None, _) => Err("server_required"),
        ((_, true), _, None) => Err("content_required"),
        ((false, _), Some(_), _) => Err("server_not_expected"),
        ((_, false), _, Some(_)) => Err("content_not_expected"),
        (_, Some(server), _) if !valid_server(server) => Err("server_needs_url_or_command"),
        (_, _, Some(content)) if !valid_skill(&change.name, content) => {
            Err("skill_header_needs_name_and_description")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "extension_change_tests.rs"]
mod tests;
