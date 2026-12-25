//! Registry discovery uses only the bound, existing native ZCode instance.
//! Its short read budget leaves time for the legacy config fallback.
use herder::{
    adapters::zcode::connection::{ZcodeConnection, ZcodeInstance},
    application::models::{CatalogObservation, zcode},
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const REGISTRY_BUDGET: Duration = Duration::from_millis(1800);

async fn live(instance: &ZcodeInstance) -> Result<Value, &'static str> {
    let mut connection = ZcodeConnection::open(instance.clone())
        .await
        .map_err(|_| "Native ZCode connection unavailable")?;
    let response = connection
        .request("model-selection", "getView", json!([]), REGISTRY_BUDGET)
        .await
        .map(|response| response.payload)
        .map_err(|_| "Native ZCode registry read failed");
    // Dropping this one read-only socket is sufficient; a delayed close handshake
    // must not discard an already received registry or consume the fallback budget.
    drop(connection);
    response
}

async fn fallback(
    path: &Path,
    pinned: Option<&str>,
    reason: &'static str,
) -> Result<CatalogObservation, String> {
    let path = path.to_owned();
    let pinned = pinned.map(str::to_owned);
    let admission = herder::mcp::transport::retain_admission();
    tokio::task::spawn_blocking(move || {
        let _admission = admission;
        let config = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null);
        zcode::fallback(reason, &config, pinned.as_deref())
    })
    .await
    .map_err(|_| "Configured ZCode catalog reader unavailable".to_owned())
}

async fn read_with(
    path: &Path,
    pinned: Option<&str>,
    registry: impl std::future::Future<Output = Result<Value, &'static str>>,
) -> Result<CatalogObservation, String> {
    let view = tokio::time::timeout(REGISTRY_BUDGET, registry)
        .await
        .unwrap_or(Err("Native ZCode registry timed out"));
    let reason = match view {
        Ok(view) => match zcode::registry(&view) {
            Ok(rows) => return Ok(rows),
            Err(reason) => reason,
        },
        Err(reason) => reason,
    };
    fallback(path, pinned, reason).await
}

pub(super) async fn read(
    path: &Path,
    pinned: Option<&str>,
    instance: Option<&ZcodeInstance>,
) -> Result<CatalogObservation, String> {
    read_with(path, pinned, async {
        match instance {
            Some(instance) => live(instance).await,
            None => Err("Native ZCode profile unavailable"),
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::application::models::CatalogCache;

    #[tokio::test]
    async fn discovery_prefers_registry_and_fallback_has_an_explicit_warning() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, br#"{"model":{"main":"stale/old$medium"}}"#).unwrap();
        let cache = CatalogCache::default();
        let live = cache.observe_dynamic("zcode", read_with(&config, None, async {
            Ok(json!({"providers":[{"providerId":"live","models":[{"modelId":"fast","config":{"optionSpecs":{"reasoningLevel":{"values":["off","high"]}}}}]}]}))
        })).await;
        assert_eq!(live["models"], json!(["live/fast$off", "live/fast$high"]));
        assert_eq!(live["source"], "live");
        assert!(live.get("warning").is_none());

        let cache = CatalogCache::default();
        let fallback_value = cache
            .observe_dynamic(
                "zcode",
                read_with(&config, None, async {
                    Err("Synthetic registry unavailable")
                }),
            )
            .await;
        assert_eq!(fallback_value["models"], json!(["stale/old$medium"]));
        assert_eq!(fallback_value["source"], "config");
        assert!(
            fallback_value["warning"]
                .as_str()
                .unwrap()
                .contains("Synthetic registry unavailable")
        );
    }
    #[tokio::test(start_paused = true)]
    async fn busy_registry_respects_the_read_budget_and_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, br#"{"model":{"main":"fallback/model$low"}}"#).unwrap();
        let observation = read_with(&config, None, std::future::pending())
            .await
            .unwrap();
        assert_eq!(observation.source, "config");
        assert_eq!(observation.rows[0].id, "fallback/model$low");
        assert!(observation.warning.unwrap().contains("timed out"));
    }
}
