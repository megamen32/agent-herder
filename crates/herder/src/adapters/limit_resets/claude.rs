//! Claude: the `cedar_ember` grants that `claude /usage` shows and spends.
use super::{Reading, stamp, word};
use crate::application::limit_resets::{Failure, Outcome, Reset};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};

/// The grants are offered only to a client that names itself as the CLI.
const AGENT: &str = "claude-cli/2.1.333 (external, cli)";

fn signed(request: RequestBuilder, token: &str) -> RequestBuilder {
    request.bearer_auth(token).header("anthropic-beta", "oauth-2025-04-20").header("user-agent", AGENT)
}

pub fn list(http: &Client, base: &str, token: &str) -> RequestBuilder {
    signed(http.get(format!("{base}/api/oauth/usage?cedar_ember=1&skip_spend=1")), token)
}

pub fn claim(http: &Client, base: &str, token: &str, org: &str, reset: &Reset, id: &str) -> RequestBuilder {
    signed(http.post(format!("{base}/api/organizations/{org}/reset_rate_limits")), token)
        .json(&json!({"program": "cedar_ember", "grant_id": reset.claim["grant_id"], "request_id": id}))
}

fn window(clears: &Value) -> &'static str {
    let has = |name: &str| clears.as_array().is_some_and(|all| all.iter().any(|item| item == name));
    match (has("seven_day"), has("five_hour"), has("seven_day_overage_included")) {
        (true, true, _) => "full",
        (true, false, _) => "weekly",
        (false, true, _) => "session",
        (false, false, true) => "model",
        _ => "full",
    }
}

/// An absent block means the account was offered nothing.
pub fn parse(body: &Value) -> Result<Reading, Failure> {
    let block = &body["cedar_ember"];
    if matches!(block["ineligible_reason"].as_str(), Some("surface" | "cli_version")) {
        return Err(Failure::new("client_version"));
    }
    let resets = block["grants"].as_array().into_iter().flatten().filter_map(|grant| {
        let id = grant["id"].as_str()?;
        Some(Reset {
            id: id.to_owned(),
            window: window(&grant["clears"]).into(),
            left: grant["resets_left"].as_u64()?.min(16) as u32,
            expires_at_ms: stamp(&grant["ends_at"]),
            claim: json!({"grant_id": id}),
        })
    });
    Ok(Reading { resets: resets.filter(|reset| reset.left > 0).collect(), owner: None })
}

pub fn outcome(body: &Value) -> Outcome {
    match body["result"].as_str() {
        Some("reset" | "already_used") => Outcome::Done,
        Some("not_limited" | "cooldown" | "ineligible") => Outcome::Refused(word(&body["result"])),
        _ => Outcome::Unknown(word(&body["result"])),
    }
}
