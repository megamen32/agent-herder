//! Coordinator digest decisions: batch flush, citations, and human-input reads.

use super::super::{Result, required};
use super::types::*;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) fn flush(
    db: &rusqlite::Transaction<'_>,
    project: &str,
    batch: &str,
    now: i64,
) -> Result<Value> {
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

pub(super) const CITATION_SCHEMA: &str = "herder.coordinator-message.v1";

pub(super) fn citation_digest(payload: &Value) -> String {
    Sha256::digest(payload.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn human_inputs(db: &rusqlite::Transaction<'_>, source: &Source) -> Result<Vec<Value>> {
    let mut statement = db.prepare("SELECT event,at,body FROM human_inputs WHERE harness=? AND session=? AND cwd=? ORDER BY at,event")?;
    let rows = statement.query_map(params![required(&source.harness,64)?,required(&source.session_id,512)?,required(&source.cwd,4096)?],|r| {
        Ok(json!({"eventId":r.get::<_,String>(0)?,"author":"human","at":r.get::<_,String>(1)?,"text":r.get::<_,String>(2)?}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
