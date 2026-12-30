//! Local configuration for the OpenCode shared-memory plugin.
use std::path::{Path, PathBuf};

const PLUGIN: &str = include_str!("../../../../../integrations/opencode/memory-brief.js");

pub(crate) fn path(config_home: &Path) -> PathBuf {
    config_home
        .join("opencode")
        .join("plugins")
        .join("agent-herder-memory-brief.js")
}

pub(crate) fn source(herder: &str, memory: &str) -> serde_json::Result<String> {
    Ok(format!(
        "const installedHerderBinary = {};\nconst installedMemoryRoot = {};\n{PLUGIN}",
        serde_json::to_string(herder)?,
        serde_json::to_string(memory)?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_lives_in_the_global_config_plugins_directory() {
        assert_eq!(
            path(Path::new("/test/config")),
            Path::new("/test/config/opencode/plugins/agent-herder-memory-brief.js"),
        );
    }

    #[test]
    fn embeds_both_paths_as_escaped_javascript_strings() {
        let script = source("/test/bin\"name", "/test/memory\nsubdir").unwrap();
        assert!(script.starts_with(concat!(
            "const installedHerderBinary = \"/test/bin\\\"name\";\n",
            "const installedMemoryRoot = \"/test/memory\\nsubdir\";\n",
        )));
        assert!(script.ends_with(PLUGIN));
    }
}
