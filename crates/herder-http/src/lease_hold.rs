//! Edge: looks now and then whether the reason of a hold has ended, and lifts
//! it. What counts as ended is in `lease_queue::hold`; the next in the queue is
//! told by `lease_turn` as always.

use crate::mailbox::Owners;
use herder::application::{
    coordination::{channel_store::ChannelStore, mailbox},
    lease_queue::{
        self, LiveScan, Operation,
        hold::{Until, item_closed, lifted_letter, run_ended, session_ended},
    },
};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};

const EVERY: Duration = Duration::from_secs(30);

/// One look at every hold with a condition. `read` answers a reading tool.
pub async fn pass<R>(store: &ChannelStore, dir: &Path, live: &mut LiveScan, now_ms: i64, read: impl Fn(&'static str, String) -> R)
where
    R: Future<Output = Option<Value>>,
{
    let now = u64::try_from(now_ms / 1000).unwrap_or_default();
    for resource in live.resources(dir).unwrap_or_default() {
        let Some(status) = lease_queue::peek(dir, &resource, now) else { continue };
        let ended = match Until::of(&status) {
            None => false,
            Some(Until::Session(session)) => {
                read("session_status", session).await.is_some_and(|status| session_ended(&status, now_ms))
            }
            Some(Until::Run(run)) => read("workflow_status", run).await.is_some_and(|status| run_ended(&status)),
            Some(Until::Item { topic, id }) => {
                let channel = store.topic_path(&topic).and_then(|path| store.read(&path).ok());
                channel.is_some_and(|channel| item_closed(&channel, &id))
            }
        };
        if ended {
            lift(store, dir, &resource, &status["holder"], now);
        }
    }
}

/// Only the very lease and condition that were looked at: others may have come since.
fn lift(store: &ChannelStore, dir: &Path, resource: &str, holder: &Value, now: u64) {
    let text = |name: &str| holder[name].as_str().unwrap_or_default().to_owned();
    let answer = lease_queue::apply(dir, resource, Operation::Lift(text("session_id"), text("queue_id"), text("until")), now);
    herder::qlog!("lease hold lifted resource={resource} until={} status={}", text("until"), answer["status"]);
    if answer["status"] != "released" {
        return;
    }
    let sent = lifted_letter(resource, holder)
        .zip(mailbox::Context::now("resource".into()).ok())
        .map(|(letter, ctx)| mailbox::call(store, "mailbox_post", letter, &ctx).map(drop));
    if let Some(Err(error)) = sent {
        herder::qlog!("lease hold letter not written: {resource} {error}");
    }
}

/// Runs until the process ends.
pub fn spawn(store: ChannelStore, owners: Arc<Owners>) {
    tokio::spawn(async move {
        let mut live = LiveScan::default();
        loop {
            tokio::time::sleep(EVERY).await;
            let now_ms = chrono::Utc::now().timestamp_millis();
            let read = |tool, about| owners.clone().ask(tool, about);
            pass(&store, &lease_queue::directory(), &mut live, now_ms, read).await;
        }
    });
}

/// The arguments with which one owner is asked for a workflow run.
pub(crate) fn run_args(instance: &str, run: &str) -> Value {
    json!({"instance_ref": instance, "run_id": run})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_asked_for_at_one_owner() {
        assert_eq!(run_args("codex-local", "wf-1"), json!({"instance_ref": "codex-local", "run_id": "wf-1"}));
    }
}
