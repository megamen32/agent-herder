//! Model catalog reader trait, read validation, and the bound-profile catalog cache.

use super::types::*;
use crate::domain::address::InstanceRef;
use std::collections::HashSet;

/// Native readers are bound to one configured instance and return its raw
/// catalog. The application checks that binding before exposing the result.
#[allow(async_fn_in_trait)]
pub trait ModelCatalogReader {
    fn instance(&self) -> &InstanceRef;
    async fn read_catalog(&self) -> Result<Vec<ModelInfo>, ModelCatalogError>;
}

/// Read and validate a catalog for the exact requested node and instance.
pub async fn read_model_catalog<R: ModelCatalogReader>(
    expected: &InstanceRef,
    reader: &R,
) -> Result<ModelCatalog, ModelCatalogError> {
    let observed = reader.instance();
    if observed != expected {
        return Err(ModelCatalogError::InstanceMismatch {
            expected: expected.clone(),
            observed: observed.clone(),
        });
    }
    let models = reader.read_catalog().await?;
    let mut ids = HashSet::with_capacity(models.len());
    for model in &models {
        if model.id.trim().is_empty() {
            return Err(ModelCatalogError::EmptyModelId);
        }
        if !ids.insert(model.id.as_str()) {
            return Err(ModelCatalogError::DuplicateModelId(model.id.clone()));
        }
    }
    Ok(ModelCatalog {
        instance: observed.clone(),
        models,
    })
}

pub const MODEL_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(2500);

/// A read catalog is reused for a minute. A missed one for two seconds only:
/// a busy or slow reader must not be served as "no catalog" for a minute.
const CATALOG_TTL: std::time::Duration = std::time::Duration::from_secs(60);
const MISSED_CATALOG_TTL: std::time::Duration = std::time::Duration::from_secs(2);

type CatalogSlot =
    tokio::sync::Mutex<Option<(std::time::Instant, std::time::Duration, serde_json::Value)>>;

/// Source metadata travels with the actual observation, not the configured reader.
pub struct CatalogObservation {
    pub rows: Vec<ObservedModel>,
    pub source: String,
    pub warning: Option<String>,
}

/// Owned by one bound profile. Replacing the binding drops its observations.
#[derive(Default)]
pub struct CatalogCache(pub(super) CatalogSlot);

impl CatalogCache {
    pub async fn observe(
        &self,
        harness: &str,
        source: &str,
        read: impl std::future::Future<Output = Result<Vec<ObservedModel>, String>>,
    ) -> serde_json::Value {
        self.observe_dynamic(harness, async {
            read.await.map(|rows| CatalogObservation {
                rows,
                source: source.to_owned(),
                warning: None,
            })
        })
        .await
    }

    pub async fn observe_dynamic(
        &self,
        harness: &str,
        read: impl std::future::Future<Output = Result<CatalogObservation, String>>,
    ) -> serde_json::Value {
        use serde_json::json;
        use std::time::{Instant, SystemTime};
        let mut slot = self.0.lock().await;
        if let Some((time, ttl, value)) = &*slot
            && time.elapsed() < *ttl
        {
            return value.clone();
        }
        let (mut rows, source, warning, error) =
            match tokio::time::timeout(MODEL_TIMEOUT, read).await {
                Ok(Ok(observation)) if !observation.rows.is_empty() => (
                    observation.rows,
                    observation.source,
                    observation.warning,
                    None,
                ),
                Ok(Ok(observation)) => (
                    Vec::new(),
                    observation.source,
                    observation.warning,
                    Some("No current model catalog available".to_owned()),
                ),
                outcome => (
                    Vec::new(),
                    "unavailable".to_owned(),
                    None,
                    Some(match outcome {
                        Err(_) => "Model catalog timed out".to_owned(),
                        Ok(Err(reason)) if !reason.is_empty() => reason,
                        _ => "No current model catalog available".to_owned(),
                    }),
                ),
            };
        rows.sort_by_key(|row| !row.is_default);
        let mut seen = HashSet::new();
        rows.retain(|row| !row.id.is_empty() && seen.insert(row.id.clone()));
        let millis = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let stamp = chrono::DateTime::from_timestamp_millis(millis).unwrap_or_default();
        let mut value = json!({"harness":harness,"name":harness,
            "observedAtMs":stamp.timestamp_millis(),
            "observedAt":stamp.to_rfc3339_opts(chrono::SecondsFormat::Millis,true),
            "models":rows.iter().map(|m| &m.id).collect::<Vec<_>>(),
            "modelDetails":rows, "source":source});
        let missed = error.is_some() || warning.is_some();
        if let Some(warning) = warning {
            value["warning"] = json!(warning);
        }
        if let Some(error) = error {
            value["source"] = json!("unavailable");
            value["error"] = json!(error);
        } else if let Some(row) = rows.iter().find(|m| m.is_default) {
            value["defaultModel"] = json!(row.id);
        }
        let ttl = if missed {
            MISSED_CATALOG_TTL
        } else {
            CATALOG_TTL
        };
        *slot = Some((Instant::now(), ttl, value.clone()));
        value
    }
}
