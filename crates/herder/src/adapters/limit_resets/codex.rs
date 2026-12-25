//! ChatGPT (Codex): banked rate limit reset credits.
use super::{Reading, stamp, word};
use crate::application::limit_resets::{Failure, Outcome, Reset};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};

const PATH: &str = "/backend-api/wham/rate-limit-reset-credits";

fn signed(request: RequestBuilder, token: &str, account: &str) -> RequestBuilder {
    request.bearer_auth(token).header("ChatGPT-Account-Id", account).header("user-agent", "codex_cli_rs")
}

pub fn list(http: &Client, base: &str, token: &str, account: &str) -> RequestBuilder {
    signed(http.get(format!("{base}{PATH}")), token, account)
}

pub fn usage(http: &Client, base: &str, token: &str, account: &str) -> RequestBuilder {
    signed(http.get(format!("{base}/backend-api/wham/usage")), token, account)
}

pub fn claim(http: &Client, base: &str, token: &str, account: &str, reset: &Reset, id: &str) -> RequestBuilder {
    signed(http.post(format!("{base}{PATH}/consume")), token, account)
        .json(&json!({"credit_id": reset.claim["credit_id"], "redeem_request_id": id}))
}

pub fn parse(body: &Value) -> Result<Reading, Failure> {
    let credits = body["credits"].as_array().ok_or_else(|| Failure::new("invalid_answer"))?;
    let resets = credits.iter().filter(|credit| credit["status"] == "available").filter_map(|credit| {
        let id = credit["id"].as_str()?;
        Some(Reset {
            id: id.to_owned(),
            window: "full".into(),
            left: 1,
            expires_at_ms: stamp(&credit["expires_at"]),
            claim: json!({"credit_id": id}),
        })
    });
    Ok(Reading { resets: resets.collect(), owner: None })
}

pub fn outcome(body: &Value) -> Outcome {
    match body["code"].as_str() {
        Some("reset" | "already_redeemed") => Outcome::Done,
        Some("no_credit") => Outcome::Gone("no_credit".into()),
        // OpenAI also answers this while most of the allowance is unused.
        Some("nothing_to_reset") => Outcome::Refused("nothing_to_reset".into()),
        _ => Outcome::Unknown(word(&body["code"])),
    }
}
