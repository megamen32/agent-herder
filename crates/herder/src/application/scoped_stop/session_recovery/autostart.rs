//! Autostart settings and quota policy file readers.
use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Autostart {
    version: u8,
    pub(super) enabled: bool,
    #[serde(default = "recovery_enabled_by_default")]
    recover_on_disconnect: bool,
    #[serde(default = "recovery_enabled_by_default")]
    recover_on_failure: bool,
    #[serde(default = "recover_within_minutes_by_default")]
    recover_within_minutes: u64,
    #[serde(default)]
    recover_expired_before_ms: Option<u64>,
    #[serde(default)]
    wait_for_quota: bool,
    #[serde(default)]
    fallback_for_quota: bool,
    #[serde(default)]
    harnesses: Vec<AutostartOverride>,
    sessions: Vec<AutostartOverride>,
    #[serde(default)]
    wait_for_quota_harnesses: Vec<QuotaOverride>,
    #[serde(default)]
    wait_for_quota_sessions: Vec<QuotaOverride>,
}

fn recovery_enabled_by_default() -> bool {
    true
}

fn recover_within_minutes_by_default() -> u64 {
    crate::domain::recovery::DEFAULT_RECOVER_WITHIN_MINUTES
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutostartOverride {
    harness: String,
    session_id: Option<String>,
    pub(super) enabled: bool,
    updated_at: chrono::DateTime<chrono::FixedOffset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaOverride {
    harness: String,
    session_id: Option<String>,
    wait_for_quota: bool,
    fallback_for_quota: Option<bool>,
    updated_at: chrono::DateTime<chrono::FixedOffset>,
}

impl Autostart {
    pub(super) fn enabled(&self, harness: &str, id: &str) -> bool {
        if !(1..=8).contains(&self.version) {
            return false;
        }
        let newest = |rows: &[AutostartOverride], session| {
            rows.iter()
                .filter(|r| r.harness == harness && r.session_id.as_deref() == session)
                .max_by_key(|r| (r.updated_at, !r.enabled))
                .map(|r| r.enabled)
        };
        newest(&self.sessions, Some(id))
            .or_else(|| {
                (self.version >= 2)
                    .then(|| newest(&self.harnesses, None))
                    .flatten()
            })
            .unwrap_or(self.enabled)
    }

    pub(super) fn quota_options(&self, harness: &str, id: &str) -> (bool, bool) {
        if self.version != 8 {
            return (false, false);
        }
        let newest = |rows: &[QuotaOverride], session| {
            rows.iter()
                .filter(|r| r.harness == harness && r.session_id.as_deref() == session)
                .max_by_key(|r| {
                    (
                        r.updated_at,
                        !r.wait_for_quota,
                        r.fallback_for_quota == Some(false),
                    )
                })
                .map(|r| (r.wait_for_quota, r.fallback_for_quota))
        };
        let harness = newest(&self.wait_for_quota_harnesses, None);
        let session = newest(&self.wait_for_quota_sessions, Some(id));
        let wait = session
            .or(harness)
            .map_or(self.wait_for_quota, |(wait, _)| wait);
        let fallback = session
            .and_then(|(_, fallback)| fallback)
            .or_else(|| harness.and_then(|(_, fallback)| fallback))
            .unwrap_or(self.fallback_for_quota);
        (wait, fallback)
    }

    pub(super) fn admits(
        &self,
        harness: &str,
        id: &str,
        boundary: &RecoveryBoundary,
        now_ms: Option<u64>,
    ) -> bool {
        self.enabled(harness, id)
            && now_ms.is_some_and(|now| boundary.worked_within(self.recover_within_minutes, now))
            && boundary.last_work_at_ms.is_some_and(|at| {
                self.recover_expired_before_ms.is_none_or(|cutoff| at >= cutoff)
            })
            && boundary
                .ancestors
                .iter()
                .all(|ancestor| self.enabled(harness, &ancestor.address.native_session_id))
            && match boundary.failure {
                RecoveryFailure::Interrupted => self.recover_on_disconnect,
                RecoveryFailure::Refused => false,
                _ => self.recover_on_failure,
            }
    }
}

#[derive(Deserialize)]
struct QuotaPolicyFile {
    version: u8,
    policy: QuotaPolicy,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct QuotaPolicy {
    pub(super) enabled: bool,
    pub(super) min_remaining_percent: f64,
}

impl Default for QuotaPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            min_remaining_percent: 20.0,
        }
    }
}

pub(super) fn quota_policy(profile: &RecoveryProfile, harness: &str) -> QuotaPolicy {
    match private_json::<QuotaPolicyFile>(
        &profile
            .autopilot_state_dir
            .join(format!("{harness}-quota-guard.json")),
    ) {
        Ok(value)
            if value.version == 1
                && (0.0..=100.0).contains(&value.policy.min_remaining_percent) =>
        {
            value.policy
        }
        _ => QuotaPolicy::default(),
    }
}


#[cfg(test)]
#[test]
fn an_expired_session_stays_old_after_the_limit_grows_until_new_work() {
    let now = 10 * 60 * 60_000u64;
    let cutoff = now - 60 * 60_000;
    let settings: Autostart = serde_json::from_value(serde_json::json!({
        "version": 8, "enabled": true, "recoverWithinMinutes": 90,
        "recoverExpiredBeforeMs": cutoff, "sessions": []
    })).unwrap();
    let boundary = |work| RecoveryBoundary {
        turn_id: "failed-turn".into(), input_item_id: "input".into(), cwd: "/fixture".into(),
        provider: "opencode".into(), model: None, started_at_ms: now - 70 * 60_000,
        last_work_at_ms: work, failure: RecoveryFailure::Retryable, ancestors: vec![],
    };
    for (work, expected) in [
        (Some(cutoff - 1), false),
        (Some(cutoff), true),
        (Some(now - 59 * 60_000), true),
        (Some(now), true),
        (None, false),
    ] {
        assert_eq!(settings.admits("opencode", "fixture", &boundary(work), Some(now)), expected, "{work:?}");
    }
}

#[cfg(test)]
#[test]
fn chatgpt_boundaries_obey_the_configured_age_limit() {
    let settings: Autostart = serde_json::from_value(serde_json::json!({"version":8,"enabled":true,"recoverWithinMinutes":60,"sessions":[]})).unwrap();
    let now = 10 * 60 * 60_000u64;
    for (age, expected) in [(60 * 60_000, true), (60 * 60_000 + 1, false)] {
        let started = now - age;
        let boundary = RecoveryBoundary {
            turn_id:"failed-turn".into(), input_item_id:"input".into(), cwd:"/fixture".into(),
            provider:"chatgpt".into(), model:None, started_at_ms:started,
            last_work_at_ms:Some(started), failure:RecoveryFailure::Retryable, ancestors:vec![],
        };
        assert_eq!(settings.admits("chatgpt","chatgpt::fixture",&boundary,Some(now)),expected);
    }
}
