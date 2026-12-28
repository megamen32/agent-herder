use serde::{Deserialize, Serialize};
use serde_json::Value;
mod format;
pub use format::chunks;

#[derive(Deserialize, PartialEq, Clone)]
pub struct Session {
    pub session_ref: String,
    pub title: String,
}

pub fn route<'a>(place: Place, sessions: &'a [Session], topics: &[Topic]) -> Option<&'a Session> {
    sessions.iter().find(|x| {
        (place.topic.is_none() && sessions.len() == 1)
            || topics
                .iter()
                .any(|t| t.place == place && t.session_ref == x.session_ref)
    })
}

pub fn receipt(v: &Value) -> Result<Option<String>, String> {
    if v["effect"] == "none" {
        return Err(v["reason"].as_str().unwrap_or("запрос отклонён").into());
    }
    if v["effect"] == "unknown"
        || matches!(
            v["state"].as_str(),
            Some("unknown" | "outcome_unknown" | "rejected")
        )
    {
        return Err(super::coordination::channel::OUTCOME_UNKNOWN.into());
    }
    Ok(v["native_receipt"]["message_id"]
        .as_str()
        .or(v["native_receipt"]["native_id"].as_str())
        .or(v["message_id"].as_str())
        .map(str::to_owned))
}

#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Place {
    pub chat: i64,
    pub topic: Option<i64>,
    pub private: bool,
}

pub fn allowed(place: Place, sender: i64, owner: i64) -> bool {
    place.private && place.chat == owner && sender == owner
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Topic {
    pub place: Place,
    pub session_ref: String,
    pub last: Option<String>,
    pub pairs: Vec<Pair>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Pair {
    pub telegram: i64,
    pub native: Option<String>,
    pub text: Option<String>,
}
impl Topic {
    pub fn record(&mut self, p: Pair) {
        self.pairs.push(p);
        if self.pairs.len() > 500 {
            self.pairs.remove(0);
        }
    }
}

pub fn message(t: &Topic, m: &Value) -> String {
    let text = |v: &Value| {
        v["text"]
            .as_str()
            .or(v["caption"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let reply = &m["reply_to_message"];
    let body = text(m);
    if t.pairs.iter().any(|p| reply["message_id"] == p.telegram) {
        let quote: String = text(reply).chars().take(200).collect();
        if !quote.is_empty() {
            return format!("> {quote}\n\n{body}");
        }
    }
    body
}

/// None asks for a wider window. Empty bodies advance the cursor silently.
pub fn changes(
    t: &Topic,
    page: &Value,
    letters: bool,
    wide: bool,
) -> Option<Vec<(String, String)>> {
    let rows = page["messages"].as_array()?;
    let Some(last) = &t.last else {
        return Some(vec![(
            rows.last()
                .and_then(|r| r["id"].as_str())
                .unwrap_or_default()
                .into(),
            String::new(),
        )]);
    };
    let start = rows
        .iter()
        .position(|r| r["id"].as_str() == Some(last))
        .map(|i| i + 1);
    let mut gap = start.is_none() && !last.is_empty();
    if gap && !wide {
        return None;
    }
    let mut out = vec![];
    let mut echoes: Vec<_> = t.pairs.iter().filter_map(|p| p.text.as_deref()).collect();
    for row in &rows[start.unwrap_or(0)..] {
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let text = row["text"].as_str().unwrap_or_default();
        let mut body = match row["role"].as_str() {
            Some("assistant") => {
                if page["ended_message_ids"]
                    .as_array()
                    .is_some_and(|a| !a.iter().any(|v| v == id))
                {
                    break;
                }
                text.to_owned()
            }
            Some("user") => {
                if t.pairs.iter().any(|p| p.native.as_deref() == Some(id))
                    || (!letters && super::coordination::is_letter(text))
                {
                    out.push((id.into(), String::new()));
                    continue;
                }
                if let Some(i) = echoes.iter().position(|x| *x == text) {
                    echoes.remove(i);
                    out.push((id.into(), String::new()));
                    continue;
                }
                format!("Вы: {text}")
            }
            _ => {
                out.push((id.into(), String::new()));
                continue;
            }
        };
        for file in row["attachments"].as_array().into_iter().flatten() {
            if let Some(name) = file["name"].as_str() {
                body.push_str(&format!("\n📎 {name}"));
            }
        }
        if gap {
            body.insert_str(0, "…часть сообщений пропущена\n");
            gap = false;
        }
        out.push((id.to_owned(), body));
    }
    Some(out)
}
#[cfg(test)]
mod tests;
