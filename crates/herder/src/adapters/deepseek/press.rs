//! The press on a call of the model. The BezHands bridge runs a call only when the browser itself made the press, so a
//! click of the page script does nothing: the script puts the focus on the call's button and herder sends the Enter key.
//! The owner allowed it (25.12) for the chats that herder's own `@mcp` message gave the tools.

use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tokio::time::{Duration, timeout};

use super::{DeepSeekReader, operation};

/// How many looks in a row may fail (the tab is loading, the browser is away) before the page is left alone. It is not the end:
/// the next read of the chat that finds the model still at the tools takes the presses up again.
const MISSES: u32 = 30;

/// How long a look or a press may take: requests wait meanwhile.
const PATIENCE: Duration = Duration::from_secs(5);
const MESSAGE_LIMIT: usize = 8;
const MESSAGE_WINDOW_MS: u64 = 60_000;
static SENDS: OnceLock<Mutex<HashMap<String, HashMap<(String, u64), u64>>>> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pace {
    Press,
    WaitUntil(u64),
}

/// Pure account-window decision; expired messages do not count.
fn pace(send_times: &[u64], now: u64) -> Pace {
    let recent: Vec<u64> = send_times.iter().copied().filter(|at| now.saturating_sub(*at) < MESSAGE_WINDOW_MS).collect();
    if recent.len() < MESSAGE_LIMIT { Pace::Press } else { Pace::WaitUntil(recent.into_iter().min().unwrap_or(now) + MESSAGE_WINDOW_MS) }
}

pub(super) fn observe(account: &str, chat: &str, sends: impl IntoIterator<Item = (u64, u64)>) {
    let mut all = SENDS.get_or_init(Default::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let profile = all.entry(account.to_owned()).or_default();
    for (turn, at) in sends { profile.insert((chat.to_owned(), turn), at); }
    profile.retain(|_, at| now_ms().saturating_sub(*at) < MESSAGE_WINDOW_MS);
}

fn account_pace(account: &str) -> Pace {
    let now = now_ms();
    let all = SENDS.get_or_init(Default::default).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let times = all.get(account).map(|profile| profile.values().copied().collect::<Vec<_>>()).unwrap_or_default();
    pace(&times, now)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis().min(u64::MAX as u128) as u64
}

/// What the next look at the page needs to know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Watch {
    misses: u32,
}

/// How the last call of the model stands, as the page tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
struct Aim {
    /// The model may still ask for calls.
    tools: bool,
    /// The call's button is there and has the focus.
    focused: bool,
    /// The browser's own press has reached it.
    pressed: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Press(Watch),
    Wait(Watch),
    Over,
    /// Not known whether the model still works with tools.
    Lost,
}

impl Watch {
    /// A message that gives the model no calls needs no presses.
    pub(super) fn of(rounds: u32) -> Option<Self> {
        (rounds > 0).then_some(Self { misses: 0 })
    }

    /// Pure: what to do after the page's answer; `None` when it gave none.
    fn after(self, aim: Option<Aim>) -> Step {
        match aim {
            Some(Aim { tools: false, .. }) => Step::Over,
            Some(Aim { focused: true, pressed: false, .. }) => Step::Press(Self { misses: 0 }),
            Some(_) => Step::Wait(Self { misses: 0 }),
            None if self.misses + 1 >= MISSES => Step::Lost,
            None => Step::Wait(Self { misses: self.misses + 1 }),
        }
    }
}

impl DeepSeekReader {
    /// The model may still ask for a call in this tab.
    pub(crate) fn tools_run(&self) -> bool {
        self.tools.is_some()
    }

    /// Presses the call that waits for it, if there is one.
    pub(crate) async fn press_tool(&mut self) {
        let Some(watch) = self.tools else { return };
        let _ = timeout(PATIENCE, self.snapshot()).await;
        if !matches!(account_pace(&self.account_scope), Pace::Press) { return; }
        let aimed = self.aim().await;
        self.tools = match watch.after(aimed) {
            Step::Press(next) => {
                // A key that got lost is no harm: the page tells again that the call waits.
                let _ = timeout(PATIENCE, self.press(next)).await;
                Some(next)
            }
            Step::Wait(next) => Some(next),
            Step::Over => None,
            Step::Lost => {
                crate::adapters::chatgpt::diag_emit("deepseek: the tab does not answer, a call of the model may wait for its press until the chat is read again");
                None
            }
        };
    }

    async fn aim(&mut self) -> Option<Aim> {
        let told = timeout(PATIENCE, self.cdp.evaluate(&operation("aim()"))).await.ok()?.ok()?;
        serde_json::from_value(told).ok()
    }

    /// The focus is set again right before the key: a person may have clicked somewhere else while the tab was made ready.
    async fn press(&mut self, watch: Watch) {
        if self.cdp.ready_for_keys().await.is_ok() && matches!(watch.after(self.aim().await), Step::Press(_)) {
            let _ = self.cdp.press_enter().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn table_the_next_press_waits_until_fewer_than_eight_recent_messages() {
        let now = 100_000;
        for (times, expected) in [
            (vec![41_000, 42_000, 43_000, 44_000, 45_000, 46_000, 47_000], Pace::Press),
            (vec![41_000, 42_000, 43_000, 44_000, 45_000, 46_000, 47_000, 48_000], Pace::WaitUntil(101_000)),
            (vec![40_000, 41_000, 42_000, 43_000, 44_000, 45_000, 46_000, 47_000], Pace::Press),
        ] {
            assert_eq!(pace(&times, now), expected, "{times:?}");
        }
    }

    #[test]
    fn table_a_call_is_pressed_when_the_page_aims_at_it() {
        let fresh = Watch { misses: 0 };
        let tired = Watch { misses: MISSES - 1 };
        let aim = |tools, focused, pressed| Some(Aim { tools, focused, pressed });
        for (watch, aimed, expected) in [
            (tired, aim(true, true, false), Step::Press(fresh)),
            (tired, aim(true, true, true), Step::Wait(fresh)),
            (fresh, aim(true, false, false), Step::Wait(fresh)),
            (fresh, aim(false, false, false), Step::Over),
            (fresh, None, Step::Wait(Watch { misses: 1 })),
            (tired, None, Step::Lost),
        ] {
            assert_eq!(watch.after(aimed), expected, "{watch:?} {aimed:?}");
        }
    }

    #[test]
    fn only_a_message_with_calls_is_watched() {
        assert_eq!((Watch::of(0), Watch::of(30)), (None, Some(Watch { misses: 0 })));
    }
}
