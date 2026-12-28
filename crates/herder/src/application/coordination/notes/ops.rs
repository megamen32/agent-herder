use super::*;

impl Store {
    pub fn note_call(&self, name: &str, args: Value, actor: &Actor<'_>) -> Result<Value> {
        self.note_at(name, args, actor, now_ms())
    }

    pub(super) fn note_at(
        &self,
        name: &str,
        args: Value,
        actor: &Actor<'_>,
        now: i64,
    ) -> Result<Value> {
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

pub(super) fn create(
    db: &Transaction<'_>,
    args: Value,
    actor: &Actor<'_>,
    now: i64,
) -> Result<Value> {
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

pub(super) fn edit(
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

pub(super) fn read(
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

pub(super) fn answer(
    db: &Transaction<'_>,
    args: Value,
    actor: &Actor<'_>,
    now: i64,
) -> Result<Value> {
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
