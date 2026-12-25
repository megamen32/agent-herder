//! Chats of neighbouring machines as rows of the shared list.
use super::{Panel, Value, json};
use herder::application::fleet::meshd::neighbours::{Neighbour, shared};
use std::collections::BTreeMap;

fn row(neighbour: &Neighbour, session: &Value) -> Option<Value> {
    let host = neighbour.host.as_deref()?;
    let mut row = Panel::source_row(session, neighbour.harness(session)?, host).ok()?;
    row["remote"] = json!(true);
    row["hostLabel"] = json!(host);
    Some(row)
}

/// Rows and, for each silent machine, one note that its rows are old. An address
/// shared by two instances of one machine cannot be opened, so it is not offered.
fn rows(neighbours: &[Neighbour]) -> (Vec<Value>, Vec<Value>) {
    let mut unique = BTreeMap::<String, Option<Value>>::new();
    let mut notes = Vec::new();
    for neighbour in neighbours {
        for row in neighbour.sessions.iter().filter_map(|session| row(neighbour, session)) {
            let address = json!([row["hostId"], row["harness"], row["id"]]).to_string();
            unique.entry(address).and_modify(|seen| *seen = None).or_insert(Some(row));
        }
        if let Some(error) = neighbour.error {
            notes.push(json!({"instance":neighbour.host,"error":error,"cached":!neighbour.sessions.is_empty()}));
        }
    }
    (unique.into_values().flatten().collect(), notes)
}

pub(super) async fn read() -> (Vec<Value>, Vec<Value>) {
    match shared() {
        Some(all) => rows(&all.snapshot().await),
        None => Default::default(),
    }
}

#[cfg(test)]
#[test]
fn rows_name_their_machine_and_survive_its_silence() {
    let session = |instance: &str, id: &str| {
        json!({"id":id,"address":{"native_session_id":id,"instance":{"node":"b","instance_id":instance}}})
    };
    let neighbour = Neighbour {
        host: Some("b".into()),
        instances: vec![
            json!({"instance_ref":"one","harness":"codex"}),
            json!({"instance_ref":"two","harness":"codex"}),
        ],
        sessions: vec![session("one", "x"), session("one", "same"), session("two", "same"), session("gone", "y")],
        error: Some("meshd_send_failed"),
        ..Default::default()
    };
    let (rows, notes) = rows(&[neighbour]);
    assert_eq!(rows.len(), 1);
    assert_eq!((&rows[0]["id"], &rows[0]["hostId"], &rows[0]["remote"]), (&json!("x"), &json!("b"), &json!(true)));
    assert_eq!(notes, [json!({"instance":"b","error":"meshd_send_failed","cached":true})]);
}
