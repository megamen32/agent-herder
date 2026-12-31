use super::{apply, stop, ChatRecord, Effect, Event, Review, PROGRESS_TIMEOUT_S};

pub(super) fn expiry(chat: &mut ChatRecord, at: u64, review: Review) -> Option<Vec<Effect>> {
    let state = &chat.runtime.run.as_ref()?.state;
    let event = if let Some(deadline) = state.pause_deadline {
        if at < deadline {
            return None;
        }
        Event::PauseExpired { at }
    } else if let Review::Failed(reason) = review {
        return Some(stop(chat, reason.into()));
    } else if review == Review::Pending
        || super::text_runs::waiting_on_checks(chat, at)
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

/// The look belongs to one ask, not to the next task or to a later role.
pub(super) fn clear_settled_recovery(chat: &mut ChatRecord) {
    if chat.runtime.role_recovery.as_ref().is_some_and(|recovery| {
        !chat
            .runtime
            .pending
            .iter()
            .any(|intent| intent.key == recovery.key)
    }) {
        chat.runtime.role_recovery = None;
    }
}
