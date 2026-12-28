//! Z.AI: reset cards of the GLM Coding Plan.
use super::{Reading, word};
use crate::application::limit_resets::{Failure, Outcome, Reset};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};

const PATH: &str = "/api/biz/customer-package-reset";

pub fn list(http: &Client, base: &str, token: &str) -> RequestBuilder {
    http.get(format!("{base}{PATH}/list?targetType=PERSONAL")).bearer_auth(token)
}

pub fn usage(http: &Client, base: &str, token: &str) -> RequestBuilder {
    http.get(format!("{base}/api/monitor/usage/quota/limit")).bearer_auth(token)
}

pub fn claim(http: &Client, base: &str, token: &str, reset: &Reset, id: &str) -> RequestBuilder {
    let mut body = reset.claim.clone();
    body["targetType"] = json!("PERSONAL");
    body["requestId"] = json!(id);
    http.post(format!("{base}{PATH}/use")).bearer_auth(token).json(&body)
}

/// The time has no zone. Beijing is the earliest reading, so a wrong guess
/// spends the card hours early and never after it is gone.
fn expires(text: &str) -> Option<i64> {
    let at = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").ok()?;
    Some(at.and_utc().timestamp_millis() - 8 * 3_600_000)
}

fn refused_sign_in(body: &Value) -> bool {
    body["code"].as_i64().is_some_and(|code| (1000..=1004).contains(&code) || code == 401)
}

pub fn parse(body: &Value) -> Result<Reading, Failure> {
    if refused_sign_in(body) {
        return Err(Failure::new("auth"));
    }
    let data = &body["data"];
    if body["success"] != true || !data.is_object() {
        return Err(Failure::new(format!("refused: {}", word(&body["msg"]))));
    }
    let cards = |field: &str, kind: &'static str, window: &'static str| {
        data[field].as_array().cloned().unwrap_or_default().into_iter().filter_map(move |card| {
            let record = &card["recordId"];
            if card["available"] == false || record.is_null() {
                return None;
            }
            let grant = card["grantType"].as_str().unwrap_or("GLOBAL");
            Some(Reset {
                id: format!("{kind}-{}", word(record)),
                window: window.into(),
                left: 1,
                expires_at_ms: card["expireTime"].as_str().and_then(expires),
                claim: json!({"resetType": kind, "recordId": record, "grantType": grant}),
            })
        })
    };
    let resets = cards("weekResets", "WEEK", "weekly").chain(cards("fiveHourResets", "FIVE_HOUR", "session"));
    let owner = (!data["customerId"].is_null()).then(|| format!("zai:{}", word(&data["customerId"])));
    Ok(Reading { resets: resets.collect(), owner })
}

pub fn outcome(body: &Value) -> Outcome {
    if body["success"] == true {
        Outcome::Done
    } else if refused_sign_in(body) {
        Outcome::Refused("auth".into())
    } else if body["success"] == false {
        Outcome::Refused(word(&body["msg"]))
    } else {
        Outcome::Unknown("invalid_answer".into())
    }
}
