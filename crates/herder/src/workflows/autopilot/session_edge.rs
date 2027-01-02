//! Effects of the session transport. Each function makes one catalog call through the
//! `ApplicationPort` the tick was given (FLEET, or the host's reads and deliver ports). The
//! decisions are in `session_source`; the chat's `Edges` (`SessionChat`) performs the steps.
use super::{ask_queue::Ask, ask_run, chat_route::{self, Lookup}, effect_receipt::NOT_SENT, live::Edges, production_ask, production_callback, production_edges, session_pages, session_source};
use crate::auth::identity::ConnectionIdentity;
use crate::domain::turn_settings::TurnSettings;
use crate::mcp::{catalog, transport::ApplicationPort};
use crate::workflows::WorkflowApplication;
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::sync::Arc;

/// The chat of one session: the Edges of its steps. Deliveries go to the session through the deliver
/// request keyed by the intent key; callbacks go to a Claude thread (native `session_…` ids through the
/// callback sender, anything else through the deliver port as the browser transport does).
pub struct SessionChat<'a> {
    pub app: &'a WorkflowApplication,
    pub edge: &'a super::edge::WorkflowEdge<'a>,
    pub port: Arc<dyn ApplicationPort>,
    pub identity: ConnectionIdentity,
    pub session_ref: String,
    pub workflow: &'a str,
}

/// Pure: the sessions request of one instance, newest rows first.
pub fn list_request(instance: &str, cursor: Option<&str>) -> catalog::Request {
    catalog::Request::Sessions(catalog::Sessions::List {
        project_ref: None,
        node_ref: None,
        instance_ref: Some(instance.to_owned()),
        cursor: cursor.map(str::to_owned),
        scope: None,
        archived: None,
        parent: None,
        panel_snapshot: false, main_session_recent: false, cost_days: None,
        limit: Some(session_source::LIST_LIMIT),
        status: None,
    })
}

/// Pure: the status request of one session.
pub fn status_request(session_ref: &str) -> catalog::Request {
    catalog::Request::Session(catalog::Session::Status { session_ref: session_ref.to_owned(), include_limit: None })
}

/// Pure: the messages request of one page of a session: the first page, or the page `cursor` names.
pub fn messages_request(session_ref: &str, cursor: Option<&str>) -> catalog::Request {
    catalog::Request::Session(catalog::Session::Messages { session_ref: session_ref.to_owned(), cursor: cursor.map(str::to_owned), last: None })
}

/// Pure: the deliver request of one message. The key makes a repeated send the same delivery.
pub fn deliver_request(session_ref: &str, key: &str, text: &str, mode: catalog::DeliveryMode, model: Option<&str>) -> catalog::Request {
    catalog::Request::Deliver(catalog::Deliver::Session {
        settings: model.map(|model| TurnSettings { model: Some(model.to_owned()), ..TurnSettings::default() }),
        session_ref: session_ref.to_owned(),
        message: text.to_owned(),
        attachments: None,
        mode,
        request_key: key.to_owned(),
        sender: None,
        expected_turn: None,
    })
}

/// Pure: the structured answer of one call. A call without a handler answers a code, so the reader
/// reports it and reads again on the next tick.
pub fn answer_of(received: Option<&CallToolResult>) -> Value {
    match received {
        None => json!({"code": "no_port"}),
        Some(result) => result.structured_content.clone().unwrap_or_else(|| json!({"code": "unstructured"})),
    }
}

/// The answers that settle a delivery as refused; every other error leaves its outcome open.
const REFUSALS: [&str; 3] = ["adapter_refused", "delivery_refused", "delivery_blocked"];

/// Pure: `code: reason` of an error answer that settles the delivery as refused with nothing sent, else None.
pub fn refusal(content: &Value) -> Option<String> {
    let code = content["code"].as_str().filter(|code| content["effect"] == "none" && REFUSALS.contains(code))?;
    Some(content["reason"].as_str().map_or_else(|| code.to_owned(), |reason| format!("{code}: {reason}")))
}

/// Pure: the outcome of one deliver call as the step reports it. An error answer is never a receipt. A
/// refusal of this delivery reached nothing and spends its key (`NOT_SENT`: sent again under a new one). After any other
/// answer the step is handed out again with the same key: a busy or timed-out call has no effect of its own, but an
/// earlier call under the key may have landed.
pub fn deliver_outcome(received: Option<&CallToolResult>) -> Result<Option<String>, String> {
    match received {
        None => Err("session deliver unavailable: no port".into()),
        Some(result) if result.is_error == Some(true) => {
            let content = result.structured_content.clone().unwrap_or_default();
            if let Some(refusal) = refusal(&content) {
                return Err(format!("{NOT_SENT}{refusal}; sent again on the next minute"));
            }
            let code = content["code"].as_str().unwrap_or("refused");
            let reason = content["reason"].as_str().map(|reason| format!(": {reason}")).unwrap_or_default();
            Err(format!("session deliver not confirmed ({code}{reason}); repeated with the same key"))
        }
        Some(result) => Ok(result.structured_content.as_ref().and_then(session_source::receipt_of)),
    }
}

/// Effect: the list of one instance's sessions, as the answer of the list call.
pub async fn list_sessions(port: &dyn ApplicationPort, identity: &ConnectionIdentity, instance: &str) -> Value {
    answer_of(port.call(identity, list_request(instance, None)).await.as_ref())
}

/// Effect: the session that holds `chat` on a browser instance, from the instance's list, page by page. A failed
/// lookup says nothing about an earlier send of the same message, so it is never `NOT_SENT`: the key stays.
pub async fn session_of_chat(port: &dyn ApplicationPort, identity: &ConnectionIdentity, instance: &str, chat: &str) -> Result<String, String> {
    let mut cursor: Option<String> = None;
    for page in 1.. {
        let list = answer_of(port.call(identity, list_request(instance, cursor.as_deref())).await.as_ref());
        match chat_route::after_page(&list, chat, page) {
            Lookup::Found(session) => return Ok(session),
            Lookup::Next(next) => cursor = Some(next),
            Lookup::Failed(reason) => return Err(format!("message not handed out, {instance}: {reason}; tried again on the next minute")),
        }
    }
    unreachable!("the page limit ends the lookup")
}

/// Effect: the status and the history of one session, as the two answers. The history is read page by
/// page in the owner's order (`session_pages::next_read`) and comes back as one page. A failed
/// page fails the whole history: its answer is the error, and the next tick reads again.
pub async fn read_session(
    port: &dyn ApplicationPort,
    identity: &ConnectionIdentity,
    session_ref: &str,
    needed: &[String],
    baseline_ms: u64,
) -> (Value, Value) {
    let status = answer_of(port.call(identity, status_request(session_ref)).await.as_ref());
    let mut pages: Vec<Value> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let answer = answer_of(port.call(identity, messages_request(session_ref, cursor.as_deref())).await.as_ref());
        if answer["code"].is_string() {
            return (status, answer);
        }
        let page = if answer["page"].is_object() { &answer["page"] } else { &answer };
        if !page["messages"].is_array() || page["isError"] == true || page["omitted"] == true {
            return (status, json!({"code": "session_history_unreadable"}));
        }
        pages.push(page.clone());
        let merged = session_pages::merge_pages(&pages);
        let collected = merged["messages"].as_array().cloned().unwrap_or_default();
        match session_pages::next_read(merged["next_cursor"].as_str(), pages.len(), needed, &collected, baseline_ms) {
            Some(next) => cursor = Some(next),
            None => return (status, json!({"page": merged})),
        }
    }
}

/// Archive needs every page to rule out owner input. Native fallback pages may be much
/// smaller than the 100-message snapshots. Merge once and check status after the last read.
pub async fn read_archive_session(
    port: &dyn ApplicationPort,
    identity: &ConnectionIdentity,
    session_ref: &str,
) -> Option<(Value, Value)> {
    let mut pages = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut cursor = None::<String>;
    for _ in 0..100 {
        let request = messages_request(session_ref, cursor.as_deref());
        let result = port.call(identity, request).await?;
        let answer = answer_of(Some(&result));
        if result.is_error == Some(true) || answer["code"].is_string() {
            return None;
        }
        let page = answer.get("page").unwrap_or(&answer);
        page["messages"].as_array()?;
        pages.push(page.clone());
        match &page["next_cursor"] {
            Value::String(next) if !next.is_empty() && seen.insert(next.clone()) => cursor = Some(next.clone()),
            Value::Null if page["complete"] != false => {
                let status = answer_of(port.call(identity, status_request(session_ref)).await.as_ref());
                return Some((status, session_pages::merge_pages(&pages)));
            }
            _ => return None,
        }
    }
    None
}

/// Effect: one delivery into a session, in the mode of an autopilot send.
pub async fn send(port: &dyn ApplicationPort, identity: &ConnectionIdentity, session_ref: &str, key: &str, text: &str, model: Option<&str>) -> Result<Option<String>, String> {
    let mode = ask_run::send_mode(true, false);
    deliver_outcome(port.call(identity, deliver_request(session_ref, key, text, mode, model)).await.as_ref())
}

impl SessionChat<'_> {
    async fn send(&self, key: &str, text: &str, model: Option<&str>) -> Result<Option<String>, String> {
        send(self.port.as_ref(), &self.identity, &self.session_ref, key, text, model).await
    }
}

impl Edges for SessionChat<'_> {
    async fn enqueue(&self, ask: &Ask) -> Result<(), String> {
        production_ask::admit_ask(self.app, ask)
    }

    async fn reconcile(&self, ask: &Ask, now_ms: u64) -> Result<(), String> {
        production_ask::reconcile_ask(self.edge, self.port.as_ref(), &self.identity, ask, now_ms).await
    }

    async fn deliver(&self, key: &str, text: &str, model: Option<&str>) -> Result<Option<String>, String> {
        self.send(key, text, model).await
    }

    async fn notify(&self, key: &str, text: &str, model: Option<&str>) -> Result<Option<String>, String> {
        self.send(key, text, model).await
    }

    async fn callback(&self, key: &str, thread: &str, text: &str) -> Result<(), String> {
        production_callback::deliver(self.app, self.port.as_ref(), key, thread, text).await
    }

    async fn stop(&self, run_key: &str, reason: &str) -> Result<(), String> {
        production_edges::stop_admitted_run(self.app, self.workflow, run_key, reason)
    }

    /// A session keeps its tools from turn to turn, so the task starts anew in the same one.
    async fn open(&self, key: &str, text: &str, model: Option<&str>) -> Result<(), String> {
        self.send(key, text, model).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_edge_requests_table() {
        let list = list_request("opencode-local", None);
        assert!(matches!(
            list,
            catalog::Request::Sessions(catalog::Sessions::List { ref instance_ref, limit: Some(50), .. }) if instance_ref.as_deref() == Some("opencode-local")
        ));
        assert!(matches!(status_request("session:a"), catalog::Request::Session(catalog::Session::Status { ref session_ref, .. }) if session_ref == "session:a"));
        assert!(matches!(messages_request("session:a", None), catalog::Request::Session(catalog::Session::Messages { cursor: None, .. })));
        assert!(matches!(messages_request("session:a", Some("page:3")), catalog::Request::Session(catalog::Session::Messages { cursor: Some(ref cursor), .. }) if cursor == "page:3"));
        match deliver_request("session:a", "key-1", "продолжай", catalog::DeliveryMode::Queue, None) {
            catalog::Request::Deliver(catalog::Deliver::Session { session_ref, message, request_key, mode, expected_turn, .. }) => {
                assert_eq!((session_ref.as_str(), message.as_str(), request_key.as_str()), ("session:a", "продолжай", "key-1"));
                assert!(matches!(mode, catalog::DeliveryMode::Queue));
                assert!(expected_turn.is_none());
            }
            _ => panic!("not a session deliver"),
        }
    }

    #[test]
    fn session_edge_answer_table() {
        let plain = CallToolResult::structured(json!({"status": "idle"}));
        let cases: Vec<(Option<CallToolResult>, Value)> = vec![
            (None, json!({"code": "no_port"})),
            (Some(plain), json!({"status": "idle"})),
        ];
        for (received, expected) in cases {
            assert_eq!(answer_of(received.as_ref()), expected);
        }
    }

    #[test]
    fn session_edge_deliver_outcome_table() {
        let accepted = CallToolResult::structured(json!({"native_receipt_id": "msg_1"}));
        let queued = CallToolResult::structured(json!({"native_receipt_id": "queued:x"}));
        let mut refused = CallToolResult::structured(json!({"code": "outcome_unknown"}));
        refused.is_error = Some(true);
        let mut bare = CallToolResult::structured(json!({}));
        bare.is_error = Some(true);
        assert_eq!(deliver_outcome(Some(&accepted)), Ok(Some("msg_1".to_owned())));
        assert_eq!(deliver_outcome(Some(&queued)), Ok(None));
        assert!(deliver_outcome(Some(&refused)).unwrap_err().contains("outcome_unknown"));
        assert!(deliver_outcome(Some(&bare)).unwrap_err().contains("refused"));
        assert!(!deliver_outcome(Some(&bare)).unwrap_err().starts_with(NOT_SENT), "no effect named: it may have landed");
        for code in ["scope_busy", "owner_read_timeout"] {
            let call = CallToolResult::structured_error(json!({"code": code, "effect": "none"}));
            assert!(!deliver_outcome(Some(&call)).unwrap_err().starts_with(NOT_SENT), "{code}: an earlier call may have landed");
        }
        let none = CallToolResult::structured_error(json!({"code": "adapter_refused", "effect": "none", "reason": "browser_before_send"}));
        let error = deliver_outcome(Some(&none)).unwrap_err();
        assert!(error.starts_with(NOT_SENT) && error.contains("adapter_refused: browser_before_send"), "{error}");
        assert!(deliver_outcome(None).is_err());
    }
}
