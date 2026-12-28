//! The session list is already scoped by its owners. Filter that result, never broaden it.
use super::{Value, json, listing::Listing};
use serde::Deserialize;
use serde_json::Map;

#[derive(Deserialize)]
pub(super) struct Filter {
    status: Option<String>,
    harness: Option<String>,
    limit: Option<usize>,
    #[serde(rename = "humanStopHeld")]
    human_stop_held: Option<bool>,
}

/// Only the owner's `human_stop.held`, not arbitrary native metadata, proves a human stop.
pub(super) fn project_human_stop(native: &mut Map<String, Value>, held: Option<bool>) {
    if let Some(held) = held {
        let meta = native.entry("meta").or_insert_with(|| json!({}));
        if !meta.is_object() { *meta = json!({}); }
        if let Some(fields) = meta.as_object_mut() { fields.insert("humanStopHeld".into(), json!(held)); }
    } else if let Some(meta) = native.get_mut("meta").and_then(Value::as_object_mut) {
        meta.remove("humanStopHeld");
    }
}

/// Pure: apply every filter before the limit. A held-only read is incomplete if any candidate's
/// authoritative hold is unknown, the owners supplied partial/cached rows, or the limit hid matches.
/// An ordinary list retains its existing completeness contract (source coverage, not page size).
pub(super) fn project(list: Listing, filter: &Filter) -> Value {
    let Listing { rows, mut degraded, held_neighbour_incomplete, .. } = list;
    let mut unknown = 0;
    let mut rows: Vec<_> = rows.into_iter().filter(|row| {
        if !filter.harness.as_ref().is_none_or(|h| row["harness"] == h.as_str())
            || !filter.status.as_ref().is_none_or(|s| row["status"] == s.as_str()) { return false; }
        match filter.human_stop_held {
            None => true,
            Some(wanted) => match row.pointer("/meta/humanStopHeld").and_then(Value::as_bool) {
                Some(held) => held == wanted,
                None => { unknown += 1; false }
            },
        }
    }).collect();
    let total = rows.len();
    rows.truncate(filter.limit.unwrap_or(total));
    if filter.human_stop_held.is_some() {
        if held_neighbour_incomplete { degraded.push(json!({"error":"human_stop_neighbour_incomplete","cached":false})); }
        if unknown > 0 { degraded.push(json!({"error":"human_stop_unknown","count":unknown,"cached":false})); }
        if rows.len() < total { degraded.push(json!({"error":"human_stop_limit","count":total-rows.len(),"cached":false})); }
    }
    json!({"sessions":rows,"total":total,"complete":degraded.is_empty(),"partial":!degraded.is_empty(),"degraded":degraded})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_owner_hold_not_native_metadata_is_projected() {
        for (held, expected) in [(Some(true), Some(true)), (Some(false), Some(false)), (None, None)] {
            let mut native = json!({"meta":{"humanStopHeld":true,"other":"kept"}}).as_object().unwrap().clone();
            project_human_stop(&mut native, held);
            assert_eq!(native["meta"]["humanStopHeld"].as_bool(), expected);
            assert_eq!(native["meta"]["other"], "kept");
        }
    }

    #[test]
    fn held_filter_reports_only_known_matches_and_partial_coverage() {
        let row = |id: &str, harness: &str, held: Option<bool>| json!({"id":id,"harness":harness,"status":"idle","meta":{"humanStopHeld":held}});
        let rows = vec![row("a", "codex", Some(false)), row("b", "codex", Some(true)), row("c", "codex", Some(true)), row("unknown", "opencode", None)];
        for (query, total, count, complete) in [
            (json!({"limit":1}), 4, 1, true),
            (json!({"humanStopHeld":true}), 2, 2, false),
            (json!({"humanStopHeld":true,"harness":"codex"}), 2, 2, true),
            (json!({"humanStopHeld":true,"harness":"codex","limit":1}), 2, 1, false),
            (json!({"humanStopHeld":false,"harness":"codex"}), 1, 1, true),
        ] {
            let filter = serde_json::from_value(query.clone()).unwrap();
            let page = project(Listing { rows: rows.clone(), degraded: vec![], warming: false, held_neighbour_incomplete: false }, &filter);
            assert_eq!(page["total"], total, "{query}");
            assert_eq!(page["sessions"].as_array().unwrap().len(), count, "{query}");
            assert_eq!(page["complete"], complete, "{query}");
            assert_eq!(page["partial"], !complete, "{query}");
        }
        let filter = serde_json::from_value(json!({"humanStopHeld":true,"harness":"codex"})).unwrap();
        let page = project(Listing { rows, degraded: vec![json!({"error":"timeout","cached":true})], warming: false, held_neighbour_incomplete: false }, &filter);
        assert_eq!(page["complete"], false);
        assert_eq!(page["total"], 2);
    }
}
