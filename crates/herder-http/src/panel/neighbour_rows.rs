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

/// The duplicate is suppressed for navigation, but that is not evidence that no session is held.
/// A partial neighbour is equally not a complete picture, even when its transport returned success.
#[cfg(test)]
#[tokio::test]
async fn ambiguous_and_partial_neighbours_do_not_prove_an_empty_held_list() {
    use crate::panel::{listing::Listing, session_filter::{Filter, project}};
    use axum::{Json, Router, extract::Query, routing::get};
    let session = |instance: &str, held: bool| json!({"id":"same","address":{"native_session_id":"same","instance":{"node":"fixture-peer","instance_id":instance}},"human_stop":{"held":held}});
    let duplicate = Neighbour {
        host: Some("fixture-peer".into()),
        instances: vec![json!({"instance_ref":"one","harness":"codex"}), json!({"instance_ref":"two","harness":"codex"})],
        sessions: vec![session("one", true), session("two", false)],
        ..Default::default()
    };
    let partial = Neighbour { host: Some("fixture-partial".into()), partial: true, silent: vec!["fixture-owner".into()], ..Default::default() };
    for (name, fixture) in [("duplicate", duplicate), ("partial", partial)] {
        // Pure production neighbour projection and list filter, served through a private loopback
        // edge. Do not inject a global meshd source; other owner-route tests run concurrently.
        let app = Router::new().route("/api/sessions", get(move |Query(filter): Query<Filter>| {
            let fixture = fixture.clone();
            async move {
                let (rows, degraded) = rows(&[fixture]);
                Json(project(Listing { rows, degraded, warming: false }, &filter))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let normal = client.get(format!("{base}/api/sessions")).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        let held = client.get(format!("{base}/api/sessions?humanStopHeld=true")).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        server.abort();
        assert_eq!(normal["sessions"], json!([]), "no clickable ambiguous address: {name}");
        assert_eq!(normal["complete"], true, "ordinary response contract: {name}");
        assert_eq!(held["sessions"], json!([]), "no ambiguous row exposed: {name}");
        assert_eq!(held["complete"], false, "suppressed or missing neighbour rows cannot prove no holds: {name}");
        assert_eq!(held["partial"], true, "{name}");
        assert_eq!(held["degraded"], json!([{"error":"human_stop_neighbour_incomplete","cached":false}]), "static marker has no private identity: {name}");
    }
}
