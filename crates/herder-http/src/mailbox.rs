//! Public mailbox pages. They sit outside owner authentication: the key in
//! the link is the permission, checked by `mailbox_page`.

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use herder::application::coordination::{
    channel_store::ChannelStore,
    mailbox::Context,
    mailbox_page::{Page, Params, handle},
};
use serde_json::Value;

pub fn router(store: ChannelStore) -> Router {
    Router::new()
        .route("/mailbox/{*path}", get(open).post(open))
        .layer(DefaultBodyLimit::max(128 * 1024))
        .with_state(store)
}

/// Body parameters win over the query; JSON and form bodies are both fine.
fn merge(mut query: Params, form: bool, body: &[u8]) -> Option<Params> {
    if body.is_empty() {
        return Some(query);
    }
    if form {
        let url =
            reqwest::Url::parse(&format!("http://x/?{}", std::str::from_utf8(body).ok()?)).ok()?;
        query.extend(url.query_pairs().into_owned());
        return Some(query);
    }
    let Value::Object(fields) = serde_json::from_slice(body).ok()? else {
        return None;
    };
    for (name, value) in fields {
        let text = match value {
            Value::Null => continue,
            Value::String(text) => text,
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
            other => other.to_string(),
        };
        query.insert(name, text);
    }
    Some(query)
}

async fn open(
    State(store): State<ChannelStore>,
    Path(path): Path<String>,
    Query(query): Query<Params>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"));
    let page = match merge(query, form, &body) {
        None => Page {
            status: 400,
            body: "Send a JSON object or a form.\n".into(),
        },
        Some(params) => tokio::task::spawn_blocking(move || {
            Context::now("link".into()).map(|context| handle(&store, &path, &params, &context))
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(Page {
            status: 503,
            body: "The mailbox did not answer. Retry with the same nonce.\n".into(),
        }),
    };
    (
        StatusCode::from_u16(page.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::HeaderName::from_static("x-robots-tag"),
                "noindex, nofollow",
            ),
        ],
        page.body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_forms_mean_the_same() {
        let query = Params::from([("from".into(), "a".into())]);
        let json = merge(
            query.clone(),
            false,
            br#"{"text":"x y","to":["b","c"],"replyTo":2}"#,
        )
        .unwrap();
        let form = merge(query.clone(), true, b"text=x+y&to=b%2Cc&replyTo=2").unwrap();
        assert_eq!(json, form);
        assert_eq!(json["to"], "b,c");
        assert_eq!(merge(query.clone(), false, b"").unwrap(), query);
        assert_eq!(merge(query, false, b"[1]"), None);
    }
}
