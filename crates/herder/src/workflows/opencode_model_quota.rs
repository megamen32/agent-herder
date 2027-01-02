//! An answered OpenCode turn can come from the provider's fallback. Keep its
//! answer, but skip that requested place on fresh asks until it proves recovery.

use super::{poll_matches, OpenCodeAnswerModel, WorkflowApplication};
use crate::adapters::worker_usage::Routes;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::path::Path;

const PROBE_MS: u64 = 15 * 60 * 1000;
pub(super) const EXHAUSTED: &str = "OpenCode model quota exhausted";

fn qualified(model: &str) -> bool {
    model
        .split_once('/')
        .is_some_and(|(provider, id)| !provider.is_empty() && !id.is_empty())
        && !model.chars().any(|c| c.is_whitespace() || c.is_control())
}

#[derive(Debug, PartialEq, Eq)]
enum Admission {
    Available,
    Skip(u64),
    Probe(u64),
}

fn admission(retry_at: Option<u64>, now: u64) -> Admission {
    match retry_at {
        Some(at) if at > now => Admission::Skip(at),
        Some(_) => Admission::Probe(now.saturating_add(PROBE_MS)),
        None => Admission::Available,
    }
}

/// Select only the assistant that answered this ask, never the session's current selection.
pub(super) fn remote_answer_model(
    messages: &Value,
    turn_id: Option<&str>,
    answer_id: &str,
) -> Option<OpenCodeAnswerModel> {
    let prompt = super::opencode_prompt_id(turn_id?);
    let rows = messages["page"]["messages"].as_array()?;
    if !rows
        .iter()
        .any(|row| row["role"] == "user" && row["id"] == prompt.as_str())
    {
        return None;
    }
    let row = rows.iter().find(|row| row["id"] == answer_id)?;
    let model = row["model"].as_str().filter(|model| qualified(model))?;
    if row["role"] != "assistant" || row["phase"] != "stop" || !row["created"].is_number() {
        return None;
    }
    let completed = row["completed"].as_f64()?;
    (completed >= row["created"].as_f64()?).then(|| OpenCodeAnswerModel {
        model: model.to_owned(),
        completed_ms: completed as u64,
    })
}

// All fields are taken from the authenticated poll's dispatch, not its
// request text or the session's current model selection.
const RECEIPT_FIELDS: [&str; 7] = [
    "harness", "turn_id", "delivery_key", "native_session_id",
    "session_ref", "child_instance", "instance",
];

fn answer_receipt(dispatch: &Value, answer: &OpenCodeAnswerModel, message_id: &str) -> Option<Value> {
    if dispatch["remote"] != true || dispatch["harness"] != "opencode"
        || dispatch["instance"] != dispatch["child_instance"]
        || dispatch["dispatched"] != true || message_id.is_empty()
        || !qualified(&answer.model) || answer.completed_ms == 0
    {
        return None;
    }
    let mut receipt = json!({
        "model": answer.model, "message_id": message_id, "remote": true
    });
    for field in RECEIPT_FIELDS {
        let part = dispatch[field].as_str()?;
        if part.is_empty() { return None; }
        receipt[field] = json!(part);
    }
    Some(receipt)
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_millis(250))?;
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS places (
            instance TEXT NOT NULL, model TEXT NOT NULL,
            observed INTEGER NOT NULL, retry_at INTEGER, probe_key TEXT,
            PRIMARY KEY (instance, model)
        )",
    )?;
    Ok(db)
}

fn switched(routes: &Routes, requested: &str, actual: &str) -> bool {
    requested != actual && routes.resolve(requested) != routes.resolve(actual)
}

fn note(
    path: &Path,
    instance: &str,
    requested: &str,
    observed: u64,
    retry_at: Option<u64>,
) -> rusqlite::Result<()> {
    open(path)?.execute(
        "INSERT INTO places (instance, model, observed, retry_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(instance, model) DO UPDATE SET observed=excluded.observed,
         retry_at=excluded.retry_at, probe_key=NULL
         WHERE excluded.observed > places.observed",
        params![instance, requested, observed, retry_at],
    )?;
    Ok(())
}

fn reserve_probe_or_skip(
    path: &Path,
    instance: &str,
    model: &str,
    key: &str,
    now: u64,
) -> rusqlite::Result<Option<u64>> {
    let mut db = open(path)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some((retry_at, probe_key)) = tx
        .query_row(
            "SELECT retry_at,probe_key FROM places WHERE instance=?1 AND model=?2",
            params![instance, model],
            |row| {
                Ok((
                    row.get::<_, Option<u64>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .optional()?
    else {
        return Ok(None);
    };
    if probe_key.as_deref() == Some(key) {
        return Ok(None);
    }
    match admission(retry_at, now) {
        Admission::Skip(at) => return Ok(Some(at)),
        Admission::Probe(at) => {
            tx.execute(
                "UPDATE places SET retry_at=?3, probe_key=?4 WHERE instance=?1 AND model=?2",
                params![instance, model, at, key],
            )?;
        }
        Admission::Available => {}
    }
    tx.commit()?;
    Ok(None)
}

impl WorkflowApplication {
    fn opencode_quota_path(&self) -> std::path::PathBuf {
        self.run_directory.with_extension("opencode-model-quota.db")
    }

    pub(super) fn record_opencode_answer(
        &self,
        id: &str,
        key: &str,
        dispatch: &Value,
        answer: &OpenCodeAnswerModel,
        message_id: &str,
        now: u64,
    ) {
        if !qualified(&answer.model) || answer.completed_ms == 0 {
            return;
        }
        let mut current = false;
        let saved = self.jobs.update(id, |job| {
            if poll_matches(job, key, dispatch) {
                let stored =
                    &mut job.result.as_mut().expect("active poll has result")["dispatch"][key];
                if stored["remote"] == true || dispatch["remote"] == true {
                    // A stale poll may not overwrite the current receipt.
                    if stored["remote"] != dispatch["remote"]
                        || RECEIPT_FIELDS.iter().any(|field| stored[*field] != dispatch[*field])
                    {
                        return;
                    }
                    stored["actual_model_receipt"] =
                        answer_receipt(dispatch, answer, message_id).unwrap_or(Value::Null);
                }
                stored["actual_model"] = json!(answer.model);
                current = true;
            }
        });
        if saved.is_ok()
            && current
            && let Some(instance) = dispatch["child_instance"].as_str()
            && let Some(requested) = dispatch["asked_model"]
                .as_str()
                .filter(|model| qualified(model))
        {
            let path = self.opencode_quota_path();
            let switched = switched(&Routes::read(), requested, &answer.model);
            if switched || path.exists() {
                let retry_at = switched.then(|| now.saturating_add(PROBE_MS));
                if let Err(error) = note(&path, instance, requested, answer.completed_ms, retry_at)
                {
                    crate::application::log_queue::line(format!(
                        "[workflow {id}] could not record OpenCode quota: {error}"
                    ));
                }
            }
        }
    }

    pub(super) fn opencode_quota_skip(
        &self,
        instance: &str,
        model: Option<&str>,
        run: &str,
        call: &str,
        now: u64,
    ) -> Option<u64> {
        let model = model.filter(|model| qualified(model))?;
        let path = self.opencode_quota_path();
        if !path.exists() {
            return None;
        }
        match reserve_probe_or_skip(&path, instance, model, &format!("{run}:{call}"), now) {
            Ok(skip) => skip,
            Err(error) => {
                crate::application::log_queue::line(format!(
                    "[workflow] OpenCode quota unavailable: {error}; allowing ask"
                ));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const REQUESTED: &str = "opencode/deepseek-v4.1-flash-free";
    const ACTUAL: &str = "zai-coding-plan/glm-5.3-flash";

    #[test]
    fn one_place_stays_out_of_quota_between_probes_and_recovers_on_a_real_answer() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("quota.db");
        note(&db, "oc", REQUESTED, 7, Some(10 + PROBE_MS)).unwrap();
        assert_eq!(
            reserve_probe_or_skip(&db, "oc", REQUESTED, "first", 11).unwrap(),
            Some(10 + PROBE_MS)
        );
        assert_eq!(
            reserve_probe_or_skip(&db, "other-oc", REQUESTED, "first", 11).unwrap(),
            None
        );
        assert_eq!(
            reserve_probe_or_skip(&db, "oc", ACTUAL, "first", 11).unwrap(),
            None
        );
        assert_eq!(
            reserve_probe_or_skip(&db, "oc", REQUESTED, "probe", 10 + PROBE_MS).unwrap(),
            None
        );
        assert_eq!(
            reserve_probe_or_skip(&db, "oc", REQUESTED, "other", 10 + PROBE_MS).unwrap(),
            Some(10 + 2 * PROBE_MS)
        );
        assert_eq!(
            reserve_probe_or_skip(&db, "oc", REQUESTED, "probe", 10 + PROBE_MS + 1).unwrap(),
            None
        );
        note(&db, "oc", REQUESTED, 12, None).unwrap();
        note(&db, "oc", REQUESTED, 7, Some(10 + 3 * PROBE_MS)).unwrap();
        assert_eq!(
            reserve_probe_or_skip(&db, "oc", REQUESTED, "other", 10 + PROBE_MS + 2).unwrap(),
            None
        );
    }

    #[test]
    fn admission_is_a_skip_until_the_probe_is_due() {
        assert_eq!(admission(None, 0), Admission::Available);
        assert_eq!(admission(Some(10), 9), Admission::Skip(10));
        assert_eq!(admission(Some(10), 10), Admission::Probe(10 + PROBE_MS));
        assert!(qualified(REQUESTED));
        assert!(!qualified("deepseek-v4.1-flash-free"));
        assert!(!qualified("opencode/"));
        assert!(!qualified("opencode/bad\nmodel"));
    }

    #[test]
    fn a_variant_or_configured_alias_is_not_a_model_switch() {
        let routes = Routes::from_config(json!({"providers":{"opencodex":{"models":{
            "alias":{"modelID":"main/luna"}
        }}}}));
        assert!(switched(&routes, REQUESTED, ACTUAL));
        assert!(!switched(
            &routes,
            "opencodex/alias#high",
            "opencodex/main/luna"
        ));
        assert!(switched(&routes, "opencodex/alias", "opencodex/maha/luna"));
    }

    #[test]
    fn receipt_needs_observed_remote_turn_identity_not_requested_model() {
        let mut dispatch = json!({
            "remote": true, "dispatched": true, "harness": "opencode",
            "turn_id": "turn", "delivery_key": "delivery", "native_session_id": "native",
            "session_ref": "session:fixture", "instance": "oc", "child_instance": "oc",
            "asked_model": REQUESTED
        });
        let answer = OpenCodeAnswerModel { model: ACTUAL.into(), completed_ms: 40 };
        let receipt = answer_receipt(&dispatch, &answer, "assistant").unwrap();
        assert_eq!(receipt, json!({
            "model": ACTUAL, "message_id": "assistant", "remote": true,
            "harness": "opencode", "turn_id": "turn", "delivery_key": "delivery",
            "native_session_id": "native", "session_ref": "session:fixture",
            "instance": "oc", "child_instance": "oc"
        }));
        assert!(answer_receipt(&dispatch, &answer, "").is_none());
        for field in RECEIPT_FIELDS {
            let before = dispatch[field].take();
            assert!(answer_receipt(&dispatch, &answer, "assistant").is_none(), "{field}");
            dispatch[field] = before;
        }
        dispatch["child_instance"] = json!("wrong");
        assert!(answer_receipt(&dispatch, &answer, "assistant").is_none());
    }

    #[test]
    fn completed_assistant_model_is_not_taken_from_another_turn() {
        let messages = json!({"page":{"messages":[
            {"id":"user", "role":"user","created":25},
            {"id":"previous", "role":"assistant", "phase":"stop", "model":REQUESTED,"created":10,"completed":20},
            {"id":"current", "role":"assistant", "phase":"stop", "model":ACTUAL,"created":30,"completed":40}
        ]}});
        let answer = remote_answer_model(&messages, Some("user"), "current").unwrap();
        assert_eq!((answer.model.as_str(), answer.completed_ms), (ACTUAL, 40));
        assert!(remote_answer_model(&messages, Some("user"), "unknown").is_none());
        assert!(remote_answer_model(&messages, None, "current").is_none());
        assert!(remote_answer_model(&messages, Some("other"), "current").is_none());
    }
}
