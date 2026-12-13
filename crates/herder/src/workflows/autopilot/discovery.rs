//! Read-only discovery for explicitly supplied browser profiles.
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{self, ConversationSnapshot, PassiveError};
use crate::application::browser_chat_parent::BrowserMcp;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub enum Candidate { Read(String), Duplicate(String) }

pub fn candidates(urls: &[String]) -> Vec<Candidate> {
    let mut counts: BTreeMap<String, (std::collections::HashSet<&str>, bool)> = BTreeMap::new();
    for raw in urls {
        let Ok(url) = reqwest::Url::parse(raw) else { continue };
        if url.origin().ascii_serialization() != "https://chatgpt.com" { continue; }
        let Some(id) = url.path().strip_prefix("/c/") else { continue };
        if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') { continue; }
        let entry = counts.entry(id.to_owned()).or_default();
        if !entry.0.insert(raw) { entry.1 = true; }
    }
    counts.into_iter().map(|(id, (_, duplicate))| if duplicate { Candidate::Duplicate(id) } else { Candidate::Read(id) }).collect()
}

pub async fn discover(
    mcp: Arc<dyn BrowserMcp + Send + Sync>, identity: CdpTargetIdentity,
    profile: &str, account: &str,
) -> Result<Vec<(String, Result<Option<ConversationSnapshot>, PassiveError>)>, PassiveError> {
    let transport = mcp.clone();
    let browser = profile.to_owned();
    let tabs = tokio::task::spawn_blocking(move || transport.call("browser_tabs", serde_json::json!({"action":"list","browserId":browser})))
        .await.map_err(|_| PassiveError::Transport)?.map_err(|_| PassiveError::Transport)?;
    let tabs = tabs.as_array().or_else(|| tabs["tabs"].as_array()).or_else(|| tabs["items"].as_array()).ok_or(PassiveError::Transport)?;
    let urls = tabs.iter().filter_map(|tab| tab["url"].as_str().map(str::to_owned)).collect::<Vec<_>>();
    let mut results = Vec::new();
    for candidate in candidates(&urls) {
        let id = match candidate {
            Candidate::Duplicate(id) => { results.push((id, Err(PassiveError::Duplicate))); continue; }
            Candidate::Read(id) => id,
        };
        let result = match passive::observe(mcp.clone(), identity.clone(), profile, &id, account).await {
            Ok(Some(mut reader)) => { let result = reader.read_conversation().await; reader.close().await; result.map(Some) }
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        };
        results.push((id, result));
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn autopilot_discovery_only_exact_open_conversations_and_stops_duplicates() {
        let urls = ["https://chatgpt.com/c/a", "https://chatgpt.com/c/a", "https://chatgpt.com/c/b", "https://evil.com/c/c", "https://chatgpt.com/c/x/extra", "https://chatgpt.com/c/b?x=1"].map(str::to_owned);
        assert_eq!(candidates(&urls), vec![Candidate::Duplicate("a".into()), Candidate::Read("b".into())]);
        assert_eq!(candidates(&["https://chatgpt.com/c/a?x=1".into(), "https://chatgpt.com/c/a#y".into()]), vec![Candidate::Read("a".into())]);
        assert_eq!(candidates(&["https://chatgpt.com/c/a?x=1".into(), "https://chatgpt.com/c/a?x=1".into()]), vec![Candidate::Duplicate("a".into())]);
    }
}
