use super::*;

pub(in super::super) fn search_failure_policy(is_rag: bool, error: &rusqlite::Error) -> SearchFailurePolicy {
    let query_limit = matches!(error,
        rusqlite::Error::InvalidParameterName(code) if code == "search_query_limit_exceeded"
    );
    SearchFailurePolicy {
        retry_literal: !is_rag && !query_limit,
        code: if query_limit {
            "search_query_limit_exceeded"
        } else {
            "search_unavailable_or_invalid_query"
        },
    }
}

/// Whether a search may read one more transcript before it answers. The first
/// is always read, or a slow account would never get into the index.
pub(in super::super) fn may_refresh(tried: usize, spent: std::time::Duration) -> bool {
    tried == 0 || (tried < REFRESH_LIMIT && spent < REFRESH_TIME)
}

#[test]
fn a_search_reads_transcripts_only_while_there_is_time() {
    let soon = std::time::Duration::ZERO;
    assert!(may_refresh(0, REFRESH_TIME) && may_refresh(REFRESH_LIMIT - 1, soon));
    assert!(!may_refresh(1, REFRESH_TIME) && !may_refresh(REFRESH_LIMIT, soon));
}

pub(in super::super) fn index_enrichment_outcome(result: Result<usize, &str>) -> IndexEnrichment {
    match result {
        Ok(_) => IndexEnrichment::Applied,
        Err("stale_index_observation") => IndexEnrichment::RevisionConflict,
        Err(_) => IndexEnrichment::Unavailable,
    }
}

pub(in super::super) fn project(metadata: &Value) -> Option<&str> {
    metadata
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
}

/// Project visibility follows the working-path hierarchy, not a synthetic
/// session lineage: two independent sessions in /repo and /repo/sub are
/// related, while /repo-other is not. Exact non-path project identifiers
/// retain their old equality semantics.
pub(in super::super) fn session_matches_project(
    metadata: Option<&Value>,
    workspace: Option<&catalog::SessionWorkspace>,
    requested: &str,
) -> bool {
    registration::nested_project_matches(requested, workspace, metadata.and_then(project))
}

pub(in super::super) fn observed_projects(paths: &[String], inventory: Option<&Value>) -> Vec<Value> {
    paths.iter().map(|path| {
        // Preserve only an exact native project match. The authorized session's
        // observed cwd remains useful when the adapter has no project inventory.
        let native = inventory.and_then(Value::as_array).and_then(|rows| rows.iter().find(|row|
            ["cwd", "path", "worktree"].iter().any(|key| row.get(*key).and_then(Value::as_str)==Some(path))));
        json!({"project_ref":path,"source":if native.is_some(){"native_project_inventory"}else{"authorized_native_session"},"native":native})
    }).collect()
}

/// An opaque legacy document can retain a prefix even when its first native
/// record exceeds the normalized budget. Never decode this prefix as full rows.
pub(in super::super) fn bounded_opaque_text(text: &str, limit: usize) -> ReadResult<String> {
    let mut content = match serde_json::from_str::<Value>(text) {
        Ok(value) => serde_json::to_string(&value).map_err(|_| "invalid_source_response")?,
        Err(_) => text.to_owned(),
    };
    let mut boundary = limit.min(content.len());
    while !content.is_char_boundary(boundary) {
        boundary -= 1;
    }
    content.truncate(boundary);
    Ok(content)
}

/// Match native page containers without projecting or inventing message metadata.
pub(in super::super) fn search_records(value: &Value) -> Vec<&Value> {
    match value.as_array()
        .or_else(|| value.get("messages").and_then(Value::as_array))
        .or_else(|| value.get("data").and_then(Value::as_array))
    {
        Some(rows) => rows.iter().flat_map(search_records).collect(),
        None => vec![value],
    }
}

/// Bound an already observed native source; the limit is explicit for policy tests.
pub(in super::super) fn bounded_search_text(text: &str, limit: usize) -> ReadResult<(String, bool)> {
    let mut content = match serde_json::from_str::<Value>(text) {
        Ok(value) => serde_json::to_string(&value).map_err(|_| "invalid_source_response")?,
        Err(_) => text.to_owned(),
    };
    let truncated = content.len() > limit;
    if truncated {
        // Validate the entire bounded native reply before selecting a prefix.
        // Flatten complete page containers, then budget whole native records.
        // A byte cutoff inside the first JSON object cannot yield observations.
        if let Ok(documents) = serde_json::Deserializer::from_str(text)
            .into_iter::<Value>().collect::<Result<Vec<_>, _>>()
        {
            let mut bounded = String::new();
            for record in documents.iter().flat_map(search_records) {
                let record = serde_json::to_string(record).map_err(|_| "invalid_source_response")?;
                let separator = usize::from(!bounded.is_empty());
                if record.len().saturating_add(separator) > limit.saturating_sub(bounded.len()) {
                    break;
                }
                if separator != 0 { bounded.push('\n'); }
                bounded.push_str(&record);
            }
            return Ok((bounded, true));
        }
        // Plain text and known truncated JSONL retain their existing handling.
        // Malformed complete objects stay malformed and cannot replace rows.
        let mut boundary = limit;
        while !content.is_char_boundary(boundary) {
            boundary -= 1;
        }
        content.truncate(boundary);
    }
    Ok((content, truncated))
}

/// Decode only adapter-owned bytes. A binary transcript remains exportable but
/// is not indexed as replacement characters or an invented normalized format.
pub(in super::super) fn search_snapshot(raw: &Value) -> ReadResult<SearchSnapshot> {
    validate_raw(raw)?;
    let bytes = STANDARD
        .decode(raw["bytes_base64"].as_str().unwrap())
        .map_err(|_| "invalid_source_response")?;
    let text = std::str::from_utf8(&bytes).map_err(|_| "non_utf8_search_source")?;
    // Canonical serialization makes escaped JSON text searchable without
    // requiring a new per-harness transcript decoder. JSONL/plain text stays raw.
    let (content, over_limit) = bounded_search_text(text, SEARCH_TEXT_LIMIT)?;
    let opaque_content = bounded_opaque_text(text, SEARCH_TEXT_LIMIT)?;
    let truncated = raw["complete"] != true || over_limit;
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    // v4 uses the token, rather than stored content, to recognize repeats.
    // A changed opaque representation must invalidate its old empty snapshot.
    let id = if opaque_content == content {
        format!("ahap-raw-sha256:{digest}")
    } else {
        format!("ahap-opaque-v1-sha256:{digest}")
    };
    Ok(SearchSnapshot {
        id,
        content,
        opaque_content,
        truncated,
    })
}

pub(in super::super) fn validate_raw(raw: &Value) -> ReadResult<()> {
    if raw.is_null() {
        return Err("source_unavailable");
    }
    let encoded = raw
        .get("bytes_base64")
        .and_then(Value::as_str)
        .ok_or("invalid_source_response")?;
    if !valid_base64(encoded)
        || !raw.get("complete").is_some_and(Value::is_boolean)
        || !raw.get("source").is_some_and(|s| {
            ["kind", "location", "format"]
                .iter()
                .all(|k| s.get(*k).is_some_and(Value::is_string))
        })
        || !matches!(
            raw.get("timestampCoverage").and_then(Value::as_str),
            Some("native" | "partial" | "none")
        )
        || raw
            .get("limitations")
            .is_some_and(|v| !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
    {
        return Err("invalid_source_response");
    }
    Ok(())
}

pub(in super::super) fn valid_base64(s: &str) -> bool {
    if !s.len().is_multiple_of(4) {
        return false;
    }
    let bytes = s.as_bytes();
    let padding = bytes.iter().rev().take_while(|b| **b == b'=').count();
    if padding > 2 {
        return false;
    }
    let body = &bytes[..bytes.len() - padding];
    if !body
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
    {
        return false;
    }
    let value = |b: u8| match b {
        b'A'..=b'Z' => b - b'A',
        b'a'..=b'z' => b - b'a' + 26,
        b'0'..=b'9' => b - b'0' + 52,
        b'+' => 62,
        _ => 63,
    };
    match padding {
        2 => body.last().is_some_and(|b| value(*b) & 15 == 0),
        1 => body.last().is_some_and(|b| value(*b) & 3 == 0),
        _ => true,
    }
}
