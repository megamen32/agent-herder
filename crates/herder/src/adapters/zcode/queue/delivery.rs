use super::*;
use crate::adapters::{
    ahap_dispatch::{Call, Fault, Profile, stdio},
    zcode::cold_continuation::Preflight,
    zcode::cold_send,
    external_registry::Backend,
    zcode::{admission, admission_read, directory::names, send_attachments},
};
use crate::application::adapter_lease::{Journal, Step, Store};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::io;
use tokio::runtime::Runtime;

pub(crate) const AUTO: &str = "agent-herder:auto:";
pub(crate) const DENIED: Fault = Fault { code: -32000, message: "ZCode precondition failed", data: None };
pub(crate) const UNKNOWN: Fault = Fault { code: -32001, message: "UNKNOWN: do not retry ZCode mutation", data: None };
pub(crate) type Reply = Result<Value, Fault>;

/// A proven refusal with its reason: the command was not sent.
fn refusal(reason: &str) -> Fault {
    Fault { data: Some(json!({"reason": reason})), ..DENIED }
}

fn id(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
}

pub(crate) fn draft(v: &Value, sid: &str, cwd: &str) -> Option<Value> {
    let s = &v["session"];
    let w = &s["workspace"];
    let r = &v["runtime"];
    let model = &v["settings"]["model"]["current"];
    let permission = &v["settings"]["permission"];
    let trace = id(&s["traceId"])?;
    id(&model["providerId"])?;
    id(&model["modelId"])?;
    (s["sessionId"] == sid
        && names(&w["workspacePath"], cwd)
        && w.get("workspaceIdentity").is_none_or(|x| x == cwd)
        && s["status"] == "idle"
        && can_send(v)
        && r["eventSeq"] == 0
        && number(&r["stateRevision"]).is_ok()
        && v["messages"] == json!([])
        && ["goalVerifications", "goalVerificationTimeline"].iter().all(|k| r.get(k).is_none_or(|x| x == &json!([])))
        && matches!(permission["mode"].as_str(), Some("build" | "plan" | "edit" | "guarded" | "auto" | "yolo")))
    .then(|| json!([trace, model, permission]))
}

fn empty(q: &Snapshot) -> bool {
    let c = &q.control.extra;
    q.control.phase == "draft"
        && q.queue.items.is_empty()
        && c["sessionEnded"] == false
        && c["activeWorks"] == json!([])
        && c.get("apiRetry") == Some(&Value::Null)
        && c["stopState"] == "idle"
        && c["canStop"] == false
}

fn cancellable(first: &Value, last: &Value, q: &Snapshot, target: Option<&str>) -> bool {
    let turn = &last["runtime"]["activeTurnId"];
    target.is_none() && id(turn).is_some() && first["runtime"]["activeTurnId"] == *turn && q.control.extra["canStop"] == true
}

/// Supervisor observation, never supplied by the AHAP caller. Unknown process state is not death.
pub struct Crash {
    pub input: String,
    pub invocation: String,
    pub killed_invocation: String,
    pub observed: u64,
    pub killed_at: u64,
    pub controller_sdk_and_tree_gone: bool,
}

fn qualifies(c: &Crash, b: &Value, now: u64) -> bool {
    c.controller_sdk_and_tree_gone
        && !c.invocation.is_empty()
        && c.invocation == c.killed_invocation
        && c.observed > 0
        && c.observed <= c.killed_at
        && b["completedAt"].as_u64().is_some_and(|t| t >= c.killed_at && t <= now)
        && id(&b["turnId"]).is_some()
        && id(&b["userMessageId"]).is_some()
}

/// The send options the queued write understands. Any other key is refused before the send.
pub(crate) const WRITER_OPTIONS: [&str; 7] =
    ["message", "inputId", "origin", "queue", "steer", "recoveryBoundary", "images"];

fn envelope(o: &Value, sid: &str, initial: bool, now: u64) -> Option<Value> {
    let input = id(&o["inputId"])?;
    let text = o["message"].as_str()?;
    let guide = o["steer"] == true;
    if text.trim().is_empty()
        || o.as_object()?
            .keys()
            .any(|k| !WRITER_OPTIONS.contains(&k.as_str()))
        || (o.get("recoveryBoundary").is_some() && (initial || guide || o["queue"] != true || o["origin"] != "automation"))
        || ["queue", "steer"].iter().any(|k| o.get(k).is_some_and(|x| !x.is_boolean()))
        || (guide && o["queue"] == true)
        || (initial && (guide || o["queue"] != true))
    {
        return None;
    }
    let command = match o.get("origin").map(Value::as_str) {
        Some(Some("human")) if !initial && !input.starts_with(AUTO) => input.to_owned(),
        None | Some(Some("automation")) if !input.starts_with(AUTO) => format!("{AUTO}{input}"),
        _ => return None,
    };
    (command.len() <= 4096).then(|| {
        json!({"commandId":command,"clientId":"agent-herder","sessionId":sid,
        "type":"sendText","issuedAt":now,"payload":{"text":text,"requestedDelivery":if guide {"guide"} else {"queue"}}})
    })
}

fn receipt(a: &Value, command: &str, sid: &str, input: &str) -> Option<Value> {
    let r = &a["result"];
    id(&r["inputId"])?;
    (a["commandId"] == command
        && a["status"] == "accepted"
        && a["admissionUnknown"] != true
        && [a, r]
            .iter()
            .all(|v| v.get("sessionId").is_none_or(|s| s == sid) && v.get("commandId").is_none_or(|c| c == command))
        && r["type"] == "inputAccepted"
        && matches!(r["delivery"].as_str(), Some("queue" | "guide" | "startNow")))
    .then(|| json!({"ok":true,"admitted":true,"inputId":input,"pending":r["delivery"]=="queue","nonRetryable":true}))
}

/// The native reason when the answer proves that the command did not run: `rejected`, or `failed`
/// for an input the native store shows as dropped without a message. Anything else, such as an
/// answer that also names an accepted input, stays unknown.
fn rejection(ack: &Value, command: &str, dropped: impl FnOnce() -> bool) -> Option<String> {
    let clean = ack["commandId"] == command
        && ack["admissionUnknown"] != true
        && ack.get("result").is_none_or(|r| r.is_null() || r == &json!({}));
    let proven = clean
        && match ack["status"].as_str() {
            Some("rejected") => true,
            Some("failed") => dropped(),
            _ => false,
        };
    proven.then(|| {
        let code = ack["reasonCode"].as_str().unwrap_or("без кода");
        let detail = ack["message"].as_str().map(|m| format!(" ({m})")).unwrap_or_default();
        format!("ZCode не принял сообщение: {code}{detail}. Ход не запущен.")
    })
}

pub(crate) fn hash(v: Value) -> String {
    Sha256::digest(v.to_string()).iter().map(|b| format!("{b:02x}")).collect()
}

// Persist a content commitment, never the prompt. A different body cannot reuse an input id.
pub(crate) fn key(input: &str, cwd: &str, command: &Value, text: &Value, mode: &Value) -> String {
    format!("send:{}:{}", hash(json!(input)), hash(json!([cwd, command, text, mode])))
}

/// Whether the journal key is the one of this stored input. The native server records a queued
/// send that starts at once as requested with `startNow`, so that word also stands for `queue`.
fn keyed(pending: &str, input: &str, cwd: &str, command: &Value, text: &Value, stored: &Value) -> bool {
    let with = |mode: &Value| pending.starts_with(&key(input, cwd, command, text, mode));
    with(stored) || (stored == "startNow" && with(&json!("queue")))
}

/// The key pins the text, so a row with another text does not match.
fn history(row: &Value, input: &str, cwd: &str, pending: &str) -> Option<Value> {
    let p = &row["payload"];
    let i = &p["intent"];
    let c = &i["sourceCommandId"];
    if !(c == input || c == &format!("{AUTO}{input}"))
        || i["clientId"] != "agent-herder"
        || i["kind"] != "sendText"
        || i["queueItemId"] != format!("queue_{}", c.as_str()?)
        || p["conversationInputIntent"]["sourceCommandId"] != *c
        || i.get("attachmentRefs").is_some_and(|v| v != &json!([]))
        || !keyed(pending, input, cwd, c, &p["text"], &i["requestedDelivery"])
    {
        return None;
    }
    match row["status"].as_str()? {
        "admitted" => Some(json!({"state":"admitted","pending":true})),
        "promoted" if row["message"]["role"] == "user" && row["message"]["anchor"]["sourceCommandId"] == *c => Some(
            json!({"state":"admitted","pending":false,"receipt":{"ok":true,"inputId":input,"nativeInputMessageId":id(&row["mid"])?}}),
        ),
        "discarded" | "cancelled" if row["mid"].is_null() => Some(json!({"state":"failed"})),
        _ => None,
    }
}

fn lookup(db: &Path, sid: &str, cwd: &str, input: &str, k: &str) -> Option<Value> {
    let db = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let mut stmt = db
        .prepare(
            "select q.status,q.payload,q.promoted_message_id,m.data,q.id from session_input q
        join session s on s.id=q.session_id left join message m on m.session_id=s.id and m.id=q.promoted_message_id
        where s.id=? and rtrim(s.directory,'/')=rtrim(?,'/') and s.parent_id is null and q.kind='sendText' and q.id in (?,?)",
        )
        .ok()?;
    let mut rows = stmt.query([sid, cwd, &format!("queue_{input}"), &format!("queue_{AUTO}{input}")]).ok()?;
    let r = rows.next().ok()??;
    let payload: Value = serde_json::from_str(&r.get::<_, String>(1).ok()?).ok()?;
    if payload["intent"]["queueItemId"] != r.get::<_, String>(4).ok()? {
        return None;
    }
    let msg = r.get::<_, Option<String>>(3).ok()?;
    let row = json!({"status":r.get::<_,String>(0).ok()?,"payload":payload,"mid":r.get::<_,Option<String>>(2).ok()?,
        "message":serde_json::from_str::<Value>(msg.as_deref().unwrap_or("null")).ok()?});
    if rows.next().ok()?.is_some() {
        return None;
    }
    history(&row, input, cwd, k)
}

/// Whether a read of the native store ends the wait for the message id: the id is there, or the
/// native side dropped the input. A missing row or an unpromoted input may still settle.
fn settled(admission: Option<&Value>) -> bool {
    admission.is_some_and(|a| a.pointer("/receipt/nativeInputMessageId").is_some() || a["state"] == "failed")
}

/// How many pauses of 100 ms to wait for the message. A started input became a message within 1.5
/// to 4.4 seconds on ZCode 4.1.2; one that waits behind a running turn may take minutes.
fn pauses(receipt: &Value) -> u32 {
    if receipt["pending"] == true { 5 } else { 80 }
}

/// The native server answers before it stores the message, and the caller needs the message id
/// as its receipt. Reads again after each of at most `pauses`, then returns the last read.
fn stored_admission(mut read: impl FnMut() -> Option<Value>, pause: impl Fn(), pauses: u32) -> Option<Value> {
    let mut last = read();
    for _ in 0..pauses {
        if settled(last.as_ref()) {
            break;
        }
        pause();
        last = read();
    }
    last
}

/// Who proves that a queued write may run on the subscription. Each authority has its own
/// predicate: the loaded one is the live send's and is not widened for the cold path.
#[derive(Clone, Copy)]
pub(crate) enum Authority<'a> {
    /// The loaded Queue of a live session: not a draft, with history.
    Loaded,
    /// The owned draft this process created, by its draft fingerprint.
    Draft(&'a Value),
    /// A cold session restored by `prepare`, by the state `cold_send::prepared` proved.
    Prepared(&'a Preflight),
}

/// A queued write decided on a proven subscription. Staging reads and decides, and writes
/// nothing; the native command runs later, inside the journal fence held by the caller.
pub(crate) enum Staged {
    Cancel {
        key: String,
        sid: String,
    },
    Send {
        key: String,
        sid: String,
        input: String,
        command: String,
        envelope: Value,
    },
}

impl Staged {
    /// The journal key and the session that the fence records this command under.
    pub(crate) fn fence(&self) -> (&str, &str) {
        match self {
            Staged::Cancel { key, sid } | Staged::Send { key, sid, .. } => (key, sid),
        }
    }
}

/// The journal key of a cold queued send, computed before the fence from the request alone.
/// It is the key the send is recorded under, so a restored session's receipt is looked up
/// by the same key as a loaded one. `None` when the envelope would not be built.
pub(crate) fn cold_key(o: &Value, sid: &str, cwd: &str) -> Option<String> {
    // A recovery boundary reads the lease; the cold path never carries one (as in the TS gate).
    if o.get("recoveryBoundary").is_some() {
        return None;
    }
    let input = id(&o["inputId"])?;
    let env = envelope(o, sid, false, 0)?;
    Some(key(input, cwd, &env["commandId"], &o["message"], &env["payload"]["requestedDelivery"]))
}

/// One supervisor-owned workspace and lease generation per AHAP process.
pub struct Writer<'a> {
    pub instance: ZcodeInstance,
    pub cwd: &'a str,
    pub native: &'a Path,
    pub lease: &'a Store,
    pub generation: u64,
    /// Owner-verified `AHAP_ZCODE_CREATE_MODEL`, checked against the native catalog before create.
    pub pin: Option<&'a str>,
    pub stopped: &'a dyn Fn(&str) -> bool,
    pub crash: &'a dyn Fn(&str, &str) -> Option<Crash>,
}
/// Owned drafts by session: the create connection, its draft proof and the draft's cwd.
pub(crate) type Drafts = HashMap<String, (ZcodeConnection, Value, String, u64)>;

impl Writer<'_> {
    fn interrupted(&self, rt: &Runtime, j: &Journal, sid: &str, b: &Value, now: u64) -> Option<()> {
        let c = (self.crash)(sid, self.cwd)?;
        if !qualifies(&c, b, now) || (self.stopped)(sid) {
            return None;
        }
        let admission = self.recover(rt, j, sid, &c.input).ok()?;
        let mid = id(&b["userMessageId"])?;
        if admission["receipt"]["nativeInputMessageId"] != mid {
            return None;
        }
        let db = Connection::open_with_flags(self.native, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        db.query_row("select 1 from turn_usage t join message m on m.session_id=t.session_id and m.id=t.user_message_id
            where t.session_id=?1 and t.turn_id=?2 and t.user_message_id=?3 and t.status='cancelled'
            and t.completed_at=?4 and t.started_at<=?5 and json_extract(m.data,'$.anchor.turnId')=?2
            and json_extract(m.data,'$.anchor.sourceCommandId')=?6
            and exists(select 1 from message where session_id=?1 and sequence>m.sequence and json_extract(data,'$.role')='assistant'
                and json_extract(data,'$.parentID')=?3 and json_extract(data,'$.anchor.turnId')=?2)
            and not exists(select 1 from turn_usage where session_id=?1 and started_at>t.started_at)
            and not exists(select 1 from session_input where session_id=?1 and status not in ('promoted','cancelled','discarded'))
            and not exists(select 1 from message where session_id=?1 and sequence>m.sequence and
                (json_extract(data,'$.role')='user' or json_extract(data,'$.finish') in ('stop','length') or json_extract(data,'$.error') is not null))
            and not exists(select 1 from part where session_id=?1 and json_extract(data,'$.type')='tool' and
                (time_created>?4 or coalesce(json_extract(data,'$.state.status'),'') not in ('completed','error')))",
            rusqlite::params![sid,id(&b["turnId"])?,mid,b["completedAt"].as_u64()?,c.observed,format!("{AUTO}{}",c.input)],|_|Ok(())).ok()
    }

    pub fn serve(&self) -> io::Result<()> {
        let profile =
            Profile::new("zcode", &["init", "createSession", "sendMessage", "cancelTurn", "getMessageAdmission"]).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let mut drafts = Drafts::new();
        stdio::serve(&profile, io::stdin().lock(), io::stdout().lock(), |call| self.invoke(&rt, &mut drafts, call))
    }

    pub(crate) fn invoke(&self, rt: &Runtime, drafts: &mut Drafts, call: &Call) -> Reply {
        let j = self.lease.load().map_err(|_| DENIED)?;
        let p = &call.params;
        let o = p.options.as_ref().unwrap_or(&Value::Null);
        let sid = p.id.as_deref().unwrap_or_default();
        if j.owner != Backend::Rust
            || j.generation != self.generation
            || !Path::new(self.cwd).is_absolute()
            || p.cwd.as_deref().is_some_and(|v| v != self.cwd)
            || j.aliases.get(sid).is_some_and(|v| v != sid)
        {
            return Err(DENIED);
        }
        match call.method() {
            "init" => return Ok(Value::Null),
            "createSession" => return self.create(rt, drafts, &j, o),
            "getMessageAdmission" => return self.recover(rt, &j, sid, p.input_id.as_deref().ok_or(DENIED)?),
            _ => {}
        }
        let cancel = call.method() == "cancelTurn";
        // A stop refuses before the owned draft is taken, so the draft keeps its authority.
        if !cancel && (self.stopped)(sid) {
            return Err(DENIED);
        }
        let owned = drafts.remove(sid);
        let original = owned.as_ref().map(|(_, proof, cwd, age)| (proof.clone(), cwd.clone(), *age));
        let attached = match owned {
            Some((conn, authority, _, age)) => {
                let workspace = json!({"workspacePath":self.cwd,"workspaceIdentity":self.cwd,"workspaceKey":self.cwd});
                match rt.block_on(Subscription::attach(conn, workspace, sid)) {
                    Ok(transport) => rt.block_on(QueueSubscription::subscribe(transport)),
                    Err((conn, error)) => {
                        // The attach only reads and registers a listener: nothing was sent, so
                        // the refusal is proven and the draft authority comes back.
                        drafts.insert(sid.to_owned(), (conn, authority, self.cwd.to_owned(), age));
                        Err(error)
                    }
                }
            }
            None => rt.block_on(async {
                let transport = Subscription::open(self.instance.clone(), Path::new(self.cwd), sid).await?;
                QueueSubscription::subscribe(transport).await
            }),
        };
        let mut sub = attached.map_err(|_| DENIED)?;
        let authority = original.as_ref().map_or(Authority::Loaded, |(proof, _, _)| Authority::Draft(proof));
        let mut rejected = None;
        let result = self.mutate(rt, &j, &mut sub, authority, cancel, p.input_id.as_deref(), o, &mut rejected);
        let mut sub = Some(sub);
        if let (Some((proof, cwd, age)), Some(settled)) = (original, rejected)
            && cwd == self.cwd
            && !(self.stopped)(sid)
        {
            // Return only the original create connection, under the exact settled journal fence.
            // A changed fence or failed detach cannot restore draft authority.
            let _ = self.lease.event(&settled, || {
                let subscription = sub.take().ok_or_else(|| io::Error::other("draft subscription"))?;
                let conn = rt
                    .block_on(subscription.transport.detach())
                    .map_err(|_| io::Error::other("draft detach"))?;
                drafts.insert(sid.to_owned(), (conn, proof, cwd, age));
                Ok(())
            });
        }
        if let Some(sub) = sub {
            rt.block_on(sub.close());
        }
        result
    }

    fn recover(&self, rt: &Runtime, j: &Journal, sid: &str, input: &str) -> Reply {
        let prefix = format!("send:{}:", hash(json!(input)));
        let unknown = json!({"state":"unknown"});
        let Some((k, _)) = j.sessions.iter().find(|(k, s)| k.starts_with(&prefix) && *s == sid) else {
            return Ok(unknown);
        };
        let read = || lookup(self.native, sid, self.cwd, input, k);
        if j.pending.as_ref() != Some(k) {
            let events = rt.block_on(admission_read::read_events(self.instance.clone(), self.cwd, sid));
            return Ok(admission::settle(admission::verdict(sid, input, events), read()));
        }
        let mut result = None;
        let settled = self.lease.reconcile(j, || {
            let verdict = || admission_read::events_verdict(rt, self.instance.clone(), self.cwd, sid, input);
            let v = read().or_else(|| admission::settled_by_events(&verdict(), input)).ok_or(io::Error::other("unproven"))?;
            let receipt = v.to_string();
            result = Some(v);
            Ok(Step::Reconciled { input: k.clone(), receipt })
        });
        Ok(if settled.is_ok() { result.unwrap_or(unknown) } else { unknown })
    }

    /// The queued write on a proven subscription, fenced: stage, then the native command
    /// inside `Store::send`. Shared by the Writer; the cold handoff calls `stage` and `native`
    /// inside its own fence, so it never takes the journal lock twice.
    fn mutate(
        &self,
        rt: &Runtime,
        j: &Journal,
        sub: &mut QueueSubscription,
        authority: Authority<'_>,
        cancel: bool,
        target: Option<&str>,
        o: &Value,
        rejected: &mut Option<Journal>,
    ) -> Reply {
        let staged = self.stage(rt, j, sub, authority, cancel, target, o)?;
        let (key, sid) = staged.fence();
        let mut result = None;
        let settled = self
            .lease
            .send(j, sid, key, || {
                let (receipt, reply, corroborated) = self.native(rt, sub, &staged)?;
                result = Some((reply, corroborated));
                Ok(receipt)
            })
            .map_err(|_| UNKNOWN)?;
        let (reply, corroborated) = result.ok_or(UNKNOWN)?;
        match reply["rejected"].as_str() {
            Some(reason) => {
                if corroborated && matches!(authority, Authority::Draft(_))
                    && matches!(&staged, Staged::Send { .. })
                    && settled.owner == Backend::Rust && settled.generation == self.generation
                    && settled.pending.is_none()
                    && settled.sessions.get(key).is_some_and(|session| session == sid)
                    && settled.receipts.get(key).is_some_and(|receipt| receipt == "rejected")
                {
                    *rejected = Some(settled);
                }
                Err(refusal(reason))
            }
            None => Ok(match &staged {
                Staged::Send { key, sid, input, .. } => self.confirmed(sid, input, key, reply),
                Staged::Cancel { .. } => reply,
            }),
        }
    }

    /// What the native store holds for an input this process sent, read again up to `pauses` times.
    fn stored(&self, sid: &str, input: &str, key: &str, pauses: u32) -> Option<Value> {
        let pause = || std::thread::sleep(std::time::Duration::from_millis(100));
        stored_admission(|| lookup(self.native, sid, self.cwd, input, key), pause, pauses)
    }

    /// The accepted reply with the id of the message ZCode stored. It waits for that message, so
    /// it runs after the fence: other processes need the journal lock meanwhile.
    pub(crate) fn confirmed(&self, sid: &str, input: &str, key: &str, mut reply: Value) -> Value {
        if let Some(admission) = self.stored(sid, input, key, pauses(&reply))
            && let Some(anchor) = admission.pointer("/receipt/nativeInputMessageId")
        {
            reply["nativeInputMessageId"] = anchor.clone();
            reply["pending"] = json!(false);
        }
        reply
    }

    /// Reads and decides the queued write, with no native write and no journal write. A refusal
    /// here is proven: the command was not sent.
    pub(crate) fn stage(
        &self,
        rt: &Runtime,
        j: &Journal,
        sub: &mut QueueSubscription,
        authority: Authority<'_>,
        cancel: bool,
        target: Option<&str>,
        o: &Value,
    ) -> Result<Staged, Fault> {
        let t = &mut sub.transport;
        let sid = t.session.clone();
        let read = |v: &Value, q: &Snapshot| {
            names(&v["session"]["workspace"]["workspacePath"], self.cwd)
                && match authority {
                    Authority::Loaded => {
                        q.control.phase != "draft" && v["messages"].as_array().is_some_and(|m| !m.is_empty())
                    }
                    Authority::Draft(p) => empty(q) && draft(v, &sid, self.cwd).as_ref() == Some(p),
                    Authority::Prepared(before) => cold_send::prepared(before, v, &snapshot_json(q)).is_ok(),
                }
        };
        let first = rt.block_on(t.read_loaded()).map_err(|_| DENIED)?;
        if !read(&first, &sub.snapshot) {
            return Err(DENIED);
        }
        let env = if cancel {
            Value::Null
        } else {
            let initial = matches!(authority, Authority::Draft(_));
            let e = envelope(o, &sid, initial, chrono::Utc::now().timestamp_millis() as u64).ok_or(DENIED)?;
            let e = send_attachments::with_attachments(e, &o["images"])
                .map_err(|error| refusal(&send_attachments::refusal_reason(&error)))?;
            if rt.block_on(t.query(id(&e["commandId"]).ok_or(DENIED)?)).map_err(|_| DENIED)?.is_some() {
                return Err(DENIED);
            }
            e
        };
        let fresh = rt.block_on(t.snapshot()).map_err(|_| DENIED)?;
        let v = rt.block_on(t.read_loaded()).map_err(|_| DENIED)?;
        if !read(&v, &fresh) || fresh.log_epoch != sub.snapshot.log_epoch || fresh.revision < sub.snapshot.revision {
            return Err(DENIED);
        }
        let turn = &v["runtime"]["activeTurnId"];
        if cancel {
            if !cancellable(&first, &v, &fresh, target) {
                return Err(DENIED);
            }
            return Ok(Staged::Cancel { key: format!("cancel:{}", hash(json!([sid, turn]))), sid });
        }
        let command = id(&env["commandId"]).ok_or(DENIED)?;
        let input = id(&o["inputId"]).ok_or(DENIED)?;
        let mode = &env["payload"]["requestedDelivery"];
        let mut k = key(input, self.cwd, &env["commandId"], &o["message"], mode);
        let prefix = format!("send:{}:", hash(json!(input)));
        if let Some(b) = o.get("recoveryBoundary") {
            let suffix = format!(":{}", hash(json!([sid, b["turnId"], b["userMessageId"]])));
            if j.sessions.keys().any(|k| k.ends_with(&suffix)) {
                return Err(DENIED);
            }
            k.push_str(&suffix);
            if !can_send(&v) || !fresh.queue.items.is_empty() || j.pending.is_some() {
                return Err(DENIED);
            }
            self.interrupted(rt, j, &sid, b, env["issuedAt"].as_u64().ok_or(DENIED)?).ok_or(DENIED)?;
        }
        if j.sessions.keys().any(|s| s.starts_with(&prefix))
            || (mode == "guide" && id(turn).is_none())
            || (self.stopped)(&sid)
        {
            return Err(DENIED);
        }
        Ok(Staged::Send {
            key: k,
            sid,
            input: input.to_owned(),
            command: command.to_owned(),
            envelope: env,
        })
    }

    /// The native command of a staged write, on the proven subscription. Returns the journal
    /// receipt and the Writer's reply; the stop is read after the send. A
    /// proven native refusal is a settled command too: its reply holds the reason in `rejected`.
    pub(crate) fn native(&self, rt: &Runtime, sub: &mut QueueSubscription, staged: &Staged) -> io::Result<(String, Value, bool)> {
        let t = &mut sub.transport;
        match staged {
            Staged::Cancel { sid, .. } => {
                let mut args = t.workspace.clone();
                args["taskId"] = json!(sid);
                let reply = rt
                    .block_on(t.conn.request("zcode-task", "stopGeneration", json!([args]), LIMIT))
                    .map_err(|_| io::Error::other("stop"))?;
                if reply.payload == false || reply.payload["ok"] == false {
                    return Err(io::Error::other("stop"));
                }
                Ok(("stopped".into(), json!({"ok": true}), false))
            }
            Staged::Send { key: k, sid, input, command, envelope } => {
                let ack = rt
                    .block_on(t.rpc("sendConversationCommandV4", json!({"envelope": envelope})))
                    .map_err(|_| io::Error::other("send"))?;
                let dropped = std::cell::LazyCell::new(|| {
                    self.stored(sid, input, k, 5).is_some_and(|a| a["state"] == "failed")
                });
                if let Some(reason) = rejection(&ack, command, || *dropped) {
                    // A clean rejection settles the journal even without proof of a reusable draft.
                    let corroborated = ack.get("sessionId").is_none_or(|s| s == sid.as_str())
                        && ack.get("inputId").is_none_or(|i| i == input.as_str())
                        && *dropped;
                    return Ok(("rejected".into(), json!({"ok": false, "rejected": reason}), corroborated));
                }
                let r = receipt(&ack, command, sid, input).ok_or(io::Error::other("ack"))?;
                let mut reply = r.clone();
                if (self.stopped)(sid) {
                    reply["ok"] = json!(false);
                    reply["held"] = json!(true);
                }
                Ok((r.to_string(), reply, false))
            }
        }
    }
}

#[cfg(test)]
#[path = "delivery_tests.rs"]
mod tests;
