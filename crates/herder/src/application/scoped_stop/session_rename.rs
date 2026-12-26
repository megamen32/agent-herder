//! The explicit owner-panel rename, separate from saving private labels.
use super::{GateError, ScopedAuthority, scope_held, scope_identity_valid};
use crate::{
    adapters::ahap_contract::Target,
    application::reconcile::ReceiptBinding,
    auth::identity::{Caller, ConnectionIdentity, Grant},
    domain::address::{InstanceRef, SessionRef},
    store::intents::{NewIntent, PrepareResult},
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub fn valid_title(title: &str) -> bool {
    !title.is_empty()
        && title.trim() == title
        && title.len() <= 512
        && !title.chars().any(char::is_control)
}
pub fn valid_operation(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            14 => b == b'4',
            19 => matches!(b, b'8' | b'9' | b'a' | b'b'),
            _ => b.is_ascii_digit() || matches!(b, b'a'..=b'f'),
        })
}
fn observed_title<'a>(raw: &'a Value, target: &Target) -> Option<&'a str> {
    if raw["id"] != target.session_id
        || raw["harness"] != target.harness
        || raw["hostId"] != target.host_id
    {
        return None;
    }
    raw["title"].as_str().filter(|s| valid_title(s))
}
fn digest(v: Value) -> String {
    Sha256::digest(v.to_string().as_bytes())
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Outcome {
    Confirmed,
    NotAttempted,
    Unknown,
}
impl Outcome {
    fn text(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::NotAttempted => "not_attempted",
            Self::Unknown => "unknown",
        }
    }
    fn journal(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::NotAttempted => "rejected",
            Self::Unknown => "unknown",
        }
    }
}
fn classify(raw: &Value, target: &Target, prior: &str, title: &str) -> Outcome {
    if raw["renameReceiptType"] != "rename-expected-title-v1"
        || raw["sessionId"] != target.session_id
        || raw["title"] != title
    {
        return Outcome::Unknown;
    }
    if raw["state"] == "confirmed"
        && raw["ok"] == true
        && raw["previousTitle"] == prior
        && raw.get("nonRetryable").is_none_or(|v| v == false)
    {
        return Outcome::Confirmed;
    }
    if raw["state"] == "not_attempted"
        && raw["ok"] == false
        && raw["expectedPriorTitle"] == prior
        && raw["nonRetryable"] == false
    {
        return Outcome::NotAttempted;
    }
    Outcome::Unknown
}
pub struct Rename<'a> {
    pub session: &'a SessionRef,
    pub instance: &'a InstanceRef,
    pub target: &'a Target,
    pub change: Option<Change<'a>>,
}
#[derive(Clone, Copy)]
pub struct Change<'a> {
    pub operation: &'a str,
    pub previous: &'a str,
    pub title: &'a str,
    pub prior_unknown_acknowledged: bool,
}
impl Change<'_> {
    fn valid(&self) -> bool {
        valid_operation(self.operation)
            && valid_title(self.previous)
            && valid_title(self.title)
            && self.previous != self.title
    }
    fn answer(&self, target: &Target, state: &str) -> Value {
        let mut v = json!({"target":target,"operationId":self.operation,"state":state});
        if state == "confirmed" {
            v["previousTitle"] = json!(self.previous);
            v["title"] = json!(self.title)
        }
        v
    }
}
// Both prefixes and the task binding are generated internally, never from a
// caller-supplied delivery key. A real dispatch row always wins over metadata.
pub(super) const RENAME_METADATA: &str = "CASE WHEN substr(i.intent_id,1,7)='rename:' THEN COALESCE((length(i.intent_id)=71 AND substr(i.intent_id,8) NOT GLOB '*[^0-9a-f]*' AND i.task_id='task:'||i.intent_id AND substr(i.payload_hash,1,10)='rename-v1:' AND length(i.payload_hash)=74 AND substr(i.payload_hash,11) NOT GLOB '*[^0-9a-f]*' AND substr(i.request_key,1,16)='panel-rename-v1:' AND length(i.request_key)=52 AND NOT EXISTS(SELECT 1 FROM humanstop_dispatches rd WHERE rd.intent_id=i.intent_id)),0) ELSE 0 END";

fn prior_unknown(
    c: &rusqlite::Connection,
    principal: &str,
    session: &str,
) -> Result<bool, GateError> {
    // The original typed unknown receipt remains evidence even if another
    // journal consumer has settled the intent state. No time cutoff applies.
    let sql="SELECT EXISTS(SELECT 1 FROM intents i LEFT JOIN tasks t ON t.task_id=i.task_id WHERE i.principal=?1 AND i.target=?2 AND {RENAME_METADATA} AND (i.state IN ('prepared','dispatching','unknown','admitted') OR CASE WHEN json_valid(t.result_json) THEN json_extract(t.result_json,'$.state')='unknown' ELSE 0 END))".replace("{RENAME_METADATA}",RENAME_METADATA);
    c.query_row(&sql, params![principal, session], |row| row.get(0))
        .map_err(|_| GateError::Store)
}

#[derive(Debug, Eq, PartialEq)]
enum Retained {
    Fresh,
    Conflict,
    Replay(&'static str),
}
fn decide_retained(previous: Option<(&str, Option<&str>)>, payload: &str) -> Retained {
    let Some((hash, result)) = previous else {
        return Retained::Fresh;
    };
    if hash != payload {
        return Retained::Conflict;
    }
    let state = result
        .and_then(|v| serde_json::from_str::<Value>(v).ok())
        .and_then(|v| match v["state"].as_str() {
            Some("confirmed") => Some("confirmed"),
            Some("not_attempted") => Some("not_attempted"),
            _ => None,
        })
        .unwrap_or("unknown");
    Retained::Replay(state)
}

#[derive(Debug, Eq, PartialEq)]
enum BeforeTitle {
    Refuse,
    CheckWarning,
    ReadTitle,
}
fn decide_before_title(held: bool, prior_unknown: Option<bool>, acknowledged: bool) -> BeforeTitle {
    if held {
        return BeforeTitle::Refuse;
    }
    if acknowledged {
        return BeforeTitle::ReadTitle;
    }
    match prior_unknown {
        Some(true) => BeforeTitle::Refuse,
        Some(false) => BeforeTitle::ReadTitle,
        None => BeforeTitle::CheckWarning,
    }
}
fn prior_title_matches(observed: Option<&str>, expected: &str) -> bool {
    observed == Some(expected)
}
impl ScopedAuthority {
    pub fn session_rename(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        req: Rename<'_>,
        fresh: impl Fn() -> bool,
        read: impl FnOnce() -> Result<Value, ()>,
        dispatch: impl FnOnce(Change<'_>) -> Result<Value, ()>,
    ) -> Result<Value, GateError> {
        let Rename {
            session,
            instance,
            target,
            change,
        } = req;
        let answer = |state: &str| {
            change
                .map(|c| c.answer(target, state))
                .unwrap_or_else(|| json!({"target":target,"state":state}))
        };
        if change.is_some_and(|c| !c.valid()) {
            return Ok(answer("not_attempted"));
        }
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let (address, generation) = self.resolve_session(identity, grants, session, instance)?;
        if self.resolve_session_read(identity, grants, session, instance)?
            != (address.clone(), generation.clone())
            || target.host_id != instance.node.0
            || target.session_id != address.native_session_id
        {
            return Err(GateError::Invalid);
        }
        let key = change
            .map(|c| format!("panel-rename-v1:{}", c.operation))
            .unwrap_or_else(|| "panel-rename-preview".into());
        let intent = format!("rename:{}", digest(json!([principal.id.0, session.0, key])));
        let binding = ReceiptBinding {
            intent_id: &intent,
            principal: &principal.id.0,
            target_ref: &session.0,
            request_key: &key,
            address: &address,
        };
        let verify = |writer: &crate::store::Writer| {
            if !scope_identity_valid(writer.connection(), &binding, &generation, &self.generation)?
                || !fresh()
            {
                Err(GateError::Invalid)
            } else {
                Ok(())
            }
        };
        if change.is_none() {
            {
                let (_gate, writer) = self.lock_wait()?;
                verify(&writer)?;
                if scope_held(writer.connection(), &binding)? {
                    return Ok(answer("unsupported"));
                }
            }
            let observed = read().ok();
            let (_gate, writer) = self.lock_wait()?;
            verify(&writer)?;
            if scope_held(writer.connection(), &binding)? {
                return Ok(answer("unsupported"));
            }
            let Some(title) = observed.as_ref().and_then(|v| observed_title(v, target)) else {
                return Ok(answer("unavailable"));
            };
            // Observation does not reconcile an earlier uncertain effect. It
            // only enables a fresh explicit action with a current prior title.
            let mut preview = json!({"target":target,"state":"available","title":title});
            if prior_unknown(writer.connection(), &principal.id.0, &session.0)? {
                preview["priorUnknown"] = json!(true);
            }
            return Ok(preview);
        }
        let change = change.expect("mutation");
        let mut fields = json!([
            address,
            self.generation,
            generation,
            target,
            change.operation,
            change.previous,
            change.title
        ]);
        // Omitted/false keeps the original payload digest for exact replay.
        // Acknowledged uncertainty is a distinct explicit request.
        if change.prior_unknown_acknowledged {
            fields
                .as_array_mut()
                .expect("rename payload array")
                .push(json!(true));
        }
        let payload = format!("rename-v1:{}", digest(fields));
        let (_gate, mut writer) = self.lock_wait()?;
        verify(&writer)?;
        let previous:Option<(String,Option<String>)>=writer.connection().query_row(
            "SELECT i.payload_hash,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.principal=?1 AND i.target=?2 AND i.request_key=?3",
            params![principal.id.0,session.0,key],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|GateError::Store)?;
        match decide_retained(
            previous.as_ref().map(|(h, r)| (h.as_str(), r.as_deref())),
            &payload,
        ) {
            Retained::Conflict => return Ok(answer("not_attempted")),
            Retained::Replay(state) => return Ok(answer(state)),
            Retained::Fresh => {}
        }
        let held = scope_held(writer.connection(), &binding)?;
        let mut decision = decide_before_title(held, None, change.prior_unknown_acknowledged);
        if decision == BeforeTitle::CheckWarning {
            let observed = prior_unknown(writer.connection(), &principal.id.0, &session.0)?;
            decision = decide_before_title(held, Some(observed), change.prior_unknown_acknowledged);
        }
        // Scope and warning checks precede native I/O and durable claim.
        if decision != BeforeTitle::ReadTitle {
            return Ok(answer("not_attempted"));
        }
        let observed = read().ok();
        if !prior_title_matches(
            observed.as_ref().and_then(|v| observed_title(v, target)),
            change.previous,
        ) {
            return Ok(answer("not_attempted"));
        }
        verify(&writer)?;
        let now = chrono::Utc::now().to_rfc3339();
        let task = format!("task:{intent}");
        let prepared = writer
            .prepare_intent(&NewIntent {
                intent_id: &intent,
                task_id: &task,
                principal: &principal.id.0,
                target: &session.0,
                request_key: &key,
                payload_hash: &payload,
                now: &now,
                retain_until: "9999-12-31T23:59:59Z",
            })
            .map_err(|_| GateError::Store)?;
        if !matches!(prepared, PrepareResult::Created { .. })
            || !writer
                .claim_dispatch(&intent, &now)
                .map_err(|_| GateError::Store)?
        {
            return Err(GateError::Unavailable);
        }
        let outcome = dispatch(change)
            .ok()
            .as_ref()
            .map(|r| classify(r, target, change.previous, change.title))
            .unwrap_or(Outcome::Unknown);
        let tx = writer
            .connection_mut()
            .transaction()
            .map_err(|_| GateError::Store)?;
        tx.execute(
            "UPDATE intents SET state=?2,updated_at=?3 WHERE intent_id=?1",
            params![intent, outcome.journal(), now],
        )
        .map_err(|_| GateError::Store)?;
        // Do not retain private title text in the journal. The exact payload hash
        // ties a replay to the original caller's prior/title and operation.
        tx.execute(
            "UPDATE tasks SET status='completed',result_json=?2,updated_at=?3 WHERE task_id=?1",
            params![task, json!({"state":outcome.text()}).to_string(), now],
        )
        .map_err(|_| GateError::Store)?;
        tx.commit().map_err(|_| GateError::Store)?;
        Ok(answer(outcome.text()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retained_rename_decision_is_pure_and_conflict_precedes_replay() {
        use super::Retained::*;
        let cases = [
            (None, "hash", Fresh),
            (Some(("hash", None)), "hash", Replay("unknown")),
            (Some(("hash", Some("not-json"))), "hash", Replay("unknown")),
            (
                Some(("hash", Some(r#"{"state":"unknown"}"#))),
                "hash",
                Replay("unknown"),
            ),
            (
                Some(("hash", Some(r#"{"state":"confirmed"}"#))),
                "hash",
                Replay("confirmed"),
            ),
            (
                Some(("hash", Some(r#"{"state":"not_attempted"}"#))),
                "hash",
                Replay("not_attempted"),
            ),
            (
                Some(("hash", Some(r#"{"state":"other"}"#))),
                "hash",
                Replay("unknown"),
            ),
            (
                Some(("other", Some(r#"{"state":"confirmed"}"#))),
                "hash",
                Conflict,
            ),
            (Some(("other", None)), "hash", Conflict),
        ];
        for (previous, payload, want) in cases {
            assert_eq!(decide_retained(previous, payload), want)
        }
    }
    #[test]
    fn before_title_and_prior_title_admission_are_pure() {
        use super::BeforeTitle::*;
        for (held, observed, ack, want) in [
            (true, None, false, Refuse),
            (true, Some(false), true, Refuse),
            (false, None, false, CheckWarning),
            (false, None, true, ReadTitle),
            (false, Some(true), false, Refuse),
            (false, Some(true), true, ReadTitle),
            (false, Some(false), false, ReadTitle),
            (false, Some(false), true, ReadTitle),
        ] {
            assert_eq!(decide_before_title(held, observed, ack), want)
        }
        for (observed, want) in [
            (None, false),
            (Some("different"), false),
            (Some(" prior "), false),
            (Some("prior"), true),
        ] {
            assert_eq!(prior_title_matches(observed, "prior"), want)
        }
    }
    #[test]
    fn prior_warning_requires_internal_rename_and_survives_state_settlement() {
        let c = crate::store::unfenced_schema();
        let id = format!("rename:{}", "a".repeat(64));
        let task = format!("task:{id}");
        c.execute(
            "INSERT INTO tasks VALUES(?1,'p','completed','now','now',NULL,?2)",
            params![task, r#"{"state":"unknown"}"#],
        )
        .unwrap();
        c.execute("INSERT INTO intents VALUES(?1,?2,'p','s','panel-rename-v1:11111111-2222-4333-8444-555555555555',?3,'rejected',NULL,'now','now','later')",
            params![id,task,format!("rename-v1:{}","b".repeat(64))]).unwrap();
        c.execute("INSERT INTO intents VALUES('mcp-delivery-intent:spoof','spoof','p','other','panel-rename-v1:aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee','sha256-dispatch-v1:spoof','unknown',NULL,'now','now','later')",[]).unwrap();
        assert!(
            prior_unknown(&c, "p", "s").unwrap(),
            "retained unknown result remains authoritative for warning even after generic state settlement"
        );
        assert!(
            !prior_unknown(&c, "p", "other").unwrap(),
            "caller key cannot create a rename warning"
        );
        c.execute(
            "UPDATE tasks SET result_json=?2 WHERE task_id=?1",
            params![task, r#"{"state":"not_attempted"}"#],
        )
        .unwrap();
        assert!(
            !prior_unknown(&c, "p", "s").unwrap(),
            "proven pre-write refusal has no uncertainty"
        );
    }
    #[test]
    fn typed_prior_and_title_and_exact_receipt() {
        let target = Target {
            host_id: "h".into(),
            harness: "opencode".into(),
            session_id: "ses_a".into(),
        };
        let row = json!({"id":"ses_a","hostId":"h","harness":"opencode","title":"old"});
        assert_eq!(observed_title(&row, &target), Some("old"));
        let mut foreign = row;
        foreign["hostId"] = json!("foreign");
        assert_eq!(observed_title(&foreign, &target), None);
        for (name, valid) in [
            ("new", true),
            (" ", false),
            (" new", false),
            ("x\u{0000}", false),
        ] {
            assert_eq!(valid_title(name), valid)
        }
        let receipt = json!({"renameReceiptType":"rename-expected-title-v1","sessionId":"ses_a","state":"confirmed","ok":true,"previousTitle":"old","title":"new"});
        assert_eq!(
            classify(&receipt, &target, "old", "new"),
            Outcome::Confirmed
        );
        for (field, value) in [
            ("previousTitle", json!("other")),
            ("ok", json!(1)),
            ("title", json!("other")),
            ("sessionId", json!("foreign")),
            ("renameReceiptType", json!(null)),
        ] {
            let mut bad = receipt.clone();
            bad[field] = value;
            assert_eq!(classify(&bad, &target, "old", "new"), Outcome::Unknown)
        }
        let stale = json!({"renameReceiptType":"rename-expected-title-v1","sessionId":"ses_a","state":"not_attempted","ok":false,"expectedPriorTitle":"old","title":"new","nonRetryable":false});
        assert_eq!(
            classify(&stale, &target, "old", "new"),
            Outcome::NotAttempted
        );
    }
}
