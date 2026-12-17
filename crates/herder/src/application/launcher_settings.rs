//! Pure compatibility decisions for launcher settings; persistence stays in the shell.
use super::launcher_identity::session_keys;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HarnessOverride {
    pub harness: String,
    pub enabled: bool,
    pub updated_at: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionOverride {
    pub harness: String,
    pub session_id: String,
    pub cwd: String,
    pub enabled: bool,
    pub updated_at: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HarnessQuota {
    pub harness: String,
    pub wait_for_quota: bool,
    #[serde(default)]
    pub fallback_for_quota: bool,
    pub updated_at: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionQuota {
    pub harness: String,
    pub session_id: String,
    pub cwd: String,
    pub wait_for_quota: bool,
    #[serde(default)]
    pub fallback_for_quota: bool,
    pub updated_at: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub version: u8,
    pub enabled: bool,
    pub wait_for_quota: bool,
    pub fallback_for_quota: bool,
    pub pin_active_sessions: bool,
    pub rollover_expired_cache: bool,
    pub move_pinned_on_rollover: bool,
    pub inventory_window_hours: u32,
    pub evidence_message_count: u32,
    pub recover_on_failure: bool,
    pub recover_on_disconnect: bool,
    pub watchdog_enabled: bool,
    pub watchdog_interval_seconds: u32,
    pub stalled_turn_minutes: u32,
    pub judge_model: String,
    pub autopilot_judge_model: String,
    pub harnesses: Vec<HarnessOverride>,
    pub sessions: Vec<SessionOverride>,
    pub wait_for_quota_harnesses: Vec<HarnessQuota>,
    pub wait_for_quota_sessions: Vec<SessionQuota>,
}
#[derive(Debug, Clone)]
pub struct Defaults(pub Settings);
impl Default for Defaults {
    fn default() -> Self {
        Self(Settings {
            version: 8,
            enabled: true,
            wait_for_quota: false,
            fallback_for_quota: false,
            pin_active_sessions: true,
            rollover_expired_cache: false,
            move_pinned_on_rollover: false,
            inventory_window_hours: 48,
            evidence_message_count: 200,
            recover_on_failure: true,
            recover_on_disconnect: true,
            watchdog_enabled: false,
            watchdog_interval_seconds: 10,
            stalled_turn_minutes: 2,
            judge_model: "MiniMax-M3.1-Flash".into(),
            autopilot_judge_model: "MiniMax-M3".into(),
            harnesses: vec![],
            sessions: vec![],
            wait_for_quota_harnesses: vec![],
            wait_for_quota_sessions: vec![],
        })
    }
}
impl Defaults {
    pub fn settings(&self) -> Settings {
        self.0.clone()
    }
}

fn key(harness: &str, id: &str, cwd: &str) -> Result<(String, String), &'static str> {
    if cwd.trim().is_empty()
        || cwd.encode_utf16().count() > 1024
        || id.encode_utf16().count() > 1024
    {
        return Err("invalid session identity");
    }
    let keys = session_keys(harness, id, cwd.trim(), None).ok_or("invalid session identity")?;
    Ok((keys.base, keys.workspace))
}
fn timestamp(s: &str) -> Result<chrono::DateTime<chrono::FixedOffset>, &'static str> {
    chrono::DateTime::parse_from_rfc3339(s).map_err(|_| "invalid updatedAt")
}
fn validate(s: &mut Settings) -> Result<(), &'static str> {
    if !(1..=2160).contains(&s.inventory_window_hours)
        || !(2..=200).contains(&s.evidence_message_count)
        || !(5..=300).contains(&s.watchdog_interval_seconds)
        || !(1..=120).contains(&s.stalled_turn_minutes)
        || s.judge_model.trim().is_empty()
        || s.autopilot_judge_model.trim().is_empty()
        || s.judge_model.encode_utf16().count() > 256
        || s.autopilot_judge_model.encode_utf16().count() > 256
    {
        return Err("invalid runtime settings");
    }
    s.judge_model = s.judge_model.trim().into();
    s.autopilot_judge_model = s.autopilot_judge_model.trim().into();
    for r in &mut s.sessions {
        let (_, cwd) = key(&r.harness, &r.session_id, &r.cwd)?;
        r.session_id = r.session_id.trim().into();
        r.cwd = cwd;
        timestamp(&r.updated_at)?;
    }
    for r in &mut s.wait_for_quota_sessions {
        let (_, cwd) = key(&r.harness, &r.session_id, &r.cwd)?;
        r.session_id = r.session_id.trim().into();
        r.cwd = cwd;
        timestamp(&r.updated_at)?;
    }
    for r in &s.harnesses {
        key(&r.harness, "validation", ".")?;
        timestamp(&r.updated_at)?;
    }
    for r in &s.wait_for_quota_harnesses {
        key(&r.harness, "validation", ".")?;
        timestamp(&r.updated_at)?;
    }
    Ok(())
}
/// Parse legacy versions into the current in-memory format, using caller-supplied defaults.
pub fn parse(value: Value, defaults: &Defaults) -> Result<Settings, &'static str> {
    let obj = value.as_object().ok_or("invalid settings")?;
    let version = obj
        .get("version")
        .and_then(Value::as_u64)
        .filter(|v| (1..=8).contains(v))
        .ok_or("invalid version")?;
    if !obj.get("enabled").is_some_and(Value::is_boolean)
        || !obj.get("sessions").is_some_and(Value::is_array)
    {
        return Err("invalid settings");
    }
    if version >= 2 && !obj.get("harnesses").is_some_and(Value::is_array) {
        return Err("invalid harnesses");
    }
    let mut merged = serde_json::to_value(defaults.settings()).map_err(|_| "invalid defaults")?;
    let m = merged.as_object_mut().ok_or("invalid defaults")?;
    for (name, val) in obj {
        m.insert(name.clone(), val.clone());
    }
    for (name, min) in [
        ("harnesses", 2),
        ("inventoryWindowHours", 3),
        ("judgeModel", 3),
        ("autopilotJudgeModel", 3),
        ("rolloverExpiredCache", 4),
        ("movePinnedOnRollover", 5),
    ] {
        if version >= min && !obj.contains_key(name) {
            return Err("missing settings field");
        }
    }
    let base = serde_json::to_value(defaults.settings()).map_err(|_| "invalid defaults")?;
    for (name, min) in [
        ("harnesses", 2),
        ("inventoryWindowHours", 3),
        ("judgeModel", 3),
        ("autopilotJudgeModel", 3),
        ("rolloverExpiredCache", 4),
        ("movePinnedOnRollover", 5),
        ("evidenceMessageCount", 6),
        ("watchdogEnabled", 6),
        ("watchdogIntervalSeconds", 6),
        ("stalledTurnMinutes", 6),
        ("waitForQuota", 8),
        ("pinActiveSessions", 8),
        ("waitForQuotaHarnesses", 8),
        ("waitForQuotaSessions", 8),
    ] {
        if version < min {
            m.insert(name.into(), base[name].clone());
        }
    }
    m.insert("version".into(), 8.into());
    let mut settings: Settings =
        serde_json::from_value(merged).map_err(|_| "invalid settings field")?;
    validate(&mut settings)?;
    Ok(settings)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Session,
    Harness,
    Global,
    Default,
}
#[derive(Debug, PartialEq, Eq)]
pub struct Effective {
    pub enabled: bool,
    pub source: Source,
    pub cwd: String,
    pub updated_at: Option<String>,
    pub wait_for_quota: bool,
    pub fallback_for_quota: bool,
    pub quota_source: Source,
    pub quota_override: Option<bool>,
}
impl Settings {
    /// Apply a validated partial settings change without touching override collections.
    pub fn update(&self, patch: &serde_json::Map<String, Value>) -> Result<Self, &'static str> {
        let mut value = serde_json::to_value(self).map_err(|_| "invalid settings")?;
        let object = value.as_object_mut().ok_or("invalid settings")?;
        for (name, field) in patch {
            if !object.contains_key(name)
                || matches!(
                    name.as_str(),
                    "version"
                        | "harnesses"
                        | "sessions"
                        | "waitForQuotaHarnesses"
                        | "waitForQuotaSessions"
                )
            {
                return Err("invalid settings field");
            }
            object.insert(name.clone(), field.clone());
        }
        parse(value, &Defaults::default())
    }
    pub fn effective(
        &self,
        caps: &crate::domain::harness_caps::HarnessCaps,
        harness: &str,
        id: &str,
        cwd: &str,
        persisted: bool,
    ) -> Result<Effective, &'static str> {
        let (base, cwd) = key(harness, id, cwd)?;
        let selected = self
            .sessions
            .iter()
            .filter(|r| key(&r.harness, &r.session_id, &r.cwd).is_ok_and(|k| k.0 == base))
            .max_by(|a, b| {
                timestamp(&a.updated_at)
                    .ok()
                    .cmp(&timestamp(&b.updated_at).ok())
                    .then_with(|| b.enabled.cmp(&a.enabled))
                    .then_with(|| (a.cwd == cwd).cmp(&(b.cwd == cwd)))
            });
        let h = self.harnesses.iter().find(|r| r.harness == harness);
        let global = if persisted {
            Source::Global
        } else {
            Source::Default
        };
        let (enabled, source, out_cwd, updated_at) = if let Some(r) = selected {
            (
                r.enabled,
                Source::Session,
                r.cwd.clone(),
                Some(r.updated_at.clone()),
            )
        } else if let Some(r) = h {
            (
                r.enabled,
                Source::Harness,
                cwd.clone(),
                Some(r.updated_at.clone()),
            )
        } else {
            (self.enabled, global, cwd.clone(), None)
        };
        let q = self.wait_for_quota_sessions.iter().find(|r| {
            key(&r.harness, &r.session_id, &r.cwd).is_ok_and(|k| k == (base.clone(), cwd.clone()))
        });
        let hq = self
            .wait_for_quota_harnesses
            .iter()
            .find(|r| r.harness == harness);
        let (wait, fallback, quota_source, quota_override) = if let Some(r) = q {
            (
                r.wait_for_quota,
                r.fallback_for_quota,
                Source::Session,
                Some(r.wait_for_quota),
            )
        } else if let Some(r) = hq {
            (
                r.wait_for_quota,
                r.fallback_for_quota,
                Source::Harness,
                Some(r.wait_for_quota),
            )
        } else {
            (self.wait_for_quota, self.fallback_for_quota, global, None)
        };
        Ok(Effective {
            enabled,
            source,
            cwd: out_cwd,
            updated_at,
            wait_for_quota: wait,
            fallback_for_quota: caps.quota_fallback && fallback,
            quota_source,
            quota_override,
        })
    }
    pub fn set_harness(
        &mut self,
        harness: &str,
        enabled: bool,
        now: &str,
    ) -> Result<(), &'static str> {
        key(harness, "validation", ".")?;
        timestamp(now)?;
        self.harnesses.retain(|r| r.harness != harness);
        self.harnesses.push(HarnessOverride {
            harness: harness.into(),
            enabled,
            updated_at: now.into(),
        });
        self.harnesses.sort_by(|a, b| a.harness.cmp(&b.harness));
        Ok(())
    }
    pub fn set_session(
        &mut self,
        harness: &str,
        id: &str,
        cwd: &str,
        enabled: bool,
        now: &str,
    ) -> Result<(), &'static str> {
        let (base, cwd) = key(harness, id, cwd)?;
        timestamp(now)?;
        self.sessions.retain(|r| {
            key(&r.harness, &r.session_id, &r.cwd).is_ok_and(|k| k != (base.clone(), cwd.clone()))
        });
        self.sessions.push(SessionOverride {
            harness: harness.into(),
            session_id: id.trim().into(),
            cwd,
            enabled,
            updated_at: now.into(),
        });
        self.sessions.sort_by(|a, b| {
            (&a.harness, &a.session_id, &a.cwd).cmp(&(&b.harness, &b.session_id, &b.cwd))
        });
        Ok(())
    }
    pub fn set_harness_quota(
        &mut self,
        caps: &crate::domain::harness_caps::HarnessCaps,
        harness: &str,
        wait: Option<bool>,
        fallback: Option<bool>,
        now: &str,
    ) -> Result<(), &'static str> {
        key(harness, "validation", ".")?;
        timestamp(now)?;
        if !caps.quota_fallback && fallback == Some(true) {
            return Err("adapter does not support quota fallback");
        }
        let prior = self
            .wait_for_quota_harnesses
            .iter()
            .find(|r| r.harness == harness)
            .map(|r| r.fallback_for_quota)
            .unwrap_or(self.fallback_for_quota);
        self.wait_for_quota_harnesses
            .retain(|r| r.harness != harness);
        if let Some(wait_for_quota) = wait {
            self.wait_for_quota_harnesses.push(HarnessQuota {
                harness: harness.into(),
                wait_for_quota,
                fallback_for_quota: fallback.unwrap_or(prior),
                updated_at: now.into(),
            });
        }
        self.wait_for_quota_harnesses
            .sort_by(|a, b| a.harness.cmp(&b.harness));
        Ok(())
    }
    pub fn set_session_quota(
        &mut self,
        caps: &crate::domain::harness_caps::HarnessCaps,
        harness: &str,
        id: &str,
        cwd: &str,
        wait: Option<bool>,
        fallback: Option<bool>,
        now: &str,
    ) -> Result<(), &'static str> {
        let (base, cwd) = key(harness, id, cwd)?;
        timestamp(now)?;
        if !caps.quota_fallback && fallback == Some(true) {
            return Err("adapter does not support quota fallback");
        }
        let prior = self
            .wait_for_quota_sessions
            .iter()
            .find(|r| {
                key(&r.harness, &r.session_id, &r.cwd)
                    .is_ok_and(|k| k == (base.clone(), cwd.clone()))
            })
            .map(|r| r.fallback_for_quota)
            .or_else(|| {
                self.wait_for_quota_harnesses
                    .iter()
                    .find(|r| r.harness == harness)
                    .map(|r| r.fallback_for_quota)
            })
            .unwrap_or(self.fallback_for_quota);
        self.wait_for_quota_sessions.retain(|r| {
            key(&r.harness, &r.session_id, &r.cwd).is_ok_and(|k| k != (base.clone(), cwd.clone()))
        });
        if let Some(wait_for_quota) = wait {
            self.wait_for_quota_sessions.push(SessionQuota {
                harness: harness.into(),
                session_id: id.trim().into(),
                cwd,
                wait_for_quota,
                fallback_for_quota: fallback.unwrap_or(prior),
                updated_at: now.into(),
            });
        }
        self.wait_for_quota_sessions.sort_by(|a, b| {
            (&a.harness, &a.session_id, &a.cwd).cmp(&(&b.harness, &b.session_id, &b.cwd))
        });
        Ok(())
    }
    pub fn migrate_workspace(
        &mut self,
        harness: &str,
        id: &str,
        cwd: &str,
    ) -> Result<usize, &'static str> {
        let (base, cwd) = key(harness, id, cwd)?;
        let rows: Vec<_> = self
            .sessions
            .iter()
            .filter(|r| key(&r.harness, &r.session_id, &r.cwd).is_ok_and(|k| k.0 == base))
            .collect();
        if rows.is_empty() || (rows.len() == 1 && rows[0].cwd == cwd) {
            return Ok(0);
        }
        let count = rows.len();
        let mut selected = rows
            .into_iter()
            .max_by(|a, b| {
                timestamp(&a.updated_at)
                    .ok()
                    .cmp(&timestamp(&b.updated_at).ok())
                    .then_with(|| b.enabled.cmp(&a.enabled))
                    .then_with(|| (a.cwd == cwd).cmp(&(b.cwd == cwd)))
            })
            .unwrap()
            .clone();
        selected.cwd = cwd;
        self.sessions
            .retain(|r| key(&r.harness, &r.session_id, &r.cwd).is_ok_and(|k| k.0 != base));
        self.sessions.push(selected);
        self.sessions.sort_by(|a, b| {
            (&a.harness, &a.session_id, &a.cwd).cmp(&(&b.harness, &b.session_id, &b.cwd))
        });
        Ok(count)
    }
    pub fn delete_harness(&mut self, harness: &str) -> Result<bool, &'static str> {
        key(harness, "validation", ".")?;
        let before = self.harnesses.len() + self.wait_for_quota_harnesses.len();
        self.harnesses.retain(|r| r.harness != harness);
        self.wait_for_quota_harnesses
            .retain(|r| r.harness != harness);
        Ok(before != self.harnesses.len() + self.wait_for_quota_harnesses.len())
    }
    pub fn delete_session(&mut self, harness: &str, id: &str) -> Result<bool, &'static str> {
        let (base, _) = key(harness, id, ".")?;
        let before = self.sessions.len() + self.wait_for_quota_sessions.len();
        self.sessions
            .retain(|r| key(&r.harness, &r.session_id, &r.cwd).is_ok_and(|k| k.0 != base));
        self.wait_for_quota_sessions
            .retain(|r| key(&r.harness, &r.session_id, &r.cwd).is_ok_and(|k| k.0 != base));
        Ok(before != self.sessions.len() + self.wait_for_quota_sessions.len())
    }
}
