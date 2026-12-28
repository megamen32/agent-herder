//! OmniRoute keeps its ChatGPT tokens encrypted and renews them itself, so the
//! credits of its accounts are read and spent through its own local API.
use super::{Reading, stamp};
use crate::application::limit_resets::{Failure, Reset};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};

/// The local OmniRoute and the key of its management API.
#[derive(Clone)]
pub struct Router {
    pub base: String,
    pub key: String,
}

const PATH: &str = "/api/usage/codex-reset-credit";

pub fn connections(http: &Client, router: &Router, provider: &str) -> RequestBuilder {
    http.get(format!("{}/api/providers?provider={provider}&limit=64", router.base)).bearer_auth(&router.key)
}

pub fn list(http: &Client, router: &Router, connection: &str) -> RequestBuilder {
    http.get(format!("{}{PATH}", router.base)).query(&[("connectionId", connection)]).bearer_auth(&router.key)
}

pub fn claim(http: &Client, router: &Router, connection: &str, reset: &Reset, id: &str) -> RequestBuilder {
    http.post(format!("{}{PATH}", router.base)).bearer_auth(&router.key).json(
        &json!({"connectionId": connection, "idempotencyKey": id, "creditId": reset.claim["selection"]}),
    )
}

/// The selection token names a credit only for a while, so credits are known
/// here by their expiry, and those that share it are uses of one reset.
pub fn parse(body: &Value) -> Result<Reading, Failure> {
    let credits = body["credits"].as_array().ok_or_else(|| Failure::new("invalid_answer"))?;
    let mut resets: Vec<Reset> = Vec::new();
    for credit in credits.iter().filter(|credit| credit["selectionToken"].is_string()) {
        let expires_at_ms = stamp(&credit["expiresAt"]);
        match resets.iter_mut().find(|reset| reset.expires_at_ms == expires_at_ms) {
            Some(reset) => reset.left += 1,
            None => resets.push(Reset {
                id: format!("credit-{}", expires_at_ms.unwrap_or(0)),
                window: "full".into(),
                left: 1,
                expires_at_ms,
                claim: json!({"selection": credit["selectionToken"]}),
            }),
        }
    }
    Ok(Reading { resets, owner: None })
}
