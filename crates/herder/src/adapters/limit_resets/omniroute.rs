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

/// The selection token names a credit only for a while, so a credit is known
/// here by its expiry and its place among those that share it.
pub fn parse(body: &Value) -> Result<Reading, Failure> {
    let credits = body["credits"].as_array().ok_or_else(|| Failure::new("invalid_answer"))?;
    let mut seen = std::collections::HashMap::<i64, u32>::new();
    let resets = credits.iter().filter(|credit| credit["selectionToken"].is_string()).map(|credit| {
        let expires_at_ms = stamp(&credit["expiresAt"]);
        let place = seen.entry(expires_at_ms.unwrap_or(0)).or_default();
        *place += 1;
        Reset {
            id: format!("credit-{}-{place}", expires_at_ms.unwrap_or(0)),
            window: "full".into(),
            left: 1,
            expires_at_ms,
            claim: json!({"selection": credit["selectionToken"]}),
        }
    });
    Ok(Reading { resets: resets.collect(), owner: None })
}
