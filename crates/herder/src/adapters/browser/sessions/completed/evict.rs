//! Close one herder tab under its lease. The verdicts are pure and are the
//! safety net: a page that is not what herder's records say is kept.
use super::*;
use crate::adapters::browser::page::call_mcp;
use crate::adapters::browser::tab_capacity::{Lease, Slot, Use};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

/// One line per close decision, beside the draft store: a vetoed eviction is
/// otherwise invisible (the runner's stderr goes nowhere).
fn note(config: &Config, message: &str) {
    let path = config.home.join("tab-capacity.log");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path) {
        let _ = writeln!(file, "{} {message}", chrono::Utc::now().to_rfc3339());
    }
}

/// Nothing generating and no files attached.
fn settled(v: &Value) -> bool {
    !super::observation::busy(v) && v["files"] == 0
}

/// Nobody is typing in the composer.
fn empty_composer(v: &Value) -> bool {
    v["editors"]
        .as_array()
        .is_some_and(|a| !a.is_empty() && a.iter().all(|n| n == 0))
}

/// Herder's orphaned draft (its marker is set and no record is left) or an untouched home page.
fn home(v: &Value) -> bool {
    settled(v)
        && matches!(v["href"].as_str(), Some("https://chatgpt.com/" | "https://chatgpt.com/chat"))
        && (v["marker"].is_string() || empty_composer(v))
}

/// A quiet conversation on the exact route of the tab record.
fn exact_chat_page(v: &Value, remote: &str) -> bool {
    read_page(v) && v["href"] == format!("https://chatgpt.com{}", crate::adapters::chatgpt::dots::path(remote))
}

/// A tab herder opened only to read a chat (its id is remembered as \`readtab:<id>\`): finished, nobody typing.
/// It carries no draft marker, so the exact tab/route record is the ownership proof instead.
fn read_page(v: &Value) -> bool {
    settled(v) && empty_composer(v)
        && v["user"] != true && v["role"] != "user"
        && v["href"].as_str().is_some_and(|href| href.starts_with("https://chatgpt.com/c/"))
}

/// An unowned slot is not eligible just because herder read its conversation.
/// The page must still carry the marker of a draft herder created there.
fn conversation_page(v: &Value, remote: &str, owned: bool) -> bool {
    exact_chat_page(v, remote)
        && (owned || v["marker"].as_str().is_some_and(|marker| marker.starts_with("draft:")))
}

/// A tab with no chat id to check against: herder's own finished chat (`tab_capacity::slots` says `Read` only for
/// a chat page of ours) goes when it is quiet and its box is empty; anything else only as an untouched home page.
fn unrouted(used: Use, v: &Value) -> bool {
    if used == Use::Read { read_page(v) } else { home(v) }
}

/// A Dot page herder opened: the room lives on the server, so a quiet page with an empty composer
/// loses nothing when closed. It never carries a draft marker. `may_go`: herder's own tab or a spare copy;
/// the owner's only Dot tab is never one.
fn dot_page(v: &Value, remote: &str, may_go: bool) -> bool {
    may_go
        && crate::adapters::chatgpt::dots::is_session(remote)
        && settled(v)
        && empty_composer(v)
        && v["href"] == format!("https://chatgpt.com{}", crate::adapters::chatgpt::dots::path(remote))
}

/// A conversation tab herder tracks goes on the idle test alone. Closing it loses nothing: the chat lives on the
/// site, and a read or a send opens it again (a tab of ours, under a lease). What must stay is a page that is
/// generating, holds typed text or attachments, or is not a chat page: `read_page` says exactly that.
/// A tab whose answer herder already read keeps its stricter rule: a newer answer than the one read stays.
fn judged_by_idleness(used: &Use, ours: bool, answer_known: bool) -> bool {
    ours && !answer_known && matches!(used, Use::Read | Use::Unread)
}

/// `last` is the conversation's last message as read now (`None` inside: unreadable).
/// The answer must be the one herder already read (`expected`), or any final
/// answer when herder read none; an unreadable conversation is trusted only
/// on the strength of herder's own earlier read.
fn answered(expected: Option<&str>, last: Option<Option<&str>>) -> bool {
    match (expected, last) {
        (Some(answer), Some(last)) => last == Some(answer),
        (Some(_), None) => true,
        (None, last) => last.is_some_and(|last| last.is_some()),
    }
}

/// The final answer herder recorded for this conversation, when it read one.
fn expected_answer(memory: &TabMemory, remote: &str) -> Option<String> {
    memory.snapshot().ok()?.into_iter().find_map(|(key, _)| {
        key.strip_prefix(&format!("idle:{remote}:"))
            .filter(|answer| valid_route(answer))
            .map(str::to_owned)
    })
}

/// Give herder's own lease back before the close claims the tab: a claim refuses
/// a tab that still holds another lease id. `false` when the release was refused.
async fn release_own_lease(config: &Config, slot: &Slot) -> bool {
    let (Some(mcp), Some(browser_id), Some(lease_id)) =
        (config.bezbrowser.clone(), config.browser_id.clone(), slot.lease_id.clone())
    else {
        return false;
    };
    call_mcp(mcp, "browser_tab_release", json!({"browserId": browser_id, "tabId": slot.id, "leaseId": lease_id}))
        .await
        .is_ok()
}

/// Close `slot`'s tab under a lease. `Ok(false)` keeps it: another holder has
/// it now, or the page changed since herder last looked.
pub(in crate::adapters::browser) async fn one(
    config: &Config,
    memory: &TabMemory,
    slot: &Slot,
) -> Result<bool, RpcError> {
    let target = format!("bezbrowser-tab-{}", slot.id);
    if config.browser_id.as_deref().is_some_and(|browser| super::super::super::page::tab_turn_held(browser, slot.id)) {
        return Ok(false);
    }
    if slot.lease == Lease::Herder && !release_own_lease(config, slot).await {
        note(config, &format!("kept {} (lease release refused)", slot.id));
        return Ok(false);
    }
    let Ok(mut page) = Page::attach(config, &target).await else {
        note(config, &format!("kept {} (the page could not be attached)", slot.id));
        return Ok(false);
    };
    let remote = slot.remote();
    let expected = remote.as_deref().and_then(|remote| expected_answer(memory, remote));
    let probe: Result<(bool, Value), RpcError> = async {
        let v = page.connection().evaluate(super::observation::READ).await.map_err(|_| RpcError::Unavailable)?;
        let Some(remote) = remote.as_deref() else {
            return Ok((unrouted(slot.used, &v), v));
        };
        if crate::adapters::chatgpt::dots::is_session(remote) {
            return Ok((dot_page(&v, remote, slot.herder || slot.used == Use::Spare), v));
        }
        if memory.remembered_tab(&format!("readtab:{}", slot.id)).ok().flatten().is_some() {
            return Ok((exact_chat_page(&v, remote), v));
        }
        if judged_by_idleness(&slot.used, slot.herder, expected.is_some()) {
            return Ok((exact_chat_page(&v, remote), v));
        }
        if !conversation_page(&v, remote, slot.herder) {
            return Ok((false, v));
        }
        if expected.as_deref().is_some_and(|answer| v["id"] == answer && v["role"] == "assistant") {
            return Ok((true, v));
        }
        let last = Box::pin(page.messages(remote, "tab-capacity", 1))
            .await
            .ok()
            .map(|rows| super::final_answer(&rows).map(str::to_owned));
        Ok((answered(expected.as_deref(), last.as_ref().map(|id| id.as_deref())), v))
    }
    .await;
    let (verdict, v) = match probe {
        Ok(pair) => pair,
        Err(error) => {
            note(config, &format!("probe {target} failed: {error:?}"));
            (false, Value::Null)
        }
    };
    if !verdict {
        let (id, used, href, marker, busy, editors, files, expected_read) =
            (slot.id, &slot.used, v["href"].as_str().unwrap_or("?"), v["marker"].is_string(), super::observation::busy(&v), v["editors"].as_array(), v["files"].as_i64(), expected.is_some());
        note(config, &format!("kept {id} ({used:?}) remote={remote:?} href={href:?} marker={marker} busy={busy:?} editors={editors:?} files={files:?} expected_read={expected_read}"));
        page.release().await;
        return Ok(false);
    }
    if let Some(remote) = remote.as_deref() {
        memory
            .remember_tab(&format!("evicted:{remote}"), slot.id)
            .map_err(stored_error)?;
    }
    note(config, &format!("close {target} ({:?})", slot.used));
    let closed = page.connection().close_idle(slot.id).await;
    page.release().await;
    closed.map_err(|_| RpcError::Unavailable)?;
    if let (Some(remote), Some(answer)) = (remote.as_deref(), expected.as_deref()) {
        let _ = memory.forget_tab(&format!("idle:{remote}:{answer}"));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";

    fn probe(href: &str) -> Value {
        json!({"href": href, "marker": "draft:one", "user": false, "role": "assistant", "id": "answer",
            "editors": [0], "files": 0, "stop": []})
    }

    #[test]
    fn table_a_dot_page_closes_only_when_herder_s_quiet_and_empty() {
        let dot = "dot_35ff2d12a14b7a36af7b888a77fa7c540775de6088f229e28fa98cd2db28cf17_6b194f3b506081929df3a21f625fe807";
        let page = "https://chatgpt.com/dots/35ff2d12a14b7a36af7b888a77fa7c540775de6088f229e28fa98cd2db28cf17~6b194f3b506081929df3a21f625fe807";
        let quiet = json!({"href": page, "marker": null, "editors": [0], "files": 0, "stop": []});
        let typing = json!({"href": page, "marker": null, "editors": [5], "files": 0, "stop": []});
        let elsewhere = json!({"href": format!("https://chatgpt.com/c/{REMOTE}"), "marker": null, "editors": [0], "files": 0, "stop": []});
        for (v, remote, herder, expected) in [
            (&quiet, dot, true, true),
            (&quiet, dot, false, false),
            (&typing, dot, true, false),
            (&elsewhere, dot, true, false),
            (&elsewhere, REMOTE, true, false),
        ] {
            assert_eq!(dot_page(v, remote, herder), expected, "{v} {remote} {herder}");
        }
    }

    #[test]
    fn table_home_closes_only_an_untouched_or_orphaned_page() {
        let home = "https://chatgpt.com/";
        for (change, expected) in [
            (json!({}), true),
            (json!({"marker": null}), true),
            (json!({"marker": "draft:one", "editors": [6135]}), true),
            (json!({"marker": null, "editors": [12]}), false),
            (json!({"stop": [true]}), false),
            (json!({"stop": [false]}), true),
            (json!({"files": 1}), false),
            (json!({"marker": null, "editors": []}), false),
            (json!({"href": format!("https://chatgpt.com/c/{REMOTE}")}), false),
            (json!({"href": "https://chatgpt.com/?model=x"}), false),
            (json!({"href": "https://chatgpt.com/chat"}), true),
            (json!({"href": "https://chatgpt.com/chat", "marker": null, "editors": [12]}), false),
            (json!({"href": "https://chatgpt.com/chatx"}), false),
            (json!({"href": "https://example.org/"}), false),
        ] {
            let mut v = probe(home);
            v.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            assert_eq!(super::home(&v), expected, "{change}");
        }
    }

    #[test]
    fn table_conversation_closes_only_herder_s_finished_and_unchanged_page() {
        let href = format!("https://chatgpt.com/c/{REMOTE}");
        for (change, closes) in [
            (json!({}), true),
            (json!({"marker": null}), false),
            (json!({"marker": "someone"}), false),
            (json!({"stop": [true]}), false),
            (json!({"stop": [false]}), true),
            (json!({"editors": [3]}), false),
            (json!({"files": 2}), false),
            (json!({"editors": []}), false),
            (json!({"href": "https://chatgpt.com/c/other"}), false),
        ] {
            let mut v = probe(&href);
            v.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            assert_eq!(conversation_page(&v, REMOTE, false), closes, "{change}");
        }
    }

    #[test]
    fn exact_tab_ownership_survives_marker_loss_but_never_a_pending_user_message() {
        let href = format!("https://chatgpt.com/c/{REMOTE}");
        let mut v = probe(&href);
        v["marker"] = Value::Null;
        assert!(conversation_page(&v, REMOTE, true));
        assert!(!conversation_page(&v, REMOTE, false));
        v["role"] = json!("user");
        assert!(!conversation_page(&v, REMOTE, true));
    }

    #[test]
    fn table_a_read_only_tab_goes_when_finished_and_untouched_even_without_a_draft_marker() {
        let href = format!("https://chatgpt.com/c/{REMOTE}");
        for (change, closes) in [
            (json!({"marker": null}), true),
            (json!({}), true),
            (json!({"stop": [true]}), false),
            (json!({"editors": [3]}), false),
            (json!({"editors": []}), false),
            (json!({"files": 1}), false),
            (json!({"href": "https://chatgpt.com/"}), false),
            (json!({"href": "https://example.org/c/x"}), false),
        ] {
            let mut v = probe(&href);
            v.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            assert_eq!(read_page(&v), closes, "{change}");
        }
    }

    #[test]
    fn table_herder_s_finished_chat_without_a_chat_id_closes_only_quiet_and_empty() {
        let own = "https://chatgpt.com/c/local-chatgpt:300";
        for (used, href, change, closes) in [
            (Use::Read, own, json!({}), true),
            (Use::Read, own, json!({"editors": [12]}), false),
            (Use::Read, own, json!({"stop": [true]}), false),
            (Use::Read, own, json!({"files": 1}), false),
            (Use::Home, own, json!({}), false),
            (Use::Foreign, own, json!({}), false),
            (Use::Home, "https://chatgpt.com/", json!({}), true),
            (Use::Home, "https://chatgpt.com/", json!({"marker": null, "editors": [5]}), false),
        ] {
            let mut v = probe(href);
            v.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
            assert_eq!(unrouted(used, &v), closes, "{used:?} {href} {change}");
        }
    }

    #[test]
    fn table_only_conversation_tabs_herder_tracks_are_judged_by_idleness() {
        for (used, ours, known, expected) in [
            (Use::Read, true, false, true),
            (Use::Unread, true, false, true),
            (Use::Read, true, true, false),
            (Use::Unread, true, true, false),
            (Use::Read, false, false, false),
            (Use::Unread, false, false, false),
            (Use::Foreign, true, false, false),
            (Use::Home, true, false, false),
            (Use::Anchor, true, false, false),
            (Use::Reserved, true, false, false),
        ] {
            assert_eq!(judged_by_idleness(&used, ours, known), expected, "{used:?} {ours} {known}");
        }
    }

    #[test]
    fn table_answer_must_match_what_herder_read_unless_the_page_cannot_be_read() {
        let (same, newer, pending, unreadable) = (Some(Some("answer")), Some(Some("newer")), Some(None), None);
        for (expected, last, closes) in [
            (None, same, true),
            (Some("answer"), same, true),
            (None, newer, true),
            (Some("answer"), newer, false),
            (None, pending, false),
            (Some("answer"), pending, false),
            (None, unreadable, false),
            (Some("answer"), unreadable, true),
        ] {
            assert_eq!(answered(expected, last), closes, "{expected:?} {last:?}");
        }
    }
}
