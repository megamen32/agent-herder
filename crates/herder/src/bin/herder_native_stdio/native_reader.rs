//! Read-only, instance-bound Codex snapshot and exact receipt observation.
use herder::{
    adapters::codex::{connection::CodexInstance, read::CodexReader},
    application::scoped_stop::wait_automation::{
        NativeTurn, NativeTurnReader, NativeTurnStatus, native_turn,
    },
    domain::{
        adapter::{
            NativeReceipt, NativeSessionReader, Observation, ReadError, SessionActivity,
            SessionSnapshot,
        },
        address::{
            Authorization, Availability, Capability, CapabilityVersion, InstanceRef,
            SessionAddress, Support,
        },
    },
};
use serde_json::Value;
use std::{sync::Mutex, time::Duration};

pub struct NativeReader {
    instance: InstanceRef,
    reader: Mutex<CodexReader>,
}
impl NativeReader {
    pub fn open(
        process: CodexInstance,
        instance: InstanceRef,
        timeout: Duration,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if process.instance_id != instance.instance_id || timeout.is_zero() {
            return Err("invalid reader instance or timeout".into());
        }
        Ok(Self {
            instance,
            reader: Mutex::new(CodexReader::open(process, timeout)?),
        })
    }
    fn read(&self, target: &SessionAddress) -> Result<Value, ReadError> {
        if target.instance != self.instance || target.native_session_id.is_empty() {
            return Err(ReadError("wrong instance or empty target".into()));
        }
        self.reader
            .lock()
            .map_err(|_| ReadError("reader lock poisoned".into()))?
            .read_thread_with_turns(&target.native_session_id)
            .map_err(|error| ReadError(error.to_string()))
    }
}
fn exact_wait_turn(
    thread: &Value,
    captured: Option<&str>,
    successor: bool,
) -> Result<Option<NativeTurn>, ReadError> {
    let turns = thread
        .get("turns")
        .and_then(Value::as_array)
        .ok_or_else(|| ReadError("thread turns unavailable".into()))?;
    let mut seen = std::collections::HashSet::new();
    let mut parsed = Vec::new();
    for turn in turns {
        let id = turn
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ReadError("turn identity unavailable".into()))?;
        if !seen.insert(id) {
            return Err(ReadError("ambiguous turn identity".into()));
        }
        let status = turn
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(|| ReadError("turn state unavailable".into()))?;
        if !matches!(
            status,
            "inProgress" | "completed" | "failed" | "interrupted"
        ) {
            return Err(ReadError("turn state unavailable".into()));
        }
        parsed.push(native_turn(id, status).ok_or_else(|| ReadError("invalid turn proof".into()))?);
    }
    if let Some(captured) = captured {
        let mut turns = parsed.into_iter();
        let found = turns.find(|t| t.turn_id == captured);
        return Ok(if successor { found.and_then(|_| turns.next()) } else { found });
    }
    let mut running = parsed
        .iter()
        .filter(|t| t.status == NativeTurnStatus::Running);
    let active = running.next();
    if running.next().is_some() {
        return Err(ReadError("ambiguous current turn".into()));
    }
    // thread/read exposes the ordered native turn history. Explicit turn status
    // is required even when the enclosing thread advertises idle.
    Ok(active.or_else(|| parsed.last()).cloned())
}
impl NativeTurnReader for NativeReader {
    fn current_turn(&self, target: &SessionAddress) -> Result<Option<NativeTurn>, ReadError> {
        exact_wait_turn(&self.read(target)?, None, false)
    }
    fn next_turn(&self, target: &SessionAddress, baseline: &str) -> Result<Option<NativeTurn>, ReadError> {
        exact_wait_turn(&self.read(target)?, Some(baseline), true)
    }
    fn observed_turn(
        &self,
        target: &SessionAddress,
        turn_id: &str,
    ) -> Result<Option<NativeTurn>, ReadError> {
        exact_wait_turn(&self.read(target)?, Some(turn_id), false)
    }
}
fn activity(thread: &Value) -> SessionActivity {
    let Some(turns) = thread.get("turns").and_then(Value::as_array) else {
        return SessionActivity::Unknown;
    };
    let mut active = None;
    for turn in turns {
        match turn.get("status").and_then(Value::as_str) {
            Some("inProgress") => {
                let Some(id) = turn
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                else {
                    return SessionActivity::Unknown;
                };
                if active.replace(id.to_owned()).is_some() {
                    return SessionActivity::Unknown;
                }
            }
            Some("completed" | "failed" | "interrupted") => {}
            _ => return SessionActivity::Unknown,
        }
    }
    active
        .map(|turn_id| SessionActivity::Busy { turn_id })
        .unwrap_or(SessionActivity::Idle)
}
fn observe(thread: &Value, receipt: &NativeReceipt) -> Observation {
    let unknown = || Observation::Unknown {
        receipt: receipt.clone(),
    };
    let Some(turns) = thread.get("turns").and_then(Value::as_array) else {
        return unknown();
    };
    let mut found = turns
        .iter()
        .filter(|t| t.get("id").and_then(Value::as_str) == Some(receipt.native_id.as_str()));
    let Some(turn) = found.next() else {
        return unknown();
    };
    if found.next().is_some() {
        return unknown();
    }
    match turn.get("status").and_then(Value::as_str) {
        Some("inProgress")
            if turn
                .get("items")
                .and_then(Value::as_array)
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item.get("type").and_then(Value::as_str) == Some("userMessage"))
                }) =>
        {
            Observation::Confirmed {
                receipt: receipt.clone(),
            }
        }
        Some("inProgress") => Observation::Pending {
            receipt: receipt.clone(),
        },
        Some("completed")
            if turn
                .get("items")
                .and_then(Value::as_array)
                .is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item.get("type").and_then(Value::as_str) == Some("userMessage"))
                }) =>
        {
            Observation::Confirmed {
                receipt: receipt.clone(),
            }
        }
        Some("failed" | "interrupted") => unknown(),
        _ => unknown(),
    }
}
pub fn snapshot_from_metadata(target: &SessionAddress, thread: &Value) -> SessionSnapshot {
    snapshot_from_thread(target, thread)
}
pub fn snapshot_from_thread(target: &SessionAddress, thread: &Value) -> SessionSnapshot {
    SessionSnapshot {
        address: target.clone(),
        human_stop: false,
        activity: activity(thread),
        capabilities: ["deliver.start", "deliver.queue", "deliver.current"]
            .into_iter()
            .map(|name| Capability {
                name: name.into(),
                version: CapabilityVersion {
                    adapter_version: "codex-native".into(),
                    capability_version: "1".into(),
                },
                supported: Support::Supported,
                available: Availability::Available,
                authorized: Authorization::Authorized,
            })
            .collect(),
    }
}
impl NativeSessionReader for NativeReader {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        let thread = self.read(target)?;
        Ok(snapshot_from_thread(target, &thread))
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        let thread = self.read(&receipt.target)?;
        Ok(observe(&thread, receipt))
    }

    async fn reconcile_admitted_recovery(
        &self,
        receipt: &NativeReceipt,
        key: &str,
    ) -> Result<Observation, ReadError> {
        if receipt.target.instance != self.instance {
            return Err(ReadError("wrong Codex receipt instance".into()));
        }
        self.reader
            .try_lock()
            .map_err(|_| ReadError("Codex receipt reader unavailable".into()))?
            .observe_admitted_recovery(receipt, key)
            .map_err(|error| ReadError(error.to_string()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use herder::domain::address::NodeRef;
    use serde_json::json;
    #[test]
    fn waits_require_exact_native_turn_and_keep_prior_turn_proof_after_a_new_run() {
        let thread = json!({"status":{"type":"idle"},"turns":[{"id":"old","status":"failed"},{"id":"current","status":"inProgress"}]});
        assert_eq!(
            exact_wait_turn(&thread, None, false).unwrap().unwrap().turn_id,
            "current"
        );
        let old = exact_wait_turn(&thread, Some("old"), false).unwrap().unwrap();
        assert_eq!(old.status, NativeTurnStatus::Failed);
        assert_eq!(exact_wait_turn(&thread, Some("missing"), false).unwrap(), None);
        assert_eq!(
            exact_wait_turn(&json!({"status":{"type":"idle"},"turns":[]}), None, false).unwrap(),
            None
        );
        for malformed in [
            json!({"turns":[{"id":"same","status":"completed"},{"id":"same","status":"completed"}]}),
            json!({"turns":[{"id":"a","status":"inProgress"},{"id":"b","status":"inProgress"}]}),
            json!({"turns":[{"id":"a","status":"idle"}]}),
            json!({"turns":[{"status":"completed"}]}),
        ] {
            assert!(exact_wait_turn(&malformed, None, false).is_err());
        }
    }
    #[test]
    fn successor_is_first_turn_after_baseline() {
        let thread = json!({"turns":[{"id":"old","status":"completed"},
            {"id":"next","status":"completed"},{"id":"later","status":"inProgress"}]});
        for (baseline, expected) in [("old", Some("next")), ("next", Some("later")),
            ("later", None), ("missing", None)] {
            assert_eq!(exact_wait_turn(&thread, Some(baseline), true).unwrap()
                .as_ref().map(|t| t.turn_id.as_str()), expected);
        }
    }
    fn receipt() -> NativeReceipt {
        NativeReceipt {
            target: SessionAddress {
                instance: InstanceRef {
                    node: NodeRef("n".into()),
                    instance_id: "i".into(),
                },
                native_session_id: "s".into(),
            },
            native_id: "t".into(),
        }
    }
    #[test]
    fn exact_completed_turn_needs_user_item() {
        let r = receipt();
        assert!(matches!(
            observe(
                &json!({"turns":[{"id":"t","status":"completed","items":[]}]}),
                &r
            ),
            Observation::Unknown { .. }
        ));
        assert!(matches!(
            observe(
                &json!({"turns":[{"id":"t","status":"completed","items":[{"type":"userMessage"}]}]}),
                &r
            ),
            Observation::Confirmed { .. }
        ));
        assert!(matches!(
            observe(
                &json!({"turns":[{"id":"t","status":"inProgress","items":[{"type":"userMessage"}]}]}),
                &r
            ),
            Observation::Confirmed { .. }
        ));
        assert!(matches!(
            observe(
                &json!({"turns":[{"id":"t","status":"inProgress","items":[]}]}),
                &r
            ),
            Observation::Pending { .. }
        ));
        assert!(matches!(
            observe(
                &json!({"turns":[{"id":"other","status":"completed","items":[{"type":"userMessage"}]}]}),
                &r
            ),
            Observation::Unknown { .. }
        ));
    }
    #[test]
    fn malformed_and_multiple_active_are_unknown() {
        assert_eq!(
            activity(
                &json!({"turns":[{"id":"a","status":"inProgress"},{"id":"b","status":"inProgress"}]})
            ),
            SessionActivity::Unknown
        );
        assert_eq!(activity(&json!({"turns":[]})), SessionActivity::Idle);
        assert_eq!(
            activity(&json!({"turns":[{"status":"new"}]})),
            SessionActivity::Unknown
        );
    }
    #[test]
    fn metadata_uses_live_turn_state() {
        let r = receipt();
        use herder::domain::adapter::{SendCommand, SendMode, decide_send};
        let active = snapshot_from_metadata(
            &r.target,
            &json!({"turns":[{"id":"turn-1","status":"inProgress"}]}),
        );
        assert_eq!(
            decide_send(
                &active,
                &SendCommand {
                    mode: SendMode::Current
                }
            )
            .unwrap()
            .expected_turn
            .as_deref(),
            Some("turn-1")
        );
        assert_eq!(
            snapshot_from_metadata(&r.target, &json!({"status":{"type":"active"},"turns":[]}))
                .activity,
            SessionActivity::Idle
        );
        assert_eq!(
            snapshot_from_metadata(
                &r.target,
                &json!({"status":{"type":"idle"},"turns":[{"id":"turn-1","status":"inProgress"}]})
            )
            .activity,
            SessionActivity::Busy {
                turn_id: "turn-1".into()
            }
        );
        assert_eq!(
            snapshot_from_metadata(&r.target, &json!({"status":{"type":"active"}})).activity,
            SessionActivity::Unknown
        );
    }
    fn receipt_server(status: &str, with_user: bool) -> String {
        let items = if with_user {
            "[{'type':'userMessage'}]"
        } else {
            "[]"
        };
        format!(r#"#!/usr/bin/python3
import json,os,sys
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r: continue
 if r['method']=='initialize': result={{'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}}
 elif r['method']=='thread/read':
  assert r['params']['threadId']=='s' and r['params']['includeTurns'] is False
  result={{'thread':{{'id':'s'}}}}
 elif r['method']=='thread/turns/list':
  assert r['params']['itemsView']=='summary'
  result={{'data':[{{'id':'t','status':'{status}','items':{items}}}], 'nextCursor':None}}
 else: raise Exception('unexpected method')
 print(json.dumps({{'id':r['id'],'result':result}}),flush=True)
"#, status=status, items=items)
    }

    #[tokio::test]
    async fn running_turn_with_user_item_confirms_without_waiting_for_completion() {
        for (status, with_user, expected) in [("inProgress", true, true), ("inProgress", false, false)] {
            let dir = std::env::temp_dir().join(format!(
                "herder-running-reader-{}-{:?}-{}",
                std::process::id(),
                std::thread::current().id(),
                with_user
            ));
            std::fs::create_dir(&dir).unwrap();
            let script = dir.join("codex");
            crate::local_owner::test_support::write_executable(&script, &receipt_server(status, with_user));
            let r = receipt();
            let process = CodexInstance {
                instance_id: "i".into(),
                executable: script,
                code_home: dir.clone(),
                cwd: dir.clone(),
                socket_path: None,
            };
            let reader = NativeReader::open(process, r.target.instance.clone(), Duration::from_secs(3)).unwrap();
            assert_eq!(matches!(reader.reconcile(&r).await.unwrap(), Observation::Confirmed { .. }), expected);
            drop(reader);
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[tokio::test]
    async fn reader_checks_profile_target_and_exact_receipt_over_rpc() {
        let dir = std::env::temp_dir().join(format!(
            "herder-reader-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let script = dir.join("codex");
        crate::local_owner::test_support::write_executable(&script, &receipt_server("completed", true));
        let r = receipt();
        let process = CodexInstance {
            instance_id: "i".into(),
            executable: script,
            code_home: dir.clone(),
            cwd: dir.clone(),
            socket_path: None,
        };
        let reader =
            NativeReader::open(process, r.target.instance.clone(), Duration::from_secs(3)).unwrap();
        assert_eq!(
            reader.snapshot(&r.target).await.unwrap().activity,
            SessionActivity::Idle
        );
        assert!(matches!(
            reader.reconcile(&r).await.unwrap(),
            Observation::Confirmed { .. }
        ));
        assert_eq!(
            reader.current_turn(&r.target).unwrap(),
            Some(NativeTurn {
                turn_id: "t".into(),
                completed_at_ms: None,
                status: NativeTurnStatus::Completed,
                last_assistant: None,
                failure: None,
            })
        );
        assert!(reader.observed_turn(&r.target, "other").unwrap().is_none());
        let mut wrong = r.target.clone();
        wrong.instance.instance_id = "other".into();
        assert!(reader.snapshot(&wrong).await.is_err());
        drop(reader);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
