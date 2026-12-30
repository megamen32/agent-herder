//! The environment an AHAP runner starts with. The runner starts from a clean
//! environment: only its configured variables, plus the herder runtime settings
//! that the service itself was started with, so a drop-in on the service unit
//! reaches the owner process that applies it.

/// Herder runtime settings that every runner inherits from the herder process.
/// A value configured for the runner itself wins.
pub(super) const INHERITED: [&str; 15] = [
    // A runner has a HOME of its own, so it cannot find these two by itself (`current`).
    "AGENT_HERDER_CHANNEL_DIR",
    "AGENT_HERDER_RUNTIME_SETTINGS_PATH",
    "AGENT_HERDER_HUMAN_STOP_STORE",
    // The GPT Admin link and the settings of chats that work through commands they write (`chatgpt::text_run`).
    "AGENT_HERDER_FLEET_CREDENTIAL_PIN",
    "AGENT_HERDER_FLEET_MESH_CONFIG",
    "AGENT_HERDER_TEXT_RUN_USER",
    "AGENT_HERDER_TEXT_RUN_GAP_S",
    "AGENT_HERDER_TEXT_RUN_PER_HOUR",
    "AGENT_HERDER_TEXT_RUN_LOCAL_SHELL",
    "AGENT_HERDER_TEXT_RUN_BLOCK_LIMIT_S",
    "AGENT_HERDER_TEXT_RUN_STALL_S",
    "AGENT_HERDER_TEXT_RUN_GH",
    "AGENT_HERDER_STALL_WATCHDOG",
    "AGENT_HERDER_CHATGPT_AUTO_CONTINUE",
    "AGENT_HERDER_CHATGPT_AUTO_CONTINUE_LIMIT",
];

/// Edge: a setting as this process uses it. The mail folder and the settings document are named even when herder
/// itself finds them by default.
pub(super) fn current(name: &str) -> Option<String> {
    use crate::{application::coordination::channel_store::ChannelStore, workflows::autopilot::settings};
    let path = match name {
        "AGENT_HERDER_CHANNEL_DIR" => ChannelStore::from_env()?.root().to_owned(),
        "AGENT_HERDER_RUNTIME_SETTINGS_PATH" => settings::document_path()?,
        _ => return std::env::var(name).ok(),
    };
    // The runner has a working directory of its own.
    std::path::absolute(path).ok()?.into_os_string().into_string().ok()
}

/// The configured variables followed by every inherited setting the runner's
/// configuration does not already set.
pub(super) fn forwarded(
    configured: &[(String, String)],
    lookup: impl Fn(&str) -> Option<String>,
) -> Vec<(String, String)> {
    let inherited = INHERITED
        .iter()
        .filter(|name| !configured.iter().any(|(key, _)| key == *name))
        .filter_map(|name| lookup(name).map(|value| ((*name).to_owned(), value)));
    configured.iter().cloned().chain(inherited).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(k: &str, v: &str) -> (String, String) {
        (k.into(), v.into())
    }

    #[test]
    fn inherits_runtime_settings_the_config_does_not_set() {
        let configured = vec![pair("HOME", "/h"), pair("AGENT_HERDER_STALL_WATCHDOG", "[]")];
        let env = forwarded(&configured, |name| match name {
            "AGENT_HERDER_STALL_WATCHDOG" => Some("auto".into()),
            "AGENT_HERDER_CHATGPT_AUTO_CONTINUE" => Some("all".into()),
            _ => None,
        });
        assert_eq!(
            env,
            vec![
                pair("HOME", "/h"),
                pair("AGENT_HERDER_STALL_WATCHDOG", "[]"),
                pair("AGENT_HERDER_CHATGPT_AUTO_CONTINUE", "all"),
            ]
        );
    }

    #[test]
    fn the_human_stop_store_path_reaches_the_runner_as_the_ts_store_uses_it() {
        let env = forwarded(&[], |name| match name {
            "AGENT_HERDER_HUMAN_STOP_STORE" => Some("/srv/stops.json".into()),
            _ => None,
        });
        assert_eq!(env, vec![pair("AGENT_HERDER_HUMAN_STOP_STORE", "/srv/stops.json")]);
        let configured = [pair("AGENT_HERDER_HUMAN_STOP_STORE", "/own.json")];
        let own = forwarded(&configured, |name| {
            (name == "AGENT_HERDER_HUMAN_STOP_STORE").then(|| "/herder.json".to_owned())
        });
        assert_eq!(own, vec![pair("AGENT_HERDER_HUMAN_STOP_STORE", "/own.json")]);
    }

    #[test]
    fn passes_nothing_else_from_the_herder_process() {
        let env = forwarded(&[], |name| Some(format!("{name}-value")));
        assert_eq!(env.len(), INHERITED.len());
        assert!(env.iter().all(|(key, _)| INHERITED.contains(&key.as_str())));
        for name in ["AGENT_HERDER_TEXT_RUN_LOCAL_SHELL", "AGENT_HERDER_TEXT_RUN_BLOCK_LIMIT_S", "AGENT_HERDER_TEXT_RUN_STALL_S", "AGENT_HERDER_TEXT_RUN_GH"] {
            assert!(env.iter().any(|(key, _)| key == name), "{name} reaches the runner");
        }
    }
}
