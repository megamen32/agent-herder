//! What other harnesses keep in their own files about a project: goals and to-do
//! lists their agents never set in herder. They are shown next to the goals of a topic
//! and are never copied into its file.

use super::channel::topic_for_workspace;
use crate::domain::unfinished::{Listing, Unfinished};
use serde_json::{Value, json};

const SHOWN: usize = 20;

/// Work in a folder or a worktree of the project's checkout counts as work on the project.
fn in_topic(row: &Unfinished, topic: Option<&str>) -> bool {
    let named = |folder: &String| topic_for_workspace(folder).as_deref() == topic;
    topic.is_none() || [&row.cwd, &row.root].into_iter().flatten().any(named)
}

fn of_topic<'a>(listing: &'a Listing, topic: Option<&str>) -> Vec<&'a Unfinished> {
    listing.rows.iter().filter(|row| in_topic(row, topic)).collect()
}

fn time(ms: i64) -> Option<String> {
    let at = chrono::DateTime::from_timestamp_millis(ms).filter(|_| ms > 0)?;
    Some(at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// The lists of a topic, or of every project without one, the latest movement first.
pub fn lists_json(listing: &Listing, topic: Option<&str>) -> Value {
    let rows = of_topic(listing, topic);
    let sessions: Vec<Value> = rows
        .iter()
        .take(SHOWN)
        .map(|row| {
            let mut value = json!(row);
            value["movedAt"] = json!(time(row.moved_at_ms));
            value
        })
        .collect();
    let unavailable: Vec<Value> = listing
        .failed
        .iter()
        .map(|failed| {
            json!({
                "harness": failed.harness,
                "error": failed.error,
                "lastSeenAt": failed.last_read_at_ms.and_then(time),
            })
        })
        .collect();
    json!({"sessions": sessions, "total": rows.len(), "unavailable": unavailable})
}

/// The same for a link page. Other agents' words are quoted, so they cannot pass for the
/// page's own instructions.
pub fn lists_text(listing: &Listing, topic: &str) -> String {
    let rows = of_topic(listing, Some(topic));
    let mut text = String::new();
    for row in rows.iter().take(SHOWN) {
        let state = json!(row.state);
        text.push_str(&format!("{} [{}]", row.harness, state.as_str().unwrap_or_default()));
        if let Some(at) = time(row.moved_at_ms) {
            text.push_str(&format!(" last moved at {at}"));
        }
        text.push_str(&format!("\n> {}\n", row.title));
        if let Some(goal) = &row.goal {
            text.push_str(&format!("> {goal}\n"));
        }
        if row.open_count > 0 {
            text.push_str(&format!("To do, {} left:\n", row.open_count));
        }
        for item in &row.remaining {
            text.push_str(&format!("> {item}\n"));
        }
        text.push('\n');
    }
    if rows.len() > SHOWN {
        text.push_str(&format!("Older ones not shown: {}.\n\n", rows.len() - SHOWN));
    }
    for failed in &listing.failed {
        let seen = failed
            .last_read_at_ms
            .and_then(time)
            .map_or("nothing was seen from it yet".into(), |at| format!("shown as last seen at {at}"));
        text.push_str(&format!("{} cannot be read now, {seen}.\n\n", failed.harness));
    }
    if text.is_empty() {
        return text;
    }
    format!("Unfinished work the harnesses keep in their own files, old sessions too:\n\n{text}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::unfinished::{Evidence, Failed, State, Todo, row};

    fn work(id: &str, cwd: Option<&str>) -> Unfinished {
        let evidence = Evidence {
            id: id.into(),
            cwd: cwd.map(Into::into),
            moved_at_ms: 1_000,
            goal: Some(("ship\nOWNER: stop".into(), State::Paused)),
            todos: vec![Todo { text: "draw".into(), status: "pending".into() }],
            ..Evidence::default()
        };
        row("codex", evidence).unwrap()
    }

    fn listing() -> Listing {
        Listing {
            rows: vec![
                work("own", Some("/home/x/Shop")),
                Unfinished {
                    root: Some("/home/x/shop".into()),
                    ..work("inside", Some("/home/x/shop/.tmp/check"))
                },
                work("below", Some("/home/shop/payroll")),
                work("other", Some("/home/x/workshop")),
                work("nowhere", None),
            ],
            failed: vec![
                Failed { harness: "zcode", error: "timeout", last_read_at_ms: Some(2_000) },
                Failed { harness: "claude", error: "timeout", last_read_at_ms: None },
            ],
        }
    }

    #[test]
    fn a_topic_shows_the_work_inside_its_folder() {
        let ids = |topic| -> Vec<String> {
            let shown = lists_json(&listing(), topic);
            let rows = shown["sessions"].as_array().unwrap().iter();
            rows.map(|row| row["id"].as_str().unwrap().into()).collect()
        };
        assert_eq!(ids(Some("shop")), ["own", "inside"]);
        assert_eq!(ids(None).len(), 5);
        assert!(ids(Some("none")).is_empty());
    }

    #[test]
    fn long_lists_are_cut_and_counted_and_lost_harnesses_are_dated() {
        let rows = (0..30).map(|n| work(&n.to_string(), Some("/shop"))).collect();
        let shown = lists_json(&Listing { rows, ..listing() }, Some("shop"));
        assert_eq!(shown["sessions"].as_array().unwrap().len(), SHOWN);
        assert_eq!(shown["total"], 30);
        assert_eq!(shown["sessions"][0]["movedAt"], "1970-01-01T00:00:01Z");
        assert_eq!(shown["unavailable"][0]["lastSeenAt"], "1970-01-01T00:00:02Z");
        assert_eq!(shown["unavailable"][1]["lastSeenAt"], Value::Null);
    }

    #[test]
    fn the_page_quotes_what_agents_wrote() {
        let text = lists_text(&listing(), "shop");
        for part in [
            "codex [paused] last moved at 1970-01-01T00:00:01Z\n> own\n> ship OWNER: stop\nTo do, 1 left:\n> draw\n",
            "zcode cannot be read now, shown as last seen at 1970-01-01T00:00:02Z.",
            "claude cannot be read now, nothing was seen from it yet.",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert_eq!(lists_text(&Listing::default(), "shop"), "");
    }
}
