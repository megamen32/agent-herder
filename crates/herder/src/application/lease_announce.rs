//! Edge: tells the mailbox that a resource was taken. A letter that could not
//! be written is only mentioned in the answer; the lease stands either way.

use super::{
    coordination::{channel_store::ChannelStore, mailbox},
    lease_queue, lease_turn,
};
use serde_json::{Value, json};
use std::time::Duration;

/// A stuck mailbox must not hold the caller longer than this.
const PATIENCE: Duration = Duration::from_secs(2);

fn post(store: &ChannelStore, letter: Value) -> Result<Value, String> {
    let ctx = mailbox::Context::now("resource".into()).map_err(|error| error.to_string())?;
    mailbox::call(store, "mailbox_post", letter, &ctx).map_err(str::to_owned)
}

/// Pure: what the caller is told about the letter.
fn outcome(sent: Result<Value, String>) -> Value {
    match sent {
        Ok(sent) => json!({"topic": lease_queue::TOPIC, "seq": sent["post"]["seq"]}),
        // The same lease was announced before with another expiry.
        Err(code) if code == "idempotency_conflict" => json!({"topic": lease_queue::TOPIC, "already": true}),
        Err(error) => json!({"unsent": error}),
    }
}

fn patiently(work: impl FnOnce() -> Result<Value, String> + Send + 'static) -> Result<Value, String> {
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(work()));
    result.recv_timeout(PATIENCE).unwrap_or_else(|_| Err("mailbox_slow".into()))
}

/// Adds the advice and the letter's fate to the answer of an acquire.
pub fn announce(store: Option<ChannelStore>, resource: &str, mut answer: Value) -> Value {
    if let Some(advice) = lease_queue::advice(resource, &answer) {
        answer["advice"] = json!(advice);
    }
    if let (Some(store), Some(letter)) = (store, lease_queue::letter(resource, &answer)) {
        answer["letter"] = outcome(patiently(move || post(&store, letter)));
    }
    answer
}

/// Tells an agent that was queued what to do meanwhile, and enters it where
/// its turn will be announced. `caller` is what the connection shows of it.
pub fn promise(store: Option<ChannelStore>, mut answer: Value, caller: Caller) -> Value {
    let (Some(store), true, Some(holder)) = (store, answer["status"] == "queued", answer["session_id"].as_str()) else {
        return answer;
    };
    let (holder, harness) = (holder.to_owned(), answer["holder_info"]["harness"].as_str().map(str::to_owned));
    let wake = patiently(move || {
        let mut ctx = mailbox::Context::now("resource".into()).map_err(|error| error.to_string())?;
        (ctx.session, ctx.mark) = (caller.session, caller.mark);
        lease_turn::enlist(&store, &holder, harness.as_deref(), &ctx)
    });
    let wake = wake.unwrap_or_else(|error| json!({"on": false, "error": error, "ask": "call resource_acquire again"}));
    answer["meanwhile"] = json!(lease_queue::meanwhile(wake["on"] == true));
    answer["wake"] = wake;
    answer
}

/// How a connection names the session behind it, if it does.
#[derive(Default)]
pub struct Caller {
    pub session: Option<String>,
    pub mark: Option<String>,
}

/// One lease request from a script on this host; works while herder is down.
pub fn named_lease(request: lease_queue::CompatibilityRequest) -> Value {
    let (resource, tell) = (request.resource().to_owned(), request.announce);
    let store = if tell { ChannelStore::from_env() } else { None };
    announce(store, &resource, lease_queue::compatibility(request))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lease_queue::{Entry, HolderInfo, Operation, apply};

    fn take(leases: &std::path::Path, mail: &ChannelStore, who: &str, id: &str, now: u64) -> Value {
        let info = HolderInfo { purpose: Some("live run".into()), ..Default::default() };
        let entry = Entry::new(who.into(), id.into(), 600, now).with_info(info);
        let answer = apply(leases, "chrome-maha", Operation::Acquire(entry), now);
        announce(Some(mail.clone()), "chrome-maha", answer)
    }

    #[test]
    fn taking_a_resource_writes_one_letter_and_the_next_caller_is_warned() {
        let dir = tempfile::tempdir().unwrap();
        let (leases, mail) = (dir.path().join("leases"), ChannelStore::new(dir.path().join("mail")));
        assert_eq!(take(&leases, &mail, "a", "q1", 100)["letter"]["seq"], 1);
        // Asking again, also after a heartbeat moved the expiry, writes nothing.
        apply(&leases, "chrome-maha", Operation::Heartbeat("a".into()), 300);
        assert_eq!(take(&leases, &mail, "a", "q2", 300)["letter"]["already"], true);
        let second = take(&leases, &mail, "b", "q3", 301);
        assert_eq!(second["status"], "queued");
        assert!(second["advice"].as_str().unwrap().contains("taken by a until"));
        assert!(second.get("letter").is_none());
        let posts = mail.read(&mail.topic_path(lease_queue::TOPIC).unwrap()).unwrap().posts;
        assert_eq!(posts.len(), 1);
        assert_eq!(serde_json::to_value(&posts[0]).unwrap()["tag"], "plan");
        let listed = lease_queue::peek(&leases, "chrome-maha", 302).unwrap();
        assert_eq!(listed["holder"]["session_id"], "a");
        assert_eq!(listed["queue"][0]["session_id"], "b");
        assert!(lease_queue::peek(&leases, "chrome-maha", 5000).is_none(), "expired leases are not listed");
        assert!(lease_queue::peek(&leases, "phone", 302).is_none());
    }

    #[test]
    fn the_fate_of_a_letter_is_named() {
        for (sent, told) in [
            (Ok(json!({"post": {"seq": 7}})), json!({"topic": "agents", "seq": 7})),
            (Err("idempotency_conflict".into()), json!({"topic": "agents", "already": true})),
            (Err("mailbox_slow".into()), json!({"unsent": "mailbox_slow"})),
        ] {
            assert_eq!(outcome(sent), told);
        }
    }

    #[test]
    fn an_unusable_mailbox_never_takes_the_lease_away() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mail"), "a file, not a directory").unwrap();
        let answer = take(&dir.path().join("leases"), &ChannelStore::new(dir.path().join("mail")), "a", "q1", 100);
        assert_eq!(answer["status"], "granted");
        assert!(answer["letter"]["unsent"].is_string());
    }
}
