use super::{CodexReadError, open_connection};
use crate::adapters::codex::connection::{CodexConnection, CodexInstance, RpcError};
#[cfg(test)]
use crate::application::models::MODEL_TIMEOUT;
use crate::application::models::{ObservedModel, catalog_reply};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant, SystemTime},
};

const SNAPSHOT_FRESH_AGE: Duration = Duration::from_secs(60);
const SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(3600);

struct Snapshot {
    rows: Vec<Value>,
    read_at: Instant,
    observed_at: SystemTime,
}

impl Snapshot {
    fn listed_model(&self, model: &str) -> Option<&Value> {
        self.rows
            .iter()
            .find(|row| [row["model"].as_str(), row["id"].as_str()].contains(&Some(model)))
    }
}

type RefreshOutcome = Result<Arc<Snapshot>, Arc<CodexReadError>>;

#[derive(Default)]
struct Refresh {
    outcome: Mutex<Option<RefreshOutcome>>,
    ready: Condvar,
}

impl Refresh {
    fn wait(&self, deadline: Instant) -> RefreshOutcome {
        let (outcome, _) = self
            .ready
            .wait_timeout_while(
                self.outcome.lock().unwrap(),
                deadline.saturating_duration_since(Instant::now()),
                |outcome| outcome.is_none(),
            )
            .unwrap();
        outcome
            .as_ref()
            .cloned()
            .unwrap_or_else(|| Err(CodexReadError::ModelCatalog("deadline elapsed").into()))
    }
}

#[derive(Default)]
struct CatalogState {
    connection: Option<CodexConnection>,
    last_good: Option<Arc<Snapshot>>,
    refresh: Option<Arc<Refresh>>,
}

/// One instance's dedicated model reader, shared by discovery and model validation.
pub struct CodexModelCatalog {
    instance: CodexInstance,
    timeout: Duration,
    state: Mutex<CatalogState>,
}

impl CodexModelCatalog {
    pub fn new(instance: CodexInstance, timeout: Duration) -> Self {
        Self {
            instance,
            timeout,
            state: Mutex::default(),
        }
    }

    fn read(
        self: &Arc<Self>,
        deadline: Instant,
        accepts: impl Fn(&Snapshot) -> bool,
    ) -> Result<(Arc<Snapshot>, bool), Arc<CodexReadError>> {
        let mut state = self.state.lock().unwrap();
        let reusable_snapshot = |snapshot: Option<&Arc<Snapshot>>, age| {
            snapshot
                .filter(|snapshot| snapshot.read_at.elapsed() < age && accepts(snapshot))
                .cloned()
        };
        let fallback = |snapshot, error| {
            reusable_snapshot(snapshot, SNAPSHOT_MAX_AGE)
                .map(|snapshot| (snapshot, true))
                .ok_or(error)
        };
        let deadline_error = || CodexReadError::ModelCatalog("deadline elapsed").into();
        if Instant::now() >= deadline {
            return fallback(state.last_good.as_ref(), deadline_error());
        }
        // A snapshot can only satisfy a positive lookup.
        if let Some(snapshot) = reusable_snapshot(state.last_good.as_ref(), SNAPSHOT_FRESH_AGE) {
            return Ok((snapshot, true));
        }
        let refresh = if let Some(refresh) = &state.refresh {
            Arc::clone(refresh)
        } else {
            let refresh = Arc::new(Refresh::default());
            let worker = Arc::clone(self);
            let work = Arc::clone(&refresh);
            let refresh_deadline = Instant::now() + self.timeout;
            if std::thread::Builder::new()
                .name("codex-model-catalog".into())
                .spawn(move || worker.complete_refresh(work, refresh_deadline))
                .is_ok()
            {
                state.refresh = Some(Arc::clone(&refresh));
            } else {
                *refresh.outcome.lock().unwrap() = Some(Err(CodexReadError::ModelCatalog(
                    "could not start refresh",
                )
                .into()));
            }
            refresh
        };
        drop(state);

        // Each caller can leave independently while the shared read continues.
        let outcome = refresh.wait(deadline);
        let state = self.state.lock().unwrap();
        let latest = state.last_good.as_ref();
        if let Ok(snapshot) = &outcome
            && snapshot.read_at <= deadline
            && snapshot.read_at.elapsed() < SNAPSHOT_FRESH_AGE
            && latest.is_some_and(|latest| Arc::ptr_eq(latest, snapshot))
        {
            return Ok((Arc::clone(snapshot), false));
        }
        // A timed-out waiter must never fall back to a replaced snapshot.
        fallback(latest, outcome.err().unwrap_or_else(deadline_error))
    }

    fn complete_refresh(&self, refresh: Arc<Refresh>, deadline: Instant) {
        let mut connection = self.state.lock().unwrap().connection.take();
        let rows = self.refresh(&mut connection, deadline);
        let mut published = refresh.outcome.lock().unwrap();
        let mut state = self.state.lock().unwrap();
        state.connection = connection;
        let outcome = rows.map_err(Arc::new).map(|rows| {
            let snapshot = Arc::new(Snapshot {
                rows,
                read_at: Instant::now(),
                observed_at: SystemTime::now(),
            });
            state.last_good = Some(Arc::clone(&snapshot));
            snapshot
        });
        *published = Some(outcome);
        state.refresh = None;
        refresh.ready.notify_all();
    }

    fn refresh(
        &self,
        slot: &mut Option<CodexConnection>,
        deadline: Instant,
    ) -> Result<Vec<Value>, CodexReadError> {
        if slot.as_mut().is_none_or(CodexConnection::unavailable) {
            *slot = Some(open_connection(
                &self.instance,
                self.timeout,
                Some(deadline),
            )?);
        }
        let connection = slot.as_mut().unwrap();
        let rows = pages(|cursor| {
            Ok(connection.request_until(
                "model/list",
                json!({"limit":100,"includeHidden":false,"cursor":cursor}),
                deadline,
            )?)
        })?;
        if rows.is_empty() {
            return Err(CodexReadError::ModelCatalog("contains no visible models"));
        }
        Ok(rows)
    }

    #[cfg(test)]
    pub(crate) fn age_snapshot(&self, age: Duration) {
        let mut state = self.state.lock().unwrap();
        Arc::get_mut(state.last_good.as_mut().unwrap())
            .unwrap()
            .read_at -= age;
    }

    #[cfg(test)]
    pub(crate) fn with_refresh_outcome_locked(&self, hold: impl FnOnce()) {
        let refresh = self.state.lock().unwrap().refresh.clone().unwrap();
        let _outcome = refresh.outcome.lock().unwrap();
        hold();
    }

    pub(crate) fn listed_model(
        self: &Arc<Self>,
        model: &str,
        deadline: Instant,
    ) -> Result<Option<Value>, Arc<CodexReadError>> {
        self.listed_model_matching(model, deadline, |_| true)
    }

    pub(crate) fn listed_model_matching(
        self: &Arc<Self>,
        model: &str,
        deadline: Instant,
        accepts: impl Fn(&Value) -> bool,
    ) -> Result<Option<Value>, Arc<CodexReadError>> {
        self.read(deadline, |snapshot| {
            snapshot.listed_model(model).is_some_and(&accepts)
        })
        .map(|(snapshot, _)| snapshot.listed_model(model).cloned())
    }

    #[cfg(test)]
    pub(crate) fn discover(self: &Arc<Self>, harness: &str) -> Value {
        self.discover_until(harness, Instant::now() + MODEL_TIMEOUT)
    }

    pub(crate) fn discover_until(self: &Arc<Self>, harness: &str, deadline: Instant) -> Value {
        let unavailable = |reason| {
            catalog_reply(
                harness,
                "unavailable",
                Vec::new(),
                SystemTime::now(),
                Some(reason),
            )
        };
        match self.read(deadline, |_| true) {
            Ok((snapshot, cached)) => {
                let models = observed_models(&snapshot.rows);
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
        if data.iter().any(|row| !valid_model_row(row)) {
            return Err(invalid("model/list page has an invalid model row"));
        }
        rows.extend(data.drain(..).filter(|row| row["hidden"] != true));
        match page.get("nextCursor") {
            Some(Value::Null) => return Ok(rows),
            Some(Value::String(next))
                if !next.trim().is_empty() && seen.len() < 128 && seen.insert(next.clone()) =>
            {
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

fn nonblank_string(value: &Value) -> bool {
    value.as_str().is_some_and(|id| !id.trim().is_empty())
}

fn valid_model_row(row: &Value) -> bool {
    let optional = |key, valid: fn(&Value) -> bool| {
        row.get(key)
            .is_none_or(|value| value.is_null() || valid(value))
    };
    (nonblank_string(&row["model"]) || nonblank_string(&row["id"]))
        && optional("model", nonblank_string)
        && optional("id", nonblank_string)
        && optional("hidden", Value::is_boolean)
        && optional("isDefault", Value::is_boolean)
        && optional("contextWindow", Value::is_u64)
        && optional("maxOutputTokens", Value::is_u64)
        && optional("supportedReasoningEfforts", |value| {
            value.as_array().is_some_and(|efforts| {
                efforts
                    .iter()
                    .all(|row| nonblank_string(&row["reasoningEffort"]))
            })
        })
        && optional("serviceTiers", |value| {
            value
                .as_array()
                .is_some_and(|tiers| tiers.iter().all(|row| nonblank_string(&row["id"])))
        })
        && optional("additionalSpeedTiers", |value| {
            value
                .as_array()
                .is_some_and(|tiers| tiers.iter().all(nonblank_string))
        })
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
    fn late_waiter_uses_catalog_published_before_deadline() {
        let root = tempfile::tempdir().unwrap();
        let catalog = Arc::new(CodexModelCatalog::new(
            CodexInstance {
                instance_id: "late-waiter".into(),
                executable: "/unused".into(),
                code_home: root.path().join("missing-profile"),
                cwd: "/unused".into(),
                socket_path: None,
            },
            MODEL_TIMEOUT,
        ));
        let snapshot = |model, read_at| {
            Arc::new(Snapshot {
                rows: vec![json!({"model": model})],
                read_at,
                observed_at: SystemTime::now(),
            })
        };
        let refresh = Arc::new(Refresh::default());
        {
            let mut state = catalog.state.lock().unwrap();
            state.last_good = Some(snapshot("removed", Instant::now() - SNAPSHOT_FRESH_AGE));
            state.refresh = Some(Arc::clone(&refresh));
        }
        let mut outcome = refresh.outcome.lock().unwrap();
        let deadline = Instant::now() + Duration::from_millis(500);
        let result = std::thread::scope(|scope| {
            let waiter = scope.spawn(|| catalog.listed_model("removed", deadline));
            while Arc::strong_count(&refresh) < 3 {
                assert!(Instant::now() < deadline, "waiter did not join the refresh");
                std::thread::yield_now();
            }
            {
                let mut state = catalog.state.lock().unwrap();
                let read_at = Instant::now();
                assert!(read_at < deadline);
                let current = snapshot("replacement", read_at);
                state.last_good = Some(Arc::clone(&current));
                state.refresh = None;
                *outcome = Some(Ok(current));
                refresh.ready.notify_all();
            }
            std::thread::sleep(
                deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(20),
            );
            drop(outcome);
            waiter.join().unwrap()
        });
        eprintln!("late waiter for removed model -> {result:?}");
        assert_eq!(result.unwrap(), None);
    }

    #[test]
    fn expired_snapshot_does_not_mask_catalog_failure() {
        let root = tempfile::tempdir().unwrap();
        let catalog = Arc::new(CodexModelCatalog::new(
            CodexInstance {
                instance_id: "expired".into(),
                executable: "/unused".into(),
                code_home: root.path().join("missing-profile"),
                cwd: "/unused".into(),
                socket_path: None,
            },
            MODEL_TIMEOUT,
        ));
        catalog.state.lock().unwrap().last_good = Some(Arc::new(Snapshot {
            rows: vec![json!({"model":"fixture"})],
            read_at: Instant::now() - SNAPSHOT_MAX_AGE,
            observed_at: SystemTime::now() - SNAPSHOT_MAX_AGE,
        }));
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
