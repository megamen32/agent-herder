use super::{ChatRecord, Effect, Event, PROGRESS_TIMEOUT_S, apply};

pub(super) fn expiry(chat: &mut ChatRecord, at: u64) -> Option<Vec<Effect>> {
    let state = &chat.runtime.run.as_ref()?.state;
    let event = if let Some(deadline) = state.pause_deadline {
        if at < deadline {
            return None;
        }
        Event::PauseExpired { at }
    } else if super::text_runs::waiting_on_checks(chat, at)
        || at.saturating_sub(state.last_progress_at) < PROGRESS_TIMEOUT_S
    {
        return None;
    } else if chat
        .runtime
        .pending
        .iter()
        .any(|p| matches!(p.effect, Effect::AskLeader { .. }))
    {
        Event::LeaderTimedOut
    } else {
        Event::TimedOut
    };
    Some(apply(chat, event))
}
