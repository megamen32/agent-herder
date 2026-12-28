//! Route substitution quota API: availability and bound-quota reads.

use super::decide::*;
use super::query::*;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OpenFlags, params};
use std::{path::Path, time::Duration};

/// True means every applicable observed window is above the reserve. False means
/// a verified quota blocks the route. Missing or inconclusive evidence yields None.
pub(in crate::application::scoped_stop) fn available(
    database: &Path,
    credential_sha256: &str,
    provider: &str,
    connection_id: &str,
    model: &str,
    reserve: u8,
    now: DateTime<Utc>,
) -> Option<bool> {
    bound_quota(
        database,
        credential_sha256,
        provider,
        connection_id,
        model,
        reserve,
        now,
    )?
    .available
}

pub(in crate::application::scoped_stop) struct BoundQuota {
    pub available: Option<bool>,
}

// Authorization and model/account binding remain mandatory for route substitution.
// Missing usage observations do not invalidate a verified binding.
pub(in crate::application::scoped_stop) fn bound_quota(
    database: &Path,
    credential_sha256: &str,
    provider: &str,
    connection_id: &str,
    model: &str,
    reserve: u8,
    now: DateTime<Utc>,
) -> Option<BoundQuota> {
    if !crate::adapters::ahap_dispatch::manifest::quota_provider(provider)
        || connection_id.trim().is_empty()
        || reserve > 100
        || credential_sha256.len() != 64
        || !credential_sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let model_id = codex_model_id(model)?;
    // Codex OAuth serves the versioned GPT family. OmniRoute can reroute other
    // model families and fold reasoning suffixes into an upstream model ID.
    if !model_id
        .strip_prefix("gpt-")
        .and_then(|version| version.as_bytes().first())
        .is_some_and(u8::is_ascii_digit)
        || model_id.rsplit_once('-').is_some_and(|(_, suffix)| {
            matches!(
                suffix,
                "none" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
            )
        })
    {
        return None;
    }

    let db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.busy_timeout(Duration::ZERO).ok()?;
    let alias = format!("cx/{model_id}");
    let (direct, expires_at, accounts, models, cache) = db
        .query_one(
            QUOTA_SQL,
            params![credential_sha256, provider, connection_id, model, alias],
            |row| {
                Ok((
                    row.get::<_, bool>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            },
        )
        .ok()?;
    if !direct {
        return None;
    }
    if let Some(expires_at) = expires_at
        && timestamp(&expires_at)? <= now
    {
        return None;
    }
    let accounts: Vec<String> = serde_json::from_str(&accounts).ok()?;
    let models: Vec<String> = serde_json::from_str(&models).ok()?;
    if accounts.as_slice() != [connection_id]
        || !models.iter().any(|allowed| allowed == model)
        || !models
            .iter()
            .all(|allowed| codex_model_id(allowed).is_some())
    {
        return None;
    }

    Some(BoundQuota {
        available: cache
            .and_then(|s| serde_json::from_str(&s).ok())
            .and_then(|v| quota_decision(&v, model_id, reserve, now)),
    })
}
