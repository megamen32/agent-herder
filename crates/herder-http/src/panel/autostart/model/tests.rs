//! Table-driven tests of the pure settings rules. No I/O, no clock, no environment.
use super::*;

const NOW: &str = "2026-12-19T10:00:00.000Z";
const LATER: &str = "2026-12-19T11:00:00.000Z";

fn no_env(_: &str) -> Option<String> {
    None
}

fn file() -> File {
    defaults(&no_env)
}

fn session(cwd: &str) -> Target {
    target("zcode", "s1", cwd).expect("valid target")
}
#[test]
fn normalize_cwd_table() {
    let cases = [
        ("/a/b", "/a/b"),
        ("/a//b/./c", "/a/b/c"),
        ("/a/b/../c", "/a/c"),
        ("/../a", "/a"),
        ("/a/b/", "/a/b/"),
        ("/", "/"),
        ("a/../..", ".."),
        ("a/..", "."),
        ("  /x  ", "/x"),
    ];
    for (raw, expected) in cases {
        assert_eq!(normalize_cwd(raw), Ok(expected.to_owned()), "raw {raw:?}");
    }
    assert!(normalize_cwd("   ").is_err());
}
#[test]
fn query_cwd_defaults_to_root() {
    assert_eq!(query_cwd(None), "/");
    assert_eq!(query_cwd(Some("")), "/");
    assert_eq!(query_cwd(Some("/w")), "/w");
}
#[test]
fn known_harness_table() {
    assert_eq!(known_harness("codex"), Ok("codex"));
    assert_eq!(known_harness("fast-agent"), Ok("fast-agent"));
    assert_eq!(
        known_harness("browser-chat"),
        Err(invalid(UNSUPPORTED_HARNESS))
    );
}
#[test]
fn defaults_follow_environment_flags() {
    let env = |key: &str| match key {
        "AGENT_HERDER_UNFINISHED_AUTOSTART" => Some("false".to_owned()),
        "AGENT_HERDER_UNFINISHED_WATCHDOG" => Some("true".to_owned()),
        "AGENT_HERDER_UNFINISHED_INVENTORY_HOURS" => Some("12".to_owned()),
        "AGENT_HERDER_AUTOPILOT_JUDGE_MODEL" => Some("  ".to_owned()),
        _ => None,
    };
    let base = defaults(&no_env);
    assert!(base.enabled && base.recover_on_failure && !base.watchdog_enabled);
    assert_eq!(base.inventory_window_hours, 48);
    assert_eq!(base.autopilot_judge_model, "MiniMax-M3");
    let set = defaults(&env);
    assert!(!set.enabled);
    assert!(set.watchdog_enabled);
    assert_eq!(set.inventory_window_hours, 12);
    assert_eq!(set.autopilot_judge_model, "MiniMax-M3");
    assert_eq!(set.version, 8);
}
#[test]
fn parse_file_overlays_defaults_and_forces_version_8() {
    let persisted = json!({"version": 3, "enabled": false, "waitForQuota": true, "sessions": [],
        "harnesses": [{"harness": "zcode", "enabled": true, "updatedAt": NOW}]});
    let parsed = parse_file(&no_env, &persisted).expect("parses");
    assert_eq!(parsed.version, 8);
    assert!(!parsed.enabled && parsed.wait_for_quota);
    assert!(parsed.recover_on_failure, "missing field takes its default");
    assert_eq!(parsed.harnesses.len(), 1);
    assert_eq!(parse_file(&no_env, &json!([])), Err(Failure::Unavailable));
    assert_eq!(
        parse_file(&no_env, &json!({"enabled": "yes"})),
        Err(Failure::Unavailable)
    );
}
#[test]
fn live_recovery_window_changes_keep_the_inclusive_cutoff() {
    const MINUTE: u64 = 60_000;
    for (previous, next, prior_cutoff, time, expected) in [
        (60, 90, None, 100, Some(40)),
        (90, 30, Some(40), 120, Some(90)),
        (30, 240, Some(90), 119, Some(90)), // a backward clock cannot reopen older work
        (60, 60, Some(40), 120, Some(40)),  // unrelated/repeated edits don't move it
        (60, 90, None, 10, None),          // no effective cutoff before the epoch
    ] {
        let mut settings = file();
        settings.recover_within_minutes = next;
        settings.recovery_not_before_ms = prior_cutoff.map(|minutes| minutes * MINUTE);
        let changed = preserve_recovery_cutoff(settings, previous, time * MINUTE);
        let saved = serde_json::to_value(changed).unwrap();
        assert_eq!(
            parse_file(&no_env, &saved).unwrap().recovery_not_before_ms,
            expected.map(|minutes| minutes * MINUTE)
        );
    }
}

#[test]
fn recovery_age_limit_is_an_hour_until_the_owner_changes_it() {
    let old_file = json!({"version": 8, "enabled": true, "sessions": []});
    let saved = parse_file(&no_env, &old_file).expect("parses");
    assert_eq!(saved.recover_within_minutes, 60);
    let put = |body: Value| match parse_global(&body).expect("valid edit") {
        GlobalPut::Options(options) => set_global(saved.clone(), &options),
        GlobalPut::Runtime(runtime) => set_runtime(saved.clone(), &runtime),
    };
    assert_eq!(put(json!({"recoverWithinMinutes": 15})).recover_within_minutes, 15);
    let mut whole_form = runtime_body();
    assert_eq!(put(whole_form.clone()).recover_within_minutes, 60);
    whole_form["recoverWithinMinutes"] = json!(240);
    assert_eq!(put(whole_form).recover_within_minutes, 240);
    for wrong in [json!(0), json!(2881), json!(1.5)] {
        assert_eq!(
            parse_global(&json!({"recoverWithinMinutes": wrong})),
            Err(invalid("recoverWithinMinutes must be an integer from 1 to 2880"))
        );
    }
}
#[test]
fn parse_json_table() {
    assert_eq!(parse_json(b""), Ok(json!({})));
    assert_eq!(parse_json(b"  \n"), Ok(json!({})));
    assert_eq!(
        parse_json(br#"{"enabled":true}"#),
        Ok(json!({"enabled": true}))
    );
    assert!(matches!(parse_json(b"{"), Err(Failure::Invalid(_))));
}
#[test]
fn parse_global_chooses_form_by_runtime_keys() {
    let options = json!({"enabled": false});
    assert_eq!(
        parse_global(&options),
        Ok(GlobalPut::Options(GlobalOptions {
            enabled: Some(false),
            wait_for_quota: None,
            fallback_for_quota: None,
            recover_within_minutes: None,
        }))
    );
    assert_eq!(
        parse_global(&json!({})),
        Err(invalid("enabled or waitForQuota is required"))
    );
    assert_eq!(
        parse_global(&json!({"enabled": 1})),
        Err(invalid("enabled and waitForQuota must be booleans"))
    );
    assert_eq!(
        parse_global(&json!({"enabled": true, "watchdogEnabled": true})),
        Err(invalid(RUNTIME_REQUIRED))
    );
}

fn runtime_body() -> Value {
    json!({
        "enabled": true,
        "pinActiveSessions": true,
        "rolloverExpiredCache": false,
        "movePinnedOnRollover": false,
        "inventoryWindowHours": 48,
        "evidenceMessageCount": 20,
        "watchdogEnabled": false,
        "watchdogIntervalSeconds": 10,
        "stalledTurnMinutes": 2,
        "judgeModel": " judge ",
        "autopilotJudgeModel": "auto",
    })
}
#[test]
fn runtime_bounds_table() {
    let with = |key: &str, value: Value| {
        let mut body = runtime_body();
        body[key] = value;
        parse_global(&body)
    };
    let cases: Vec<(&str, Value, bool)> = vec![
        ("inventoryWindowHours", json!(0), false),
        ("inventoryWindowHours", json!(1), true),
        ("inventoryWindowHours", json!(2160), true),
        ("inventoryWindowHours", json!(2161), false),
        ("inventoryWindowHours", json!(1.5), false),
        ("evidenceMessageCount", json!(1), false),
        ("evidenceMessageCount", json!(2), true),
        ("evidenceMessageCount", json!(200), true),
        ("evidenceMessageCount", json!(201), false),
        ("watchdogIntervalSeconds", json!(4), false),
        ("watchdogIntervalSeconds", json!(300), true),
        ("stalledTurnMinutes", json!(0), false),
        ("stalledTurnMinutes", json!(120), true),
        ("judgeModel", json!("   "), false),
    ];
    for (key, value, ok) in cases {
        assert_eq!(with(key, value.clone()).is_ok(), ok, "{key}={value}");
    }
    let parsed = parse_global(&runtime_body()).expect("valid runtime");
    let GlobalPut::Runtime(runtime) = parsed else {
        panic!("expected runtime form");
    };
    assert_eq!(runtime.judge_model, "judge", "judge model is trimmed");
}
#[test]
fn parse_change_table() {
    let cases: Vec<(Value, bool, Result<Change, Failure>)> = vec![
        (
            json!({"enabled": true}),
            false,
            Ok(Change {
                enabled: Some(true),
                ..Change::default()
            }),
        ),
        (
            json!({"waitForQuota": null}),
            false,
            Ok(Change {
                wait: Some(None),
                ..Change::default()
            }),
        ),
        (
            json!({"waitForQuota": true, "fallbackForQuota": null}),
            false,
            Ok(Change {
                wait: Some(Some(true)),
                ..Change::default()
            }),
        ),
        (json!({}), false, Err(invalid(HARNESS_REQUIRED))),
        (
            json!({"enabled": true}),
            true,
            Err(invalid(SESSION_REQUIRED)),
        ),
        (
            json!({"enabled": true, "cwd": " "}),
            true,
            Err(invalid(SESSION_REQUIRED)),
        ),
        (
            json!({"enabled": "no"}),
            false,
            Err(invalid("enabled must be a boolean")),
        ),
        (
            json!({"waitForQuota": "x"}),
            false,
            Err(invalid("waitForQuota must be a boolean or null")),
        ),
        (
            json!({"fallbackForQuota": true}),
            false,
            Err(invalid("waitForQuota is required with fallbackForQuota")),
        ),
        (
            json!({"waitForQuota": true, "fallbackForQuota": 1}),
            false,
            Err(invalid("fallbackForQuota must be a boolean or null")),
        ),
    ];
    for (body, session, expected) in cases {
        assert_eq!(parse_change(&body, session), expected, "{body}");
    }
}
#[test]
fn parse_session_put_returns_raw_cwd() {
    let body = json!({"enabled": false, "cwd": " /w/app "});
    let (cwd, change) = parse_session_put(&body).expect("valid");
    assert_eq!(cwd, "/w/app");
    assert_eq!(change.enabled, Some(false));
}

#[cfg(test)]
mod edit_tests;
#[cfg(test)]
mod view_tests;
