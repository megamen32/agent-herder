//! Export is a snapshot. Never use the bounded catalog or transcript tail.
use super::{
    channels::{self, Address},
    native, times,
    web::web_id,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};
mod files;
const CHANNELS: &str = "../code/channels";

pub fn parse(link: &str) -> Option<String> {
    let url = reqwest::Url::parse(link).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("claude.ai")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let segments: Vec<_> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let id = *segments.last()?;
    // A project URL retains the selected thread even when sharing the entire project.
    if !segments.contains(&"project")
        && matches!(channels::address(id), Some(Address::Channel(_)))
        && let Some((_, thread)) = url.query_pairs().find(|(k, _)| k == "thread")
    {
        return matches!(channels::address(&thread),Some(Address::Thread{channel,..}) if channel==id).then(||thread.into_owned());
    }
    let id = id
        .strip_prefix("cse_")
        .map_or_else(|| id.to_owned(), |suffix| format!("session_{suffix}"));
    (web_id(&id) || channels::address(&id).is_some()).then_some(id)
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Failure {
    Expired,
    Refused,
    Missing,
    Wait(u64),
    Unavailable,
    Invalid,
}
impl Failure {
    fn resumable(self) -> bool {
        matches!(self, Self::Expired | Self::Unavailable)
    }

    pub(super) fn reason(self) -> String {
        match self {
            Self::Expired => "sign-in expired or missing; sign in again".into(),
            Self::Refused => "no plan / access refused".into(),
            Self::Missing => "not found on this account".into(),
            Self::Wait(n) => format!("rate limited; retry this link in {n}s"),
            Self::Unavailable => "Claude Web unavailable".into(),
            Self::Invalid => "incomplete or invalid page".into(),
        }
    }
}

type Page = Result<Value, Failure>;
async fn get<F: Future<Output = Page>>(
    read: &mut impl FnMut(usize, String) -> F,
    i: usize,
    path: String,
) -> Page {
    let mut delay = 1;
    let mut reopened = false;
    let mut retries = 0;
    loop {
        match read(i, path.clone()).await {
            Err(Failure::Wait(seconds)) => {
                tokio::time::sleep(std::time::Duration::from_secs(seconds.max(delay))).await;
                delay = (delay * 2).min(300);
            }
            Err(Failure::Expired) if !reopened => reopened = true,
            Err(Failure::Unavailable) if retries < 3 => {
                tokio::time::sleep(std::time::Duration::from_secs(1 << retries)).await;
                retries += 1;
            }
            result => return result,
        }
    }
}

fn cursor(page: &Value) -> Result<Option<String>, Failure> {
    let next = match &page["next_cursor"] {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Null | Value::String(_) => None,
        _ => return Err(Failure::Invalid),
    };
    if next.is_none() && page["has_more"] == true {
        return Err(Failure::Invalid);
    }
    Ok(next)
}
fn query(path: &str, name: &str, value: &str) -> String {
    let mut url = reqwest::Url::parse(&format!("https://claude.ai/{path}")).unwrap();
    url.query_pairs_mut().append_pair(name, value);
    format!(
        "{}?{}",
        path.split_once('?').unwrap().0,
        url.query().unwrap()
    )
}

async fn threads<F: Future<Output = Page>>(
    read: &mut impl FnMut(usize, String) -> F,
    i: usize,
    id: &str,
    roots: &mut BTreeMap<String, Value>,
) -> Result<(), Failure> {
    let base = format!("{CHANNELS}/{id}/threads?limit=100");
    let mut pending = vec![base.clone()];
    let mut seen = HashSet::new();
    while let Some(path) = pending.pop() {
        if !seen.insert(path.clone()) {
            return Err(Failure::Invalid);
        }
        let page = get(read, i, path).await?;
        for section in page["sections"].as_array().ok_or(Failure::Invalid)? {
            for row in section["data"].as_array().ok_or(Failure::Invalid)? {
                let key = row["id"].as_str().ok_or(Failure::Invalid)?;
                if !matches!(channels::address(key),Some(Address::Thread{channel,..}) if channel==id)
                {
                    return Err(Failure::Invalid);
                }
                roots.insert(key.to_owned(), row.clone());
            }
            if let Some(next) = cursor(section)? {
                let status = section["status"].as_str().ok_or(Failure::Invalid)?;
                pending.push(query(&query(&base, "status", status), "cursor", &next));
            }
        }
    }
    Ok(())
}

struct Chat {
    key: String,
    title: String,
    rows: Vec<Value>,
    messages: Vec<Value>,
    meta: Value,
}

async fn history<F: Future<Output = Page>>(
    read: &mut impl FnMut(usize, String) -> F,
    i: usize,
    id: &str,
    mut initial: Option<Value>,
    chat: &mut Chat,
) -> Result<(), Failure> {
    let session = web_id(id);
    let base = if session {
        format!(
            "../code/sessions/{}/events?limit=100&sort_order=desc",
            id.replacen("session_", "cse_", 1)
        )
    } else {
        format!(
            "{}?limit=100",
            channels::place(&channels::address(id).ok_or(Failure::Invalid)?).0
        )
    };
    let mut path = base.clone();
    let mut seen = HashSet::new();

    loop {
        if !seen.insert(path.clone()) {
            return Err(Failure::Invalid);
        }
        let mut page = match initial.take() {
            Some(page) => page,
            None => get(read, i, path).await?,
        };
        let next = cursor(&page)?;
        chat.rows
            .append(page["data"].as_array_mut().ok_or(Failure::Invalid)?);
        let Some(next) = next else { break };
        path = query(&base, "cursor", &next);
    }
    Ok(())
}

fn finish(chat: &mut Chat, id: &str) {
    if web_id(id) {
        chat.messages = chat
            .rows
            .iter()
            .rev()
            .enumerate()
            .filter_map(|(index, event)| {
                native::message(event["payload"].clone(), id, index)
                    .map(|m| times::timed(m, times::said_at(event)))
            })
            .collect();
    } else {
        let mut rows = chat.rows.clone();
        if id.starts_with("cmsg_")
            && chat.meta["body"].is_string()
            && !rows.iter().any(|r| r["id"] == id)
        {
            rows.insert(0, chat.meta.clone());
        }
        if id.starts_with("chan_") {
            rows.reverse()
        }
        chat.messages = channels::messages(rows, usize::MAX);
    }
}

pub(super) async fn export<F: Future<Output = Page>>(
    root: &Path,
    id: &str,
    accounts: &[&str],
    read: &mut impl FnMut(usize, String) -> F,
) -> std::io::Result<Value> {
    let channel = matches!(channels::address(id), Some(Address::Channel(_)));
    let mut tried = vec![];
    let mut resume = false;
    for (i, account) in accounts.iter().enumerate() {
        let probe = if channel {
            format!("{CHANNELS}/{id}")
        } else if web_id(id) {
            id.into()
        } else if let Some(at) = channels::address(id) {
            format!("{}?limit=100", channels::place(&at).0)
        } else {
            return Ok(json!({"code":"invalid_link"}));
        };
        let meta = match get(read, i, probe).await {
            Ok(v) if channel && v["channel"]["id"] == id => v["channel"].clone(),
            Ok(v) if web_id(id) && v["id"] == id => v,
            Ok(v) if id.starts_with("cmsg_") && v["data"].is_array() => v,
            result => {
                let failure = result.err().unwrap_or(Failure::Invalid);
                resume |= failure.resumable();
                tried.push(json!({"account":account,"reason":failure.reason()}));
                continue;
            }
        };
        let title = meta["name"]
            .as_str()
            .or(meta["title"].as_str())
            .unwrap_or(id)
            .to_owned();
        let mut chats = vec![];
        let mut issues = vec![];
        let mut interrupted = false;

        let mut pending = vec![(id.to_owned(), meta.clone())];
        while let Some((key, row)) = pending.pop() {
            let first = key == id;
            let name = if first {
                title.clone()
            } else {
                row["title"]
                    .as_str()
                    .or(row["body"].as_str())
                    .unwrap_or(&key)
                    .lines()
                    .next()
                    .unwrap_or(&key)
                    .chars()
                    .take(120)
                    .collect()
            };
            let mut chat = Chat {
                key: if first && channel {
                    "coordinator".into()
                } else {
                    key.clone()
                },
                title: name,
                rows: vec![],
                messages: vec![],
                meta: row,
            };

            let initial = (first && id.starts_with("cmsg_")).then(|| meta.clone());
            if let Err(e) = history(read, i, &key, initial, &mut chat).await {
                interrupted |= e.resumable();
                issues.push(format!("{key}: {}", e.reason()));
            }
            finish(&mut chat, &key);
            if chat.messages.is_empty() {
                issues.push(format!("{key}: no readable messages"))
            }
            if first && channel {
                let mut roots = BTreeMap::new();
                for row in &chat.rows {
                    if row["has_thread"] == true {
                        match row["id"].as_str().and_then(channels::address) {
                            Some(Address::Thread { channel, message }) if channel == id => {
                                roots.insert(message, row.clone());
                            }
                            _ => issues.push("Invalid timeline thread id".into()),
                        }
                    }
                }
                if !meta["template"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("aibo"))
                    && let Err(e) = threads(read, i, id, &mut roots).await
                {
                    interrupted |= e.resumable();
                    issues.push(format!("Thread list: {}", e.reason()));
                }
                pending.extend(roots);
            }
            chats.push(chat);
        }
        let mut receipt = files::write(root, &title, account, &chats, &issues)?;
        if interrupted {
            receipt["resumable"] = json!(true);
        }
        if receipt["messages"] == 0 {
            resume |= interrupted;
            tried.push(json!({"account":account,"reason":issues,"directory":receipt["directory"]}));
            continue;
        }
        return Ok(receipt);
    }
    Ok(json!({"code":"claude_export_unreadable","tried":tried,"resumable":resume}))
}
mod runner;
pub(super) use runner::run;
