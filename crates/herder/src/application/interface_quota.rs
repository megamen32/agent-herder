//! Capacity is aggregated only in calls. Percentages from different plans are not additive.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{future::Future, path::PathBuf, time::Duration};

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Sum,
    Min,
    FirstAvailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackendQuota {
    pub backend_id: String,
    pub kind: String,
    pub remaining: Option<u64>,
    pub limit: Option<u64>,
    pub used_percent: Option<f64>,
    pub reset_at: Option<i64>,
    pub state: String,
    pub error_class: Option<String>,
}
impl BackendQuota {
    pub fn unknown(kind: &str, reason: &str) -> Self {
        Self {
            backend_id: kind.into(),
            kind: kind.into(),
            remaining: None,
            limit: None,
            used_percent: None,
            reset_at: None,
            state: "unknown".into(),
            error_class: Some(reason.into()),
        }
    }
}
#[derive(Debug, Serialize)]
pub struct InterfaceQuota {
    pub mode: Mode,
    pub state: &'static str,
    pub remaining: Option<u64>,
    pub known_remaining: Option<u64>,
    pub partial: bool,
    pub unknown_backends: usize,
    pub routing_hint: &'static str,
    pub backends: Vec<BackendQuota>,
}

pub fn aggregate(mode: Mode, backends: Vec<BackendQuota>) -> InterfaceQuota {
    let values = backends
        .iter()
        .map(|b| b.remaining.filter(|_| b.state == "reported"))
        .collect::<Vec<_>>();
    let unknown = values.iter().filter(|n| n.is_none()).count();
    let known: Vec<u64> = values.iter().flatten().copied().collect();
    let observed = if known.is_empty() {
        None
    } else {
        match mode {
            Mode::Sum => known.iter().try_fold(0u64, |sum, n| sum.checked_add(*n)),
            Mode::Min => known.iter().min().copied(),
            Mode::FirstAvailable => known.iter().copied().find(|n| *n > 0).or(Some(0)),
        }
    };
    // An unknown earlier fallback might answer. An unknown later fallback cannot
    // change which positive backend is selected first.
    let remaining = match mode {
        Mode::FirstAvailable => values
            .iter()
            .copied()
            .find(|n| *n != Some(0))
            .unwrap_or(observed),
        _ if unknown == 0 => observed,
        _ => None,
    };
    InterfaceQuota {
        mode,
        state: if remaining.is_some() {
            "reported"
        } else {
            "unknown"
        },
        remaining,
        known_remaining: observed,
        partial: unknown > 0 && !known.is_empty(),
        unknown_backends: unknown,
        routing_hint: if remaining == Some(0) && unknown == 0 {
            "prefer_alternate"
        } else {
            "proceed"
        },
        backends,
    }
}

/// The deadline and task boundary isolate telemetry failures from its caller.
pub async fn bounded<F, Fut, T>(probe: F) -> Result<T, &'static str>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, &'static str>> + Send,
    T: Send + 'static,
{
    bounded_with(Duration::from_millis(1200), probe).await
}
/// Same isolation with an explicit budget, for callers whose providers are slower.
pub async fn bounded_with<F, Fut, T>(limit: Duration, probe: F) -> Result<T, &'static str>
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, &'static str>> + Send,
    T: Send + 'static,
{
    let mut task = tokio::spawn(async move { probe().await });
    match tokio::time::timeout(limit, &mut task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("adapter_error"),
        Err(_) => {
            task.abort();
            Err("timeout")
        }
    }
}
use super::router_quota::Pool;
trait QuotaSource {
    fn read(self) -> impl Future<Output = Pool> + Send;
}
struct RouterSource {
    router: &'static str,
    model: String,
}
impl QuotaSource for RouterSource {
    async fn read(self) -> Pool {
        super::router_quota::router_backends(self.router, self.model).await
    }
}
struct PlanSource {
    kind: &'static str,
    home: Option<PathBuf>,
}
impl QuotaSource for PlanSource {
    async fn read(self) -> Pool {
        let v = super::model_quotas::read_provider(self.kind, self.home.as_deref()).await;
        let mut b = BackendQuota::unknown(self.kind, "quota_fields_missing");
        b.state = v["state"].as_str().unwrap_or("unknown").into();
        b.error_class = v["error_class"].as_str().map(str::to_owned);
        b.used_percent = v["used_percent"].as_f64();
        b.reset_at = v["reset_at"].as_i64();
        if b.state == "reported"
            && v["limit_reached"] == true
            && (self.kind != "codex" || v["allowed"] == false)
        {
            b.remaining = Some(0);
        }
        if b.state == "reported" && b.remaining.is_none() {
            b.error_class = Some("call_count_unreported".into());
        }
        Pool::known(Mode::Sum, vec![b])
    }
}

pub fn adapter(provider: &str, base_url: Option<&str>) -> &'static str {
    let host = base_url
        .and_then(|s| reqwest::Url::parse(s).ok())
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    if host.split('.').any(|p| p == "ocx" || p == "opencodex") {
        return "ocx";
    }
    if host.split('.').any(|p| p == "omniroute") {
        return "omniroute";
    }
    match provider.to_ascii_lowercase().as_str() {
        "ocx" | "opencodex" => "ocx",
        "omniroute" => "omniroute",
        "openai" | "codex"
            if base_url.is_none() || matches!(host.as_str(), "api.openai.com" | "chatgpt.com") =>
        {
            "codex"
        }
        "zai" | "glm" | "z-ai" => "glm",
        "minimax" | "minimax-coding-plan" => "minimax",
        _ => "unknown",
    }
}
pub async fn snapshot(
    provider: &str,
    model: &str,
    base_url: Option<String>,
    home: Option<PathBuf>,
) -> Value {
    use std::collections::HashMap;
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::Instant;
    type RouteKey = (String, String, Option<String>, Option<PathBuf>);
    type Cache = HashMap<RouteKey, (Instant, Arc<tokio::sync::OnceCell<Value>>)>;
    static RECENT: LazyLock<Mutex<Cache>> = LazyLock::new(Mutex::default);
    let key = (
        provider.to_owned(),
        model.to_owned(),
        base_url.clone(),
        home.clone(),
    );
    let slot = {
        let mut cache = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, (created, _)| created.elapsed() < Duration::from_secs(10));
        if cache.len() >= 64 && !cache.contains_key(&key) {
            Arc::default()
        } else {
            cache
                .entry(key)
                .or_insert_with(|| (Instant::now(), Arc::default()))
                .1
                .clone()
        }
    };
    slot.get_or_init(|| read_snapshot(provider, model, base_url, home))
        .await
        .clone()
}
async fn read_snapshot(
    provider: &str,
    model: &str,
    base_url: Option<String>,
    home: Option<PathBuf>,
) -> Value {
    let kind = adapter(provider, base_url.as_deref());
    let model = model.to_owned();
    let result = bounded(move || async move {
        Ok(match kind {
            "ocx" | "omniroute" => {
                RouterSource {
                    router: kind,
                    model,
                }
                .read()
                .await
            }
            "unknown" => Pool::unknown("unrecognized_provider"),
            _ => PlanSource { kind, home }.read().await,
        })
    })
    .await;
    let pool = result.unwrap_or_else(Pool::unknown);
    let mut out = if let Some(reason) = pool.inventory_error {
        json!({"mode":null,"state":"unknown","remaining":null,"known_remaining":null,"partial":false,
            "unknown_backends":null,"backends":null,"observed_accounts":pool.accounts,"error_class":reason,"routing_hint":"proceed"})
    } else {
        json!(aggregate(pool.mode, pool.accounts))
    };
    // The accounts behind the interface are shown even when the local store
    // cannot say which of them serve this exact model.
    if pool.inventory_error.is_none() {
        out["model_membership"] = json!(pool.membership);
    }
    out["interface"] = json!(kind);
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    fn backend(n: Option<u64>) -> BackendQuota {
        let mut b = BackendQuota::unknown("fixture", "unknown");
        b.remaining = n;
        if n.is_some() {
            b.state = "reported".into();
            b.error_class = None;
        }
        b
    }
    #[test]
    fn interface_capacity_uses_only_observed_call_counts() {
        for (mode, nums, total, partial, observed, unknown) in [
            (
                Mode::Sum,
                vec![Some(3), None, Some(7)],
                None,
                true,
                Some(10),
                1,
            ),
            (
                Mode::Sum,
                vec![Some(0), Some(7)],
                Some(7),
                false,
                Some(7),
                0,
            ),
            (Mode::Sum, vec![None, None], None, false, None, 2),
            (
                Mode::Min,
                vec![Some(0), Some(2)],
                Some(0),
                false,
                Some(0),
                0,
            ),
            (
                Mode::FirstAvailable,
                vec![Some(0), Some(3), None],
                Some(3),
                true,
                Some(3),
                1,
            ),
            (
                Mode::FirstAvailable,
                vec![None, Some(9)],
                None,
                true,
                Some(9),
                1,
            ),
        ] {
            let q = aggregate(mode, nums.into_iter().map(backend).collect());
            assert_eq!(
                (
                    q.remaining,
                    q.partial,
                    q.known_remaining,
                    q.unknown_backends
                ),
                (total, partial, observed, unknown)
            );
            assert_eq!(
                q.routing_hint,
                if total == Some(0) && unknown == 0 {
                    "prefer_alternate"
                } else {
                    "proceed"
                }
            );
        }
    }
    #[tokio::test]
    async fn adapter_error_timeout_and_panic_leave_routing_open() {
        for sample in 0..3 {
            let probe = bounded(move || async move {
                match sample {
                    0 => Err("adapter_error"),
                    1 => std::future::pending().await,
                    _ => panic!("fixture panic"),
                }
            })
            .await;
            let result: Result<u64, _> = probe;
            let q = aggregate(
                Mode::Sum,
                vec![BackendQuota::unknown("test", result.unwrap_err())],
            );
            assert_eq!(q.routing_hint, "proceed");
        }
    }
}
