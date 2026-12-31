//! Whether a request may name the local OpenCode session that calls this owner.
use herder::local_owner;
pub(crate) fn has_local_opencode_caller(
    owner: &local_owner::scoped_profile::OwnerProfile,
    kind: &str,
    node: &str,
    principal: &str,
) -> bool {
    // The header carries a session ID only, so it cannot select a remote node or owner.
    herder::adapters::profiles::profile(kind).http_binding && node == owner.node && principal == owner.principal
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod caller_profile_tests {
    use super::has_local_opencode_caller;
    use herder::local_owner::scoped_profile::OwnerProfile;

    fn profile(kind: &str, node: &str, principal: &str) -> OwnerProfile {
        serde_json::from_value(serde_json::json!({
            "kind": kind, "node": node, "principal": principal, "instance": kind,
            "executable": "/fixture/runner", "code_home": "/fixture", "cwd": "/fixture"
        }))
        .unwrap()
    }

    #[test]
    fn owner_request_limit_defaults_and_clamps_invalid_values() {
        use serde_json::json;
        let mut profile = json!({"kind":"codex","node":"local","principal":"owner","instance":"codex",
            "executable":"/fixture/runner","code_home":"/fixture","cwd":"/fixture"});
        assert_eq!(
            serde_json::from_value::<OwnerProfile>(profile.clone())
                .unwrap()
                .request_limit,
            8
        );
        profile["request_limit"] = json!(2);
        assert_eq!(
            serde_json::from_value::<OwnerProfile>(profile.clone())
                .unwrap()
                .request_limit,
            2
        );
        for (value, expected) in [
            (json!(0), 8),
            (json!(9), 9),
            (json!(999), 64),
            (json!("4"), 8),
            (json!(-1), 8),
            (json!(null), 8),
        ] {
            profile["request_limit"] = value;
            assert_eq!(
                serde_json::from_value::<OwnerProfile>(profile.clone())
                    .unwrap()
                    .request_limit,
                expected
            );
        }
    }

    #[test]
    fn codex_primary_uses_only_the_same_owner_and_node_opencode_binding() {
        let codex = profile("codex", "local", "owner");
        let opencode = profile("opencode", "local", "owner");
        for (owner, kind, node, principal, expected) in [
            (&codex, "codex", "local", "owner", false),
            (&codex, "zcode", "local", "owner", false),
            (&codex, "chatgpt", "local", "owner", false),
            (&codex, "opencode", "remote", "owner", false),
            (&codex, "opencode", "local", "other", false),
            (&codex, "opencode", "local", "owner", true),
            (&opencode, "opencode", "local", "owner", true),
        ] {
            assert_eq!(has_local_opencode_caller(owner, kind, node, principal), expected);
        }
    }
}

