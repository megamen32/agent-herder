//! Pages of one session's history for the session transport. An owner answers its pages in one of two
//! orders: oldest first (OpenCode: `next_cursor` leads to newer messages) or newest first (it leads to
//! older ones). The order is read from the message times. Pure: the page reads are in `session_edge.rs`.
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

/// Pure: what one read looks for: the needed ids and the commands of starts still waiting for their first
/// answer, which is looked up after the command. A command out of reach does not make the window incomplete.
pub fn wanted_ids(needed: &[String], queue: &[super::Start]) -> Vec<String> {
    let waiting = queue.iter().filter(|start| start.is_awaiting()).map(|start| start.command_id.clone());
    match needed {
        [] => Vec::new(),
        needed => needed.iter().cloned().chain(waiting).collect(),
    }
}

/// Pure: whether the messages come oldest first, by the first and the last message time.
pub fn oldest_first(messages: &[Value]) -> bool {
    let times: Vec<f64> = messages.iter().filter_map(|message| session_source::message_time_ms(&message["created"])).collect();
    matches!((times.first(), times.last()), (Some(first), Some(last)) if first < last)
}

/// Pure: the cursor of the next page to read, or None when the read is complete. Oldest-first pages are
/// read to the end, because the newest messages are on the last one. Newest-first reading goes on while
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
    if oldest_first(collected) {
        return (pages_read < PAGE_LIMIT).then(|| cursor.to_owned());
    }
    let reached = !needed.is_empty()
        && needed.iter().all(|id| collected.iter().any(|message| message["id"].as_str() == Some(id.as_str())));
    let oldest = collected.iter().filter_map(|message| session_source::message_time_ms(&message["created"])).reduce(f64::min);
    let before_baseline = oldest.is_some_and(|ms| ms < baseline_ms as f64);
    // The oldest visible user row can still belong to a turn that began on the next page.
    let missing_request = collected.iter().rev().find(|row| row["role"] == "user")
        .and_then(|row| row["text"].as_str()).is_some_and(|text| {
            use crate::application::text_commands::output;
            output::is_output(text) || output::is_reminder(text)
        });
    if missing_request && pages_read < PAGE_LIMIT { return Some(cursor.to_owned()); }
    (pages_read < PAGE_LIMIT && !reached && !before_baseline).then(|| cursor.to_owned())
}

/// Pure: the pages of one read as one page, in the order of the owner, each message once. The cursors and the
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
        "limitations": last["limitations"],
        "gap": pages.iter().any(|page| page["gap"] == true || page["truncated"] == true),
        "ended_message_ids": pages.iter().filter_map(|page| page["ended_message_ids"].as_array())
            .flatten().collect::<Vec<_>>(),
    })
}

/// Pure: the oldest message of a snapshot whose window holds every needed id. The window is contiguous
/// from it to the newest message, so the chat can settle on it. None when an id is missing, when none is
/// needed, or when an oldest-first read stopped before its last page: the newest messages are not in it.
pub fn contiguous_tail(needed: &[String], page: &Value, snapshot: &ConversationSnapshot) -> Option<String> {
    let cut_before_newest = !page["next_cursor"].is_null() && page["messages"].as_array().is_some_and(|rows| oldest_first(rows));
    if cut_before_newest
        || needed.is_empty()
        || !needed.iter().all(|id| snapshot.messages.iter().any(|message| &message.id == id))
    {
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
    fn read_past_a_cursor_inside_a_written_turn() {
        let rows = [message("[Output of your block]", 5000.0), message("[Output of your block] older", 4000.0)];
        let needed = ids(&["[Output of your block]"]);
        assert_eq!(next_read(Some("older"), 1, &needed, &rows, 6000), Some("older".into()));
        assert_eq!(next_read(Some("older"), PAGE_LIMIT, &needed, &rows, 6000), None);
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
    fn session_pages_oldest_first_history_is_read_to_its_newest_page() {
        let rows = [message("m1", 1_000.0), message("m2", 2_000.0)];
        let needed = ids(&["m2"]);
        // the needed id is reached, but the newest messages are still ahead
        assert_eq!(next_read(Some("page:2"), 1, &needed, &rows, 9_000).as_deref(), Some("page:2"));
        assert_eq!(next_read(None, 2, &needed, &rows, 9_000), None);
        assert_eq!(next_read(Some("page:2"), PAGE_LIMIT, &needed, &rows, 0), None);
        for (next, expected) in [(json!("page:2"), None), (Value::Null, Some("m1"))] {
            let page = json!({"messages": rows, "next_cursor": next, "backwards_cursor": null, "complete": next.is_null()});
            let snapshot = translate("session:s", &page, &json!({"status": "idle"})).snapshot;
            assert_eq!(contiguous_tail(&needed, &page, &snapshot).as_deref(), expected, "{next}");
        }
        assert!(!oldest_first(&[]) && !oldest_first(&rows[..1]));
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
            assert_eq!(contiguous_tail(&ids(&needed), &page, &snapshot).as_deref(), expected, "{needed:?}");
        }
    }
}
