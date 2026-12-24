//! The turn of a chat as the page's own stream carried it (see `chatgpt::answer_events`), presented as the rows of a read.
//! A read that our own pause refused (`RateLimited`) or that could not be made has an answer when the browser's ring of
//! script events already holds the whole answer of the chat's latest turn: it is returned without touching the page.
use super::{Config, port::chatgpt_values, protocol::RpcError};
use crate::adapters::chatgpt::answer_events;
use serde_json::Value;

/// Pure: the read's own result, or, when it failed for a reason that is ours (a pause, an unreadable page), the rows the
/// stream gave. Never replaces a read that worked, and never an error that says the chat is not ours.
pub(super) fn or_stream(result: Result<Value, RpcError>, stream: Option<Value>) -> Result<Value, RpcError> {
    match (result, stream) {
        (Err(RpcError::RateLimited(_) | RpcError::Paused(..) | RpcError::Unavailable), Some(rows)) => Ok(rows),
        (result, _) => result,
    }
}

/// `None` when the ring says nothing whole about the latest turn of the chat.
pub(super) async fn of(config: &Config, chat: &str, session: &str, limit: usize) -> Option<Value> {
    let items = super::page::ring_events(config.bezbrowser.clone()?, config.browser_id.as_deref()?, chat).await?;
    let confirmed = answer_events::confirmed(&items, chat)?;
    let mut rows = Vec::new();
    answer_events::overlay(&mut rows, &confirmed);
    Some(Value::Array(chatgpt_values(rows, session, limit)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn table_only_our_own_failures_of_a_read_give_way_to_the_stream() {
        let stream = || Some(json!([{"id": "a"}]));
        let read = || Ok(json!([{"id": "from the page"}]));
        assert_eq!(or_stream(read(), stream()).unwrap()[0]["id"], "from the page", "a read that worked stays");
        assert_eq!(or_stream(Err(RpcError::RateLimited(Some(119_613))), stream()).unwrap()[0]["id"], "a");
        assert_eq!(or_stream(Err(RpcError::Unavailable), stream()).unwrap()[0]["id"], "a");
        assert_eq!(or_stream(Err(RpcError::Paused("local_read_pause", 4_000)), stream()).unwrap()[0]["id"], "a", "our own pause gives way to the stream too");
        assert_eq!(or_stream(Err(RpcError::RateLimited(None)), None), Err(RpcError::RateLimited(None)), "no stream: the refusal stands");
        for error in [RpcError::Identity, RpcError::Missing] {
            assert_eq!(or_stream(Err(error), stream()), Err(error), "{error:?}: not ours to answer");
        }
    }

    struct Ring(Vec<Value>);
    impl crate::application::browser_chat_parent::BrowserMcp for Ring {
        fn call(&self, tool: &str, args: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
            assert_eq!(tool, "browser_script_events");
            let since = args["since"].as_u64().unwrap() as usize;
            Ok(json!({"events": self.0.iter().skip(since).cloned().collect::<Vec<_>>(), "next": self.0.len()}))
        }
    }

    fn config(ring: Vec<Value>, home: &std::path::Path) -> Config {
        use crate::adapters::{browser::Provider, cdp::CdpTargetIdentity};
        Config {
            provider: Provider::ChatGpt,
            identity: CdpTargetIdentity { node_id: "node".into(), instance_id: "instance".into(), browser_context_id: "profile".into(), target_id: "bezbrowser-anchor".into() },
            endpoint: "https://chatgpt.com".into(), scope: "a".repeat(64), origin_port: None, extension: None,
            browser_id: Some("profile".into()), bezbrowser_namespace: Some("binding".into()), bezbrowser_legacy_namespace: None,
            bezbrowser: Some(std::sync::Arc::new(Ring(ring))), home: home.into(), cwd: home.into(),
        }
    }

    /// Our own pause refused the read (`RateLimited`, 119 s) while the ring already holds the whole turn of the chat:
    /// the prompt and the answer come back as rows, with the end of the turn, and no page was read.
    #[tokio::test]
    async fn a_paused_read_is_answered_by_the_prompt_and_answer_the_ring_holds() {
        const CHAT: &str = "6b2b8c27-fab0-83e8-84e9-782dd4d8bd0c";
        let event = |name: &str, data: Value| json!({"name": name, "data": data, "ts": 1});
        let ring = vec![
            event("conversation", json!({"conversationId": CHAT, "startedAt": 1})),
            event("prompt", json!({"conversationId": CHAT, "messageId": "u2", "part": 1, "parts": 1, "text": "second prompt"})),
            event("answer", json!({"conversationId": CHAT, "messageId": "a2", "part": 1, "parts": 1, "text": "second answer", "complete": true})),
            event("done", json!({"conversationId": CHAT, "reason": "turn_complete", "currentMessageId": "a2"})),
        ];
        let home = tempfile::tempdir().unwrap();
        let rows = of(&config(ring.clone(), home.path()), CHAT, "session", 10).await.unwrap();
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.iter().map(|row| (row["id"].as_str().unwrap(), row["role"].as_str().unwrap())).collect::<Vec<_>>(), [("u2", "user"), ("a2", "assistant")]);
        assert_eq!((rows[1]["text"].as_str(), rows[1]["_herder_index"]["endTurn"].as_bool()), (Some("second answer"), Some(true)));
        let refused = or_stream(Err(RpcError::RateLimited(Some(119_613))), Some(Value::Array(rows.clone())));
        assert_eq!(refused.unwrap().as_array().unwrap().len(), 2);
        // A chat whose turn has not ended gives nothing: the refusal stands.
        assert!(of(&config(ring[..3].to_vec(), home.path()), CHAT, "session", 10).await.is_none());
        assert!(of(&config(vec![], home.path()), CHAT, "session", 10).await.is_none());
    }
}
