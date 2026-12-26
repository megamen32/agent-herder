//! Bounded, process-local display evidence from the existing recovery scanner.
//! Not a scheduler, grant, recovery receipt, or persisted source of authority.
use super::*;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::OnceLock};

const TTL_MS: u64 = 120_000;
const MAX_ROWS: usize = 1024;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct Key {
    database: PathBuf,
    generation: String,
    principal: PrincipalId,
    session: SessionRef,
    address: SessionAddress,
    scope: String,
}

impl Key {
    fn new(authority: &ScopedAuthority, principal: &PrincipalId, session: &SessionRef, address: &SessionAddress, scope: &str) -> Self {
        Self { database: authority.db.clone(), generation: authority.generation.clone(),
            principal: principal.clone(), session: session.clone(), address: address.clone(), scope: scope.into() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Waiting {
    observed_at_ms: u64,
    turn: String,
    input: String,
}

type Rows = HashMap<Key, Waiting>;
static OBSERVED: OnceLock<Mutex<Rows>> = OnceLock::new();

fn rows() -> &'static Mutex<Rows> { OBSERVED.get_or_init(|| Mutex::new(HashMap::new())) }
fn fresh(at: u64, now: u64) -> bool { now.checked_sub(at).is_some_and(|age| age < TTL_MS) }
fn prune(rows: &mut Rows, now: u64) { rows.retain(|_, value| fresh(value.observed_at_ms, now)); }

pub(in crate::application::scoped_stop) fn clear(authority: &ScopedAuthority, principal: &PrincipalId, instance: &InstanceRef, session: &SessionRef) {
    if let Ok(mut cache) = rows().lock() {
        if let Some(now) = now_ms() { prune(&mut cache, now); }
        cache.retain(|key, _| !(key.database == authority.db && key.generation == authority.generation
            && &key.principal == principal && &key.session == session && &key.address.instance == instance));
    }
}

pub(super) fn clear_instance(authority: &ScopedAuthority, principal: &PrincipalId, instance: &InstanceRef) {
    if let Ok(mut cache) = rows().lock() {
        if let Some(now) = now_ms() { prune(&mut cache, now); }
        cache.retain(|key, _| !(key.database == authority.db && key.generation == authority.generation
            && &key.principal == principal && &key.address.instance == instance));
    }
}

pub(super) fn record(authority: &ScopedAuthority, principal: &PrincipalId, session: &SessionRef, address: &SessionAddress, scope: &str, boundary: &RecoveryBoundary, at: u64) {
    if boundary.failure != RecoveryFailure::Quota || boundary.turn_id.is_empty() || boundary.input_item_id.is_empty() { return; }
    let Some(now) = now_ms().filter(|now| fresh(at, *now)) else { return; };
    if let Ok(mut cache) = rows().lock() {
        prune(&mut cache, now);
        if cache.len() >= MAX_ROWS && let Some(oldest) = cache.iter().min_by_key(|(_, value)| value.observed_at_ms).map(|(key, _)| key.clone()) {
            cache.remove(&oldest);
        }
        cache.insert(Key::new(authority, principal, session, address, scope), Waiting {
            observed_at_ms: at, turn: boundary.turn_id.clone(), input: boundary.input_item_id.clone()
        });
    }
}

/// Only a complete native message projection that still identifies the exact
/// failed assistant and its input can confirm the cached boundary. No guessing
/// from generic HTTP 429, stale messages, missing timestamps, or turn aliases.
fn latest_terminal(messages: &[Value], waiting: &Waiting) -> bool {
    let mut ordered = Vec::with_capacity(messages.len());
    for row in messages {
        let Some(created) = row["created"].as_f64().filter(|t| t.is_finite()) else { return false; };
        ordered.push((created, row));
    }
    ordered.sort_by(|a, b| a.0.total_cmp(&b.0));
    let [.., (before, input), (after, assistant)] = ordered.as_slice() else { return false; };
    before < after && input["id"] == waiting.input && input["role"] == "user"
        && assistant["id"] == waiting.turn && assistant["parent_id"] == waiting.input
        && assistant["role"] == "assistant" && assistant["partial"] == false
        && assistant["completed"].as_f64().is_some_and(|completed| completed >= *after)
        && assistant["terminal_failure"]["interrupted"] != true
        && assistant["terminal_failure"]["cause"] == "quota_exhausted"
        && ordered.iter().filter(|(_, row)| row["id"] == waiting.turn).count() == 1
        && ordered.iter().filter(|(_, row)| row["id"] == waiting.input).count() == 1
}

/// Codex's ordinary error-only turns have a user item but no assistant
/// message. Only an explicitly complete ascending native item page may
/// corroborate the scanner's matching failed turn and input. A prior retry's
/// input from a different turn, a later user/assistant, or ambiguous IDs
/// cannot confirm the boundary.
fn message_for_page(page: &Value, waiting: &Waiting) -> Option<String> {
    let messages = page["messages"].as_array()?;
    if let Some(raw_tail_turn) = page.get("_herder_quota_complete_ascending") {
        if raw_tail_turn.as_str() != Some(waiting.turn.as_str())
            || page.get("next_cursor") != Some(&Value::Null) || page.get("backwards_cursor") != Some(&Value::Null) {
            return None;
        }
        let mut ids = std::collections::HashSet::new();
        if messages.iter().any(|row| {
            row["id"].as_str().is_none_or(|id| id.is_empty() || !ids.insert(id))
                || row["turn_id"].as_str().is_none_or(str::is_empty)
                || !matches!(row["role"].as_str(), Some("user" | "assistant"))
        }) { return None; }
        let last = messages.last()?;
        return (last["role"] == "user" && last["id"] == waiting.input && last["turn_id"] == waiting.turn
            && messages.iter().filter(|row| row["turn_id"] == waiting.turn).count() == 1)
            .then(|| waiting.input.clone());
    }
    (page["complete"] == true && latest_terminal(messages, waiting)).then(|| waiting.turn.clone())
}

/// Read only after the caller's existing exact session ACL is revalidated.
/// Any new/uncertain durable send, hold, incomplete history or changed scope
/// removes the visible assertion. The cached observation never admits work.
pub(in crate::application::scoped_stop) fn project(authority: &ScopedAuthority, identity: &ConnectionIdentity, grants: &[Grant], session: &SessionRef, address: &SessionAddress, scope: &str, page: &Value) -> Option<Value> {
    let Caller::Principal(principal) = identity.caller() else { return None; };
    if page["complete"] != true && page["_herder_quota_complete_ascending"].as_str().is_none() { return None; }
    let now = now_ms()?;
    let key = Key::new(authority, &principal.id, session, address, scope);
    let waiting = {
        let mut cache = rows().lock().ok()?;
        prune(&mut cache, now);
        cache.get(&key)?.clone()
    };
    let message_id = message_for_page(page, &waiting)?;
    // Avoid extra authority store reads on ordinary pages without evidence.
    // The cached key is never a grant: after matching it, verify the live scope.
    let (current, current_scope) = authority.resolve_session_read(identity, grants, session, &address.instance).ok()?;
    if current != *address || current_scope != scope || authority.human_stop_held(identity, grants, session, &address.instance).ok()? { return None; }
    let db = authority.read_snapshot().ok()?;
    // Intent clocks are RFC3339 second precision. Include the observation's
    // whole second (conservative), and any still-unsettled older send.
    let newer = has_newer_send(db.connection(), session, waiting.observed_at_ms)?;
    if newer { return None; }
    // A scanner may have invalidated the observation while we read the page.
    if !fresh(waiting.observed_at_ms, now_ms()?) || rows().lock().ok()?.get(&key) != Some(&waiting) { return None; }
    Some(json!({"state":"waiting_for_quota","messageId":message_id,"observedAtMs":waiting.observed_at_ms}))
}

fn has_newer_send(db: &rusqlite::Connection, session: &SessionRef, at: u64) -> Option<bool> {
    let since = i64::try_from(at / 1000).ok()?;
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM intents WHERE target=?1 AND state!='rejected' AND
         (state IN ('prepared','dispatching','admitted','unknown') OR
          strftime('%s',created_at) IS NULL OR strftime('%s',updated_at) IS NULL OR
          CAST(strftime('%s',created_at) AS INTEGER)>=?2 OR CAST(strftime('%s',updated_at) AS INTEGER)>=?2))",
        params![session.0, since], |row| row.get(0)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_terminal_only_and_expiry() {
        let waiting = Waiting { observed_at_ms: 1000, turn: "a".into(), input: "u".into() };
        let human = json!({"id":"u","role":"user","created":1});
        let assistant = json!({"id":"a","role":"assistant","parent_id":"u","created":2,"completed":3,"partial":false,
            "terminal_failure":{"cause":"quota_exhausted"}});
        assert!(latest_terminal(&[human.clone(),assistant.clone()], &waiting));
        assert!(latest_terminal(&[assistant.clone(),human.clone()], &waiting));
        assert!(!latest_terminal(&[human.clone(),assistant.clone(),json!({"id":"new","role":"user","created":4})], &waiting));
        let mut foreign = assistant.clone(); foreign["id"] = json!("other");
        assert!(!latest_terminal(&[human.clone(),foreign], &waiting));
        let mut interrupted = assistant.clone(); interrupted["terminal_failure"]["interrupted"] = json!(true);
        assert!(!latest_terminal(&[human.clone(),interrupted], &waiting));
        assert!(!latest_terminal(&[assistant], &waiting));
        assert!(fresh(1000, 120999));
        assert!(!fresh(1000, 121000));
        assert!(!fresh(1000, 999));
    }
    #[test]
    fn cache_key_separates_authority_principal_host_instance_session_and_scope() {
        use crate::domain::address::NodeRef;
        let key = Key {
            database: "/fixture/db".into(), generation: "g".into(), principal: PrincipalId("p".into()),
            session: SessionRef("s".into()), scope: "scope".into(),
            address: SessionAddress { instance: InstanceRef { node: NodeRef("h".into()), instance_id: "i".into() },
                native_session_id: "native".into() },
        };
        let waiting = Waiting { observed_at_ms: 1000, turn: "a".into(), input: "u".into() };
        let mut cache = HashMap::from([(key.clone(), waiting)]);
        let mut foreign = key.clone(); foreign.principal = PrincipalId("foreign".into());
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.address.instance.node = NodeRef("other".into());
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.address.instance.instance_id = "other".into();
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.session = SessionRef("other".into());
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.scope = "new".into();
        assert!(!cache.contains_key(&foreign));
        let mut foreign = key.clone(); foreign.generation = "new".into();
        assert!(!cache.contains_key(&foreign));
        assert!(cache.contains_key(&key));
        prune(&mut cache, 121000);
        assert!(cache.is_empty());
    }

    #[test]
    fn newer_or_unsettled_send_blocks_even_if_the_old_transcript_is_unchanged() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE intents(target TEXT,state TEXT,created_at TEXT,updated_at TEXT);
            INSERT INTO intents VALUES('s','confirmed','1970-01-01T00:00:01Z','1970-01-01T00:00:02Z');
            INSERT INTO intents VALUES('other','unknown','1970-01-01T00:00:01Z','1970-01-01T00:00:09Z');").unwrap();
        let session = SessionRef("s".into());
        assert_eq!(has_newer_send(&db, &session, 3500), Some(false));
        db.execute("UPDATE intents SET updated_at='1970-01-01T00:00:03Z' WHERE target='s'", []).unwrap();
        assert_eq!(has_newer_send(&db, &session, 3500), Some(true));
        db.execute("UPDATE intents SET updated_at='1970-01-01T00:00:02Z',state='unknown' WHERE target='s'", []).unwrap();
        assert_eq!(has_newer_send(&db, &session, 3500), Some(true));
    }

    #[test]
    fn missing_grant_cannot_read_projection() {
        use crate::{auth::identity::VerifiedPrincipal, domain::address::NodeRef};
        let authority = ScopedAuthority { db:"/nonexistent/quota-fixture.db".into(), gate:"/nonexistent/quota-fixture.gate".into(),
            generation:"g".into(), migration_epoch:None, caller_session:None };
        let principal = PrincipalId("p".into());
        let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id:principal.clone() }), None);
        let address = SessionAddress { instance: InstanceRef { node:NodeRef("h".into()),instance_id:"i".into() },native_session_id:"n".into() };
        let session = SessionRef("s".into());
        let key = Key::new(&authority,&principal,&session,&address,"scope");
        rows().lock().unwrap().insert(key.clone(), Waiting { observed_at_ms:now_ms().unwrap(), turn:"a".into(),input:"u".into() });
        let page = json!({"complete":true,"messages":[{"id":"u","role":"user","created":1},
            {"id":"a","role":"assistant","parent_id":"u","created":2,"completed":3,"partial":false,
            "terminal_failure":{"cause":"quota_exhausted"}}]});
        assert!(project(&authority,&identity,&[],&session,&address,"scope",&page).is_none());
        rows().lock().unwrap().remove(&key);
    }

    #[test]
    fn actual_codex_error_only_native_serialization_matches_both_ids_and_explicit_end() {
        use crate::{adapters::codex::{connection::CodexInstance, read::CodexReader},
            application::scoped_stop::mcp_read::ScopedMessageReader, domain::address::NodeRef};
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("app-server"), r#"#!/usr/bin/python3
import json, os, sys
for line in sys.stdin:
    req=json.loads(line)
    if 'id' not in req: continue
    if req['method']=='initialize':
        result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}
    elif req['method']=='thread/items/list':
        p=req['params']
        assert p['sortDirection']=='asc' and p['cursor'] is None
        mode=p['threadId']
        user={'turnId':'failed-turn','item':{'type':'userMessage','id':'input','content':[{'type':'text','text':'fixture'}]}}
        # The failed turn's error is in its turn record, not a message item.
        rows=[user]
        if mode=='wrong-turn':user['turnId']='old-turn'
        if mode=='newer':rows.append({'turnId':'new-turn','item':{'type':'userMessage','id':'new','content':[]}})
        if mode=='assistant':rows.append({'turnId':'failed-turn','item':{'type':'agentMessage','id':'answer','text':'partial'}})
        if mode=='assistant-before':rows.insert(0,{'turnId':'failed-turn','item':{'type':'agentMessage','id':'answer','text':'partial'}})
        if mode=='newer-filtered':rows.append({'turnId':'new-turn','item':{'type':'reasoning','id':'new-reasoning'}})
        if mode=='duplicate':rows.append(user)
        result={'data':rows,'nextCursor':None,'backwardsCursor':None}
        if mode=='missing-end':del result['nextCursor']
        if mode=='older-page':result['nextCursor']='next'
        if mode=='backwards-page':result['backwardsCursor']='earlier'
    else:raise AssertionError(req)
    print(json.dumps({'id':req['id'],'result':result}),flush=True)
"#).unwrap();
        let mut reader = CodexReader::open(CodexInstance {
            instance_id:"fixture".into(), executable:"/usr/bin/python3".into(), code_home:home.path().into(),
            cwd:home.path().into(), socket_path:None,
        }, Duration::from_secs(2)).unwrap();
        let waiting = Waiting { observed_at_ms:1000, turn:"failed-turn".into(), input:"input".into() };
        for (mode, expected) in [
            ("complete",Some("input")), ("missing-end",None), ("older-page",None), ("backwards-page",None),
            ("wrong-turn",None), ("newer",None), ("assistant",None), ("assistant-before",None),
            ("newer-filtered",None), ("duplicate",None),
        ] {
            let address=SessionAddress{instance:InstanceRef{node:NodeRef("fixture-host".into()),instance_id:"fixture".into()},native_session_id:mode.into()};
            let page=ScopedMessageReader::read_messages(&mut reader,&address).unwrap();
            if mode=="complete" {
                assert_eq!(page["messages"],json!([{"id":"input","turn_id":"failed-turn","role":"user","text":"fixture"}]));
                assert!(!page.as_object().unwrap().contains_key("complete"),"ordinary completeness contract is unchanged");
            }
            assert_eq!(message_for_page(&page,&waiting).as_deref(),expected,"{mode}");
            let public=crate::search::observation::public_page(page);
            assert!(!public.as_object().unwrap().contains_key("_herder_quota_complete_ascending"));
        }
    }

}
