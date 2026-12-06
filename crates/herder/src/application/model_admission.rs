//! Admission for a configured provider/model concurrency limit.
//!
//! The Codex daemon is the source of truth for active turns. This module only
//! owns the local FIFO of callers waiting for a slot. A missing document means
//! that the route is unlimited.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

pub const DEFAULT_TTL_SECONDS: u64 = 3 * 60;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ModelLimit {
    pub provider: String,
    pub model: String,
    #[serde(rename = "maxConcurrent")]
    pub max_concurrent: usize,
    #[serde(rename = "ttlSeconds", default = "default_ttl")]
    pub ttl_seconds: u64,
}

fn default_ttl() -> u64 {
    DEFAULT_TTL_SECONDS
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Admission {
    Proceed,
    Queued { position: usize },
    Unavailable { reason: String },
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

pub fn parse_limits(value: &Value) -> Result<Vec<ModelLimit>, String> {
    let rows = value
        .as_array()
        .ok_or_else(|| "model admission must be an array".to_owned())?;
    let mut result = Vec::with_capacity(rows.len());
    for row in rows {
        let limit: ModelLimit = serde_json::from_value(row.clone())
            .map_err(|_| "invalid model admission row".to_owned())?;
        if !valid_id(&limit.provider)
            || !valid_id(&limit.model)
            || limit.max_concurrent == 0
            || limit.max_concurrent > 10_000
            || limit.ttl_seconds == 0
            || limit.ttl_seconds > 24 * 60 * 60
        {
            return Err("invalid model admission limit".to_owned());
        }
        if result
            .iter()
            .any(|item: &ModelLimit| item.provider == limit.provider && item.model == limit.model)
        {
            return Err("duplicate model admission route".to_owned());
        }
        result.push(limit);
    }
    Ok(result)
}

pub fn settings_path(home: &Path) -> PathBuf {
    home.join(".local/state/agent-herder/settings/model-admission.json")
}

pub fn read_limits(home: &Path) -> Result<Vec<ModelLimit>, String> {
    let path = settings_path(home);
    match fs::read_to_string(path) {
        Ok(raw) => parse_limits(
            &serde_json::from_str(&raw)
                .map_err(|_| "invalid model admission document".to_owned())?,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("model admission document unavailable: {error}")),
    }
}

pub fn default_limits() -> Vec<ModelLimit> {
    vec![ModelLimit {
        provider: "codex-local".into(),
        model: "gpt-6.2-astra".into(),
        max_concurrent: 4,
        ttl_seconds: DEFAULT_TTL_SECONDS,
    }]
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Default)]
pub struct ModelAdmission {
    limits: Mutex<Vec<ModelLimit>>,
    settings_home: Option<PathBuf>,
    queues: Mutex<HashMap<(String, String), crate::application::lease_queue::AdmissionQueue>>,
}

impl ModelAdmission {
    pub fn new(limits: Vec<ModelLimit>) -> Self {
        Self {
            limits: Mutex::new(limits),
            settings_home: None,
            queues: Mutex::default(),
        }
    }

    pub fn from_home(home: &Path) -> Result<Self, String> {
        let mut admission = Self::new(read_limits(home)?);
        admission.settings_home = Some(home.to_owned());
        Ok(admission)
    }

    pub fn refresh(&self) -> Result<(), String> {
        let Some(home) = &self.settings_home else {
            return Ok(());
        };
        let limits = read_limits(home)?;
        let mut current = self
            .limits
            .lock()
            .map_err(|_| "admission limits are unavailable".to_owned())?;
        *current = limits;
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.limits
            .lock()
            .map(|limits| limits.is_empty())
            .unwrap_or(true)
    }

    fn limit(&self, provider: &str, model: &str) -> Option<ModelLimit> {
        self.limits
            .lock()
            .ok()?
            .iter()
            .find(|limit| limit.provider == provider && limit.model == model)
            .cloned()
    }

    pub fn has_limit(&self, provider: &str, model: &str) -> bool {
        self.limit(provider, model).is_some()
    }

    pub fn has_model_limit(&self, model: &str) -> bool {
        self.limits
            .lock()
            .map(|limits| limits.iter().any(|limit| limit.model == model))
            .unwrap_or(false)
    }

    pub fn route_for_model(&self, model: &str) -> Option<(String, String)> {
        self.limits.lock().ok()?.iter().find_map(|limit| {
            (limit.model == model).then(|| (limit.provider.clone(), limit.model.clone()))
        })
    }

    pub fn queue_without_snapshot(
        &self,
        provider: &str,
        model: &str,
        holder: &str,
    ) -> Admission {
        let Some(limit) = self.limit(provider, model) else {
            return Admission::Proceed;
        };
        let Ok(mut queues) = self.queues.lock() else {
            return Admission::Unavailable {
                reason: "admission_unavailable: admission queue is unavailable".into(),
            };
        };
        let queue = queues
            .entry((provider.to_owned(), model.to_owned()))
            .or_default();
        queue.expire(now());
        if let Some(position) = queue.position(holder) {
            return Admission::Queued { position };
        }
        let position = queue.len() + 1;
        queue.push_back(holder.to_owned(), now().saturating_add(limit.ttl_seconds));
        Admission::Queued { position }
    }

    pub fn admit(
        &self,
        provider: &str,
        model: &str,
        holder: &str,
        active: Result<usize, String>,
    ) -> Admission {
        self.admit_at(provider, model, holder, active, now())
    }

    pub fn admit_at(
        &self,
        provider: &str,
        model: &str,
        holder: &str,
        active: Result<usize, String>,
        now: u64,
    ) -> Admission {
        let Some(limit) = self.limit(provider, model) else {
            return Admission::Proceed;
        };
        let Ok(active) = active else {
            return Admission::Unavailable {
                reason: "admission_unavailable: Codex active-turn snapshot could not be read"
                    .into(),
            };
        };
        let Ok(mut queues) = self.queues.lock() else {
            return Admission::Unavailable {
                reason: "admission_unavailable: admission queue is unavailable".into(),
            };
        };
        let queue = queues
            .entry((provider.to_owned(), model.to_owned()))
            .or_default();
        queue.expire(now);
        if queue.front_is(holder) && active < limit.max_concurrent {
            queue.pop_front();
            return Admission::Proceed;
        }
        if queue.contains(holder) {
            return Admission::Queued {
                position: queue.position(holder).unwrap_or(1),
            };
        }
        if queue.is_empty() && active < limit.max_concurrent {
            return Admission::Proceed;
        }
        let position = queue.len() + 1;
        queue.push_back(holder.to_owned(), now.saturating_add(limit.ttl_seconds));
        Admission::Queued { position }
    }

    pub fn cancel(&self, provider: &str, model: &str, holder: &str, now: u64) -> bool {
        let Ok(mut queues) = self.queues.lock() else {
            return false;
        };
        let Some(queue) = queues.get_mut(&(provider.to_owned(), model.to_owned())) else {
            return false;
        };
        queue.expire(now);
        queue.remove(holder)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admission(max: usize) -> ModelAdmission {
        ModelAdmission::new(vec![ModelLimit {
            provider: "pinned".into(),
            model: "model".into(),
            max_concurrent: max,
            ttl_seconds: 10,
        }])
    }

    #[test]
    fn missing_limit_is_unlimited() {
        assert_eq!(
            ModelAdmission::new(Vec::new()).admit_at("p", "m", "h", Ok(100), 0),
            Admission::Proceed
        );
    }

    #[test]
    fn unreadable_occupancy_refuses_without_starting() {
        assert!(matches!(
            admission(1).admit_at("pinned", "model", "h", Err("read failed".into()), 0),
            Admission::Unavailable { .. }
        ));
    }

    #[test]
    fn refresh_reads_a_changed_limit_without_reopening() {
        let root = std::env::temp_dir().join(format!("herder-admission-{}", std::process::id()));
        let path = settings_path(&root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"[{"provider":"pinned","model":"model","maxConcurrent":1}]"#,
        )
        .unwrap();
        let admission = ModelAdmission::from_home(&root).unwrap();
        fs::write(
            &path,
            r#"[{"provider":"pinned","model":"model","maxConcurrent":2}]"#,
        )
        .unwrap();
        admission.refresh().unwrap();
        assert_eq!(
            admission.admit_at("pinned", "model", "holder", Ok(1), 0),
            Admission::Proceed
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fifo_queue_promotes_and_cancel_has_no_effect() {
        let admission = admission(1);
        assert_eq!(
            admission.admit_at("pinned", "model", "a", Ok(1), 0),
            Admission::Queued { position: 1 }
        );
        assert_eq!(
            admission.admit_at("pinned", "model", "b", Ok(1), 0),
            Admission::Queued { position: 2 }
        );
        assert!(admission.cancel("pinned", "model", "a", 1));
        assert_eq!(
            admission.admit_at("pinned", "model", "b", Ok(0), 2),
            Admission::Proceed
        );
    }

    #[test]
    fn expired_waiter_is_removed_without_native_effect() {
        let admission = admission(1);
        assert_eq!(
            admission.admit_at("pinned", "model", "a", Ok(1), 0),
            Admission::Queued { position: 1 }
        );
        assert_eq!(
            admission.admit_at("pinned", "model", "b", Ok(0), 11),
            Admission::Proceed
        );
        assert_eq!(
            admission.admit_at("pinned", "model", "a", Ok(0), 11),
            Admission::Proceed
        );
    }
}
