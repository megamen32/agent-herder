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
        .call("search_transcripts", json!(input))
        .await
        .map(|mut result| { attach_links(&mut result); Json(result) })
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
            match panel.call("search_transcripts", json!(input)).await {
                Ok(mut result) => {
                    attach_links(&mut result);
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

fn attach_links(result: &mut Value) {
    use herder::session_link::{SessionRoute, session_link};
    for row in result["results"].as_array_mut().into_iter().flatten().filter(|row| row.is_object()) {
        let link = row["harness"].as_str().zip(row["session_id"].as_str()).and_then(|(harness, id)| {
            session_link("", harness, id, SessionRoute::Native { id, host: row["hostId"].as_str() })
        });
        row["link"] = json!(link);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn search_projects_the_hit_as_a_session_link() {
        let mut result = json!({"results":[{"session_id":"ses_1","harness":"opencode","text":"hit"}]});
        attach_links(&mut result);
        assert_eq!(result["results"][0]["link"], json!({"label":"opencode/ses_1","url":"/#/session/opencode%3Ases_1"}));
    }
}
