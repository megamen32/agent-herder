use super::*;
use serde_json::json;
use crate::domain::harness_caps::HarnessCaps;

#[test]
fn launcher_settings_legacy_and_explicit_false_round_trip() {
    let mut settings = parse(
        json!({"version":1,"enabled":true,"sessions":[]}),
        &Defaults::default(),
    )
    .unwrap();
    assert!(settings.enabled);
    settings.recover_on_failure = false;
    settings = settings
        .update(json!({"enabled": false}).as_object().unwrap())
        .unwrap();
    let reopened = parse(
        serde_json::to_value(&settings).unwrap(),
        &Defaults::default(),
    )
    .unwrap();
    assert!(!reopened.enabled);
    assert!(!reopened.recover_on_failure);
    assert!(reopened.recover_on_disconnect);
}

#[test]
fn launcher_settings_priority_quota_and_aliases() {
    let mut settings = Defaults::default().settings();
    let caps = HarnessCaps { quota_fallback: true, ..Default::default() };
    settings
        .set_harness("zcode", false, "2026-01-01T00:00:00Z")
        .unwrap();
    settings
        .set_session("zcode", "s", "/old", true, "2026-01-02T00:00:00Z")
        .unwrap();
    settings
        .set_session("zcode", "s", "/new", false, "2026-01-02T00:00:00Z")
        .unwrap();
    settings
        .set_harness_quota(&caps, "zcode", Some(true), Some(true), "2026-01-01T00:00:00Z")
        .unwrap();
    settings
        .set_session_quota(
            &caps, "zcode",
            "s",
            "/new",
            Some(false),
            Some(false),
            "2026-01-01T00:00:00Z",
        )
        .unwrap();
    let effective = settings.effective(&caps, "zcode", "s", "/new", true).unwrap();
    assert_eq!(
        (effective.enabled, effective.source),
        (false, Source::Session)
    );
    assert_eq!(
        (
            effective.wait_for_quota,
            effective.fallback_for_quota,
            effective.quota_source
        ),
        (false, false, Source::Session)
    );
    settings
        .set_session_quota(&caps, "zcode", "s", "/new", None, None, "2026-01-01T00:00:00Z")
        .unwrap();
    assert!(
        settings
            .effective(&caps, "zcode", "s", "/new", true)
            .unwrap()
            .fallback_for_quota
    );
    assert_eq!(settings.migrate_workspace("zcode", "s", "/new").unwrap(), 2);
    assert!(!settings.sessions[0].enabled);
}

#[test]
fn launcher_settings_codex_fallback_and_validation() {
    let mut settings = Defaults::default().settings();
    assert!(settings
        .set_harness_quota(&HarnessCaps::default(), "codex", Some(true), Some(true), "2026-01-01T00:00:00Z")
        .is_err());
    settings.fallback_for_quota = true;
    assert!(
        !settings
            .effective(&HarnessCaps::default(), "codex", "s", "/a", false)
            .unwrap()
            .fallback_for_quota
    );
    assert!(parse(
        json!({"version":8,"enabled":true,"sessions":[],"harnesses":[],"inventoryWindowHours":0}),
        &Defaults::default()
    )
    .is_err());
}
