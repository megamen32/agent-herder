//! The press on a call of the model. The BezHands bridge runs a call only when the browser itself made the press, so a
//! click of the page script does nothing: the script puts the focus on the call's button and herder sends the Enter key.
//! The owner allowed it (25.12) for the chats that herder's own `@mcp` message gave the tools.

use serde::Deserialize;
use tokio::time::{Duration, timeout};

use super::{DeepSeekReader, operation};

/// How many looks in a row may fail (the tab is loading, the browser is away) before the page is left alone. It is not the end:
/// the next read of the chat that finds the model still at the tools takes the presses up again.
const MISSES: u32 = 30;

/// How long a look or a press may take: requests wait meanwhile.
const PATIENCE: Duration = Duration::from_secs(5);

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
    pub(crate) fn pending_route(&self) -> Option<&str> {
        (self.tools.is_some() && !self.route.is_empty()).then_some(self.route.as_str())
    }
    /// The model may still ask for a call in this tab.
    pub(crate) fn tools_run(&self) -> bool {
        self.tools.is_some() || self.observing_owner()
    }

    /// Presses the call that waits for it, if there is one.
    pub(crate) async fn press_tool(&mut self) {
        let _ = timeout(PATIENCE, self.tool_tick()).await;
    }

    async fn tool_tick(&mut self) {
        if !matches!(self.ready_screen().await, Ok(true)) { return; }
        let Some(watch) = self.tools else { return };
        if self.snapshot().await.is_err() { return; }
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
        if self.cdp.ready_for_keys().await.is_ok() && matches!(watch.after(self.aim().await), Step::Press(_)) && self.reserve().unwrap_or(false) {
            let _ = self.cdp.press_enter().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
