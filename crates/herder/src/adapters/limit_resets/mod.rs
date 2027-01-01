//! Edge: reads and spends free limit resets through the sign-ins this host
//! already has. Each provider module turns its answers into the shared types
//! purely; only `send` talks to the network. A token never leaves this module.
mod claude;
mod codex;
pub mod logins;
pub(crate) mod minimax;
mod minimax_login;
mod omniroute;
pub(super) mod usage;
pub(super) use usage::claude_reset_ms;
mod zai;

pub use logins::{Access, Login, logins};

use crate::application::limit_resets::{Failure, Outcome, Reset, usage::Usage};
use reqwest::{Client, RequestBuilder, redirect::Policy};
use serde_json::Value;
use std::time::Duration;

/// Base addresses, so that tests answer instead of the providers.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub claude: String,
    pub codex: String,
    pub zai: String,
    pub minimax: String,
    pub minimax_account: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            claude: "https://api.anthropic.com".into(),
            codex: "https://chatgpt.com".into(),
            zai: "https://api.z.ai".into(),
            minimax: "https://platform.minimax.io".into(),
            minimax_account: "https://account.minimax.io".into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    pub resets: Vec<Reset>,
    /// The provider's own account id where a key does not tell it.
    pub owner: Option<String>,
}

pub struct Provider {
    http: Client,
    ends: Endpoints,
}

/// One answer: status, the pause the provider asked for, body.
struct Answer {
    status: u16,
    retry_after_ms: Option<i64>,
    body: Value,
}

enum Lost {
    /// The request never reached the provider.
    Unsent,
    Unanswered,
}

async fn send(request: RequestBuilder) -> Result<Answer, Lost> {
    let response = request.send().await.map_err(|error| {
        if error.is_connect() || error.is_builder() { Lost::Unsent } else { Lost::Unanswered }
    })?;
    let status = response.status().as_u16();
    let retry_after_ms = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok()?.trim().parse::<i64>().ok())
        .map(|seconds| seconds.clamp(0, 86_400) * 1000);
    let body = match super::opencodex_live_quota::response_json(response).await {
        Ok(body) => body,
        Err("provider_unreachable") => return Err(Lost::Unanswered),
        Err(_) => Value::Null,
    };
    Ok(Answer { status, retry_after_ms, body })
}

/// Read the Claude account meter with its existing OAuth token. No CLI turn.
pub(in crate::adapters) async fn claude_oauth_week(http: &Client, token: &str) -> Option<Value> {
    let request = claude::list(http, &Endpoints::default().claude, token);
    listed(send(request).await).ok()
}

/// Pure: a reading that did not succeed, or the body to parse.
fn listed(answer: Result<Answer, Lost>) -> Result<Value, Failure> {
    let answer = answer.map_err(|_| Failure::new("provider_unreachable"))?;
    let reason = match answer.status {
        200..=299 if answer.body.is_object() => return Ok(answer.body),
        200..=299 => "invalid_answer".into(),
        401 | 403 => "auth".into(),
        429 => "rate_limited".into(),
        status => format!("http_{status}"),
    };
    Err(Failure { reason, retry_after_ms: answer.retry_after_ms })
}

/// Pure: an attempt whose answer has no verdict of the provider, or the body.
/// Only an answer that rules out a spent reset is a refusal.
fn claimed(answer: Result<Answer, Lost>) -> Result<Value, Outcome> {
    match answer {
        Err(Lost::Unsent) => Err(Outcome::Refused("provider_unreachable".into())),
        Err(Lost::Unanswered) => Err(Outcome::Unknown("no_answer".into())),
        Ok(answer) => match answer.status {
            200..=299 if answer.body.is_object() => Ok(answer.body),
            200..=299 => Err(Outcome::Unknown("invalid_answer".into())),
            401 | 403 => Err(Outcome::Refused("auth".into())),
            429 => Err(Outcome::Refused("rate_limited".into())),
            status @ 400..=499 => Err(Outcome::Refused(format!("http_{status}"))),
            status => Err(Outcome::Unknown(format!("http_{status}"))),
        },
    }
}

impl Provider {
    pub fn new(ends: Endpoints) -> Option<Self> {
        let http = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .ok()?;
        Some(Self { http, ends })
    }

    pub async fn read(&self, access: &Access) -> Result<Reading, Failure> {
        let request = match access {
            Access::Claude { token, .. } => claude::list(&self.http, &self.ends.claude, token),
            Access::Codex { token, account } => codex::list(&self.http, &self.ends.codex, token, account),
            Access::Zai { token } => zai::list(&self.http, &self.ends.zai, token),
            Access::MiniMax { token } => minimax::list(&self.http, &self.ends.minimax, token),
            Access::OmniCodex { router, connection } => omniroute::list(&self.http, router, connection),
        };
        let body = listed(send(request).await)?;
        match access {
            Access::Claude { .. } => claude::parse(&body),
            Access::Codex { .. } => codex::parse(&body),
            Access::Zai { .. } => zai::parse(&body),
            Access::MiniMax { .. } => minimax::parse(&body),
            Access::OmniCodex { .. } => omniroute::parse(&body),
        }
    }

    /// How much of its limits the account has used.
    pub async fn usage(&self, access: &Access, now: i64) -> Result<Usage, Failure> {
        let request = match access {
            // The usage API is throttled per account and running CLI sessions
            // use that allowance up, so the CLI itself is asked.
            Access::Claude { dir, .. } => return usage::ask_claude(dir).await,
            Access::Codex { token, account } => codex::usage(&self.http, &self.ends.codex, token, account),
            Access::Zai { token } => zai::usage(&self.http, &self.ends.zai, token),
            Access::MiniMax { .. } | Access::OmniCodex { .. } => return Err(Failure::new("usage_unsupported")),
        };
        let body = listed(send(request).await)?;
        match access {
            Access::Codex { .. } => usage::codex(&body),
            _ => usage::zai(&body, now),
        }
    }

    pub async fn spend(&self, access: &Access, reset: &Reset, request_id: &str) -> Outcome {
        let request = match access {
            Access::Claude { token, org, .. } => {
                claude::claim(&self.http, &self.ends.claude, token, org, reset, request_id)
            }
            Access::Codex { token, account } => {
                codex::claim(&self.http, &self.ends.codex, token, account, reset, request_id)
            }
            Access::Zai { token } => zai::claim(&self.http, &self.ends.zai, token, reset, request_id),
            Access::MiniMax { token } => minimax::claim(&self.http, &self.ends.minimax, token, reset),
            Access::OmniCodex { router, connection } => {
                omniroute::claim(&self.http, router, connection, reset, request_id)
            }
        };
        match claimed(send(request).await) {
            Err(outcome) => outcome,
            Ok(body) => match access {
                Access::Claude { .. } => claude::outcome(&body),
                Access::Codex { .. } | Access::OmniCodex { .. } => codex::outcome(&body),
                Access::Zai { .. } => zai::outcome(&body),
                Access::MiniMax { .. } => minimax::outcome(&body),
            },
        }
    }
}

/// Pure: RFC 3339 text or an epoch in seconds or milliseconds.
fn stamp(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().map(|at| if at < 100_000_000_000 { at * 1000 } else { at }),
        Value::String(text) => chrono::DateTime::parse_from_rfc3339(text).ok().map(|at| at.timestamp_millis()),
        _ => None,
    }
}

/// Pure: a provider's own word for its verdict, short enough for a letter.
fn word(value: &Value) -> String {
    match value {
        Value::String(text) => text.chars().take(120).collect(),
        Value::Null => "unnamed".into(),
        other => other.to_string().chars().take(120).collect(),
    }
}

#[cfg(test)]
mod tests;
