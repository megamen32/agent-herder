use super::config::{Config, Snapshot};
use std::path::PathBuf;

#[test]
fn outbox_config_preserves_defaults_and_overrides() {
    for (grace, budget, harnesses, expected_grace, expected_budget, expected_harnesses) in [
        (None, None, None, 60_000, 8, vec!["codex", "opencode"]),
        (
            Some("0"),
            Some("3"),
            Some(" a, b,,"),
            0,
            3,
            vec!["a", "b", "", ""],
        ),
        (
            Some("-1"),
            Some("bad"),
            Some("   "),
            60_000,
            8,
            vec!["codex", "opencode"],
        ),
    ] {
        let snapshot = Snapshot {
            home: Some("/home/user".into()),
            cwd: Some("/work".into()),
            grace: grace.map(Into::into),
            budget: budget.map(Into::into),
            harnesses: harnesses.map(Into::into),
            ..Default::default()
        };
        let config = Config::parse(snapshot).unwrap();
        assert_eq!(
            (config.policy.grace, config.policy.budget),
            (expected_grace, expected_budget)
        );
        assert_eq!(config.policy.enabled, expected_harnesses);
        assert_eq!(
            config.inbox,
            PathBuf::from("/home/user/.local/state/agent-herder/deferred-messages.json")
        );
        assert_eq!(
            config.receipts,
            PathBuf::from("/home/user/.local/state/agent-herder/autopilot-live/receipts.json")
        );
    }
}

#[test]
fn outbox_config_paths_and_missing_home() {
    assert!(Config::parse(Snapshot::default()).is_none());
    for (inbox, cwd, expected) in [
        (Some("relative/file"), Some("/work"), "/work/relative/file"),
        (Some("/absolute/file"), None, "/absolute/file"),
        (Some("./a//b/"), Some("/work"), "/work/a/b/"),
        (Some("//host//file"), None, "//host/file"),
        (
            Some(""),
            Some("/work"),
            "/h/.local/state/agent-herder/deferred-messages.json",
        ),
        (
            Some("relative"),
            None,
            "/h/.local/state/agent-herder/deferred-messages.json",
        ),
    ] {
        let config = Config::parse(Snapshot {
            home: Some("/h".into()),
            cwd: cwd.map(Into::into),
            inbox: inbox.map(Into::into),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(config.inbox, PathBuf::from(expected));
    }
}
