use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UrlObservation {
    Response {
        status: u16,
        observed_at_unix_ms: u64,
    },
    Error {
        reason: String,
        observed_at_unix_ms: u64,
    },
}

impl UrlObservation {
    pub async fn observe(url: &str) -> std::result::Result<Self, &'static str> {
        let parsed = reqwest::Url::parse(url).map_err(|_| "invalid_url")?;
        let observed_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "clock_unavailable")?
            .as_millis() as u64;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .map_err(|_| "request_unavailable")?;
        match client.head(parsed).send().await {
            Ok(response) => Ok(Self::Response {
                status: response.status().as_u16(),
                observed_at_unix_ms: observed_at,
            }),
            Err(error) if error.is_timeout() => Ok(Self::Error {
                reason: "timeout".into(),
                observed_at_unix_ms: observed_at,
            }),
            Err(_) => Ok(Self::Error {
                reason: "transport".into(),
                observed_at_unix_ms: observed_at,
            }),
        }
    }

    pub fn evidence(&self) -> Value {
        match self {
            Self::Response {
                status,
                observed_at_unix_ms,
            } => serde_json::json!({
                "kind": "url_response",
                "status": status,
                "observed_at_unix_ms": observed_at_unix_ms,
            }),
            Self::Error {
                reason,
                observed_at_unix_ms,
            } => serde_json::json!({
                "kind": "url_transport_error",
                "reason": reason,
                "observed_at_unix_ms": observed_at_unix_ms,
            }),
        }
    }
}
