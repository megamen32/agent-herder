use super::*;

pub(super) fn init(db: &Transaction<'_>) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS notes(
        id TEXT PRIMARY KEY, owner TEXT NOT NULL, expires INTEGER NOT NULL, body TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS note_creates(owner TEXT,key TEXT,payload TEXT,response TEXT,expires INTEGER,
        PRIMARY KEY(owner,key));")?;
    Ok(())
}

pub(super) fn load(db: &Transaction<'_>, id: &str, now: i64) -> Result<Option<(String, Note)>> {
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

pub(super) fn list(db: &Transaction<'_>, filter: &Filter, now: i64) -> Result<Vec<Note>> {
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

pub(super) fn body(note: &Note) -> Result<String> {
    serde_json::to_string(note).map_err(|_| Error("coordination_unavailable"))
}

pub(super) fn save(db: &Transaction<'_>, note: &Note) -> Result<()> {
    db.execute(
        "UPDATE notes SET body=? WHERE id=?",
        params![body(note)?, note.id],
    )?;
    Ok(())
}

pub(super) fn uuid(db: &Transaction<'_>) -> Result<String> {
    Ok(db.query_row("SELECT lower(hex(randomblob(4))||'-'||hex(randomblob(2))||'-4'||substr(hex(randomblob(2)),2)||'-8'||substr(hex(randomblob(2)),2)||'-'||hex(randomblob(6)))", [], |row| row.get(0))?)
}
