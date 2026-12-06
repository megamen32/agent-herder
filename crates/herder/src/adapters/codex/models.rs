use super::{CodexReadError, open_connection};
use crate::adapters::codex::connection::{CodexConnection, CodexInstance, RpcError};
use crate::application::models::{MODEL_TIMEOUT, ObservedModel, catalog_reply};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(3600);

struct Snapshot {
    rows: Vec<Value>,
    read_at: Instant,
    observed_at: SystemTime,
}

impl Snapshot {
    fn listed_model(&self, model: &str) -> Option<Value> {
        self.rows
            .iter()
            .find(|row| [row["model"].as_str(), row["id"].as_str()].contains(&Some(model)))
            .cloned()
    }
}

/// One instance's dedicated model reader, shared by discovery and model validation.
pub struct CodexModelCatalog {
    instance: CodexInstance,
    connection: Mutex<Option<CodexConnection>>,
    last_good: Mutex<Option<Arc<Snapshot>>>,
}

impl CodexModelCatalog {
    pub fn new(instance: CodexInstance) -> Self {
        Self {
            instance,
            connection: Mutex::default(),
            last_good: Mutex::default(),
        }
    }

    fn read(&self, deadline: Instant) -> Result<(Arc<Snapshot>, bool), CodexReadError> {
        match self.refresh(deadline) {
            Ok(snapshot) => Ok((snapshot, false)),
            Err(error) => {
                let snapshot = self.last_good.lock().unwrap();
                snapshot
                    .as_ref()
                    .filter(|snapshot| snapshot.read_at.elapsed() < SNAPSHOT_MAX_AGE)
                    .map(|snapshot| (Arc::clone(snapshot), true))
                    .ok_or(error)
            }
        }
    }

    fn refresh(&self, deadline: Instant) -> Result<Arc<Snapshot>, CodexReadError> {
        let mut slot = self
            .connection
            .try_lock()
            .map_err(|_| CodexReadError::ModelCatalog("reader is busy or unavailable"))?;
        if slot.as_mut().is_none_or(CodexConnection::unavailable) {
            *slot = Some(open_connection(
                &self.instance,
                MODEL_TIMEOUT,
                Some(deadline),
            )?);
        }
        let connection = slot.as_mut().unwrap();
        let rows = pages(|cursor| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(CodexReadError::ModelCatalog("deadline elapsed"));
            }
            Ok(connection.request(
                "model/list",
                json!({"limit":100,"includeHidden":false,"cursor":cursor}),
                remaining,
            )?)
        })?;
        let snapshot = Arc::new(Snapshot {
            rows,
            read_at: Instant::now(),
            observed_at: SystemTime::now(),
        });
        *self.last_good.lock().unwrap() = Some(Arc::clone(&snapshot));
        Ok(snapshot)
    }

    pub(crate) fn listed_model(
        &self,
        model: &str,
        deadline: Instant,
    ) -> Result<Option<Value>, CodexReadError> {
        self.read(deadline)
            .map(|(snapshot, _)| snapshot.listed_model(model))
    }

    pub(crate) fn discover(&self, harness: &str) -> Value {
        let unavailable = |reason| {
            catalog_reply(
                harness,
                "unavailable",
                Vec::new(),
                SystemTime::now(),
                Some(reason),
            )
        };
        match self.read(Instant::now() + MODEL_TIMEOUT) {
            Ok((snapshot, cached)) => {
                let models = observed_models(&snapshot.rows);
                if models.is_empty() {
                    return unavailable("No current model catalog available".into());
                }
                let source = if cached { "cached" } else { "live" };
                catalog_reply(harness, source, models, snapshot.observed_at, None)
            }
            Err(error) => unavailable(error.to_string()),
        }
    }
}

fn pages(
    mut request: impl FnMut(Option<&str>) -> Result<Value, CodexReadError>,
) -> Result<Vec<Value>, CodexReadError> {
    let invalid = |reason: &str| {
        CodexReadError::Rpc(RpcError::MalformedResponse {
            request_id: 0,
            reason: reason.into(),
        })
    };
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = None;
    loop {
        let mut page = request(cursor.as_deref())?;
        let data = page
            .get_mut("data")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("model/list page has no data array"))?;
        rows.extend(data.drain(..).filter(|row| row["hidden"] != true));
        match &page["nextCursor"] {
            Value::Null => return Ok(rows),
            Value::String(next) if next.is_empty() => return Ok(rows),
            Value::String(next) if seen.len() < 128 && seen.insert(next.clone()) => {
                cursor = Some(next.clone());
            }
            _ => {
                return Err(invalid(
                    "model/list returned a repeated or invalid page cursor",
                ));
            }
        }
    }
}

fn observed_models(rows: &[Value]) -> Vec<ObservedModel> {
    rows.iter()
        .filter_map(|row| {
            let id = row["model"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .or(row["id"].as_str())?;
            let mut model = ObservedModel::new(id);
            model.is_default = row["isDefault"] == true;
            model.context_tokens = row["contextWindow"].as_u64();
            model.output_tokens = row["maxOutputTokens"].as_u64();
            Some(model)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_pages_preserve_native_ids_and_reject_cycles() {
        let result = observed_models(&pages(|cursor| Ok(match cursor {
            None => json!({"data":[{"model":"preferred","isDefault":true},{"model":"off","hidden":true}],"nextCursor":"page2"}),
            Some("page2") => json!({"data":[{"id":"second","contextWindow":123}],"nextCursor":null}),
            _ => panic!("unexpected cursor"),
        })).unwrap());
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].id, "preferred");
        assert!(result[0].is_default);
        assert_eq!(result[1].context_tokens, Some(123));
        assert!(pages(|_| Ok(json!({"data":[],"nextCursor":"loop"}))).is_err());
        assert!(pages(|_| Ok(json!({"nextCursor":"loop"}))).is_err());
        assert!(pages(|_| Ok(json!(123))).is_err());
    }

    #[test]
    fn expired_snapshot_does_not_mask_catalog_failure() {
        let catalog = CodexModelCatalog::new(CodexInstance {
            instance_id: "expired".into(),
            executable: "/unused".into(),
            code_home: "/unused".into(),
            cwd: "/unused".into(),
            socket_path: None,
        });
        *catalog.last_good.lock().unwrap() = Some(Arc::new(Snapshot {
            rows: vec![json!({"model":"fixture"})],
            read_at: Instant::now() - SNAPSHOT_MAX_AGE,
            observed_at: SystemTime::now() - SNAPSHOT_MAX_AGE,
        }));
        let _busy_reader = catalog.connection.lock().unwrap();
        let result = catalog.discover("codex");
        eprintln!(
            "expired snapshot -> source={}, error={}",
            result["source"], result["error"]
        );
        assert_eq!(result["source"], "unavailable");
        assert_eq!(result["models"], json!([]));
        assert!(
            catalog
                .listed_model("fixture", Instant::now() + MODEL_TIMEOUT)
                .is_err()
        );
    }
}
