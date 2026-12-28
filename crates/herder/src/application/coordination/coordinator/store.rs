//! Coordinator store: schema init and the transactional digest/worker/reaction API.

use super::super::{Error, Result, Store, decode, now_ms, required, timestamp};
use super::digest::*;
use super::types::*;
use rusqlite::params;
use serde_json::{Value, json};

pub(super) fn init(db: &rusqlite::Transaction<'_>) -> Result<()> {
    // Use the legacy coordinator SQLite table layouts for transferred state.
    db.execute_batch("CREATE TABLE IF NOT EXISTS workers(project TEXT,harness TEXT,session TEXT,title TEXT,state TEXT,prs TEXT DEFAULT '[]',PRIMARY KEY(project,harness,session));
        CREATE TABLE IF NOT EXISTS reactions(project TEXT,harness TEXT,session TEXT,message TEXT,actor TEXT,reaction TEXT,PRIMARY KEY(project,harness,session,message,actor));
        CREATE TABLE IF NOT EXISTS presence(project TEXT PRIMARY KEY,quietUntil INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS updates(project TEXT,id TEXT,body TEXT,batch TEXT,PRIMARY KEY(project,id));
        CREATE TABLE IF NOT EXISTS digest_batches(project TEXT,id TEXT,body TEXT,PRIMARY KEY(project,id));
        CREATE TABLE IF NOT EXISTS human_inputs(harness TEXT,session TEXT,cwd TEXT,event TEXT,at TEXT,body TEXT,PRIMARY KEY(harness,session,cwd,event));
        CREATE TABLE IF NOT EXISTS citation_receipts(id TEXT PRIMARY KEY);")?;
    Ok(())
}

impl Store {
    pub fn track_worker(
        &self,
        project: &str,
        harness: &str,
        session: &str,
        title: &str,
    ) -> Result<()> {
        self.transaction(|db| {
            init(db)?;
            db.execute("INSERT OR IGNORE INTO workers(project,harness,session,title,state) VALUES(?,?,?,?,'tracking')", params![project,harness,session,title])?;
            Ok(())
        })
    }

    pub fn worker(&self, args: Value) -> Result<Value> {
        let args: WorkerRequest = decode(args)?;
        self.transaction(|db| {
            init(db)?;
            if let WorkerRequest::List { project } = &args {
                let mut statement = db.prepare("SELECT harness,session,title,state,prs FROM workers WHERE project=? ORDER BY title,session")?;
                let rows = statement.query_map([required(project,512)?], |r| {
                    Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?))
                })?;
                let mut workers = Vec::new();
                for row in rows {
                    let (harness,session,title,state,prs) = row?;
                    let prs: Value = serde_json::from_str(&prs).map_err(|_| Error("coordination_unavailable"))?;
                    let mut worker = json!({"harness":harness,"sessionId":session,"title":title,"state":state,"prs":prs});
                    if state == "tracking" {
                        worker["state"] = json!("working");
                        worker["nativeState"] = json!("unknown");
                    }
                    workers.push(worker);
                }
                return Ok(json!({"workers":workers}));
            }
            let (project,harness,session,state,prs) = match &args {
                WorkerRequest::Update { project,harness,session_id,state,prs } => (project,harness,session_id,state.as_str(),prs.as_ref()),
                WorkerRequest::Resolve { project,harness,session_id } => (project,harness,session_id,"done",None),
                WorkerRequest::Reopen { project,harness,session_id } => (project,harness,session_id,"working",None),
                WorkerRequest::List { .. } => unreachable!(),
            };
            if !matches!(state,"working"|"blocked-on-human"|"review-ready"|"done"|"failed"|"stopped") {
                return Err(Error("invalid_worker_state"));
            }
            if prs.is_some_and(|prs| prs.len()>16 || prs.iter().any(|p| reqwest::Url::parse(p).map_or(true,|u| u.scheme()!="https"))) {
                return Err(Error("invalid_worker_prs"));
            }
            let prs = prs.map(|urls| json!(urls).to_string());
            let changed = db.execute("UPDATE workers SET state=?,prs=coalesce(?,prs) WHERE project=? AND harness=? AND session=?",
                params![state,prs,required(project,512)?,required(harness,512)?,required(session,512)?])?;
            if changed == 0 {
                return Err(Error("worker_not_found"));
            }
            Ok(json!({"state":state}))
        })
    }

    pub fn reaction(&self, args: Value, actor: &str) -> Result<Value> {
        let input: Reaction = decode(args)?;
        let project = required(&input.project, 512)?;
        let harness = required(&input.harness, 512)?;
        let session = required(&input.session_id, 512)?;
        let message = required(&input.message_id, 512)?;
        self.transaction(|db| {
            init(db)?;
            if let Some(ack) = input.ack {
                if required(&ack.actor,512)? != actor {
                    return Err(Error("caller_identity_mismatch"));
                }
                db.execute("INSERT OR REPLACE INTO reactions VALUES(?,?,?,?,?,?)",
                    params![project,harness,session,message,actor,required(&ack.reaction,32)?])?;
            }
            let mut statement = db.prepare("SELECT actor,reaction FROM reactions WHERE project=? AND harness=? AND session=? AND message=? ORDER BY actor")?;
            let rows = statement.query_map(params![project,harness,session,message], |r| {
                Ok(json!({"actor":r.get::<_,String>(0)?,"reaction":r.get::<_,String>(1)?}))
            })?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({"reactions":rows}))
        })
    }

    pub fn digest(&self, args: Value) -> Result<Value> {
        self.digest_at(args, now_ms())
    }

    pub(super) fn digest_at(&self, args: Value, now: i64) -> Result<Value> {
        let input = decode(args)?;
        self.transaction(|db| {
            init(db)?;
            match input {
                DigestRequest::Presence { project, quiet_ms } => {
                    if quiet_ms > 86_400_000 {
                        return Err(Error("invalid_quiet_window"));
                    }
                    let quiet_until = now + quiet_ms as i64;
                    db.execute(
                        "INSERT OR REPLACE INTO presence VALUES(?,?)",
                        params![required(&project, 512)?, quiet_until],
                    )?;
                    Ok(json!({"quietUntil":quiet_until}))
                }
                DigestRequest::Queue { project, id, text } => {
                    let project = required(&project, 512)?;
                    let id = required(&id, 512)?;
                    if text.is_empty() || text.encode_utf16().count() > 4000 {
                        return Err(Error("invalid_arguments"));
                    }
                    db.execute(
                        "INSERT OR IGNORE INTO updates(project,id,body) VALUES(?,?,?)",
                        params![project, id, text],
                    )?;
                    let original: String = db.query_row(
                        "SELECT body FROM updates WHERE project=? AND id=?",
                        params![project, id],
                        |r| r.get(0),
                    )?;
                    if original != text {
                        return Err(Error("idempotency_conflict"));
                    }
                    Ok(json!({"queued":true}))
                }
                DigestRequest::Flush {
                    project,
                    batch_id,
                    send,
                } => {
                    if send {
                        return Err(Error("notice_producer_not_connected"));
                    }
                    flush(db, required(&project, 512)?, required(&batch_id, 512)?, now)
                }
            }
        })
    }

    /// The caller must be the trusted human input ingress. MCP has no write
    /// action for evidence, so a worker cannot manufacture a human citation.
    pub fn record_human_input(
        &self,
        source: &Source,
        event: &str,
        text: &str,
        accepted_at_ms: i64,
    ) -> Result<()> {
        self.transaction(|db| {
            init(db)?;
            db.execute(
                "INSERT OR IGNORE INTO human_inputs VALUES(?,?,?,?,?,?)",
                params![
                    source.harness,
                    source.session_id,
                    source.cwd,
                    event,
                    timestamp(accepted_at_ms),
                    text
                ],
            )?;
            Ok(())
        })
    }

    pub fn human_messages(
        &self,
        args: Value,
        authorize: impl Fn(&Source) -> bool,
    ) -> Result<Value> {
        match decode(args)? {
            HumanRequest::Source(source) => {
                if !authorize(&source) {
                    return Err(Error("session_grant_required"));
                }
                self.transaction(|db| {
                    init(db)?;
                    Ok(json!({"source":source,"messages":human_inputs(db,&source)?}))
                })
            }
            HumanRequest::Envelope { envelope } => self.verify_citations(&envelope, authorize),
        }
    }

    /// Resolve the original accepted messages before the caller admits a new
    /// delivery. Retry/reconciliation must use the admitted native payload.
    pub fn render_citations(
        &self,
        body: &str,
        refs: &[Citation],
        authorize: impl Fn(&Source) -> bool,
    ) -> Result<String> {
        if refs.is_empty() && !body.contains(CITATION_SCHEMA) {
            return Ok(body.into());
        }
        if refs.len() > 16 {
            return Err(Error("invalid_arguments"));
        }
        self.transaction(|db| {
            init(db)?;
            let mut quotes = Vec::new();
            for citation in refs {
                if !authorize(&citation.source) {
                    return Err(Error("session_grant_required"));
                }
                let mut message = human_inputs(db, &citation.source)?
                    .into_iter()
                    .find(|message| {
                        message["eventId"] == citation.event_id
                            && message["at"].as_str().is_some_and(|v| !v.is_empty())
                    })
                    .ok_or(Error("citation_not_found"))?;
                message["source"] = json!(citation.source);
                quotes.push(message);
            }
            let mut payload =
                json!({"schema":CITATION_SCHEMA,"instructions":body,"humanMessages":quotes});
            let receipt = citation_digest(&payload);
            db.execute(
                "INSERT OR IGNORE INTO citation_receipts VALUES(?)",
                [&receipt],
            )?;
            payload["receipt"] = json!(receipt);
            Ok(payload.to_string())
        })
    }

    pub(super) fn verify_citations(
        &self,
        envelope: &str,
        authorize: impl Fn(&Source) -> bool,
    ) -> Result<Value> {
        if envelope.len() > 1_000_000 {
            return Err(Error("invalid_arguments"));
        }
        let Ok(message) = serde_json::from_str::<Value>(envelope) else {
            return Ok(json!({"verified":false}));
        };
        let payload = json!({"schema":message["schema"],"instructions":message["instructions"],"humanMessages":message["humanMessages"]});
        let digest = citation_digest(&payload);
        if payload["schema"] != CITATION_SCHEMA || message["receipt"] != digest {
            return Ok(json!({"verified":false}));
        }
        let quotes = payload["humanMessages"]
            .as_array()
            .ok_or(Error("invalid_arguments"))?;
        for quote in quotes {
            let source: Source = decode(quote["source"].clone())?;
            if !authorize(&source) {
                return Err(Error("session_grant_required"));
            }
        }
        self.transaction(|db| {
            init(db)?;
            let verified = db.query_row("SELECT EXISTS(SELECT 1 FROM citation_receipts WHERE id=?)",[digest],|r|r.get::<_,bool>(0))?;
            Ok(if verified {
                json!({"verified":true,"instructions":payload["instructions"],"humanMessages":quotes})
            } else { json!({"verified":false}) })
        })
    }
}
