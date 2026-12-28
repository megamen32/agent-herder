//! After a letter went out: asks whether its addressee still has its limit, and
//! if not, hands the letter to the deputy. What is written and to whom is in
//! `coordination::limit_relay`.

use herder::application::coordination::{
    channel_store::ChannelStore,
    limit_relay::{concerns, look_again, send, used_up},
    mailbox::Context,
    mailbox_wake::TopicWake,
};
use serde_json::Value;
use std::time::Duration;

/// The turn that the letter started has met the limit by then.
pub const AGAIN: Duration = Duration::from_secs(90);

/// Looks at once and, if that did not settle it, once more after `again`.
/// `status` is `session_status` with `include_limit`.
pub async fn relay<R>(store: ChannelStore, due: TopicWake, status: impl Fn(String) -> R, again: Duration)
where
    R: Future<Output = Option<Value>>,
{
    observed(store, due, status, again, |_| {}).await
}

pub(crate) async fn observed<R>(store: ChannelStore, due: TopicWake, status: impl Fn(String) -> R,
    again: Duration, first: impl FnOnce(Option<&Value>))
where
    R: Future<Output = Option<Value>>,
{
    let read = store.topic_path(&due.topic).map(|path| store.read(&path));
    if !matches!(read, Some(Ok(channel)) if concerns(&channel, &due.wake)) {
        first(None);
        return;
    }
    let mut first = Some(first);
    for pause in [None, Some(again)] {
        if let Some(pause) = pause {
            tokio::time::sleep(pause).await;
        }
        let seen = status(due.wake.session.clone()).await;
        if let Some(first) = first.take() { first(seen.as_ref()); }
        let Ok(ctx) = Context::now("limit".into()) else { return };
        if let Some(until_ms) = seen.as_ref().and_then(|seen| used_up(seen, ctx.now_ms)) {
            let sent = send(&store, &due.topic, &due.wake, until_ms, &ctx);
            herder::qlog!("mailbox limit topic={} member={} relayed={sent:?}", due.topic, due.wake.member);
            return;
        }
        if !look_again(seen.as_ref()) {
            return;
        }
    }
}
