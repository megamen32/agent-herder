//! `GET /api/shared-tasks`: the shared to-do items of every mailbox topic, open and
//! closed within a week. Read from the topic files on request; nothing is cached.
use super::{Panel, now_ms};
use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use herder::application::coordination::{channel_store::ChannelStore, goals::all_tasks, timestamp};
use serde_json::Value;

const CLOSED_FOR_MS: i64 = 7 * 24 * 60 * 60 * 1000;

async fn list(State(store): State<Option<ChannelStore>>) -> Result<Json<Value>, StatusCode> {
    let store = store.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let since = timestamp(now_ms() - CLOSED_FOR_MS);
    tokio::task::spawn_blocking(move || all_tasks(&store, &since))
        .await
        .ok()
        .and_then(Result::ok)
        .map(Json)
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

fn routes_with(store: Option<ChannelStore>) -> Router<Panel> {
    Router::new()
        .route("/api/shared-tasks", get(list))
        .with_state(store)
}

pub(super) fn routes() -> Router<Panel> {
    routes_with(ChannelStore::from_env())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn open_items_and_fresh_results_of_every_topic_are_listed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("topics")).unwrap();
        let write = |topic: &str, lines: &str| {
            std::fs::write(dir.path().join(format!("topics/{topic}.jsonl")), lines).unwrap();
        };
        write("game", r#"{"type":"task","id":"g","from":"a","text":"level"}"#);
        write("roadmap", concat!(
            r#"{"type":"task","id":"old","from":"a","text":"o","state":"done","at":"2020-01-01T00:00:00.000Z"}"#, "\n",
            r#"{"type":"task","id":"new","from":"a","text":"n","state":"done","at":"2999-01-01T00:00:00.000Z"}"#, "\n",
            r#"{"type":"task","id":"pay","from":"a","text":"p","needsOwner":true}"#,
        ));
        let store = Some(ChannelStore::new(dir.path()));
        let Json(answer) = list(State(store)).await.unwrap();
        let ids: Vec<_> = answer["tasks"].as_array().unwrap().iter()
            .map(|task| (task["topic"].as_str().unwrap(), task["id"].as_str().unwrap()))
            .collect();
        assert_eq!(ids, [("game", "g"), ("roadmap", "pay"), ("roadmap", "new")]);
    }
}
