use super::{Error, Panel};
use axum::{
    Json,
    extract::State,
    response::sse::{Event, Sse},
};
use futures_util::{Stream, stream};
use herder::mcp::catalog::{IndexedSearch, SearchMode};
use serde_json::{Value, json};
use std::{convert::Infallible, time::Instant};
use tokio::sync::mpsc;

pub(super) async fn search(
    State(panel): State<Panel>,
    Json(input): Json<IndexedSearch>,
) -> Result<Json<Value>, Error> {
    panel
        .call("agent_herder_search", json!(input))
        .await
        .map(Json)
}

pub(super) async fn subscribe(
    State(panel): State<Panel>,
    Json(mut input): Json<IndexedSearch>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        let start = Instant::now();
        let mut times = json!({"type":"complete"});
        let stages: &[_] = match input.mode {
            SearchMode::Exact => &[(SearchMode::Exact, "exact")],
            SearchMode::Semantic => &[(SearchMode::Semantic, "semantic")],
            SearchMode::Hybrid => &[
                (SearchMode::Exact, "exact"),
                (SearchMode::Semantic, "semantic"),
            ],
        };
        for &(mode, stage) in stages {
            if tx
                .send(json!({"type":"phase","stage":stage}))
                .await
                .is_err()
            {
                return;
            }
            let t = Instant::now();
            input.mode = mode;
            match panel.call("agent_herder_search", json!(input)).await {
                Ok(result) => {
                    let elapsed = t.elapsed().as_millis();
                    times[format!("{stage}Ms")] = json!(elapsed);
                    let unavailable = result["semantic"] == "unavailable";
                    let source = if unavailable { "exact" } else { stage };
                    if tx.send(json!({"type":"results","source":source,"results":result["results"],"elapsedMs":elapsed})).await.is_err(){return}
                    if unavailable
                        && tx
                            .send(json!({"type":"error","message":"semantic: unavailable"}))
                            .await
                            .is_err()
                    {
                        return;
                    }
                }
                Err((_, Json(error))) => {
                    let _ = tx
                        .send(json!({"type":"error","message":error["error"]}))
                        .await;
                    break;
                }
            }
        }
        times["totalMs"] = json!(start.elapsed().as_millis());
        let _ = tx.send(times).await;
    });
    Sse::new(stream::unfold(rx, |mut rx| async move {
        let value = rx.recv().await?;
        Some((Ok(Event::default().data(value.to_string())), rx))
    }))
}
