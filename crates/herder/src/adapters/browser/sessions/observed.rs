use super::BrowserActivity;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Observation {
    pub activity: BrowserActivity,
    pub at_ms: u64,
}

pub(super) fn update(
    previous: Option<Observation>,
    activity: BrowserActivity,
    at_ms: u64,
) -> Option<Observation> {
    if activity == BrowserActivity::Unknown || previous.is_some_and(|old| old.at_ms > at_ms) {
        previous
    } else {
        Some(Observation { activity, at_ms })
    }
}

pub(super) fn select(
    observed: Option<Observation>,
    fallback: BrowserActivity,
) -> (BrowserActivity, Option<u64>) {
    observed.map_or((fallback, None), |value| {
        (value.activity, Some(value.at_ms))
    })
}

fn timestamp(ms: u64) -> Option<String> {
    i64::try_from(ms)
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

type Key = (std::path::PathBuf, String, String, String);
static OBSERVED: std::sync::OnceLock<std::sync::Mutex<HashMap<Key, Observation>>> =
    std::sync::OnceLock::new();

fn key(config: &super::Config, remote: &str) -> Key {
    (
        config.home.clone(),
        config.provider.name().to_owned(),
        config.scope.clone(),
        remote.to_owned(),
    )
}

pub(super) fn record(config: &super::Config, remote: &str, activity: BrowserActivity) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64;
    let mut map = OBSERVED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let key = key(config, remote);
    if let Some(value) = update(map.get(&key).copied(), activity, now) {
        map.insert(key, value);
    }
}

pub(super) fn get(config: &super::Config, remote: &str) -> Option<Observation> {
    OBSERVED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key(config, remote))
        .copied()
}

pub(super) fn session(
    config: &super::Config,
    id: &str,
    title: &str,
    fallback: BrowserActivity,
    remote: Option<&str>,
) -> serde_json::Value {
    let (activity, time) = select(remote.and_then(|id| get(config, id)), fallback);
    let mut row = super::session(config, id, title, activity, remote);
    if let Some(time) = time.and_then(timestamp) {
        row["lastActivity"] = serde_json::json!(time);
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn timestamp_formats_milliseconds_as_rfc3339() {
        for (ms, expected) in [
            (0, Some("1970-01-01T00:00:00.000Z")),
            (123, Some("1970-01-01T00:00:00.123Z")),
            (1_700_000_000_000, Some("2023-11-14T22:13:20.000Z")),
            (u64::MAX, None),
        ] {
            assert_eq!(timestamp(ms).as_deref(), expected);
        }
    }
    #[test]
    fn listing_rows_use_cached_status_without_changing_unknown_fallback() {
        let config = super::super::Config {
            provider: super::super::Provider::ChatGpt,
            identity: crate::adapters::cdp::CdpTargetIdentity {
                node_id: "node".into(),
                instance_id: "instance".into(),
                browser_context_id: "context".into(),
                target_id: "target".into(),
            },
            endpoint: String::new(),
            scope: "observed-row-test".into(),
            origin_port: None,
            extension: None,
            browser_id: None,
            bezbrowser_namespace: None,
            bezbrowser_legacy_namespace: None,
            bezbrowser: None,
            home: "/observed-row-test".into(),
            cwd: "/observed-row-test".into(),
        };
        OBSERVED
            .get_or_init(Default::default)
            .lock()
            .unwrap()
            .insert(
                key(&config, "cached"),
                Observation {
                    activity: BrowserActivity::Busy,
                    at_ms: 123,
                },
            );
        for (remote, expected_status, expected_time) in [
            ("cached", "running", Some("1970-01-01T00:00:00.123Z")),
            ("unseen", "unknown", None),
        ] {
            let row = session(
                &config,
                remote,
                remote,
                BrowserActivity::Unknown,
                Some(remote),
            );
            assert_eq!(row["status"], expected_status);
            assert_eq!(
                row.get("lastActivity").and_then(|v| v.as_str()),
                expected_time
            );
        }
    }
    #[test]
    fn observations_keep_latest_known_status() {
        use BrowserActivity::{Busy, Idle, Unknown};
        let old = Some(Observation {
            activity: Busy,
            at_ms: 10,
        });
        for (previous, next, time, expected) in [
            (None, Unknown, 1, None),
            (
                None,
                Idle,
                2,
                Some(Observation {
                    activity: Idle,
                    at_ms: 2,
                }),
            ),
            (old, Unknown, 20, old),
            (old, Idle, 9, old),
            (
                old,
                Idle,
                11,
                Some(Observation {
                    activity: Idle,
                    at_ms: 11,
                }),
            ),
        ] {
            assert_eq!(update(previous, next, time), expected);
        }
        for (value, fallback, expected) in [
            (None, Unknown, (Unknown, None)),
            (None, Idle, (Idle, None)),
            (old, Unknown, (Busy, Some(10))),
        ] {
            assert_eq!(select(value, fallback), expected);
        }
    }
}
