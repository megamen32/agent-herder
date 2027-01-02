//! Local profile conventions and migration tools at the hook boundary.

pub mod cli;
pub(crate) mod legacy;
mod migration;
pub mod inventory;

use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Codex,
    Claude,
}

impl Profile {
    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
    /// The account place used by the legacy guard; other profiles opt in.
    pub(crate) fn default_account_place(self) -> Option<&'static str> {
        match self {
            Self::Codex => Some("codex-local"),
            Self::Claude => None,
        }
    }

    /// Some wire formats carry replacements as tool decisions instead.
    pub(crate) fn requires_tool_decisions(self) -> bool {
        self == Self::Codex
    }

    pub fn directory(self, home: &Path) -> PathBuf {
        let (var, sub) = match self {
            Self::Codex => ("CODEX_HOME", ".codex"),
            Self::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
        };
        std::env::var_os(var)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(sub))
    }

    pub fn files(self, root: &Path) -> Vec<PathBuf> {
        match self {
            Self::Codex => vec![root.join("hooks.json")],
            Self::Claude => ["settings.json", "settings.local.json"]
                .map(|file| root.join(file))
                .into(),
        }
    }
}

pub(crate) fn detect(input: &Value, claude_env: bool, codex_env: bool) -> Profile {
    // A nested harness inherits its parent's environment variables; prefer
    // fields and transcript layout over the environment.
    if input.get("turn_id").is_some() || input.get("thread_id").is_some() {
        return Profile::Codex;
    }
    if let Some(path) = input["transcript_path"].as_str() {
        if path
            .rsplit('/')
            .next()
            .is_some_and(|file| file.starts_with("rollout-"))
        {
            return Profile::Codex;
        }
        if path.contains("/projects/") {
            return Profile::Claude;
        }
    }
    if input.get("prompt_id").is_some() || claude_env && !codex_env {
        Profile::Claude
    } else {
        Profile::Codex
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn profile_capabilities_and_user_files() {
        let home = Path::new("/fixture");
        assert_eq!(Profile::Codex.id(), "codex");
        assert_eq!(Profile::Codex.files(home), [home.join("hooks.json")]);
        assert_eq!(Profile::Codex.default_account_place(), Some("codex-local"));
        assert!(Profile::Codex.requires_tool_decisions());
        assert_eq!(Profile::Claude.id(), "claude");
        assert_eq!(
            Profile::Claude.files(home),
            [home.join("settings.json"), home.join("settings.local.json")]
        );
        assert_eq!(Profile::Claude.default_account_place(), None);
        assert!(!Profile::Claude.requires_tool_decisions());
    }

    #[test]
    fn payload_overrides_inherited_environment() {
        assert_eq!(
            detect(&json!({"thread_id":"thread"}), true, false),
            Profile::Codex
        );
        assert_eq!(
            detect(&json!({"prompt_id":"prompt"}), false, true),
            Profile::Claude
        );
        assert_eq!(detect(&json!({}), true, false), Profile::Claude);
        assert_eq!(detect(&json!({}), true, true), Profile::Codex);
    }
}
