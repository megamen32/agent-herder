use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};

use super::types::{PAGE_SIZE, SearchFailurePolicy};

/// The trusted owner path requires both the pinned principal and instance.
pub(super) fn owner_identity_matches(principal_matches: bool, instance_matches: bool) -> bool {
    principal_matches && instance_matches
}

/// Preserve the existing query validation, including byte length rather than
/// character count and trimming only for the empty-query check.
pub(super) fn valid_search_query(query: &str) -> bool {
    !query.trim().is_empty() && query.len() <= 4096
}

/// An absent or empty harness filter means all harnesses remain eligible.
pub(super) fn search_harness_matches(harnesses: Option<&[String]>, harness: &str) -> bool {
    harnesses.is_none_or(|values| values.is_empty() || values.iter().any(|value| value == harness))
}

/// Keep metadata fallback matching case-insensitive and limited to the old fields.
pub(super) fn search_metadata_matches(
    native_id: &str,
    metadata: Option<&serde_json::Value>,
    query: &str,
) -> bool {
    let needle = query.to_lowercase();
    native_id.to_lowercase().contains(&needle)
        || metadata.is_some_and(|row| {
            ["title", "name", "cwd"].iter().any(|field| {
                row[*field]
                    .as_str()
                    .is_some_and(|value| value.to_lowercase().contains(&needle))
            })
        })
}

/// The post-refresh ACL still requires both a grant and the exact binding.
pub(super) fn search_binding_allowed(has_grant: bool, exact_binding: bool) -> bool {
    has_grant && exact_binding
}

/// A message cursor is unsupported even when it is an empty string.
pub(super) fn message_cursor_supported(cursor_present: bool) -> bool {
    !cursor_present
}

/// Discover accepts an omitted instance reference or the exact current instance.
pub(super) fn discover_instance_matches(requested: Option<&str>, actual: &str) -> bool {
    requested.is_none_or(|value| value == actual)
}

/// Preserve the legacy adapter contract: adapters without visible-tail support
/// always receive 200, even when the caller supplied another limit.
pub(super) fn native_message_limit(last: Option<usize>, supports_visible_tail: bool) -> usize {
    if supports_visible_tail { last.unwrap_or(200) } else { 200 }
}

/// Number of authorized rows eligible for a refresh this search.
pub(super) fn search_refresh_count(search_refresh: bool, allowed_rows: usize) -> usize {
    if search_refresh { allowed_rows } else { 0 }
}

/// Whether the refreshed index can truthfully claim complete coverage.
pub(super) fn search_snapshot_complete(
    corpus_truncated: bool,
    failures_empty: bool,
    refreshed: usize,
    allowed: usize,
    rag: bool,
    all_allowed_observed: bool,
    partial_snapshot: bool,
) -> bool {
    !corpus_truncated
        && failures_empty
        && refreshed == allowed
        && (rag || all_allowed_observed)
        && !partial_snapshot
}

/// RAG uses an exact quoted literal; ordinary search keeps the caller's query.
pub(super) fn search_index_query(query: &str, rag: bool) -> String {
    if rag {
        format!("\"{}\"", query.replace('"', "\"\""))
    } else {
        query.to_owned()
    }
}

/// Convert an indexing outcome into the existing export response contract.
pub(super) fn export_indexing_result(result: Result<bool, &'static str>) -> serde_json::Value {
    match result {
        Ok(truncated) => serde_json::json!({
            "status": "indexed",
            "content_truncated": truncated
        }),
        Err(code) => serde_json::json!({
            "status": "not_indexed",
            "code": code
        }),
    }
}

/// Preserve the current distinction between retryable FTS failures and query limits.
pub(super) fn search_failure_decision(
    is_rag: bool,
    query_limit_exceeded: bool,
) -> SearchFailurePolicy {
    SearchFailurePolicy {
        retry_literal: !is_rag && !query_limit_exceeded,
        code: if query_limit_exceeded {
            "search_query_limit_exceeded"
        } else {
            "search_unavailable_or_invalid_query"
        },
    }
}

/// Validate a snapshot-bound cursor and decide the exact page boundaries.
pub(super) fn search_page_decision(
    cursor: Option<&str>,
    snapshot: &str,
    hits_len: usize,
) -> Result<(usize, usize, Option<String>), &'static str> {
    let offset = if let Some(cursor) = cursor {
        if cursor.len() > 4096 {
            return Err("unsupported_cursor");
        }
        let bytes = URL_SAFE_NO_PAD
            .decode(cursor)
            .map_err(|_| "unsupported_cursor")?;
        let (saved, offset): (String, usize) =
            serde_json::from_slice(&bytes).map_err(|_| "unsupported_cursor")?;
        if saved != snapshot
            || offset == 0
            || offset >= hits_len
            || offset % PAGE_SIZE != 0
        {
            return Err("unsupported_cursor");
        }
        offset
    } else {
        0
    };
    let end = offset.saturating_add(PAGE_SIZE).min(hits_len);
    let next = (end < hits_len)
        .then(|| URL_SAFE_NO_PAD.encode(serde_json::json!([snapshot, end]).to_string()));
    Ok((offset, end, next))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_identity_requires_principal_and_instance() {
        for (principal, instance, expected) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            assert_eq!(owner_identity_matches(principal, instance), expected);
        }
    }

    #[test]
    fn query_validation_preserves_trim_and_utf8_byte_limit() {
        let ascii_limit = "x".repeat(4096);
        let ascii_over = "x".repeat(4097);
        let utf8_limit = "é".repeat(2048);
        let utf8_over = "é".repeat(2049);
        for (query, expected) in [
            ("", false),
            ("  \t\n", false),
            (" x ", true),
            (ascii_limit.as_str(), true),
            (ascii_over.as_str(), false),
            (utf8_limit.as_str(), true),
            (utf8_over.as_str(), false),
        ] {
            assert_eq!(valid_search_query(query), expected);
        }
    }

    #[test]
    fn harness_filter_preserves_absent_empty_and_exact_matching() {
        let selected = vec!["codex".to_owned(), "claude-web".to_owned()];
        for (filter, harness, expected) in [
            (None, "other", true),
            (Some(&[][..]), "other", true),
            (Some(&selected[..]), "codex", true),
            (Some(&selected[..]), "claude-web", true),
            (Some(&selected[..]), "Codex", false),
            (Some(&selected[..]), "other", false),
        ] {
            assert_eq!(search_harness_matches(filter, harness), expected);
        }
    }

    #[test]
    fn metadata_fallback_preserves_fields_and_case_insensitive_matching() {
        let metadata = serde_json::json!({
            "title":"Release Notes",
            "name":"Project Alpha",
            "cwd":"/work/Agent",
            "description":"unmatched field"
        });
        let invalid_metadata = serde_json::json!({"title":42});
        for (id, row, query, expected) in [
            ("Native-42", None, "NATIVE", true),
            ("other", Some(&metadata), "release", true),
            ("other", Some(&metadata), "ALPHA", true),
            ("other", Some(&metadata), "agent", true),
            ("other", Some(&metadata), "unmatched", false),
            ("other", None, "release", false),
            ("other", Some(&invalid_metadata), "42", false),
        ] {
            assert_eq!(search_metadata_matches(id, row, query), expected);
        }
    }

    #[test]
    fn final_search_binding_requires_both_acl_and_exact_binding() {
        for (grant, exact, expected) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            assert_eq!(search_binding_allowed(grant, exact), expected);
        }
    }

    #[test]
    fn message_cursor_remains_unsupported_when_present() {
        assert!(message_cursor_supported(false));
        assert!(!message_cursor_supported(true));
    }

    #[test]
    fn discover_instance_accepts_absent_or_exact_instance_only() {
        for (requested, actual, expected) in [
            (None, "node-a", true),
            (Some("node-a"), "node-a", true),
            (Some("node-b"), "node-a", false),
            (Some(""), "node-a", false),
        ] {
            assert_eq!(discover_instance_matches(requested, actual), expected);
        }
    }

    #[test]
    fn native_message_limit_preserves_legacy_adapters_and_unspecified_reads() {
        for (last, supported, expected) in [
            (None, false, 200),
            (None, true, 200),
            (Some(20), true, 20),
            (Some(20), false, 200),
            (Some(1), true, 1),
            (Some(200), true, 200),
            (Some(0), true, 0),
        ] {
            assert_eq!(native_message_limit(last, supported), expected);
        }
    }

    #[test]
    fn refresh_count_preserves_disabled_and_empty_cases() {
        for (enabled, rows, expected) in [
            (false, 0, 0),
            (false, 5, 0),
            (true, 0, 0),
            (true, 1, 1),
            (true, 4, 4),
            (true, 257, 257),
        ] {
            assert_eq!(search_refresh_count(enabled, rows), expected);
        }
    }

    #[test]
    fn snapshot_completeness_preserves_each_partial_condition() {
        for (truncated, failures, refreshed, allowed, rag, observed, partial, expected) in [
            (false, true, 2, 2, false, true, false, true),
            (true, true, 2, 2, false, true, false, false),
            (false, false, 2, 2, false, true, false, false),
            (false, true, 1, 2, false, true, false, false),
            (false, true, 2, 2, false, false, false, false),
            (false, true, 2, 2, true, false, false, true),
            (false, true, 2, 2, true, true, true, false),
        ] {
            assert_eq!(
                search_snapshot_complete(
                    truncated, failures, refreshed, allowed, rag, observed, partial
                ),
                expected
            );
        }
    }

    #[test]
    fn index_query_preserves_literal_quoting_and_ordinary_query() {
        for (query, rag, expected) in [
            ("hello", false, "hello"),
            ("hello", true, "\"hello\""),
            ("say \"hi\"", true, "\"say \"\"hi\"\"\""),
            ("  ", false, "  "),
            ("", true, "\"\""),
        ] {
            assert_eq!(search_index_query(query, rag), expected);
        }
    }

    #[test]
    fn export_indexing_result_preserves_success_and_failure_responses() {
        for (result, expected) in [
            (
                Ok(false),
                serde_json::json!({"status":"indexed","content_truncated":false}),
            ),
            (
                Ok(true),
                serde_json::json!({"status":"indexed","content_truncated":true}),
            ),
            (
                Err("scope_unavailable"),
                serde_json::json!({"status":"not_indexed","code":"scope_unavailable"}),
            ),
            (
                Err("stale_index_observation"),
                serde_json::json!({"status":"not_indexed","code":"stale_index_observation"}),
            ),
        ] {
            assert_eq!(export_indexing_result(result), expected);
        }
    }

    #[test]
    fn failure_policy_preserves_rag_and_query_limit_exceptions() {
        for (rag, limited, retry, code) in [
            (false, false, true, "search_unavailable_or_invalid_query"),
            (false, true, false, "search_query_limit_exceeded"),
            (true, false, false, "search_unavailable_or_invalid_query"),
            (true, true, false, "search_query_limit_exceeded"),
        ] {
            let policy = search_failure_decision(rag, limited);
            assert_eq!(policy.retry_literal, retry);
            assert_eq!(policy.code, code);
        }
    }

    #[test]
    fn cursor_decision_preserves_first_page_and_snapshot_bound_pagination() {
        let snapshot = "snapshot";
        let (start, end, next) = search_page_decision(None, snapshot, 120).unwrap();
        assert_eq!((start, end), (0, PAGE_SIZE));
        let next = next.unwrap();
        let decoded = URL_SAFE_NO_PAD.decode(&next).unwrap();
        let (saved, offset): (String, usize) = serde_json::from_slice(&decoded).unwrap();
        assert_eq!(saved, snapshot);
        assert_eq!(offset, PAGE_SIZE);

        let (start, end, next) =
            search_page_decision(Some(next.as_str()), snapshot, 120).unwrap();
        assert_eq!((start, end), (PAGE_SIZE, PAGE_SIZE * 2));
        assert!(next.is_some());

        let next = next.unwrap();
        let (start, end, next) =
            search_page_decision(Some(next.as_str()), snapshot, 120).unwrap();
        assert_eq!((start, end), (PAGE_SIZE * 2, 120));
        assert!(next.is_none());
    }

    #[test]
    fn cursor_decision_rejects_legacy_invalid_cursor_cases() {
        let invalid = [
            URL_SAFE_NO_PAD.encode(serde_json::json!(["other", 50]).to_string()),
            URL_SAFE_NO_PAD.encode(serde_json::json!(["snapshot", 0]).to_string()),
            URL_SAFE_NO_PAD.encode(serde_json::json!(["snapshot", 1]).to_string()),
            URL_SAFE_NO_PAD.encode(serde_json::json!(["snapshot", 100]).to_string()),
            "not-base64!".to_owned(),
            URL_SAFE_NO_PAD.encode("not json"),
        ];
        for cursor in invalid {
            assert_eq!(
                search_page_decision(Some(&cursor), "snapshot", 100),
                Err("unsupported_cursor")
            );
        }
        assert_eq!(
            search_page_decision(Some(&"x".repeat(4097)), "snapshot", 100),
            Err("unsupported_cursor")
        );
        assert_eq!(
            search_page_decision(
                Some(&URL_SAFE_NO_PAD.encode(serde_json::json!(["snapshot", 50]).to_string())),
                "snapshot",
                50
            ),
            Err("unsupported_cursor")
        );
    }
}
