//! Nothing is sent before the click, so a page that is still loading is waited for: the message box is the same element
//! at two looks in a row and the model picker is there (or the time is up). A fill the page refused because it drew
//! its box again is tried again on the new box, until the time is up. Pure decisions first, the page calls at the end.
use std::time::Duration;

use tokio::time::{Instant, sleep};

use super::{ChatGptReader, Value, diag, json};
use crate::adapters::browser::BrowserSubmitError;

/// DOM reads only (decisions are in this file): the mark of the message box (it stays on the same element, so a box the page
/// draws again gets another one) and whether the model picker is there yet.
pub(super) const READY: &str = r#"(() => {
async function chatGptReady(request, {surface, visible, exact}) {
  if (request.id && !exact(request.id)) return {editor: null, picker: false};
  const editor = surface().editor;
  if (editor && !editor.__herderReadyMark) editor.__herderReadyMark = Math.random().toString(36).slice(2);
  const picker = [...document.querySelectorAll('button[data-selected-reasoning-effort]')].some(visible);
  return {editor: editor ? editor.__herderReadyMark : null, picker};
}
return chatGptReady;
})()"#;
const DEFAULT_WAIT_MS: u64 = 20_000;
const POLL_MS: u64 = 500;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Look { editor: Option<String>, picker: bool }

fn look(value: &Value) -> Look {
    Look { editor: value["editor"].as_str().map(str::to_owned), picker: value["picker"] == true }
}

/// Looks (one every POLL_MS) of the same box after which a page that shows no model picker is ready all the same: some
/// accounts and views have none. A page with the picker loses half a second, one without it about six seconds.
const NO_PICKER_LOOKS: u32 = 12;

/// Pure: the looks in a row at the same box (1 for the first look at a box, 0 when there is none).
fn run_of_looks(before: &Look, run: u32, now: &Look) -> u32 {
    match (&now.editor, &before.editor) {
        (None, _) => 0,
        (Some(a), Some(b)) if a == b => run + 1,
        _ => 1,
    }
}

/// Pure: the page is ready when its box was the same element at two looks in a row and the picker is there, or the box
/// stood still for `NO_PICKER_LOOKS` looks without one; once the time is up the picker is no longer waited for (the model
/// stays the page's choice).
fn settled(run: u32, picker: bool, expired: bool) -> bool {
    run >= 2 && (picker || run >= NO_PICKER_LOOKS || expired)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Refilled { Filled, Unknown, Refused }

impl ChatGptReader {
    /// How long a send may wait for its page: the wait for readiness, and again as much for fills that are tried again.
    pub(super) fn ready_window() -> (Duration, Duration) {
        let wait = Duration::from_millis(DEFAULT_WAIT_MS);
        (wait, wait * 2)
    }

    /// Waits until `settled` or `wait` is over. Fail open: the send goes on either way, with a line saying why.
    pub(super) async fn wait_ready(&mut self, id: Option<&str>, wait: Duration) {
        let until = Instant::now() + wait;
        let (mut before, mut run) = (Look::default(), 0);
        loop {
            let Some(now) = self.native("ready", json!({"id": id})).await.ok().map(|value| look(&value)) else { return };
            let expired = Instant::now() >= until;
            run = run_of_looks(&before, run, &now);
            if settled(run, now.picker, expired) { return; }
            if expired {
                diag::emit(&format!("chatgpt send: the page did not settle in {}ms (box={} picker={}); sending anyway", wait.as_millis(), now.editor.is_some(), now.picker));
                return;
            }
            before = now;
            sleep(Duration::from_millis(POLL_MS)).await;
        }
    }

    /// The fill was refused before the click, so nothing is sent: try again on the box the page has now, until `until`.
    /// What is left of our own text is taken out first (only text that is exactly ours); a person's draft stays.
    pub(super) async fn refill(&mut self, id: Option<&str>, text: &str, baseline: &Value, fill: &Value, until: Instant) -> Refilled {
        while Instant::now() < until {
            sleep(Duration::from_millis(POLL_MS * 2)).await;
            self.wait_ready(id, Duration::from_millis(POLL_MS * 8)).await;
            let _ = self.native("clearDraft", json!({"id": id, "text": text})).await;
            if !self.native("baseline", baseline.clone()).await.is_ok_and(|value| value.is_array()) { continue; }
            match self.native("fill", fill.clone()).await {
                Ok(Value::Bool(true)) => return Refilled::Filled,
                Ok(Value::String(status)) if status == "unknown" => return Refilled::Unknown,
                Err(super::ChatGptReadError::Cdp(super::CdpError::OutcomeUnknown { .. })) => return Refilled::Unknown,
                other => diag::emit(&format!("chatgpt fill refused again; {}", diag::fill_refused(&other))),
            }
        }
        Refilled::Refused
    }
}

impl From<Refilled> for Option<BrowserSubmitError> {
    fn from(outcome: Refilled) -> Self {
        match outcome {
            Refilled::Filled => None,
            Refilled::Unknown => Some(BrowserSubmitError::Unknown),
            Refilled::Refused => Some(BrowserSubmitError::Refused(crate::adapters::browser::Refusal::Fill)),
        }
    }
}

#[test]
fn table_a_page_is_ready_when_its_box_stood_still_and_the_picker_is_there_or_the_wait_is_over() {
    for (run, picker, expired, expected) in [
        (0, true, false, false),                       // no box
        (1, true, false, false),                       // the first look at a box: nothing to compare with
        (2, true, false, true),                        // same box twice, picker there: half a second
        (2, false, false, false),                      // no picker yet
        (NO_PICKER_LOOKS - 1, false, false, false),
        (NO_PICKER_LOOKS, false, false, true),         // no picker at all, the box stood still for a while
        (2, false, true, true),                        // time is up
        (1, false, true, false),                       // time is up but the box never stood still: baseline decides
    ] {
        assert_eq!(settled(run, picker, expired), expected, "run={run} picker={picker} expired={expired}");
    }
}

#[test]
fn table_a_box_the_page_drew_again_starts_the_count_anew() {
    let look = |editor: Option<&str>| Look { editor: editor.map(str::to_owned), picker: true };
    for (before, run, now, expected) in [
        (look(None), 0, look(Some("a")), 1),
        (look(Some("a")), 1, look(Some("a")), 2),
        (look(Some("a")), 5, look(Some("b")), 1),
        (look(Some("a")), 5, look(None), 0),
    ] {
        assert_eq!(run_of_looks(&before, run, &now), expected, "{before:?} {run} {now:?}");
    }
}
