//! The environment an AHAP runner starts with. The runner starts from a clean
//! environment: only its configured variables, plus the herder runtime settings
//! that the service itself was started with, so a drop-in on the service unit
//! reaches the owner process that applies it.

/// Herder runtime settings that every runner inherits from the herder process.
/// A value configured for the runner itself wins.
pub(super) const INHERITED: [&str; 3] = [
    "AGENT_HERDER_STALL_WATCHDOG",
    "AGENT_HERDER_CHATGPT_AUTO_CONTINUE",
    "AGENT_HERDER_CHATGPT_AUTO_CONTINUE_LIMIT",
];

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
    fn passes_nothing_else_from_the_herder_process() {
        let env = forwarded(&[], |name| Some(format!("{name}-value")));
        assert_eq!(env.len(), INHERITED.len());
        assert!(env.iter().all(|(key, _)| INHERITED.contains(&key.as_str())));
    }
}
