//! Effects of the tab-capacity plan: snapshot the profile, close the chosen
//! herder tab under its lease, or poll until a lease clears. What to do is
//! decided by `tab_capacity::eviction_plan`; this module only carries it out.
use super::{
    Config,
    protocol::RpcError,
    sessions::Sessions,
    tab_capacity::{self, Plan, POLL, Slot},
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
async fn classify(config: &Config, memory: &TabMemory, listing: &Value) -> Result<Vec<Slot>, RpcError> {
    let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
    let entries = memory.snapshot().map_err(|_| RpcError::Unavailable)?;
    let drafts = Sessions::store(config).list().map_err(|_| RpcError::Unavailable)?;
    let slots = tab_capacity::slots(listing, &entries, &drafts, browser, now_ms());
    Ok(super::tab_pins::pin(slots, &super::tab_pins::current(browser, now_ms())))
}

async fn snapshot(config: &Config) -> Result<Vec<Slot>, RpcError> {
    let listing = tab_open::list_tabs(config).await?;
    classify(config, &tab_open::memory(config)?, &listing).await
}

/// What the owner needs to decide when herder cannot free a slot itself.
pub(in crate::adapters::browser) async fn ask_details(config: &Config) -> Value {
    snapshot(config).await.map(|slots| tab_capacity::ask_details(&slots)).unwrap_or(Value::Null)
}

/// Fail open at the tab cap. Returns once a slot is free and asks the owner
/// (`RpcError::TabAsk`) when nothing herder owns may close. Tabs in `held`
/// carry a page of this process and are left to their owner.
pub(in crate::adapters::browser) async fn make_room(
    config: &Config,
    memory: &TabMemory,
    wait: Duration,
    held: &[u64],
) -> Result<(), RpcError> {
    let started = Instant::now();
    let hard = started + wait + PROBE_BUDGET;
    let mut skipped = HashSet::new();
    loop {
        let listing = tab_open::list_tabs(config).await?;
        if tab_open::below_limit(listing["tabs"].as_array().ok_or(RpcError::Unavailable)?) {
            return Ok(());
        }
        let slots: Vec<Slot> = classify(config, memory, &listing).await?.into_iter().filter(|slot| !held.contains(&slot.id)).collect();
        let waited = started.elapsed().as_millis() as u64;
        match tab_capacity::eviction_plan(&slots, waited, wait.as_millis() as u64, &skipped) {
            Plan::Evict(id) => {
                let slot = slots.iter().find(|slot| slot.id == id).ok_or(RpcError::Unavailable)?;
                // A page that cannot be attached or changed since the listing is left alone.
                match timeout_at(hard, super::sessions::completed::evict::one(config, memory, slot)).await {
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
