//! Effects of the tab-capacity plan: snapshot the profile, close the chosen
//! herder tab under its lease, or poll until a lease clears. What to do is
//! decided by `tab_capacity::eviction_plan`; this module only carries it out.
use super::{
    Config,
    protocol::RpcError,
    sessions::Sessions,
    tab_capacity::{self, Plan, POLL, Slot, Use},
    tab_memory::TabMemory,
    tab_open,
};
use serde_json::Value;
use std::collections::HashSet;
use tokio::time::{Duration, Instant, sleep, timeout_at};

/// Page probes on top of the wait; keeps the request inside the owner's RPC deadline.
const PROBE_BUDGET: Duration = Duration::from_secs(20);

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64
}

/// The listing through herder's records: every ChatGPT tab with its classification.
pub(super) async fn classify(config: &Config, memory: &TabMemory, listing: &Value) -> Result<Vec<Slot>, RpcError> {
    let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
    let entries = memory.snapshot().map_err(|_| RpcError::Unavailable)?;
    let drafts = Sessions::store(config).list().map_err(|_| RpcError::Unavailable)?;
    let slots = super::tab_spare::spare_dots(tab_capacity::slots(listing, &entries, &drafts, browser, now_ms()), listing);
    let slots = super::tab_pins::pin(slots, &super::tab_pins::current(browser, now_ms()));
    Ok(super::idle_tabs::mark_recent(slots, &|id| super::idle_tabs::used_ago(browser, id), super::idle_tabs::RECENT))
}

async fn snapshot(config: &Config) -> Result<Vec<Slot>, RpcError> {
    let listing = tab_open::list_tabs(config).await?;
    classify(config, &tab_open::memory(config)?, &listing).await
}

/// The page probe of a close. A tab it keeps is not used by that: it may go as soon as what keeps it is over.
pub(super) async fn look(config: &Config, memory: &TabMemory, slot: &Slot) -> Result<bool, RpcError> {
    use super::sessions::read_gap::{Asker, asked_by};
    // The eviction probe can read the message history. Don't move its state
    // by value through the ask scope and into the callers' futures.
    let probe = Box::pin(super::sessions::completed::evict::one(config, memory, slot));
    asked_by(Asker::Background, probe).await
}

/// What the owner needs to decide when herder cannot free a slot itself.
pub(in crate::adapters::browser) async fn ask_details(config: &Config) -> Value {
    snapshot(config).await.map(|slots| tab_capacity::ask_details(&slots)).unwrap_or(Value::Null)
}

/// The tabs herder's own records name (see `tab_capacity::recorded`). Unreadable records name none: the count of
/// ours is then lower, and a create is refused less, never more.
pub(in crate::adapters::browser) fn recorded(config: &Config, memory: &TabMemory) -> HashSet<u64> {
    let entries = memory.snapshot().unwrap_or_default();
    let drafts = Sessions::store(config).list().unwrap_or_default();
    tab_capacity::recorded(&entries, &drafts)
}

/// Fail open at the tab cap. Returns once a slot is free and asks the owner
/// (`RpcError::TabAsk`) when nothing herder owns may close. Tabs in `held`
/// carry a page of this process and are left to their owner. `ours_only`: the
/// profile is `Room::Crowded`, only a tab of herder's own may close.
pub(in crate::adapters::browser) async fn make_room(
    config: &Config,
    memory: &TabMemory,
    wait: Duration,
    held: &[u64],
    ours_only: bool,
) -> Result<(), RpcError> {
    let started = Instant::now();
    let hard = started + wait + PROBE_BUDGET;
    let mut skipped = HashSet::new();
    loop {
        let listing = tab_open::list_tabs(config).await?;
        let room = tab_open::room(listing["tabs"].as_array().ok_or(RpcError::Unavailable)?, &recorded(config, memory));
        if room != tab_open::Room::Full && !(ours_only && room == tab_open::Room::Crowded) {
            return Ok(());
        }
        let slots: Vec<Slot> = classify(config, memory, &listing).await?.into_iter()
            .filter(|slot| !held.contains(&slot.id) && (!ours_only || slot.herder || slot.used == Use::Spare)).collect();
        let waited = started.elapsed().as_millis() as u64;
        match tab_capacity::eviction_plan(&slots, waited, wait.as_millis() as u64, &skipped) {
            Plan::Evict(id) => {
                let slot = slots.iter().find(|slot| slot.id == id).ok_or(RpcError::Unavailable)?;
                // A page that cannot be attached or changed since the listing is left alone.
                match timeout_at(hard, look(config, memory, slot)).await {
                    Ok(Ok(true)) => return Ok(()),
                    Ok(Ok(false)) => (),
                    Ok(Err(error)) => return Err(error),
                    Err(_) => return Err(RpcError::TabAsk),
                }
                skipped.insert(id);
            }
            Plan::Wait => {
                if Instant::now() + POLL > hard {
                    return Err(RpcError::TabAsk);
                }
                sleep(POLL).await;
            }
            Plan::Ask => return Err(RpcError::TabAsk),
        }
    }
}

/// The sweep of tabs of ours nobody used for `idle_tabs::IDLE` (see there): at most one sweep a minute, from the calls
/// that read, a few seconds at most. The close of each tab goes through the page probe of `evict::one`.
pub(in crate::adapters::browser) async fn sweep_idle_if_due(config: &Config) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    if cfg!(test) { return; }
    let now = now_ms();
    if now.saturating_sub(LAST.load(Ordering::Relaxed)) < super::idle_tabs::EVERY.as_millis() as u64 { return; }
    LAST.store(now, Ordering::Relaxed);
    sweep(config).await;
}

/// One sweep, whenever it is called.
pub(in crate::adapters::browser) async fn sweep(config: &Config) {
    let (Some(browser), Ok(memory)) = (config.browser_id.as_deref(), tab_open::memory(config)) else { return };
    let Ok(listing) = tab_open::list_tabs(config).await else { return };
    let Ok(slots) = classify(config, &memory, &listing).await else { return };
    use super::idle_tabs::{IDLE, PER_SWEEP, due_for, pick};
    let unused = |id| due_for(browser, id);
    let chats = pick(&slots, &unused, IDLE, PER_SWEEP);
    let remaining = PER_SWEEP - chats.len();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut closed = sweep_slots(config, browser, &memory, &slots, chats, deadline).await;
    if remaining > 0 && Instant::now() < deadline {
        let blank = timeout_at(deadline, super::blank_tabs::due(config, browser, &slots, &unused, IDLE, remaining)).await.unwrap_or_default();
        closed += sweep_slots(config, browser, &memory, &slots, blank, deadline).await;
    }
    if closed > 0 { crate::adapters::chatgpt::diag_emit(&format!("chatgpt idle tabs closed: {closed} (unused for {} min)", IDLE.as_secs() / 60)); }
}

async fn sweep_slots(config: &Config, browser: &str, memory: &TabMemory, slots: &[Slot], ids: Vec<u64>, deadline: Instant) -> usize {
    let mut closed = 0;
    for id in ids {
        if Instant::now() >= deadline { break; }
        let Some(slot) = slots.iter().find(|slot| slot.id == id) else { continue };
        if matches!(timeout_at(deadline, look(config, memory, slot)).await, Ok(Ok(true))) {
            closed += 1;
        } else {
            super::idle_tabs::kept(browser, id);
        }
    }
    closed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A create that finds the profile full must answer ("the profile is full: close a tab") well inside the owner's
    /// 60 s deadline: a create that finishes after the client gave up is a create nobody registers.
    #[test]
    fn a_full_profile_answers_a_create_inside_the_owner_deadline() {
        let longest = tab_capacity::WAIT + PROBE_BUDGET;
        assert!(longest <= Duration::from_secs(40), "{longest:?}");
    }
}
