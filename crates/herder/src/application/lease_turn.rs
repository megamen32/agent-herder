//! Edge: whoever waits in a queue is entered in the mailbox, and gets a letter
//! there when its turn comes. A grant stays marked in the lease file until its
//! letter is written, so neither a restart nor a broken mailbox loses it.

use super::{
    coordination::{channel_store::ChannelStore, mailbox, mailbox_session, newcomers},
    lease_queue::{self, LiveScan, Operation, TURNS},
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const EVERY: Duration = Duration::from_secs(1);

/// Enters a waiter as a member; the answer says whether herder can wake it.
pub fn enlist(store: &ChannelStore, holder: &str, harness: Option<&str>, ctx: &mailbox::Context) -> Result<Value, String> {
    let me = lease_queue::member(holder);
    let path = store.topic_path(TURNS).ok_or("invalid_topic")?;
    // What another topic knows about this agent is better than nothing.
    let _ = newcomers::introduce(store, &path, std::slice::from_ref(&me), ctx);
    let mut join = json!({"topic": TURNS, "me": me});
    if let Some(session) = lease_queue::address(holder, harness) {
        join["session"] = json!(session);
    }
    mailbox::call(store, "mailbox_join", join, ctx)?;
    let channel = store.read(&path).map_err(|error| error.to_string())?;
    Ok(mailbox_session::wake_json(&channel, TURNS, &me))
}

/// Writes the letters of all turns that came since the last pass.
pub fn pass(store: &ChannelStore, dir: &Path, live: &mut LiveScan, now: u64) {
    for resource in live.resources(dir).unwrap_or_default() {
        let holder = lease_queue::apply(dir, &resource, Operation::Status, now)["holder"].take();
        let Some(id) = holder["queue_id"].as_str().filter(|_| holder["notification_pending"] == true) else {
            continue;
        };
        // Another herder on this host may see the same files.
        if lease_queue::apply(dir, &resource, Operation::TakeNotification(id.into()), now)["grant"].is_null() {
            continue;
        }
        match tell(store, &resource, &holder) {
            Ok(()) => drop(lease_queue::apply(dir, &resource, Operation::Confirm(id.into()), now)),
            Err(error) => crate::qlog!("lease turn not told yet: {resource} {error}"),
        }
    }
}

fn tell(store: &ChannelStore, resource: &str, holder: &Value) -> Result<(), String> {
    let letter = lease_queue::turn_letter(resource, holder).ok_or("no holder")?;
    let ctx = mailbox::Context::now("resource".into()).map_err(|error| error.to_string())?;
    // Someone who joined the queue by file was never entered.
    let name = holder["session_id"].as_str().unwrap_or_default();
    let wake = enlist(store, name, holder["holder_info"]["harness"].as_str(), &ctx)?;
    if wake["on"] != true {
        crate::qlog!("lease turn wakes nobody: {resource} holder={name}");
    }
    match mailbox::call(store, "mailbox_post", letter, &ctx) {
        // Written before; the lease has been prolonged since.
        Ok(_) | Err("idempotency_conflict") => Ok(()),
        Err(code) => Err(code.into()),
    }
}

/// Runs until the process ends.
pub fn spawn(store: ChannelStore) {
    tokio::spawn(async move {
        let mut live = LiveScan::default();
        loop {
            tokio::time::sleep(EVERY).await;
            let store = store.clone();
            let round = tokio::task::spawn_blocking(move || {
                pass(&store, &lease_queue::directory(), &mut live, chrono::Utc::now().timestamp().unsigned_abs());
                live
            });
            live = round.await.unwrap_or_default();
        }
    });
}
