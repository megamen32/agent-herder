//! Pages of one session's history for the session transport. A page holds messages newest first, and
//! its `next_cursor` leads to older ones. Pure: the page reads are in `session_edge.rs`.
use super::session_source;
use crate::adapters::chatgpt::passive::ConversationSnapshot;
use serde_json::{Value, json};
use std::collections::HashSet;

/// Pages one session read may take in one tick.
pub const PAGE_LIMIT: usize = 10;

/// Pure: the message ids one tick needs in its window: the chat's cursor and the cursor of its run; the
/// run's cursor is the older one, so the window must reach both. A chat without an established cursor
/// (none, or the fresh marker "") needs the history back to the baseline instead, so none is needed.
pub fn needed_cursors(record_cursor: Option<&str>, run_cursor: Option<&str>) -> Vec<String> {
    let mut needed: Vec<String> = Vec::new();
    if record_cursor.is_none_or(str::is_empty) {
        return needed;
    }
    for id in [record_cursor, run_cursor].into_iter().flatten().filter(|id| !id.is_empty()) {
        if !needed.iter().any(|known| known == id) {
            needed.push(id.to_owned());
        }
    }
    needed
}

/// Pure: the cursor of the next page to read, or None when the read is complete. Reading goes on while
/// the history has an older page, `PAGE_LIMIT` is not reached, not every needed id is among the
/// collected messages, and the oldest collected message is not older than the baseline. With no needed
/// id the baseline alone ends the read.
pub fn next_read(
    next_cursor: Option<&str>,
    pages_read: usize,
    needed: &[String],
    collected: &[Value],
    baseline_ms: u64,
) -> Option<String> {
    let cursor = next_cursor.filter(|cursor| !cursor.is_empty())?;
    let reached = !needed.is_empty()
        && needed.iter().all(|id| collected.iter().any(|message| message["id"].as_str() == Some(id.as_str())));
    let oldest = collected.iter().filter_map(|message| session_source::message_time_ms(&message["created"])).reduce(f64::min);
    let before_baseline = oldest.is_some_and(|ms| ms < baseline_ms as f64);
    (pages_read < PAGE_LIMIT && !reached && !before_baseline).then(|| cursor.to_owned())
}

/// Pure: the pages of one read as one page, newest first, each message once. The cursors and the
/// completeness are those of the last page read.
pub fn merge_pages(pages: &[Value]) -> Value {
    let mut seen = HashSet::new();
    let messages: Vec<Value> = pages
        .iter()
        .flat_map(|page| page["messages"].as_array().cloned().unwrap_or_default())
        .filter(|message| match message["id"].as_str() {
            Some(id) => seen.insert(id.to_owned()),
            None => true,
        })
        .collect();
    let last = pages.last().cloned().unwrap_or(Value::Null);
    json!({
        "messages": messages,
        "next_cursor": last["next_cursor"],
        "backwards_cursor": last["backwards_cursor"],
        "complete": last["complete"],
    })
}

/// Pure: the oldest message of a snapshot whose window holds every needed id. The window is contiguous
/// from it to the newest message, so the chat can settle on it. None when an id is missing or none is needed.
pub fn contiguous_tail(needed: &[String], snapshot: &ConversationSnapshot) -> Option<String> {
    if needed.is_empty() || !needed.iter().all(|id| snapshot.messages.iter().any(|message| &message.id == id)) {
        return None;
    }
    snapshot.messages.first().map(|message| message.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::session_source::translate;

    fn message(id: &str, created: f64) -> Value {
        json!({"id": id, "role": "user", "text": id, "created": created})
    }

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn session_pages_needed_cursors_table() {
        let cases = [
            (Some("m4"), Some("m2"), vec!["m4", "m2"]),
            (Some("m4"), Some("m4"), vec!["m4"]),
            (Some("m4"), None, vec!["m4"]),
            (Some(""), Some("m2"), vec![]),
            (None, Some("m2"), vec![]),
            (None, None, vec![]),
        ];
        for (record, run, expected) in cases {
            assert_eq!(needed_cursors(record, run), ids(&expected), "{record:?} {run:?}");
        }
    }

    #[test]
    fn session_pages_next_read_table() {
        let newer = [message("m5", 5_000.0), message("m4", 4_000.0)];
        let older = [message("m5", 5_000.0), message("m4", 4_000.0), message("m3", 3_000.0)];
        let cases: Vec<(Option<&str>, usize, Vec<String>, &[Value], u64, Option<&str>)> = vec![
            // no older page: the read is complete
            (None, 1, vec![], &newer, 0, None),
            (Some(""), 1, vec![], &newer, 0, None),
            // the page limit ends the read
            (Some("page:3"), PAGE_LIMIT, ids(&["m2"]), &newer, 0, None),
            // every needed id is among the collected messages: the window meets the record
            (Some("page:3"), 2, ids(&["m4"]), &newer, 0, None),
            // the chat's cursor is newer than the run's: the run's cursor is still to be reached
            (Some("page:3"), 1, ids(&["m4", "m3"]), &newer, 0, Some("page:3")),
            (Some("page:3"), 1, ids(&["m4", "m3"]), &older, 0, None),
            // the needed id is not reached yet: the older page is read
            (Some("page:3"), 1, ids(&["m2"]), &newer, 0, Some("page:3")),
            // no needed id: read while the oldest message is not older than the baseline
            (Some("page:3"), 1, vec![], &newer, 4_000, Some("page:3")),
            (Some("page:3"), 1, vec![], &newer, 4_001, None),
            // nothing collected yet: the older page is read
            (Some("page:0"), 1, vec![], &[], 9_000, Some("page:0")),
        ];
        for (next, pages, needed, collected, baseline, expected) in cases {
            assert_eq!(next_read(next, pages, &needed, collected, baseline).as_deref(), expected, "next={next:?} pages={pages} needed={needed:?}");
        }
    }

    #[test]
    fn session_pages_merge_table() {
        let first = json!({"messages": [message("m5", 5_000.0), message("m4", 4_000.0)], "next_cursor": "page:2", "backwards_cursor": null, "complete": false});
        let second = json!({"messages": [message("m4", 4_000.0), message("m3", 3_000.0)], "next_cursor": null, "backwards_cursor": null, "complete": true});
        let merged = merge_pages(&[first.clone(), second]);
        let ids: Vec<&str> = merged["messages"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["m5", "m4", "m3"]);
        assert!(merged["next_cursor"].is_null());
        assert_eq!(merged["complete"], true);
        assert_eq!(merge_pages(&[first.clone()])["next_cursor"], "page:2");
        assert!(merge_pages(&[])["messages"].as_array().unwrap().is_empty());
    }

    #[test]
    fn session_pages_contiguous_tail_table() {
        let page = json!({"messages": [message("m5", 5_000.0), message("m4", 4_000.0), message("m3", 3_000.0)],
            "next_cursor": "page:3", "backwards_cursor": null, "complete": false});
        let snapshot = translate("session:s", &page, &json!({"status": "idle"})).snapshot;
        let cases = [
            (vec!["m4"], Some("m3")),
            (vec!["m4", "m3"], Some("m3")),
            (vec!["m4", "gone"], None),
            (vec![], None),
        ];
        for (needed, expected) in cases {
            assert_eq!(contiguous_tail(&ids(&needed), &snapshot).as_deref(), expected, "{needed:?}");
        }
    }
}
