//! Pure Hermes AHAP profile decisions: advertised methods and the CLI job create model.
//! TS parity: `createSession` (`adapter.ts`) and the method set served by each route.

/// TS `createSession` CLI job model: `HERMES_HEALTH_MODEL` when non-empty, else the default.
pub(crate) fn create_model(env_model: Option<&str>) -> String {
    env_model
        .filter(|m| !m.is_empty())
        .unwrap_or("gpt-5.6-luna")
        .to_string()
}

/// Methods this route advertises. Both routes serve event subscription and polling.
pub(crate) fn advertised(gateway: bool) -> Vec<&'static str> {
    let mut names = vec![
        "init",
        "createSession",
        "getSession",
        "sendMessage",
        "listSessions",
        "findNamedSessions",
        "getSessionMessages",
        "getTranscript",
        "getRawTranscript",
        "isReady",
        "getExecutionProfile",
        "listModels",
        "respondPermission",
        "setPermissions",
        "recover",
        "forkSession",
        "resumeSession",
        "changeModel",
        "detach",
        "terminate",
        "subscribeEvents",
        "pollEvents",
    ];
    if gateway {
        names.extend([
            "getMessageAdmission",
            "getCoordinationMessageAdmission",
            "stopSession",
            "cancelTurn",
            "sendActiveMessage",
        ]);
    } else {
        names.extend(["stopSession", "cancelTurn"]);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_model_table() {
        for (env, expected) in [
            (None, "gpt-5.6-luna"),
            (Some(""), "gpt-5.6-luna"),
            (Some("m-1"), "m-1"),
            (Some(" m "), " m "),
        ] {
            assert_eq!(create_model(env), expected, "{env:?}");
        }
    }

    #[test]
    fn advertised_methods_table() {
        for gateway in [false, true] {
            let names = advertised(gateway);
            let unique: std::collections::HashSet<_> = names.iter().collect();
            assert_eq!(unique.len(), names.len(), "duplicates gateway={gateway}");
            for method in ["subscribeEvents", "pollEvents", "cancelTurn", "stopSession"] {
                assert!(names.contains(&method), "{method} gateway={gateway}");
            }
            assert_eq!(names.contains(&"sendActiveMessage"), gateway);
            assert_eq!(names.contains(&"getMessageAdmission"), gateway);
        }
    }
}
