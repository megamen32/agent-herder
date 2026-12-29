//! Pure FIFO queue decisions over lease entries (no I/O).

use super::types::*;
use crate::{application::coordination::channel::session::split, domain::lease_holder::HolderInfo};
use serde_json::{Value, json};
use std::collections::HashSet;

/// How long an agent keeps its place while it works on something else.
const PATIENCE: u64 = 24 * 3600;
/// How long a resource is kept for an agent whose turn came. An agent that is
/// gone holds up the next one no longer than this.
pub(super) const OFFER: u64 = 900;

impl Entry {
    /// Entry of a release owner: its harness, host and pid are the holder info.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn for_owner(
        owner: &super::super::project_release_bridge::ReleaseOwner,
        id: String,
        ttl: u64,
        now: u64,
    ) -> Self {
        Self::new(owner.native_session_id.clone(), id, ttl, now).with_info(HolderInfo {
            purpose: None,
            harness: Some(owner.harness.clone()),
            host: Some(owner.host_id.clone()),
            // No pid: the canonical release claim outlives the process, so a
            // dead pid must not drop this entry from the queue on its own.
            pid: None,
        })
    }
    pub fn with_info(mut self, info: HolderInfo) -> Self {
        self.info = Some(info).filter(|i| !i.is_empty());
        self
    }
    pub fn new(session: String, id: String, ttl: u64, now: u64) -> Self {
        Self {
            queue_id: id,
            session_id: session,
            enqueued_at: now,
            ttl,
            heartbeat_at: None,
            granted_at: None,
            attempts: 0,
            retry_at: None,
            patient: false,
            offered: false,
            info: None,
            until: None,
        }
    }
    pub fn until(mut self, until: Option<String>) -> Self {
        self.until = until;
        self
    }
    pub fn patient(mut self) -> Self {
        self.patient = true;
        self
    }
    /// The holder is at work: from now on its own TTL counts.
    fn seen(&mut self, now: u64) {
        self.offered = false;
        self.heartbeat_at = Some(now);
    }
    /// Its session asks for the resource once more. Taking an offered turn starts
    /// the TTL. An agent prolongs what it has, never shortens it. Release tooling
    /// asks again only to find its place.
    fn asked_again(&mut self, asked: Entry, now: u64) {
        let prolongs = asked.patient && now.saturating_add(asked.ttl) > self.expiry();
        self.until = asked.until.or(self.until.take());
        if self.offered || prolongs || (asked.patient && self.granted_at.is_none()) {
            self.ttl = asked.ttl;
            self.info = asked.info.or(self.info.take());
            self.seen(now);
        }
    }
    fn lasts(&self) -> u64 {
        match (self.offered, self.granted_at) {
            (true, _) => OFFER,
            (false, None) if self.patient => self.ttl.max(PATIENCE),
            _ => self.ttl,
        }
    }
    pub(super) fn expiry(&self) -> u64 {
        self.heartbeat_at
            .or(self.granted_at)
            .unwrap_or(self.enqueued_at)
            .saturating_add(self.lasts())
    }
    /// Wait to the reservation (the offer for a patient waiter), not proof
    /// the caller resumed. Old holders without a grant time and inconsistent
    /// timestamps cannot establish a duration.
    fn queue_wait_seconds(&self, position: usize, now: u64) -> Option<u64> {
        match (position, self.granted_at) {
            (0, Some(granted)) if granted <= now => granted.checked_sub(self.enqueued_at),
            (position, None) if position > 0 => now.checked_sub(self.enqueued_at),
            _ => None,
        }
    }
    pub(super) fn view(&self, position: usize, now: u64) -> Value {
        json!({"session_id": self.session_id, "queue_id": self.queue_id, "position": position,
            "ahead": position, "ttl": self.ttl, "expires_at": self.expiry(), "heartbeat_at": self.heartbeat_at, "offered": self.offered,
            "notification_pending": self.retry_at.is_some(), "notification_attempts":self.attempts, "age_seconds": now.saturating_sub(self.granted_at.unwrap_or(self.enqueued_at)),
            "queue_wait_seconds": self.queue_wait_seconds(position, now), "holder_info": self.info, "until": self.until})
    }
}

/// One holder under two spellings: a mail notice tells its reader an id with a
/// code (`id~code`), and both stand for the same agent.
fn same(a: &str, b: &str) -> bool {
    split(a).0 == split(b).0
}

impl Queue {
    /// Fail open for dead holders: drop entries whose process is gone instead
    /// of waiting out the TTL. Returns what was dropped, for the response.
    pub(super) fn reap(&mut self, orphaned: &dyn Fn(&Entry) -> bool, now: u64) -> Vec<Value> {
        let mut reaped = Vec::new();
        if self.holder.as_ref().is_some_and(orphaned) {
            reaped.extend(self.holder.take().map(|e| e.view(0, now)));
        }
        self.waiting.retain(|e| {
            let dead = orphaned(e);
            if dead {
                reaped.push(e.view(1, now));
            }
            !dead
        });
        reaped
    }
    pub(super) fn advance(&mut self, now: u64) {
        self.holder = self.holder.take().filter(|e| e.expiry() > now);
        let mut ids = HashSet::new();
        let mut sessions = HashSet::new();
        if let Some(e) = &self.holder {
            ids.insert(e.queue_id.clone());
            sessions.insert(split(&e.session_id).0.to_owned());
        }
        self.waiting.retain(|e| {
            e.expiry() > now
                && ids.insert(e.queue_id.clone())
                && sessions.insert(split(&e.session_id).0.to_owned())
        });
        if self.holder.is_none()
            && let Some(mut e) = self.waiting.pop_front()
        {
            e.granted_at = Some(now);
            e.heartbeat_at = Some(now);
            e.retry_at = Some(now);
            e.offered = e.patient;
            self.holder = Some(e);
        }
    }
    fn release(&mut self, session: &str, queue_id: Option<&str>, now: u64) -> Value {
        if self.holder.as_ref().is_some_and(|e| {
            same(&e.session_id, session) && queue_id.is_none_or(|id| e.queue_id == id)
        }) {
            self.holder = None;
            self.advance(now);
            return json!({"status":"released"});
        }
        let before = self.waiting.len();
        self.waiting.retain(|e| !same(&e.session_id, session) || queue_id.is_some_and(|id| e.queue_id != id));
        if queue_id.is_some() && self.waiting.len() == before {
            return json!({"status":"absent"});
        }
        json!({"status":"released"})
    }
    pub(super) fn run(&mut self, op: Operation, now: u64) -> Value {
        self.advance(now);
        match op {
            Operation::Acquire(mut entry) => {
                if entry.ttl == 0 || entry.session_id.is_empty() || entry.queue_id.is_empty() {
                    return json!({"error":"invalid_lease_request"});
                }
                if let Some((pos, e)) = self
                    .holder
                    .iter_mut()
                    .chain(&mut self.waiting)
                    .enumerate()
                    .find(|(_, e)| same(&e.session_id, &entry.session_id))
                {
                    e.asked_again(entry, now);
                    let mut result = disposition(e, pos, now);
                    if pos > 0 {
                        result["held_by"] = json!(self.holder.as_ref().map(|h| h.view(0, now)));
                    }
                    return result;
                }
                if self.holder.is_none() {
                    entry.granted_at = Some(now);
                    let result = disposition(&entry, 0, now);
                    self.holder = Some(entry);
                    result
                } else {
                    let mut result = disposition(&entry, self.waiting.len() + 1, now);
                    // A refused caller must see who it is waiting for.
                    result["held_by"] = json!(self.holder.as_ref().map(|e| e.view(0, now)));
                    self.waiting.push_back(entry);
                    result
                }
            }
            Operation::Release(session) => self.release(&session, None, now),
            Operation::ReleaseExact(session, queue_id) => {
                self.release(&session, Some(&queue_id), now)
            }
            Operation::Lift(session, queue_id, until) => {
                // Its holder may have named another condition since the look.
                if self.holder.as_ref().is_some_and(|holder| holder.until.as_deref() == Some(until.as_str())) {
                    self.release(&session, Some(&queue_id), now)
                } else {
                    json!({"status":"absent"})
                }
            }
            Operation::Renew(session, ttl) => {
                if let Some(e) = &mut self.holder
                    && same(&e.session_id, &session)
                {
                    e.ttl = ttl;
                    e.seen(now);
                    disposition(e, 0, now)
                } else {
                    json!({"status":"absent"})
                }
            }
            Operation::Heartbeat(session) => {
                if let Some((pos, e)) = self
                    .holder
                    .iter_mut()
                    .chain(&mut self.waiting)
                    .enumerate()
                    .find(|(_, e)| same(&e.session_id, &session))
                {
                    e.seen(now);
                    disposition(e, pos, now)
                } else {
                    json!({"status":"absent"})
                }
            }
            Operation::Cancel(id) => {
                self.waiting.retain(|e| e.queue_id != id);
                json!({"status":"cancelled"})
            }
            Operation::Status => json!({"holder":self.holder.as_ref().map(|e|e.view(0,now)),
                "queue":self.waiting.iter().enumerate().map(|(i,e)| e.view(i+1,now)).collect::<Vec<_>>() }),
            Operation::TakeNotification(id) => {
                if let Some(e) = &mut self.holder
                    && e.queue_id == id
                    && e.retry_at.is_some_and(|t| t <= now)
                {
                    e.attempts = e.attempts.saturating_add(1);
                    e.retry_at = Some(now.saturating_add(30));
                    return json!({"grant":e});
                }
                Value::Null
            }
            Operation::Confirm(id) => {
                if let Some(e) = &mut self.holder
                    && e.queue_id == id
                {
                    e.retry_at = None;
                }
                Value::Null
            }
        }
    }
}

pub(super) fn disposition(e: &Entry, pos: usize, now: u64) -> Value {
    let mut result = e.view(pos, now);
    result["status"] = json!(if pos == 0 { "granted" } else { "queued" });
    result
}

/// The queue operation behind `resource_acquire`.
pub fn acquire_op(
    holder: &str,
    ttl: Option<u64>,
    info: Option<&HolderInfo>,
    until: Option<&str>,
    now: std::time::Duration,
) -> Operation {
    let id = format!("q-{}-{}", std::process::id(), now.as_nanos());
    let until = until.and_then(super::hold::Until::parse).map(|until| until.to_string());
    let ttl = ttl.unwrap_or(if until.is_some() { super::hold::TTL } else { 300 });
    let entry = Entry::new(holder.to_owned(), id, ttl, now.as_secs()).patient().until(until);
    Operation::Acquire(info.cloned().map_or(entry.clone(), |i| entry.with_info(i)))
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    #[test]
    fn notice_spelling_preserves_the_existing_fifo_position() {
        let mut q = Queue::default();
        q.run(Operation::Acquire(Entry::new("agent".into(), "first".into(), 300, 10)), 10);
        q.run(Operation::Acquire(Entry::new("other".into(), "second".into(), 300, 11)), 11);
        q.run(Operation::Acquire(Entry::new("agent~0123456789abcdef".into(), "retry".into(), 300, 12)), 12);
        q.reap(&|_| false, 12);
        let view = q.run(Operation::Status, 12);
        assert_eq!(view["holder"]["queue_id"], "first");
        assert_eq!(view["queue"].as_array().unwrap().len(), 1);
        assert_eq!(view["queue"][0]["queue_id"], "second");
    }

    #[test]
    fn invalid_notice_suffix_does_not_alias_a_holder() {
        assert!(!same("agent", "agent~not-a-code"));
        assert!(same("agent", "agent~0123456789abcdef"));
    }
}
