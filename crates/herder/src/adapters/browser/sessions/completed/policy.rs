use super::*;
use std::collections::BTreeMap;

pub(super) fn replacement<'a>(
    entries: &BTreeMap<String, u64>,
    drafts: &'a [Draft],
    reader: &str,
) -> Option<(u64, &'a str)> {
    let current = reader.strip_prefix("bezbrowser-tab-")?.parse().ok()?;
    let home = *entries.get("anchor")?;
    if current == home {
        return None;
    }
    let route = |tab| {
        let remote = drafts
            .iter()
            .find(|d| entries.get(&d.id) == Some(&tab))?
            .remote_id
            .as_deref()?;
        binding(drafts, remote, tab, Some(entries))?;
        Some(remote)
    };
    let remote = route(current)?;
    let prefix = format!("idle:{remote}:");
    if !entries.keys().any(|key| key.starts_with(&prefix)) {
        return None;
    }
    Some((home, route(home)?))
}

#[derive(Debug, PartialEq)]
pub(super) enum Publication {
    Published,
    Elsewhere,
    Unknown,
}

pub(super) fn publication(observed: Option<&str>, target: &str) -> Publication {
    match observed {
        Some(id) if id == target => Publication::Published,
        Some(_) => Publication::Elsewhere,
        None => Publication::Unknown,
    }
}

pub(super) fn binding<'a>(
    drafts: &'a [Draft],
    remote: &str,
    tab: u64,
    memory: Option<&BTreeMap<String, u64>>,
) -> Option<&'a Draft> {
    let target = format!("bezbrowser-tab-{tab}");
    let mut matches = drafts
        .iter()
        .filter(|d| d.state == DraftState::Admitted && d.remote_id.as_deref() == Some(remote));
    let draft = matches.next()?;
    (matches.next().is_none()
        && draft.target_id.as_deref() == Some(&target)
        && memory.is_none_or(|m| m.get(&draft.id) == Some(&tab)))
    .then_some(draft)
}

#[derive(Debug, PartialEq)]
pub(super) enum Reopen {
    /// Neither the evicted tab nor any tab of the chat is open: open the chat in a new tab.
    Open,
    /// Some tab is open that can be the writer: one that shows the chat (taken), or the evicted id on another page (a
    /// stale record). The record is dropped, the chat is opened by the ordinary resolver (it takes the open tab).
    TakeOpen,
    /// The listing says nothing we can judge (another browser, no listing): no new writer.
    Unknown,
}

/// Pure: what a send into a chat that herder once evicted does. A refusal is justified only by the lease of another
/// holder with a running turn, and that is the resolver's to say with its own reason, not this record's.
pub(super) fn reopen_verdict(listing: &Value, browser: Option<&str>, tab: u64, remote: &str) -> Reopen {
    let url = format!("https://chatgpt.com{}", crate::adapters::chatgpt::dots::path(remote));
    let comparable = browser.is_some() && listing["browserId"].as_str().is_none_or(|b| Some(b) == browser);
    let Some(tabs) = listing["tabs"].as_array().filter(|_| comparable) else { return Reopen::Unknown };
    if tabs.iter().any(|t| t["tabId"] == tab || t["id"] == tab || t["url"] == url) { Reopen::TakeOpen } else { Reopen::Open }
}

pub(super) fn absent(listing: &Value, browser: Option<&str>, tab: u64, remote: &str) -> bool {
    let url = format!("https://chatgpt.com{}", crate::adapters::chatgpt::dots::path(remote));
    browser.is_some()
        && listing["browserId"]
            .as_str()
            .is_none_or(|b| Some(b) == browser)
        && listing["tabs"].as_array().is_some_and(|tabs| {
            tabs.iter()
                .all(|t| t["tabId"] != tab && t["id"] != tab && t["url"] != url)
        })
}

#[derive(Debug, PartialEq)]
pub(super) enum Release {
    Writer,
    Swap,
    Keep,
}
pub(super) fn release(writing: bool, same: bool, reader: bool, home: bool) -> Release {
    if writing {
        Release::Writer
    } else if same && reader && home {
        Release::Swap
    } else {
        Release::Keep
    }
}

/// Pure: the look at a kept tab says it was closed. Any other failure may pass, so the tab stays with the runner.
pub(super) fn tab_closed(look: &Result<serde_json::Value, crate::adapters::cdp::CdpError>) -> bool {
    matches!(look, Err(crate::adapters::cdp::CdpError::TabNotFound))
}

#[test]
fn only_a_tab_the_bridge_does_not_know_counts_as_closed() {
    use crate::adapters::cdp::CdpError;
    for (look, expected) in [
        (Err(CdpError::TabNotFound), true),
        (Err(CdpError::Protocol), false),
        (Err(CdpError::Connect), false),
        (Err(CdpError::OutcomeUnknown { request_id: 0 }), false),
        (Err(CdpError::RateLimited { retry_after_ms: 1 }), false),
        (Ok(serde_json::json!({"path": "/"})), false),
    ] {
        assert_eq!(tab_closed(&look), expected, "{look:?}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn table_an_evicted_chat_is_reopened_only_when_nothing_of_it_is_open() {
        use super::{reopen_verdict, Reopen};
        use serde_json::json;
        let url = "https://chatgpt.com/c/chat-a";
        for (name, tabs, expected) in [
            ("nothing of the chat is open", json!([{"tabId": 1, "url": "https://chatgpt.com/c/other"}]), Reopen::Open),
            ("the evicted tab is alive and shows the chat: it is the writer", json!([{"tabId": 7, "url": url}]), Reopen::TakeOpen),
            ("the evicted id is alive on another page: the record is stale", json!([{"tabId": 7, "url": "https://chatgpt.com/c/other"}]), Reopen::TakeOpen),
            ("the chat is shown by another tab: that tab is the writer", json!([{"tabId": 9, "url": url}]), Reopen::TakeOpen),
            ("both", json!([{"tabId": 7, "url": url}, {"tabId": 9, "url": url}]), Reopen::TakeOpen),
        ] {
            assert_eq!(reopen_verdict(&json!({"browserId": "b", "tabs": tabs}), Some("b"), 7, "chat-a"), expected, "{name}");
        }
        for (name, listing, browser) in [("another browser", json!({"browserId": "other", "tabs": []}), Some("b")), ("no browser id", json!({"tabs": []}), None), ("no listing", json!({"browserId": "b"}), Some("b"))] {
            assert_eq!(reopen_verdict(&listing, browser, 7, "chat-a"), Reopen::Unknown, "{name}: not ours to judge");
        }
    }

    use super::*;
    #[test]
    fn cleanup_is_safe_only_after_a_proven_different_target() {
        for (observed, expected) in [
            (Some("new"), Publication::Published),
            (Some("old"), Publication::Elsewhere),
            (None, Publication::Unknown),
        ] {
            assert_eq!(publication(observed, "new"), expected);
        }
    }
    #[test]
    fn matching_requires_one_admitted_binding_in_this_profile() {
        let d = Draft {
            id: "draft:a".into(),
            title: String::new(),
            state: DraftState::Admitted,
            remote_id: Some("chat".into()),
            target_id: Some("bezbrowser-tab-7".into()),
            first_message: Some("input".into()),
            zai_attempt: None,
            chatgpt_attempt: None,
        };
        let ds = [d.clone()];
        for (remote, tab, remembered, ok) in [
            ("chat", 7, 7, true),
            ("other", 7, 7, false),
            ("chat", 8, 8, false),
            ("chat", 7, 8, false),
        ] {
            let map = BTreeMap::from([(d.id.clone(), remembered)]);
            assert_eq!(binding(&ds, remote, tab, Some(&map)).is_some(), ok);
        }
        assert!(binding(&[d.clone(), d.clone()], "chat", 7, None).is_none());
        let home = Draft {
            id: "draft:b".into(),
            remote_id: Some("home".into()),
            target_id: Some("bezbrowser-tab-6".into()),
            ..d.clone()
        };
        let pair = [d.clone(), home];
        for (reader, anchor, idle, expected) in [
            (7, 6, true, Some((6, "home"))),
            (7, 6, false, None),
            (7, 7, true, None),
            (7, 5, true, None),
            (9, 6, true, None),
        ] {
            let mut entries = BTreeMap::from([
                ("anchor".into(), anchor),
                ("draft:a".into(), 7),
                ("draft:b".into(), 6),
            ]);
            if idle {
                entries.insert("idle:chat:answer".into(), 1);
            }
            assert_eq!(
                replacement(&entries, &pair, &format!("bezbrowser-tab-{reader}")),
                expected
            );
        }
        assert!(
            binding(
                &[Draft {
                    state: DraftState::Uncertain,
                    ..d
                }],
                "chat",
                7,
                None
            )
            .is_none()
        );
    }
    #[test]
    fn restore_requires_a_verified_absence() {
        for (listing, ok) in [
            (json!({"browserId":"b","tabs":[]}), true),
            (json!({"browserId":"other","tabs":[]}), false),
            (json!({}), false),
            (json!({"tabs":[{"tabId":7}]}), false),
            (
                json!({"tabs":[{"url":"https://chatgpt.com/c/chat"}]}),
                false,
            ),
        ] {
            assert_eq!(absent(&listing, Some("b"), 7, "chat"), ok);
        }
    }
    #[test]
    fn lifecycle_preserves_other_anchors() {
        for (writer, same, reader, home, expected) in [
            (true, false, false, false, Release::Writer),
            (false, true, true, true, Release::Swap),
            (false, false, true, true, Release::Keep),
            (false, true, false, true, Release::Keep),
            (false, true, true, false, Release::Keep),
        ] {
            assert_eq!(release(writer, same, reader, home), expected);
        }
    }
}
