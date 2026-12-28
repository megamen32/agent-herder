//! `/api/progress`: the tool calls of the progress board for the signed-in owner. The board is
//! the same page that chats open with `progress_show`, so its calls go through the same MCP
//! service. Reading is a GET; the only thing it can change is the owner's answer to a question.
use super::{Error, error, workflow_owner};
use axum::{
    Json, Router,
    body::Body,
    extract::{Query, Request},
    http::{HeaderMap, StatusCode, header},
    middleware,
    routing::get,
};
use rmcp::{
    ServerHandler,
    transport::streamable_http_server::{StreamableHttpService, session::local::LocalSessionManager},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

type Service<S> = StreamableHttpService<S, LocalSessionManager>;

#[derive(Deserialize)]
struct Read {
    tool: String,
    #[serde(default)]
    arguments: String,
}

/// What the owner chose; the name of the one who answers is not taken from the page.
#[derive(Deserialize)]
struct Answer {
    topic: String,
    id: String,
    choice: Value,
}

/// The tool call of a read, if the board may make it.
fn read_call(read: &Read) -> Option<(String, Value)> {
    let known = matches!(read.tool.as_str(), "goal_list" | "workflow_runs");
    let arguments = if read.arguments.is_empty() { json!({}) } else { serde_json::from_str(&read.arguments).ok()? };
    (known && arguments.is_object()).then(|| (read.tool.clone(), arguments))
}

fn answer_call(answer: Answer) -> (String, Value) {
    ("goal_set".into(), json!({"topic":answer.topic,"me":"owner","id":answer.id,"choice":answer.choice}))
}

/// A refusal of the tool stays an answer: it names the owners to ask instead.
fn result(reply: Value) -> Option<Value> {
    let result = reply.get("result")?;
    Some(json!({
        "isError": result["isError"] == true,
        "structuredContent": result["structuredContent"],
        "content": if result["structuredContent"].is_null() { result["content"].clone() } else { json!([]) },
    }))
}

async fn call<S: ServerHandler + 'static>(
    mcp: Service<S>,
    headers: HeaderMap,
    (name, arguments): (String, Value),
) -> Result<Json<Value>, Error> {
    let unanswered = || error(StatusCode::BAD_GATEWAY, "progress_unanswered");
    let message = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    let mut request = Request::post("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream");
    if let Some(host) = headers.get(header::HOST) {
        request = request.header(header::HOST, host);
    }
    let request = request.body(Body::from(message.to_string())).map_err(|_| unanswered())?;
    let reply = Body::new(mcp.handle(request).await.into_body());
    let bytes = axum::body::to_bytes(reply, usize::MAX).await.map_err(|_| unanswered())?;
    serde_json::from_slice(&bytes).ok().and_then(result).map(Json).ok_or_else(unanswered)
}

pub fn routes<S: ServerHandler + 'static>(
    mcp: Service<S>,
    sso: Option<Arc<crate::oauth::OAuthService>>,
) -> Router {
    let answering = mcp.clone();
    let route = get(move |headers: HeaderMap, Query(read): Query<Read>| async move {
        let request = read_call(&read).ok_or_else(|| error(StatusCode::BAD_REQUEST, "progress_call_unknown"))?;
        call(mcp, headers, request).await
    })
    .post(move |headers: HeaderMap, Json(answer): Json<Answer>| call(answering, headers, answer_call(answer)));
    let routes = Router::new().route("/api/progress", route);
    match sso {
        Some(oauth) => routes.route_layer(middleware::from_fn_with_state(oauth, workflow_owner)),
        None => routes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_board_reads_two_tools_and_changes_only_an_answer() {
        let read = |tool: &str, arguments: &str| read_call(&Read { tool: tool.into(), arguments: arguments.into() });
        assert_eq!(read("goal_list", ""), Some(("goal_list".into(), json!({}))));
        assert_eq!(read("workflow_runs", r#"{"limit":1}"#), Some(("workflow_runs".into(), json!({"limit":1}))));
        for (tool, arguments) in [("goal_set", "{}"), ("session_stop", "{}"), ("goal_list", "[]"), ("goal_list", "{")] {
            assert_eq!(read(tool, arguments), None, "{tool} {arguments}");
        }
        let answer = serde_json::from_value(json!({"topic":"t","id":"i","me":"x","state":"done","choice":{"answer":"Да"}})).unwrap();
        assert_eq!(answer_call(answer).1, json!({"topic":"t","me":"owner","id":"i","choice":{"answer":"Да"}}));
    }

    #[test]
    fn a_refusal_is_passed_on_with_its_candidates() {
        let refusal = json!({"code":"instance_or_session_required","candidates":[{"instance_ref":"a"}]});
        let seen = result(json!({"result":{"isError":true,"structuredContent":refusal,"content":[{"text":"copy"}]}})).unwrap();
        assert_eq!(seen, json!({"isError":true,"structuredContent":refusal,"content":[]}));
        assert_eq!(result(json!({"error":{"code":-32602}})), None);
    }
}
