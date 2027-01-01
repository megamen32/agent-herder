use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
mod format;
mod history_plan;
pub use format::chunks;
pub use history_plan::{HistoryPlan, plan_history};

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

#[derive(Clone, Copy)]
pub enum Access {
    Closed,
    Manage,
    Addressed(bool),
    All,
}

pub fn allowed(place: Place, message: &Value, owner: i64, access: Access) -> bool {
    let Some(sender) = message["from"]["id"].as_i64() else { return false };
    if sender <= 0 || message["from"]["is_bot"] == true || !message["sender_chat"].is_null() {
        return false;
    }
    if place.private {
        return place.chat == owner && sender == owner;
    }
    place.chat < 0 && match access {
        Access::Manage => sender == owner,
        Access::Closed => false,
        Access::Addressed(hit) => hit,
        Access::All => true,
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Topic {
    #[serde(default)]
    pub reply_to: Option<i64>,
    pub place: Place,
    pub session_ref: String,
    pub last: Option<String>,
    pub pairs: Vec<Pair>,
    /// Confirmed group deliveries whose user rows have not been consumed yet.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pending_group_anchors: BTreeSet<i64>,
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
            let evicted = self.pairs.remove(0);
            self.pending_group_anchors.remove(&evicted.telegram);
        }
    }

    pub fn record_delivery(&mut self, pair: Pair) {
        if !self.place.private && pair.telegram > 0 && pair.native.is_some() {
            self.pending_group_anchors.insert(pair.telegram);
        }
        self.record(pair);
    }

    pub fn advance_group_user(&mut self, id: String, text: &str, letters: bool) {
        if !self.pairs.iter().any(|pair| pair.native.as_ref() == Some(&id)) {
            recognise(self, &id, text);
        }
        // A hidden Herder mailbox notice is not a new group question. Keep
        // the current anchor while consuming it, but a real Telegram pair
        // (even an invalid anchor) and every ordinary user row
        // still replace the anchor. Never create one for an unbound letter.
        let bound = self.pairs.iter().any(|pair| pair.native.as_ref() == Some(&id));
        if bound || !hidden_service_letter(letters, text) {
            self.reply_to = self.pairs.iter().find_map(|pair| {
                (pair.native.as_ref() == Some(&id) && pair.telegram > 0).then_some(pair.telegram)
            });
        }
        for pair in &self.pairs {
            if pair.native.as_ref() == Some(&id) {
                self.pending_group_anchors.remove(&pair.telegram);
            }
        }
        self.last = Some(id);
    }
}

pub fn message(t: &Topic, m: &Value) -> String {
    let text = |v: &Value| {
        let transcript = v["transcript"].as_str().unwrap_or_default();
        let caption = v["caption"].as_str().unwrap_or_default();
        if !caption.is_empty() && !transcript.is_empty() {
            format!("{caption}\n{transcript}")
        } else if !transcript.is_empty() {
            transcript.to_owned()
        } else {
            v["text"].as_str().or((!caption.is_empty()).then_some(caption)).unwrap_or_default().to_owned()
        }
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

/// The newest row of a look: its id and its text.
pub type Newest = (String, String);

pub fn newest(page: &Value) -> Option<Newest> {
    let row = page["messages"].as_array()?.last()?;
    Some((row["id"].as_str()?.to_owned(), row["text"].as_str().unwrap_or_default().to_owned()))
}

/// Many chats prove no answer finished (`ended_message_ids` stays empty). Then an
/// answer is whole when a message follows it or it stood the same a look ago.
fn finished(page: &Value, row: &Value, newest: bool, before: Option<&Newest>) -> bool {
    let id = row["id"].as_str().unwrap_or_default();
    let ended = page["ended_message_ids"].as_array();
    !newest
        || ended.is_none_or(|ids| ids.iter().any(|v| v == id))
        || before.is_some_and(|(seen, text)| seen == id && row["text"] == text.as_str())
}

/// The page of a chat may space a sent text in its own way.
fn same_words(a: &str, b: &str) -> bool {
    a.split_whitespace().eq(b.split_whitespace())
}

/// The page id of a message that came from Telegram, once it is seen there.
pub fn recognise(t: &mut Topic, id: &str, text: &str) {
    if let Some(p) = t.pairs.iter_mut().find(|p| p.text.as_deref().is_some_and(|sent| same_words(sent, text))) {
        p.native = Some(id.to_owned());
        p.text = None;
    }
}

/// A refusal that only means "not now", with nothing sent.
pub fn try_again(reason: &str, tries: u32) -> bool {
    tries < 6 && reason.split(':').next().is_some_and(|code| code.contains("busy"))
}

/// How long a message with an unknown outcome is looked for before the owner hears of it.
/// A room that could not be read just now says nothing about the message, so it gets longer.
pub fn keep_looking(elapsed: std::time::Duration, read: bool) -> bool {
    elapsed.as_secs() < if read { 180 } else { 900 }
}

/// The row of a message whose receipt was lost: the first one after the cursor
/// with the same words that no other Telegram message has claimed.
pub fn landed(t: &Topic, page: &Value, body: &str) -> Option<String> {
    let rows = page["messages"].as_array()?;
    let last = t.last.as_deref()?;
    let start = rows.iter().position(|r| r["id"] == last).map(|i| i + 1).or(last.is_empty().then_some(0))?;
    rows[start..]
        .iter()
        .filter(|r| r["role"] == "user" && same_words(r["text"].as_str().unwrap_or_default(), body))
        .filter_map(|r| r["id"].as_str())
        .find(|id| !t.pairs.iter().any(|p| p.native.as_deref() == Some(*id)))
        .map(str::to_owned)
}

fn hidden_service_letter(letters: bool, text: &str) -> bool {
    !letters && super::coordination::is_letter(text)
}

/// None asks for a wider window. Empty bodies advance the cursor silently.
/// `before` is the newest row of the look before this one.
pub fn changes(
    t: &Topic,
    page: &Value,
    letters: bool,
    wide: bool,
    before: Option<&Newest>,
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
    let missing_cursor = start.is_none() && !last.is_empty();
    if missing_cursor && !wide {
        return None;
    }
    let mut gap = missing_cursor && t.place.private;
    let mut out = vec![];
    let mut echoes: Vec<_> = t.pairs.iter().filter_map(|p| p.text.as_deref()).collect();
    for (at, row) in rows.iter().enumerate().skip(start.unwrap_or(0)) {
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let text = row["text"].as_str().unwrap_or_default();
        let mut body = match row["role"].as_str() {
            // An open question picker of a Dot is shown once, on the Questions page.
            Some("assistant") if row["question"]["open"] == true => {
                out.push((id.into(), String::new()));
                continue;
            }
            Some("assistant") => {
                if !finished(page, row, at + 1 == rows.len(), before) {
                    break;
                }
                text.to_owned()
            }
            Some("user") => {
                if t.pairs.iter().any(|p| p.native.as_deref() == Some(id))
                    || hidden_service_letter(letters, text)
                {
                    out.push((id.into(), String::new()));
                    continue;
                }
                if let Some(i) = echoes.iter().position(|x| same_words(x, text)) {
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
        if body.trim().is_empty() {
            out.push((id.into(), String::new()));
            continue;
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
