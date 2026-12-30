//! Owner-only suggestions. Only the turn digest and the verdict survive a restart.
use crate::{
    mailbox::Owners,
    mailbox_first::{self, Edges},
};
use axum::{extract::Query, routing::get, Json, Router};
use futures_util::future::BoxFuture;
use herder::application::{
    coordination::{
        channel_store::ChannelStore,
        first_answer::{self, FirstAnswer},
        mailbox_cold::is_quiet,
    },
    next_steps::{build_prompt, parse, Suggestion},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::time::{timeout_at, Instant};

type Read = dyn Fn(&'static str, String, Value) -> BoxFuture<'static, Option<Value>> + Send + Sync;

#[derive(Clone)]
pub struct Judge {
    root: PathBuf,
    load: Arc<dyn Fn() -> Option<FirstAnswer> + Send + Sync>,
    read: Arc<Read>,
    edges: Edges,
}

#[derive(serde::Deserialize)]
struct Target {
    session_ref: String,
}

impl Judge {
    pub fn configured(owners: Arc<Owners>) -> Option<Self> {
        let root = ChannelStore::from_env()?.root().join("next-steps");
        let edges = mailbox_first::edges(owners.clone());
        Some(Self::new(
            root,
            first_answer::load,
            move |tool, session, args| Box::pin(owners.clone().judge_read(tool, session, args)),
            edges,
        ))
    }

    pub fn new(
        root: PathBuf,
        load: impl Fn() -> Option<FirstAnswer> + Send + Sync + 'static,
        read: impl Fn(&'static str, String, Value) -> BoxFuture<'static, Option<Value>>
            + Send
            + Sync
            + 'static,
        edges: Edges,
    ) -> Self {
        Self {
            root,
            load: Arc::new(load),
            read: Arc::new(read),
            edges,
        }
    }

    pub fn routes(self) -> Router {
        Router::new().route(
            "/api/next-steps",
            get(move |Query(target): Query<Target>| async move {
                (
                    [("cache-control", "no-store")],
                    Json(self.suggest(&target.session_ref).await),
                )
            }),
        )
    }

    pub async fn suggest(&self, session: &str) -> Option<Suggestion> {
        let start = Instant::now();
        let end = start + Duration::from_secs(90);
        let mut by = "-".to_string();
        let result = timeout_at(end, self.run(session, end, &mut by))
            .await
            .unwrap_or(Err("timeout"));
        let reason = match &result {
            Ok(s) => s.verdict_name(),
            Err(reason) => reason,
        };
        let id = if valid_ref(session) {
            session
        } else {
            "invalid"
        };
        herder::qlog!(
            "next steps session={} by={} ms={}: {}",
            id,
            by,
            start.elapsed().as_millis(),
            reason
        );
        result.ok()
    }

    async fn run(
        &self,
        session: &str,
        end: Instant,
        by: &mut String,
    ) -> Result<Suggestion, &'static str> {
        if !valid_ref(session) {
            return Err("invalid reference");
        }
        let read = |tool, args| (self.read)(tool, session.to_owned(), args);
        let status = read("session_status", json!({}))
            .await
            .ok_or("unavailable or internal")?;
        if !is_quiet(&status)
            || status["request_key"]
                .as_str()
                .is_some_and(|key| key.starts_with("first-"))
        {
            return Err("busy or internal");
        }
        let mut rows = Vec::new();
        let mut args = json!({});
        loop {
            let mut reply = read("session_messages", args).await.ok_or("no history")?;
            let page = if reply["page"].is_object() {
                &mut reply["page"]
            } else {
                &mut reply
            };
            rows.append(page["messages"].as_array_mut().ok_or("invalid history")?);
            if page["next_cursor"].is_null() {
                break;
            }
            args = json!({"cursor":page["next_cursor"]});
            if rows.len() > 100_000 {
                return Err("history too large");
            }
        }
        let last = newest_assistant(&rows).ok_or("no answer")?;
        let answer = last["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("empty answer")?;
        let asked = rows
            .iter()
            .filter(|r| r["role"] == "user")
            .filter_map(|r| r["text"].as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        let key = Sha256::digest(
            json!([session, last["message_id"], last["id"], rows.len(), answer]).to_string(),
        );
        let digest: String = key.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = self.root.join(format!("{digest}.json"));
        std::fs::create_dir_all(&self.root).map_err(|_| "state directory")?;
        if path.exists() {
            return remembered(&path);
        }
        let first = (self.load)().ok_or("no models")?;
        let prompt = build_prompt(&asked, answer).ok_or("no request")?;
        // Reserve before sending. An interrupted or failed request must not ask twice.
        match std::fs::File::create_new(&path) {
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return remembered(&path),
            Err(_) => return Err("state reservation"),
        }
        let (model, said) =
            mailbox_first::ask_valid(&first.models.iter().collect::<Vec<_>>(), Duration::from_secs(first.timeout_seconds), &prompt, &self.edges, Some(end), |s| {
                parse(s).is_some()
            })
            .await;
        *by = model.to_owned();
        let suggestion = said.ok().and_then(|s| parse(&s));
        let temp = path.with_extension("tmp");
        let bytes = serde_json::to_vec(&suggestion).map_err(|_| "encode")?;
        std::fs::write(&temp, bytes)
            .and_then(|_| std::fs::rename(temp, path))
            .map_err(|_| "save")?;
        suggestion.ok_or("no valid reply")
    }
}

fn remembered(path: &std::path::Path) -> Result<Suggestion, &'static str> {
    std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or("no stored suggestion")
}

fn valid_ref(session: &str) -> bool {
    session.starts_with("session:")
        && session.len() <= 512
        && !session.chars().any(char::is_whitespace)
}

fn newest_assistant(rows: &[Value]) -> Option<&Value> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| row["role"] == "assistant")
        .max_by(|(left_index, left), (right_index, right)| {
            match (left["created"].as_f64(), right["created"].as_f64()) {
                (Some(left), Some(right)) => left
                    .partial_cmp(&right)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| left_index.cmp(right_index)),
                _ => left_index.cmp(right_index),
            }
        })
        .map(|(_, row)| row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newest_assistant_is_selected_across_newest_first_pages() {
        let rows = vec![
            json!({"role":"assistant", "text":"new", "created":2000.0}),
            json!({"role":"user", "text":"new request", "created":1900.0}),
            json!({"role":"assistant", "text":"old", "created":1000.0}),
        ];

        assert_eq!(newest_assistant(&rows).unwrap()["text"], "new");
    }
}
