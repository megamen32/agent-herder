//! MiniMax: reset cards of the account, read with the MiniMax Code sign-in.
//! The plan's API key is refused there ("not login").
use super::{Reading, stamp, word};
use crate::application::limit_resets::{Failure, Outcome, Reset};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};

const PATH: &str = "/backend/account/reset_card";

pub fn list(http: &Client, base: &str, token: &str) -> RequestBuilder {
    http.get(format!("{base}{PATH}/list?page=1&size=20")).bearer_auth(token)
}

pub fn claim(http: &Client, base: &str, token: &str, reset: &Reset) -> RequestBuilder {
    http.post(format!("{base}{PATH}/use")).bearer_auth(token).json(&reset.claim)
}

pub fn parse(body: &Value) -> Result<Reading, Failure> {
    match body["base_resp"]["status_code"].as_i64() {
        Some(0) | None => {}
        Some(1004) => return Err(Failure::new("login_expired")),
        Some(code) => return Err(Failure::new(format!("refused: {code}"))),
    }
    let cards = body["cards"].as_array().ok_or_else(|| Failure::new("invalid_answer"))?;
    let resets = cards.iter().filter(|card| !card["out_biz_no"].is_null()).map(|card| Reset {
        id: word(if card["card_id"].is_null() { &card["out_biz_no"] } else { &card["card_id"] }),
        window: "full".into(),
        left: 1,
        expires_at_ms: stamp(&card["expire_time"]),
        claim: json!({"source_type": card["source_type"], "out_biz_no": card["out_biz_no"]}),
    });
    Ok(Reading { resets: resets.collect(), owner: None })
}

pub fn outcome(body: &Value) -> Outcome {
    if body["base_resp"]["status_code"] == 1004 {
        return Outcome::Refused("login_expired".into());
    }
    match body["outcome"].as_str() {
        Some("SUCCESS" | "REPLAYED") => Outcome::Done,
        Some("EXPIRED" | "NOT_FOUND") => Outcome::Gone(word(&body["outcome"])),
        Some("LOCK_BUSY" | "RETRYABLE_FAIL") => Outcome::Refused(word(&body["outcome"])),
        _ => Outcome::Unknown(word(&body["outcome"])),
    }
}
