use super::{Error, Result, Store, decode, now_ms, required, timestamp};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum DigestRequest {
    Presence {
        project: String,
        quiet_ms: u64,
    },
    Queue {
        project: String,
        id: String,
        text: String,
    },
    Flush {
        project: String,
        batch_id: String,
        #[serde(default)]
        send: bool,
    },
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum WorkerRequest {
    List {
        project: String,
    },
    Update {
        project: String,
        harness: String,
        session_id: String,
        state: String,
        prs: Option<Vec<String>>,
    },
    Resolve {
        project: String,
        harness: String,
        session_id: String,
    },
    Reopen {
        project: String,
        harness: String,
        session_id: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reaction {
    project: String,
    harness: String,
    session_id: String,
    message_id: String,
    ack: Option<Ack>,
}

#[derive(Deserialize)]
struct Ack {
    actor: String,
    reaction: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Source {
    pub harness: String,
    pub session_id: String,
    pub cwd: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Citation {
    #[serde(flatten)]
    pub source: Source,
    pub event_id: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum HumanRequest {
    Source(Source),
    Envelope { envelope: String },
}

fn init(db: &rusqlite::Transaction<'_>) -> Result<()> {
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

    fn digest_at(&self, args: Value, now: i64) -> Result<Value> {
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

    fn verify_citations(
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

fn flush(db: &rusqlite::Transaction<'_>, project: &str, batch: &str, now: i64) -> Result<Value> {
    let previous: Option<String> = db
        .query_row(
            "SELECT body FROM digest_batches WHERE project=? AND id=?",
            params![project, batch],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(digest) = previous {
        return Ok(json!({"batchId":batch,"digest":digest}));
    }
    let mut statement =
        db.prepare("SELECT rowid,body FROM updates WHERE project=? AND batch=? ORDER BY rowid")?;
    let old = statement
        .query_map(params![project, batch], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !old.is_empty() {
        return Ok(json!({"batchId":batch,"digest":old.join("\n")}));
    }
    let quiet: Option<i64> = db
        .query_row(
            "SELECT quietUntil FROM presence WHERE project=?",
            [project],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(quiet) = quiet.filter(|quiet| *quiet > now) {
        return Ok(json!({"held":true,"quietUntil":quiet}));
    }
    let mut statement = db.prepare(
        "SELECT rowid,body FROM updates WHERE project=? AND batch IS NULL ORDER BY rowid LIMIT 32",
    )?;
    let pending = statement.query_map([project], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut parts = Vec::new();
    let mut size = 0;
    for row in pending {
        let (id, body) = row?;
        size += body.encode_utf16().count() + 1;
        if size > 8192 {
            break;
        }
        db.execute(
            "UPDATE updates SET batch=? WHERE rowid=?",
            params![batch, id],
        )?;
        parts.push(body);
    }
    let digest = parts.join("\n");
    db.execute(
        "INSERT INTO digest_batches VALUES(?,?,?)",
        params![project, batch, digest],
    )?;
    Ok(json!({"batchId":batch,"digest":digest}))
}

const CITATION_SCHEMA: &str = "herder.coordinator-message.v1";

fn citation_digest(payload: &Value) -> String {
    Sha256::digest(payload.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn human_inputs(db: &rusqlite::Transaction<'_>, source: &Source) -> Result<Vec<Value>> {
    let mut statement = db.prepare("SELECT event,at,body FROM human_inputs WHERE harness=? AND session=? AND cwd=? ORDER BY at,event")?;
    let rows = statement.query_map(params![required(&source.harness,64)?,required(&source.session_id,512)?,required(&source.cwd,4096)?],|r| {
        Ok(json!({"eventId":r.get::<_,String>(0)?,"author":"human","at":r.get::<_,String>(1)?,"text":r.get::<_,String>(2)?}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Owner-scoped Git reporting; the bridge is the sole release lease authority.
#[cfg(unix)]
pub fn project_integration(
    args: Value,
    allowed_root: &std::path::Path,
    bridge_config: Option<&std::path::Path>,
    fleet_audit: Option<&Value>,
) -> Result<Value> {
    use crate::application::project_release_bridge::{Bridge, BridgeAction, BridgeRequest};
    use std::path::Path;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ProjectRequest {
        action: String,
        cwd: String,
        target: Option<String>,
    }
    let input: ProjectRequest = decode(args)?;
    let cwd = Path::new(&input.cwd)
        .canonicalize()
        .map_err(|_| Error("workspace_unavailable"))?;
    let root = git_common_dir(allowed_root)?;
    if !cwd.starts_with(allowed_root) || git_common_dir(&cwd)? != root {
        return Err(Error("workspace_grant_required"));
    }
    match input.action.as_str() {
        "status" => {
            let occupancy = bridge_config
                .and_then(|config| Bridge::open(config).ok())
                .and_then(|mut bridge| {
                    bridge
                        .handle(BridgeRequest {
                            action: BridgeAction::Status,
                            project: Some(root.clone()),
                            owner: None,
                            ttl_seconds: None,
                            token: None,
                            fence: None,
                            deployment_target: None,
                            purpose: None,
                            cleanup: false,
                        })
                        .ok()
                });
            Ok(json!({"project":root,"release":occupancy,"partial":occupancy.is_none()}))
        }
        "inventory" => {
            let target = required(input.target.as_deref().unwrap_or("main"), 512)?;
            worktrees(&cwd, &root, target, fleet_audit)
        }
        _ => Err(Error("unsupported_action")),
    }
}

#[cfg(unix)]
fn git(cwd: &std::path::Path, args: &[&str]) -> Result<std::process::Output> {
    std::process::Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .map_err(|_| Error("git_unavailable"))
}

#[cfg(unix)]
fn git_text(cwd: &std::path::Path, args: &[&str]) -> Result<String> {
    let output = git(cwd, args)?;
    if !output.status.success() {
        return Err(Error("git_unavailable"));
    }
    String::from_utf8(output.stdout).map_err(|_| Error("git_unavailable"))
}

#[cfg(unix)]
fn git_common_dir(cwd: &std::path::Path) -> Result<std::path::PathBuf> {
    let dir = git_text(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    std::path::Path::new(dir.strip_suffix('\n').unwrap_or(&dir))
        .canonicalize()
        .map_err(|_| Error("git_unavailable"))
}

#[cfg(unix)]
fn worktrees(
    cwd: &std::path::Path,
    project: &std::path::Path,
    target: &str,
    fleet_audit: Option<&Value>,
) -> Result<Value> {
    use std::path::Path;

    let target_head = git_text(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{target}^{{commit}}"),
        ],
    )?;
    let target_head = target_head.trim();
    let listing = git_text(cwd, &["worktree", "list", "--porcelain", "-z"])?;
    let mut rows = Vec::new();
    let mut partial = fleet_audit.is_none();
    for fields in listing.split("\0\0").filter(|row| !row.is_empty()) {
        let mut row = json!({"path":null,"head":null,"branch":null,"primary":rows.is_empty(),
            "detached":false,"bare":false,"locked":false,"prunable":false,"dirty":null,"unmerged":null});
        for field in fields.split('\0') {
            let (name, value) = field.split_once(' ').unwrap_or((field, ""));
            match name {
                "worktree" => row["path"] = json!(value),
                "HEAD" => row["head"] = json!(value),
                "branch" => row["branch"] = json!(value),
                "detached" | "bare" | "locked" | "prunable" => row[name] = json!(true),
                _ => {}
            }
        }
        if row["bare"] == false && row["prunable"] == false {
            let inspect = || -> Result<(bool, bool)> {
                let tree = Path::new(
                    row["path"]
                        .as_str()
                        .ok_or(Error("worktree_inspection_failed"))?,
                );
                if git_common_dir(tree)? != project {
                    return Err(Error("worktree_inspection_failed"));
                }
                let status = git(
                    tree,
                    &[
                        "status",
                        "--porcelain=v1",
                        "-z",
                        "--untracked-files=all",
                        "--ignored=matching",
                    ],
                )?;
                if !status.status.success() {
                    return Err(Error("worktree_inspection_failed"));
                }
                let head = row["head"]
                    .as_str()
                    .ok_or(Error("worktree_inspection_failed"))?;
                let unmerged = match git(cwd, &["merge-base", "--is-ancestor", head, target_head])?
                    .status
                    .code()
                {
                    Some(0) => false,
                    Some(1) => true,
                    _ => return Err(Error("worktree_inspection_failed")),
                };
                Ok((!status.stdout.is_empty(), unmerged))
            };
            match inspect() {
                Ok((dirty, unmerged)) => {
                    row["dirty"] = json!(dirty);
                    row["unmerged"] = json!(unmerged);
                }
                Err(_) => {
                    row["inspectionError"] = json!("worktree_inspection_failed");
                    partial = true;
                }
            }
        }
        rows.push(row);
    }
    Ok(
        json!({"project":project,"target":target,"targetHead":target_head,"worktrees":rows,
        "fleetAudit":fleet_audit,"partial":partial}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_window_and_restart_preserve_exact_batch() {
        let path = super::super::fixture_path();
        let store = Store::new(&path);
        let flush = json!({"action":"flush","project":"A","batchId":"b"});
        store
            .digest_at(json!({"action":"presence","project":"A","quietMs":100}), 10)
            .unwrap();
        let queue = json!({"action":"queue","project":"A","id":"a","text":"first"});
        assert_eq!(store.digest_at(queue.clone(), 11).unwrap()["queued"], true);
        store.digest_at(queue, 12).unwrap();
        assert_eq!(store.digest_at(flush.clone(), 109).unwrap()["held"], true);
        assert_eq!(
            store.digest_at(flush.clone(), 110).unwrap()["digest"],
            "first"
        );
        let reopened = Store::new(&path);
        reopened
            .digest_at(
                json!({"action":"queue","project":"A","id":"c","text":"second"}),
                111,
            )
            .unwrap();
        assert_eq!(reopened.digest_at(flush, 112).unwrap()["digest"], "first");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn citations_reference_original_accepted_text() {
        let path = super::super::fixture_path();
        let store = Store::new(&path);
        let source = Source {
            harness: "codex".into(),
            session_id: "a".into(),
            cwd: "/A".into(),
        };
        store
            .record_human_input(&source, "composer:a", "original", 100)
            .unwrap();
        store
            .record_human_input(&source, "composer:a", "changed", 200)
            .unwrap();
        let envelope = store
            .render_citations(
                "delegate",
                &[Citation {
                    source,
                    event_id: "composer:a".into(),
                }],
                |_| true,
            )
            .unwrap();
        let result = store
            .human_messages(json!({"envelope":envelope}), |_| true)
            .unwrap();
        assert_eq!(result["verified"], true);
        assert_eq!(result["humanMessages"][0]["text"], "original");
        assert_eq!(
            store
                .human_messages(json!({"envelope":envelope}), |_| false)
                .unwrap_err()
                .0,
            "session_grant_required"
        );
        std::fs::remove_file(path).unwrap();
    }
}
