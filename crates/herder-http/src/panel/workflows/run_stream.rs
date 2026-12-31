//! Each connection follows just one run through the same owner-guarded router
//! and graph authorization as the one-shot read. No timers read the store.
use super::{Error, Panel, run_graph};
use axum::{
    extract::{Path, State},
    response::{IntoResponse, sse::{Event, KeepAlive, Sse}},
};
use futures_util::stream;
use herder::application::automation_jobs::subscribe_workflow_changes;
use std::convert::Infallible;
use tokio::sync::broadcast::error::RecvError;

pub(super) async fn subscribe(
    State(panel): State<Panel>,
    Path(run_id): Path<String>,
) -> Result<impl IntoResponse, Error> {
    // Listen first so a publication during the initial read cannot be lost.
    let updates = subscribe_workflow_changes();
    let first = run_graph(State(panel.clone()), Path(run_id.clone())).await?.0;
    let events = stream::unfold(
        (panel, run_id, updates, Some(first)),
        |(panel, run_id, mut updates, first)| async move {
            let graph = if let Some(first) = first {
                first
            } else {
                loop {
                    match updates.recv().await {
                        Ok(id) if id == run_id => break,
                        Err(RecvError::Lagged(_)) => break, // Recover with a fresh snapshot.
                        Ok(_) => continue,
                        Err(RecvError::Closed) => return None,
                    }
                }
                // On an error, end the stream; the next connection starts with
                // a fresh, authorized read (including the panel's SSO check).
                run_graph(State(panel.clone()), Path(run_id.clone())).await.ok()?.0
            };
            let event = Ok::<_, Infallible>(Event::default().data(graph.to_string()));
            Some((event, (panel, run_id, updates, None)))
        },
    );
    Ok((
        [("x-accel-buffering", "no"), ("cache-control", "no-store")],
        Sse::new(events).keep_alive(KeepAlive::default()),
    ))
}
