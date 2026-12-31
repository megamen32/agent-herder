//! Blank home tabs that herder opened and that nothing names any more. A tab opened for a new chat or a read is known only
//! by a lease, a label and a record; when a runner is replaced in the middle, or its records are lost, a blank page of
//! ours looks like anybody's and stayed for good (live 30.12: 36 of them, a few GB of a server short of memory).
//! The lease history of the bridge outlives all three, so it is the proof here: the first holder of the tab was herder,
//! and nobody has held it for [`UNUSED`]. The close itself is `evict::one`, which keeps a page with typed text.
use super::{Config, page::call_mcp, tab_capacity::{Lease, Slot, Use}};
use serde_json::{Value, json};
use std::time::Duration;

/// How long nobody may have held a blank tab of ours. Longer than for a chat: another runner of the same profile may keep
/// its reader on such a page.
const UNUSED: Duration = Duration::from_secs(60 * 60);
/// The same for the page of a draft that was never sent.
const DRAFT: Duration = Duration::from_secs(24 * 60 * 60);
/// How many histories one sweep reads (each is one short call of a serial runner).
const LOOKS: usize = 8;
const HOLDER: &str = "client:herder-chatgpt";

/// Pure. How long ago the tab was last held, when herder was the first to hold it; `None` for any other tab.
fn ours_unused_for(history: &Value, now_ms: u64) -> Option<Duration> {
    let ours = history["holders"][0].as_str()?.split('/').any(|part| part.starts_with(HOLDER));
    let last = history["last"]["at"].as_u64()?;
    ours.then(|| Duration::from_millis(now_ms.saturating_sub(last)))
}

/// Pure. How long a tab of this use may stand blank; `None` when it is no blank tab.
fn allowed(used: Use) -> Option<Duration> {
    match used {
        Use::Home => Some(UNUSED),
        Use::Reserved => Some(DRAFT),
        _ => None,
    }
}

/// Pure. The blank tabs without a lease that this process has not used or looked at for `idle`, oldest id first.
fn candidates<'a>(slots: &'a [Slot], unused: &dyn Fn(u64) -> Duration, idle: Duration) -> Vec<(&'a Slot, Duration)> {
    let mut found: Vec<_> = slots.iter()
        .filter(|slot| slot.route == "/" && matches!(slot.lease, Lease::Free | Lease::Expired) && unused(slot.id) >= idle)
        .filter_map(|slot| Some((slot, allowed(slot.used)?)))
        .collect();
    found.sort_by_key(|(slot, _)| slot.id);
    found.truncate(LOOKS);
    found
}

/// The blank tabs of ours to close now, at most `max`. A tab without the proof is not asked about again for a while.
pub(super) async fn due(config: &Config, browser: &str, slots: &[Slot], unused: &dyn Fn(u64) -> Duration, idle: Duration, max: usize) -> Vec<u64> {
    let mut ids = Vec::new();
    for (slot, allowed) in candidates(slots, unused, idle) {
        if ids.len() == max { break; }
        let Some(mcp) = config.bezbrowser.clone() else { break };
        // A bridge without the history proves nothing: the tab stays.
        let history = call_mcp(mcp, "browser_tab_history", json!({"browserId": browser, "tabId": slot.id})).await.unwrap_or(Value::Null);
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        if ours_unused_for(&history, now).is_some_and(|ago| ago >= allowed) { ids.push(slot.id) } else { super::idle_tabs::kept(browser, slot.id) }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_a_tab_first_held_by_herder_is_proven_ours() {
        let history = |holders: Value, last: Value| json!({"holders": holders, "last": last});
        let (ours, other) = ("owner/client:herder-chatgpt-maha-srv", "owner/client:less-mail-archive");
        for (case, expected) in [
            (history(json!([ours]), json!({"at": 400})), Some(600)),
            (history(json!([ours, other]), json!({"at": 400})), Some(600)),
            (history(json!([other, ours]), json!({"at": 400})), None),
            (history(json!(["owner/client:someone-herder-chatgpt"]), json!({"at": 400})), None),
            (history(json!([ours]), Value::Null), None),
            (history(json!([]), json!({"at": 400})), None),
            (history(json!([ours]), json!({"at": 2000})), Some(0)),
            (Value::Null, None),
        ] {
            assert_eq!(ours_unused_for(&case, 1000), expected.map(Duration::from_millis), "{case}");
        }
    }

    #[test]
    fn table_only_unleased_unused_blank_tabs_are_looked_at() {
        let slot = |id, route: &str, used, lease| Slot { id, title: String::new(), route: route.into(), used, lease, herder: false, read_at: 0, lease_id: None, used_ago: None };
        let slots = [
            slot(9, "/", Use::Home, Lease::Free), slot(2, "/", Use::Home, Lease::Expired), slot(3, "/", Use::Reserved, Lease::Free),
            slot(4, "/", Use::Home, Lease::Live), slot(5, "/", Use::Home, Lease::Herder), slot(6, "/", Use::Anchor, Lease::Free),
            slot(7, "/c/x", Use::Home, Lease::Free), slot(8, "/", Use::Home, Lease::Free),
        ];
        let unused = |id| Duration::from_secs(if id == 8 { 10 } else { 100 });
        let got: Vec<_> = candidates(&slots, &unused, Duration::from_secs(60)).iter().map(|(slot, allowed)| (slot.id, *allowed)).collect();
        assert_eq!(got, vec![(2, UNUSED), (3, DRAFT), (9, UNUSED)]);
    }
}
