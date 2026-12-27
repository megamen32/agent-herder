//! Remove the owner's private service credentials at a harness spawn boundary.
//! Ordinary ambient environment, provider configuration and harness MCP credentials remain intact.
use std::process::Command;

const OWNER_CREDENTIALS: &[&str] = &[
    "AGENT_HERDER_AUTOPILOT_JUDGE_TOKEN",
    "AGENT_HERDER_AUTOPILOT_JUDGE_TOKEN_FILE",
    "AGENT_HERDER_BROWSER_WORKER_TOKEN",
    "AGENT_HERDER_CHAT_INTRO_TOKEN",
    "AGENT_HERDER_DISARM_TOKEN",
    "AGENT_HERDER_DOT_ACCESS_TOKEN_FILE",
    "AGENT_HERDER_EMBEDDING_TOKEN",
    "AGENT_HERDER_EMBEDDING_TOKEN_FILE",
    "AGENT_HERDER_GITHUB_WEBHOOK_SECRET_FILE",
    "AGENT_HERDER_GLM_TOKEN_FILE",
    "AGENT_HERDER_HTTP_TOKEN",
    "AGENT_HERDER_QDRANT_TOKEN_FILE",
    "AGENT_HERDER_UNFINISHED_JUDGE_TOKEN",
    "AGENT_HERDER_UNFINISHED_JUDGE_TOKEN_FILE",
    "AGENT_HERDER_WHISPER_SECRET",
    "HERDER_TOKEN",
];

pub(crate) fn strip_owner_credentials(command: &mut Command) {
    for name in OWNER_CREDENTIALS {
        command.env_remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_only_owner_credentials() {
        let mut command = Command::new("fixture");
        for name in OWNER_CREDENTIALS {
            command.env(name, "synthetic-only");
        }
        for name in ["PATH", "HTTPS_PROXY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "AGENT_HERDER_MCP_TOKEN", "HERDER_MCP_TOKEN"] {
            command.env(name, "synthetic-provider");
        }
        strip_owner_credentials(&mut command);
        let entries: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        for name in OWNER_CREDENTIALS {
            assert!(matches!(entries.get(std::ffi::OsStr::new(name)), Some(None)));
        }
        for name in ["PATH", "HTTPS_PROXY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "AGENT_HERDER_MCP_TOKEN", "HERDER_MCP_TOKEN"] {
            assert!(entries.get(std::ffi::OsStr::new(name)).is_some_and(Option::is_some));
        }
    }
}
