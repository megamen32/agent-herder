use super::*;
use crate::adapters::{
    ahap_dispatch::{Call, Fault, Profile, stdio},
    external_registry::Backend,
    zcode::{admission, admission_read, create::ZcodeCreateTransport, create_model::with_pin},
};
use crate::application::adapter_lease::{Journal, Step, Store};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::io;
use tokio::runtime::Runtime;

pub(crate) const AUTO: &str = "agent-herder:auto:";
const DENIED: Fault = Fault { code: -32000, message: "ZCode precondition failed", data: None };
const UNKNOWN: Fault = Fault { code: -32001, message: "UNKNOWN: do not retry ZCode mutation", data: None };
type Reply = Result<Value, Fault>;

fn id(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
}

fn draft(v: &Value, sid: &str, cwd: &str) -> Option<Value> {
    let s = &v["session"];
    let w = &s["workspace"];
    let r = &v["runtime"];
    let model = &v["settings"]["model"]["current"];
    let permission = &v["settings"]["permission"];
    let trace = id(&s["traceId"])?;
    id(&model["providerId"])?;
    id(&model["modelId"])?;
    (s["sessionId"] == sid
        && w["workspacePath"] == cwd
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

fn envelope(o: &Value, sid: &str, initial: bool, now: u64) -> Option<Value> {
    let input = id(&o["inputId"])?;
    let text = o["message"].as_str()?;
    let guide = o["steer"] == true;
    if text.trim().is_empty()
        || o.as_object()?
            .keys()
            .any(|k| !matches!(k.as_str(), "message" | "inputId" | "origin" | "queue" | "steer" | "recoveryBoundary"))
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

pub(crate) fn hash(v: Value) -> String {
    Sha256::digest(v.to_string()).iter().map(|b| format!("{b:02x}")).collect()
}

// Persist a content commitment, never the prompt. A different body cannot reuse an input id.
pub(crate) fn key(input: &str, cwd: &str, command: &Value, text: &Value, mode: &Value) -> String {
    format!("send:{}:{}", hash(json!(input)), hash(json!([cwd, command, text, mode])))
}

fn history(row: &Value, input: &str, cwd: &str, pending: &str) -> Option<Value> {
    let p = &row["payload"];
    let i = &p["intent"];
    let c = &i["sourceCommandId"];
    if !(c == input || c == &format!("{AUTO}{input}"))
        || i["clientId"] != "agent-herder"
        || i["kind"] != "sendText"
        || i["queueItemId"] != format!("queue_{}", c.as_str()?)
        || p["conversationInputIntent"]["sourceCommandId"] != *c
        || p["text"] != i["text"]
        || i.get("attachmentRefs").is_some_and(|v| v != &json!([]))
        || !pending.starts_with(&key(input, cwd, c, &p["text"], &i["requestedDelivery"]))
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
        where s.id=? and s.directory=? and s.parent_id is null and q.kind='sendText' and q.id in (?,?)",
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
pub(crate) type Drafts = HashMap<String, (ZcodeConnection, Value)>;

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
        let owned = drafts.remove(sid);
        let proof = owned.as_ref().map(|(_, v)| v.clone());
        let cancel = call.method() == "cancelTurn";
        if !cancel && (self.stopped)(sid) {
            return Err(DENIED);
        }
        let mut sub = rt
            .block_on(async {
                let t = match owned {
                    Some((conn, _)) => {
                        Subscription::attach(
                            conn,
                            json!({"workspacePath":self.cwd,"workspaceIdentity":self.cwd,"workspaceKey":self.cwd}),
                            sid,
                        )
                        .await?
                    }
                    None => Subscription::open(self.instance.clone(), Path::new(self.cwd), sid).await?,
                };
                QueueSubscription::subscribe(t).await
            })
            .map_err(|_| DENIED)?;
        let result = self.mutate(rt, &j, &mut sub, proof.as_ref(), cancel, p.input_id.as_deref(), o);
        rt.block_on(sub.close());
        result
    }

    fn create(&self, rt: &Runtime, drafts: &mut Drafts, j: &Journal, o: &Value) -> Reply {
        if o["cwd"] != self.cwd
            || o.as_object().is_none_or(|m| m.keys().any(|k| !matches!(k.as_str(), "cwd" | "name" | "fullAccess")))
            || o.get("fullAccess").is_some_and(|v| v != false)
        {
            return Err(DENIED);
        }
        let trace = hash(json!([self.cwd, o["name"], self.generation]));
        if drafts.len() >= 32 || j.pending.is_some() || j.sessions.contains_key(&format!("create:{trace}")) {
            return Err(DENIED);
        }
        let mut conn = rt.block_on(ZcodeConnection::open(self.instance.clone())).map_err(|_| DENIED)?;
        rt.block_on(conn.initialize(self.cwd)).map_err(|_| DENIED)?;
        let args = rt
            .block_on(with_pin(&mut conn, self.pin, json!({"workspacePath":self.cwd,"workspaceIdentity":self.cwd,"workspaceKey":self.cwd,
                "mode":"build","persistence":"deferred","sessionTraceId":trace})))
            .map_err(|_| DENIED)?;
        let mut result = None;
        let created = self
            .lease
            .send(j, &trace, &format!("create:{trace}"), || {
                let v = rt
                    .block_on(conn.create_session(args))
                    .map_err(|_| io::Error::other("create"))?;
                let sid = id(&v["session"]["sessionId"]).ok_or(io::Error::other("id"))?;
                let proof = draft(&v, sid, self.cwd).ok_or(io::Error::other("draft"))?;
                result = Some((sid.to_owned(), proof));
                Ok(sid.into())
            })
            .map_err(|_| UNKNOWN)?;
        let (sid, proof) = result.ok_or(UNKNOWN)?;
        self.lease
            .lifecycle(&created, || Ok(Step::Bind { native: sid.clone(), aliases: vec![trace] }))
            .map_err(|_| UNKNOWN)?;
        drafts.insert(sid.clone(), (conn, proof));
        Ok(json!({"id":sid,"harness":"zcode","hostId":self.instance.reference.node.0,"cwd":self.cwd,
            "status":"idle","needsPermission":false,"title":o["name"],"lastActivity":chrono::Utc::now().to_rfc3339()}))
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

    fn mutate(
        &self,
        rt: &Runtime,
        j: &Journal,
        sub: &mut QueueSubscription,
        proof: Option<&Value>,
        cancel: bool,
        target: Option<&str>,
        o: &Value,
    ) -> Reply {
        let t = &mut sub.transport;
        let sid = t.session.clone();
        let read = |v: &Value, q: &Snapshot| {
            v["session"]["workspace"]["workspacePath"] == self.cwd
                && match proof {
                    Some(p) => empty(q) && draft(v, &sid, self.cwd).as_ref() == Some(p),
                    None => q.control.phase != "draft" && v["messages"].as_array().is_some_and(|m| !m.is_empty()),
                }
        };
        let first = rt.block_on(t.read_loaded()).map_err(|_| DENIED)?;
        if !read(&first, &sub.snapshot) {
            return Err(DENIED);
        }
        let env = if cancel {
            Value::Null
        } else {
            let e = envelope(o, &sid, proof.is_some(), chrono::Utc::now().timestamp_millis() as u64).ok_or(DENIED)?;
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
            let k = format!("cancel:{}", hash(json!([sid, turn])));
            self.lease
                .send(j, &sid, &k, || {
                    let mut args = t.workspace.clone();
                    args["taskId"] = json!(sid);
                    let reply = rt
                        .block_on(t.conn.request("zcode-task", "stopGeneration", json!([args]), LIMIT))
                        .map_err(|_| io::Error::other("stop"))?;
                    if reply.payload == false || reply.payload["ok"] == false {
                        return Err(io::Error::other("stop"));
                    }
                    Ok("stopped".into())
                })
                .map_err(|_| UNKNOWN)?;
            return Ok(json!({"ok":true}));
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
        let mut result = None;
        self.lease
            .send(j, &sid, &k, || {
                let ack = rt
                    .block_on(t.rpc("sendConversationCommandV4", json!({"envelope":env})))
                    .map_err(|_| io::Error::other("send"))?;
                let r = receipt(&ack, command, &sid, input).ok_or(io::Error::other("ack"))?;
                result = Some(r.clone());
                Ok(r.to_string())
            })
            .map_err(|_| UNKNOWN)?;
        let mut reply = result.ok_or(UNKNOWN)?;
        if let Some(admission) = lookup(self.native, &sid, self.cwd, input, &k)
            && let Some(anchor) = admission.pointer("/receipt/nativeInputMessageId")
        {
            reply["nativeInputMessageId"] = anchor.clone();
            reply["pending"] = json!(false);
        }
        if (self.stopped)(&sid) {
            reply["ok"] = json!(false);
            reply["held"] = json!(true);
        }
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn draft_requires_exact_empty_runtime_and_queue() {
        let v = json!({"session":{"sessionId":"s","traceId":"t","workspace":{"workspacePath":"/w"},"status":"idle"},
            "messages":[],"runtime":{"eventSeq":0,"stateRevision":1,"pendingRequestIds":[]},
            "settings":{"model":{"current":{"providerId":"p","modelId":"m"}},"permission":{"mode":"build"}}});
        let proof = draft(&v, "s", "/w").unwrap();
        for (path, value) in [
            ("/session/traceId", json!("other")),
            ("/messages", json!([{}])),
            ("/runtime/eventSeq", json!(1)),
            ("/settings/model/current/modelId", json!("other")),
            ("/settings/permission/mode", json!("yolo")),
            ("/session/workspace/workspacePath", json!("/x")),
        ] {
            let mut changed = v.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert_ne!(draft(&changed, "s", "/w").as_ref(), Some(&proof));
        }
        let mut q:Snapshot=serde_json::from_value(json!({"sessionId":"s","revision":1,"seq":0,"logEpoch":"e",
            "control":{"phase":"draft","activeWorks":[],"apiRetry":null,"stopState":"idle","canStop":false,"sessionEnded":false},
            "queue":{"autoDrain":false,"items":[]}})).unwrap();
        assert!(empty(&q));
        let active = json!({"runtime":{"activeTurnId":"t"}});
        assert!(!cancellable(&active, &active, &q, None));
        q.control.extra["canStop"] = json!(true);
        assert!(cancellable(&active, &active, &q, None));
        assert!(!cancellable(&v, &active, &q, None));
        q.control.extra["canStop"] = json!(false);
        q.control.extra["activeWorks"] = json!([{}]);
        assert!(!empty(&q));
    }

    #[test]
    fn exact_modes_and_origin() {
        let b = json!({"turnId":"t","userMessageId":"u","completedAt":3});
        let mut c = Crash {
            input: "i".into(),
            invocation: "a".into(),
            killed_invocation: "a".into(),
            observed: 1,
            killed_at: 2,
            controller_sdk_and_tree_gone: true,
        };
        assert!(qualifies(&c, &b, 4));
        assert!(!qualifies(&c, &b, 2));
        c.controller_sdk_and_tree_gone = false;
        assert!(!qualifies(&c, &b, 4));
        let mut o = json!({"inputId":"i","message":"body","queue":true});
        assert_eq!(envelope(&o, "s", true, 1).unwrap()["commandId"], "agent-herder:auto:i");
        o["origin"] = json!("human");
        assert!(envelope(&o, "s", true, 1).is_none());
        assert_eq!(envelope(&o, "s", false, 1).unwrap()["commandId"], "i");
        o["steer"] = json!(true);
        assert!(envelope(&o, "s", false, 1).is_none());
        o["queue"] = json!(false);
        assert_eq!(envelope(&o, "s", false, 1).unwrap()["payload"]["requestedDelivery"], "guide");
        for invalid in [json!(" "), json!("x\n"), json!(false), json!("a".repeat(4097))] {
            assert!(id(&invalid).is_none());
        }
    }

    #[test]
    fn collision_or_foreign_anchor_is_not_delivery() {
        let k = key("i", "/w", &json!("i"), &json!("body"), &json!("queue"));
        assert_eq!(hash(json!("i")).len(), 64);
        let row = json!({"status":"promoted","mid":"m","message":{"role":"user","anchor":{"sourceCommandId":"i"}},
            "payload":{"text":"body","intent":{"kind":"sendText","text":"body","clientId":"agent-herder",
                "queueItemId":"queue_i","sourceCommandId":"i","requestedDelivery":"queue"},"conversationInputIntent":{"sourceCommandId":"i"}}});
        assert_eq!(history(&row, "i", "/w", &k).unwrap()["receipt"]["nativeInputMessageId"], "m");
        assert!(history(&row, "i", "/other", &k).is_none());
        for path in ["/payload/text", "/payload/intent/clientId", "/message/anchor/sourceCommandId", "/message/role"] {
            let mut bad = row.clone();
            *bad.pointer_mut(path).unwrap() = json!("foreign");
            assert!(history(&bad, "i", "/w", &k).is_none());
        }
    }

    #[test]
    fn restart_reconciles_exact_native_row_without_second_write() {
        use crate::adapters::ahap_dispatch::{Action, Phase};
        use crate::domain::address::{InstanceRef, NodeRef};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(r#"create table session(id,directory,parent_id); insert into session values('s','/w',null);
            create table message(session_id,id,data,sequence); create table session_input(session_id,id,kind,status,payload,promoted_message_id);
            insert into session_input values('s','queue_agent-herder:auto:i','sendText','admitted',
            '{"text":"body","intent":{"text":"body","kind":"sendText","sourceCommandId":"agent-herder:auto:i","clientId":"agent-herder","queueItemId":"queue_agent-herder:auto:i","requestedDelivery":"queue"},"conversationInputIntent":{"sourceCommandId":"agent-herder:auto:i"}}',null);"#).unwrap();
        let store = || Store::new(dir.path(), "h", "p").unwrap();
        let lease = store();
        let j = lease
            .lifecycle(&lease.load().unwrap(), || {
                Ok(Step::Drained { turn_idle: true, permissions_clear: true, queue_empty: true, cursor: 0 })
            })
            .unwrap();
        let j = lease
            .lifecycle(&j, || {
                Ok(Step::Stopped { unsubscribed: true, exited: true, children_gone: true, tab_released: true })
            })
            .unwrap();
        let j = lease.start(&j, Backend::Rust, |_| Ok(())).unwrap();
        let j =
            lease.lifecycle(&j, || Ok(Step::Checked { capabilities: true, exact_read: true, subscriptions: 1 })).unwrap();
        let k = key("i", "/w", &json!("agent-herder:auto:i"), &json!("body"), &json!("queue"));
        assert!(lease.send(&j, "s", &k, || Err(io::Error::other("lost"))).is_err());
        let restarted = store();
        let writer = Writer {
            instance: ZcodeInstance::new(InstanceRef { node: NodeRef("h".into()), instance_id: "p".into() },dir.path().into()).unwrap(),
            cwd: "/w", native: &path,
            lease: &restarted, generation: j.generation,
            pin: None,
            stopped: &|_| false,
            crash: &|_, _| Some(Crash{input:"i".into(),invocation:"a".into(),killed_invocation:"a".into(),observed:2,killed_at:3,controller_sdk_and_tree_gone:true}),
        };
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let profile = Profile::new("zcode", &["init", "getMessageAdmission"]).unwrap();
        let invoke = |sid| {
            let line = json!({"jsonrpc":"2.0","id":1,"method":"getMessageAdmission","params":{"id":sid,"inputId":"i"}});
            let Action::Invoke(call) = profile.dispatch(Phase::Ready, line.to_string().as_bytes()).1.unwrap() else {
                panic!()
            };
            call.finish(writer.invoke(&rt, &mut Drafts::new(), &call)).unwrap()
        };
        assert_eq!(invoke("foreign")["state"], "unknown");
        assert!(lease.load().unwrap().pending.is_some());
        assert_eq!(invoke("s")["state"], "admitted");
        let settled = lease.load().unwrap();
        assert!(settled.pending.is_none());
        assert!(lease.send(&settled, "s", &k, || panic!("replay")).is_err());
        db.execute_batch(r#"create table turn_usage(session_id,turn_id,user_message_id,status,started_at,completed_at);
            insert into turn_usage values('s','t','u','cancelled',1,4); create table part(session_id,data,time_created);
            update session_input set status='promoted',promoted_message_id='u';
            insert into message values('s','u','{"role":"user","anchor":{"sourceCommandId":"agent-herder:auto:i","turnId":"t"}}',1),
            ('s','a','{"role":"assistant","parentID":"u","anchor":{"turnId":"t"}}',2);"#).unwrap();
        let b=json!({"turnId":"t","userMessageId":"u","completedAt":4});
        assert!(writer.interrupted(&rt,&settled,"s",&b,5).is_some());
        db.execute_batch(r#"insert into message values('s','x','{"role":"user"}',3)"#).unwrap();
        assert!(writer.interrupted(&rt,&settled,"s",&b,5).is_none());
    }

    #[test]
    fn only_exact_positive_receipts_settle() {
        let ack = json!({"commandId":"c","status":"accepted","result":{
            "type":"inputAccepted","inputId":"native","delivery":"queue"}});
        assert_eq!(receipt(&ack, "c", "s", "i").unwrap()["inputId"], "i");
        assert!(receipt(&ack, "other", "s", "i").is_none());
        for (key, value) in [("sessionId", "other"), ("status", "duplicate"), ("status", "rejected")] {
            let mut bad = ack.clone();
            bad[key] = json!(value);
            assert!(receipt(&bad, "c", "s", "i").is_none());
        }
    }
}
