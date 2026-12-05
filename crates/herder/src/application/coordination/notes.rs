use super::{Error, Result, Store, decode, now_ms, required, timestamp};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Scope {
    Global,
    #[default]
    Workspace,
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Working,
    Avoid,
    Handoff,
    Info,
    Question,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Filter {
    #[serde(default)]
    scope: Scope,
    host_id: Option<String>,
    cwd: Option<String>,
    path: Option<String>,
    author_session_id: Option<String>,
    #[serde(default)]
    include_closed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Create {
    #[serde(flatten)]
    filter: Filter,
    kind: Kind,
    message: String,
    author_harness: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    ttl_seconds: Option<u64>,
    request_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edit {
    note_id: String,
    author_session_id: String,
    kind: Option<Kind>,
    message: Option<String>,
    paths: Option<Vec<String>>,
    ttl_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Read {
    question_id: Option<String>,
    reader_session_id: String,
    #[serde(flatten)]
    filter: Filter,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Answer {
    question_id: String,
    answerer_session_id: String,
    answer: String,
    close: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Note {
    id: String,
    kind: Kind,
    scope: Scope,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    host_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    author_harness: Option<String>,
    author_session_id: String,
    created_at: String,
    updated_at: String,
    expires_at: String,
    #[serde(flatten)]
    question: Question,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Question {
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    read_by: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    read_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claimed_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    answered_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    answered_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed_at: Option<String>,
}

/// Authorization comes from the transport. A session name in arguments is
/// only attribution unless a verified session binding is available.
pub struct Actor<'a> {
    pub principal: &'a str,
    pub session: Option<&'a str>,
    pub local_host: &'a str,
}

impl Actor<'_> {
    fn attributed<'a>(&self, supplied: &'a str) -> Result<&'a str> {
        let supplied = required(supplied, 256)?;
        if self.session.is_some_and(|session| session != supplied) {
            return Err(Error("caller_identity_mismatch"));
        }
        Ok(supplied)
    }
}

fn normal(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            _ => normalized.push(part),
        }
    }
    normalized
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn absolute(path: &str, local: bool) -> Result<String> {
    let raw = required(path, 4096)?;
    let expanded = if local && (raw == "~" || raw.starts_with("~/")) {
        PathBuf::from(std::env::var_os("HOME").ok_or(Error("invalid_workspace"))?)
            .join(raw.trim_start_matches('~').trim_start_matches('/'))
    } else {
        PathBuf::from(raw)
    };
    if !expanded.is_absolute() || raw.chars().any(char::is_control) {
        return Err(Error("invalid_workspace"));
    }
    Ok(normal(&expanded).to_string_lossy().into_owned())
}

impl Filter {
    fn normalize(&mut self, local_host: &str) -> Result<()> {
        if self.scope == Scope::Global {
            self.host_id = None;
            self.cwd = None;
            return Ok(());
        }
        let host =
            required(self.host_id.as_deref().unwrap_or(local_host), 512)?.to_ascii_lowercase();
        if host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '\\'))
        {
            return Err(Error("invalid_host"));
        }
        let host = match host.as_str() {
            "localhost" | "127.0.0.1" | "::1" | "[::1]" => local_host.to_ascii_lowercase(),
            "104.bezrabotnyi.com" | "remote-ssh-discovered:104.bezrabotnyi.com" => {
                "roomhacker-server-100".into()
            }
            "44.bezrabotnyi.com" | "remote-ssh-discovered:44.bezrabotnyi.com" => "server-44".into(),
            "88.bezrabotnyi.com" | "remote-ssh-discovered:88.bezrabotnyi.com" => {
                "roomhacker-server-88".into()
            }
            _ => host,
        };
        self.cwd = self
            .cwd
            .as_deref()
            .map(|p| absolute(p, host.eq_ignore_ascii_case(local_host)))
            .transpose()?;
        self.host_id = Some(host);
        Ok(())
    }

    fn matches(&self, note: &Note) -> bool {
        if self.scope != note.scope
            || self.host_id != note.host_id
            || (!self.include_closed && note.question.status.as_deref() == Some("closed"))
            || self
                .author_session_id
                .as_ref()
                .is_some_and(|a| a != &note.author_session_id)
        {
            return false;
        }
        let workspaces = note.cwd.as_deref().zip(self.cwd.as_deref());
        if workspaces.is_some_and(|(a, b)| !overlaps(Path::new(a), Path::new(b))) {
            return false;
        }
        self.path
            .as_deref()
            .filter(|p| !p.is_empty())
            .is_none_or(|path| {
                note.paths.is_empty()
                    || note.paths.iter().any(|candidate| {
                        if let Some((a, b)) = workspaces {
                            overlaps(
                                &normal(&Path::new(a).join(candidate)),
                                &normal(&Path::new(b).join(path)),
                            )
                        } else {
                            overlaps(Path::new(candidate), Path::new(path))
                        }
                    })
            })
    }
}

fn paths(values: Vec<String>, cwd: Option<&str>) -> Result<Vec<String>> {
    if values.len() > 64 {
        return Err(Error("invalid_arguments"));
    }
    let mut paths = Vec::new();
    for p in &values {
        let p = required(p, 4096)?;
        let p = if Path::new(p).is_absolute() {
            let absolute = normal(Path::new(p));
            let relative = cwd
                .and_then(|cwd| absolute.strip_prefix(cwd).ok())
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(&absolute);
            relative.to_string_lossy().into_owned()
        } else {
            p.strip_prefix("./").unwrap_or(p).to_owned()
        };
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    Ok(paths)
}

fn expires(now: i64, ttl: Option<u64>) -> Result<i64> {
    let ttl = ttl.unwrap_or(1800);
    if !(60..=604_800).contains(&ttl) {
        return Err(Error("invalid_ttl"));
    }
    Ok(now + ttl as i64 * 1000)
}

fn init(db: &Transaction<'_>) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS notes(
        id TEXT PRIMARY KEY, owner TEXT NOT NULL, expires INTEGER NOT NULL, body TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS note_creates(owner TEXT,key TEXT,payload TEXT,response TEXT,expires INTEGER,
        PRIMARY KEY(owner,key));")?;
    Ok(())
}

fn load(db: &Transaction<'_>, id: &str, now: i64) -> Result<Option<(String, Note)>> {
    let row: Option<(String, String)> = db
        .query_row(
            "SELECT owner,body FROM notes WHERE id=? AND expires>?",
            params![id, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(owner, body)| {
        serde_json::from_str(&body)
            .map(|note| (owner, note))
            .map_err(|_| Error("coordination_unavailable"))
    })
    .transpose()
}

fn list(db: &Transaction<'_>, filter: &Filter, now: i64) -> Result<Vec<Note>> {
    let mut statement = db.prepare("SELECT body FROM notes WHERE expires>? ORDER BY expires,id")?;
    let rows = statement.query_map([now], |r| r.get::<_, String>(0))?;
    let mut notes = Vec::new();
    for row in rows {
        let note = serde_json::from_str(&row?).map_err(|_| Error("coordination_unavailable"))?;
        if filter.matches(&note) {
            notes.push(note);
        }
    }
    Ok(notes)
}

fn body(note: &Note) -> Result<String> {
    serde_json::to_string(note).map_err(|_| Error("coordination_unavailable"))
}

fn save(db: &Transaction<'_>, note: &Note) -> Result<()> {
    db.execute(
        "UPDATE notes SET body=? WHERE id=?",
        params![body(note)?, note.id],
    )?;
    Ok(())
}

fn uuid(db: &Transaction<'_>) -> Result<String> {
    Ok(db.query_row("SELECT lower(hex(randomblob(4))||'-'||hex(randomblob(2))||'-4'||substr(hex(randomblob(2)),2)||'-8'||substr(hex(randomblob(2)),2)||'-'||hex(randomblob(6)))", [], |row| row.get(0))?)
}

impl Store {
    pub fn note_call(&self, name: &str, args: Value, actor: &Actor<'_>) -> Result<Value> {
        self.note_at(name, args, actor, now_ms())
    }

    fn note_at(&self, name: &str, args: Value, actor: &Actor<'_>, now: i64) -> Result<Value> {
        self.transaction(|db| {
            init(db)?;
            match name {
                "coordination_note_create" => create(db, args, actor, now),
                "coordination_note_list" => {
                    let mut filter: Filter = decode(args)?;
                    filter.normalize(actor.local_host)?;
                    Ok(json!({"notes":list(db,&filter,now)?}))
                }
                "coordination_note_get" => {
                    let id = args["noteId"].as_str().ok_or(Error("invalid_arguments"))?;
                    Ok(json!({"note":load(db,id,now)?.map(|(_,note)| note)}))
                }
                "coordination_note_update" | "coordination_note_delete" => {
                    edit(db, name, args, actor, now)
                }
                "coordination_ownership_read" | "coordination_ownership_claim" => {
                    read(db, name, args, actor, now)
                }
                "coordination_ownership_answer" => answer(db, args, actor, now),
                _ => Err(Error("unsupported")),
            }
        })
    }
}

fn create(db: &Transaction<'_>, args: Value, actor: &Actor<'_>, now: i64) -> Result<Value> {
    let payload = args.to_string();
    let mut input: Create = decode(args)?;
    let author = actor.attributed(
        input
            .filter
            .author_session_id
            .as_deref()
            .ok_or(Error("invalid_arguments"))?,
    )?;
    let author = author.to_owned();
    if input.filter.scope == Scope::Global
        && (input.filter.cwd.is_some() || input.filter.host_id.is_some())
    {
        return Err(Error("invalid_workspace"));
    }
    input.filter.normalize(actor.local_host)?;
    if input.filter.scope == Scope::Workspace && input.filter.cwd.is_none() {
        return Err(Error("invalid_workspace"));
    }
    let expires = expires(now, input.ttl_seconds)?;
    db.execute("DELETE FROM notes WHERE expires<=?", [now])?;
    db.execute("DELETE FROM note_creates WHERE expires<=?", [now])?;
    let key = input
        .request_key
        .as_deref()
        .map(|key| required(key, 512))
        .transpose()?;
    if let Some(key) = key {
        let previous: Option<(String, String)> = db
            .query_row(
                "SELECT payload,response FROM note_creates WHERE owner=? AND key=?",
                params![actor.principal, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((original, response)) = previous {
            if original != payload {
                return Err(Error("idempotency_conflict"));
            }
            return serde_json::from_str(&response).map_err(|_| Error("coordination_unavailable"));
        }
    }
    let note = Note {
        id: uuid(db)?,
        kind: input.kind,
        scope: input.filter.scope,
        message: required(&input.message, 4000)?.into(),
        paths: paths(input.paths, input.filter.cwd.as_deref())?,
        cwd: input.filter.cwd,
        host_id: input.filter.host_id,
        author_harness: input
            .author_harness
            .as_deref()
            .map(|v| required(v, 64).map(str::to_owned))
            .transpose()?,
        author_session_id: author,
        created_at: timestamp(now),
        updated_at: timestamp(now),
        expires_at: timestamp(expires),
        question: Question {
            status: (input.kind == Kind::Question).then(|| "open".into()),
            ..Question::default()
        },
    };
    db.execute(
        "INSERT INTO notes VALUES(?,?,?,?)",
        params![note.id, actor.principal, expires, body(&note)?],
    )?;
    let response = json!({"note":note});
    if let Some(key) = key {
        db.execute(
            "INSERT INTO note_creates VALUES(?,?,?,?,?)",
            params![actor.principal, key, payload, response.to_string(), expires],
        )?;
    }
    Ok(response)
}

fn edit(
    db: &Transaction<'_>,
    name: &str,
    args: Value,
    actor: &Actor<'_>,
    now: i64,
) -> Result<Value> {
    let input: Edit = decode(args)?;
    let author = actor.attributed(&input.author_session_id)?;
    let deleting = name == "coordination_note_delete";
    let Some((owner, mut note)) = load(db, &input.note_id, now)? else {
        return if deleting {
            Ok(json!({"deleted":false}))
        } else {
            Err(Error("note_not_found"))
        };
    };
    if owner != actor.principal || note.author_session_id != author {
        return Err(Error("not_note_author"));
    }
    if deleting {
        db.execute("DELETE FROM notes WHERE id=?", [&note.id])?;
        return Ok(json!({"deleted":true}));
    }
    if let Some(kind) = input.kind {
        if kind == Kind::Question || note.kind == Kind::Question {
            return Err(Error("invalid_note_kind"));
        }
        note.kind = kind;
    }
    if let Some(message) = input.message {
        note.message = required(&message, 4000)?.into();
    }
    if let Some(paths_input) = input.paths {
        note.paths = paths(paths_input, note.cwd.as_deref())?;
    }
    if let Some(ttl) = input.ttl_seconds {
        let expires = expires(now, Some(ttl))?;
        db.execute(
            "UPDATE notes SET expires=? WHERE id=?",
            params![expires, note.id],
        )?;
        note.expires_at = timestamp(expires);
    }
    note.updated_at = timestamp(now);
    save(db, &note)?;
    Ok(json!({"note":note}))
}

fn read(
    db: &Transaction<'_>,
    name: &str,
    args: Value,
    actor: &Actor<'_>,
    now: i64,
) -> Result<Value> {
    let mut input: Read = decode(args)?;
    let reader = actor.attributed(&input.reader_session_id)?;
    let claiming = name == "coordination_ownership_claim";
    let mut questions = if let Some(id) = input.question_id {
        let (_, note) = load(db, &id, now)?.ok_or(Error("note_not_found"))?;
        if note.kind != Kind::Question {
            return Err(Error("not_ownership_question"));
        }
        vec![note]
    } else {
        if claiming {
            return Err(Error("invalid_arguments"));
        }
        input.filter.normalize(actor.local_host)?;
        list(db, &input.filter, now)?
            .into_iter()
            .filter(|note| note.kind == Kind::Question)
            .collect()
    };
    for note in &mut questions {
        let question = &mut note.question;
        let mut changed = false;
        if claiming && question.status.as_deref() != Some("closed") {
            match question.claimed_by.as_deref() {
                None => {
                    question.claimed_by = Some(reader.into());
                    changed = true;
                }
                Some(claim) if claim != reader => return Err(Error("question_already_claimed")),
                _ => {}
            }
        }
        if !question.read_by.iter().any(|id| id == reader) {
            question.read_by.push(reader.into());
            question.read_at = Some(timestamp(now));
            changed = true;
        }
        if changed {
            note.updated_at = timestamp(now);
            save(db, note)?;
        }
    }
    Ok(json!({"questions":questions}))
}

fn answer(db: &Transaction<'_>, args: Value, actor: &Actor<'_>, now: i64) -> Result<Value> {
    let input: Answer = decode(args)?;
    let answerer = actor.attributed(&input.answerer_session_id)?;
    let answer = required(&input.answer, 4000)?;
    let (_, mut note) = load(db, &input.question_id, now)?.ok_or(Error("note_not_found"))?;
    if note.kind != Kind::Question {
        return Err(Error("not_ownership_question"));
    }
    let question = &mut note.question;
    let close = input.close.unwrap_or(true);
    if question.status.as_deref() == Some("closed")
        || (!close
            && question.answered_by.as_deref() == Some(answerer)
            && question.answer.as_deref() == Some(answer))
    {
        return Ok(json!({"question":note}));
    }
    if !question.read_by.iter().any(|id| id == answerer) {
        question.read_by.push(answerer.into());
        question.read_at = Some(timestamp(now));
    }
    question.answer = Some(answer.into());
    question.answered_by = Some(answerer.into());
    question.answered_at = Some(timestamp(now));
    if close {
        question.status = Some("closed".into());
        question.closed_at = Some(timestamp(now));
    }
    note.updated_at = timestamp(now);
    save(db, &note)?;
    Ok(json!({"question":note}))
}

/// Advisory payload for a fresh, already authorized handoff. The caller keeps
/// the original message for the durable idempotency binding and calls this
/// only at native submission, after the existing HumanStop and mode gates.
pub struct DeliveryContext {
    pub message: String,
    pub notes_unavailable: bool,
}

impl Store {
    pub fn delivery_context(
        &self,
        host: &str,
        cwd: &str,
        session: &str,
        active_workspace: bool,
        message: &str,
    ) -> DeliveryContext {
        let original = || DeliveryContext {
            message: message.into(),
            notes_unavailable: false,
        };
        if message.contains("<agent-herder-coordination")
            || message.contains("<agent-herder-repo-peers")
        {
            return original();
        }
        let notes = self.transaction(|db| {
            init(db)?;
            let mut filter = Filter {
                host_id: Some(host.into()),
                cwd: Some(cwd.into()),
                ..Filter::default()
            };
            filter.normalize(host)?;
            let now = now_ms();
            let mut workspace = list(db, &filter, now)?;
            if !active_workspace {
                workspace.retain(|note| note.cwd == filter.cwd);
            }
            filter.scope = Scope::Global;
            filter.normalize(host)?;
            let mut global = list(db, &filter, now)?;
            global.extend(workspace);
            Ok(global)
        });
        let notes = match notes {
            Ok(notes) => notes,
            Err(_) => {
                return DeliveryContext {
                    notes_unavailable: true,
                    ..original()
                };
            }
        };
        let notes = notes
            .iter()
            .filter(|note| note.author_session_id != session);
        let mut context = String::new();
        let mut working = 0;
        for note in notes {
            if note.kind == Kind::Working {
                working += 1;
                continue;
            }
            let kind = match note.kind {
                Kind::Avoid => "avoid",
                Kind::Handoff => "handoff",
                Kind::Info => "info",
                Kind::Question => "question",
                _ => unreachable!(),
            };
            let excerpt: String = note.message.chars().take(100).collect();
            let line = format!(
                "- [{kind}] author={} noteId={} :: {excerpt}\n",
                note.author_session_id, note.id
            );
            if context.len() + line.len() > 1600 {
                break;
            }
            context.push_str(&line);
        }
        if working != 0 {
            context.insert_str(0, &format!("- Owners +{working}, -0.\n"));
        }
        if context.is_empty() {
            return original();
        }
        DeliveryContext {
            message: format!(
                "<agent-herder-coordination>\n{context}Details: coordination_note_get(noteId).\n</agent-herder-coordination>\n\n{message}"
            ),
            notes_unavailable: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: Actor<'_> = Actor {
        principal: "owner-a",
        session: Some("a"),
        local_host: "host",
    };
    const B: Actor<'_> = Actor {
        principal: "owner-b",
        session: Some("b"),
        local_host: "host",
    };

    #[test]
    fn nested_workspace_global_expiry_and_ownership() {
        let path = super::super::fixture_path();
        let store = Store::new(&path);
        let create = json!({"kind":"info","cwd":"/A","paths":["B/file"],"message":"first","authorSessionId":"a","ttlSeconds":60,"requestKey":"note-a"});
        let note = store
            .note_at("coordination_note_create", create.clone(), &A, 1)
            .unwrap();
        assert_eq!(
            store
                .note_at("coordination_note_create", create, &A, 2)
                .unwrap(),
            note
        );
        store.note_at("coordination_note_create",json!({"kind":"info","cwd":"/A/B","message":"second","authorSessionId":"b","ttlSeconds":60}),&B,1).unwrap();
        store.note_at("coordination_note_create",json!({"kind":"info","cwd":"/AB","message":"unrelated","authorSessionId":"b","ttlSeconds":60}),&B,1).unwrap();
        let q = store.note_at("coordination_note_create",json!({"kind":"question","scope":"global","message":"owner?","authorSessionId":"a","ttlSeconds":60}),&A,1).unwrap();
        let listed = store
            .note_at(
                "coordination_note_list",
                json!({"cwd":"/A/B","path":"file"}),
                &B,
                2,
            )
            .unwrap();
        assert_eq!(listed["notes"].as_array().unwrap().len(), 2);
        assert_eq!(
            store
                .note_at("coordination_note_list", json!({"cwd":"/A"}), &A, 2)
                .unwrap()["notes"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            store
                .note_at(
                    "coordination_note_list",
                    json!({"cwd":"/A/B","hostId":"peer"}),
                    &B,
                    2
                )
                .unwrap()["notes"],
            json!([])
        );
        assert_eq!(
            store
                .note_at("coordination_note_list", json!({"scope":"global"}), &B, 2)
                .unwrap()["notes"],
            json!([q["note"]])
        );
        assert_eq!(
            store
                .note_at(
                    "coordination_note_update",
                    json!({"noteId":note["note"]["id"],"authorSessionId":"b","message":"x"}),
                    &B,
                    3
                )
                .unwrap_err()
                .0,
            "not_note_author"
        );
        let impersonation = Actor { session: None, ..B };
        assert_eq!(
            store
                .note_at(
                    "coordination_note_delete",
                    json!({"noteId":note["note"]["id"],"authorSessionId":"a"}),
                    &impersonation,
                    3
                )
                .unwrap_err()
                .0,
            "not_note_author"
        );
        let claim = json!({"questionId":q["note"]["id"],"readerSessionId":"b"});
        let claimed = store
            .note_at("coordination_ownership_claim", claim.clone(), &B, 3)
            .unwrap();
        assert_eq!(
            store
                .note_at("coordination_ownership_claim", claim, &B, 4)
                .unwrap(),
            claimed
        );
        let close =
            json!({"questionId":q["note"]["id"],"answererSessionId":"b","answer":"resolved"});
        let closed = store
            .note_at("coordination_ownership_answer", close.clone(), &B, 5)
            .unwrap();
        let reopened = Store::new(&path);
        assert_eq!(
            reopened
                .note_at("coordination_ownership_answer", close, &B, 6)
                .unwrap(),
            closed
        );
        assert_eq!(
            reopened
                .note_at("coordination_note_list", json!({"scope":"global"}), &A, 7)
                .unwrap()["notes"],
            json!([])
        );
        assert_eq!(
            reopened
                .note_at(
                    "coordination_note_get",
                    json!({"noteId":note["note"]["id"]}),
                    &A,
                    60_001
                )
                .unwrap()["note"],
            Value::Null
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn optional_notes_do_not_block_delivery() {
        let path = super::super::fixture_path();
        let store = Store::new(path.join("missing.sqlite"));
        let context = store.delivery_context("host", "/A", "a", false, "exact original");
        assert_eq!(context.message, "exact original");
        assert!(context.notes_unavailable);
    }
}
