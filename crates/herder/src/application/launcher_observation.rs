//! One reducer per supervisor. Feed the reconciled inventory, never a partial
//! provider page, to poll. Permission discovery can run independently.
use self::{Action::*, Owner::*, Route::*};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[cfg(test)]
mod tests;

type Session = (String, String);

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Action {
    Created,
    Changed,
    Deleted,
}

/// Shared publication for wait and resource subscribers. Invalidate the list
/// once per nonempty batch; notify the session and optionally its messages.
#[derive(Debug)]
pub struct Transition {
    pub session: Session,
    pub action: Action,
    pub source: String,
    pub messages: bool,
}

/// A batch is one native event or the whole diff from one poll.
pub fn resources(batch: &[Transition]) -> Vec<String> {
    let Some(first) = batch.first() else {
        return vec![];
    };
    let component = |value: &str| {
        let mut path = String::new();
        for b in value.bytes() {
            if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
                path.push(b as char);
            } else {
                path.push_str(&format!("%{b:02X}"));
            }
        }
        path
    };
    let mut uris = vec![];
    let root = "herder://sessions";
    if first.source != "poll" {
        uris.push(root.to_owned());
    }
    for change in batch {
        let (provider, id) = &change.session;
        let uri = format!("{root}/{}/{}", component(provider), component(id));
        uris.push(uri.clone());
        if change.messages {
            uris.push(format!("{uri}/messages"));
        }
    }
    if first.source == "poll" {
        uris.push(root.to_owned());
    }
    uris
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Owner {
    Launcher,
    Fallback,
    Disabled,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    Forward,
    Schedule,
    Hold,
    Ignore,
}

#[derive(Default)]
pub struct State {
    snapshot: Option<Vec<Value>>,
    recent: HashMap<Session, u64>,
    spans: HashMap<Session, String>,
    scheduled: HashSet<Session>,
}

/// Instructions refer to the original event, including its evidence and time.
/// Always refresh adapter health/resources, even without a session change.
pub struct Native {
    pub connected: bool,
    pub record_completion: bool,
    pub observe_permission: bool,
    pub observe_compact: bool,
    pub route: Route,
    pub clear_resume: bool,
    pub turn: Option<String>,
    pub change: Option<Transition>,
}

type Permission = (String, String, String, Option<String>);

/// No guessing from the first pending request on an ID-less event.
pub fn notice_key(host: &str, provider: &str, event: &Value) -> Option<Permission> {
    if event["kind"] != "permission.requested" {
        return None;
    }
    let session = event["sessionId"].as_str().filter(|s| !s.is_empty())?;
    let id = event["permissionId"].as_str().filter(|s| !s.is_empty())?;
    Some((
        host.into(),
        provider.into(),
        session.into(),
        Some(id.into()),
    ))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scan {
    Initial,
    Partial,
    Late,
}

/// Per provider. The fast active list and the normal refresh share Late.
#[derive(Default)]
pub struct Permissions {
    pub initial_done: bool,
    seen: HashSet<Permission>,
    pending: HashMap<Scan, HashSet<Permission>>,
    claimed: HashSet<Permission>,
}

impl Permissions {
    /// Indices to recheck against live permission state, never delivery authority.
    pub fn scan(mut self, scan: Scan, rows: &[Value]) -> (Self, Vec<usize>) {
        if scan == Scan::Partial
            || self.pending.contains_key(&scan)
            || (scan == Scan::Initial && self.initial_done)
        {
            return (self, vec![]);
        }
        let mut current = HashSet::new();
        let mut batch = HashSet::new();
        let mut indices = vec![];
        for (i, row) in rows.iter().enumerate() {
            if row["needsPermission"] != true && row["status"] != "needs_input" {
                continue;
            }
            let Some((provider, id)) = key(row) else {
                continue;
            };
            let host = row["hostId"].as_str().unwrap_or_default();
            let k = (
                host.into(),
                provider,
                id,
                row["permissionDetails"]["id"].as_str().map(str::to_owned),
            );
            current.insert(k.clone());
            if !self.seen.contains(&k) && batch.insert(k) {
                indices.push(i);
            }
        }
        if scan == Scan::Late {
            self.seen.retain(|k| current.contains(k));
        }
        if !batch.is_empty() || scan == Scan::Initial {
            self.pending.insert(scan, batch);
        }
        (self, indices)
    }

    pub fn finish(mut self, scan: Scan, complete: bool) -> Self {
        if let Some(keys) = self.pending.remove(&scan)
            && complete
        {
            self.seen.extend(keys);
            self.initial_done |= scan == Scan::Initial;
        }
        self
    }

    /// Both sources enter here after exact target/request revalidation.
    /// Keep ambiguous POSTs claimed; only definitive non-delivery allows retry.
    pub fn claim(mut self, k: Permission) -> (Self, bool) {
        let deliver = k.3.as_ref().is_some_and(|id| !id.is_empty()) && self.claimed.insert(k);
        (self, deliver)
    }

    pub fn rejected(mut self, k: &Permission) -> Self {
        self.claimed.remove(k);
        self
    }
}

fn key(row: &Value) -> Option<Session> {
    Some((row["harness"].as_str()?.into(), row["id"].as_str()?.into()))
}

fn differs(old: &Value, new: &Value) -> bool {
    [
        "status",
        "title",
        "cwd",
        "lastActivity",
        "model",
        "needsPermission",
        "messageCount",
        "lastMessage",
        "permissionDetails",
    ]
    .iter()
    .any(|field| old[*field] != new[*field])
}

impl State {
    pub fn poll(mut self, rows: &[Value], now_ms: u64) -> (Self, Vec<Transition>) {
        self.recent
            .retain(|_, at| now_ms.saturating_sub(*at) <= 7500);
        let Some(previous) = self.snapshot.replace(rows.to_vec()) else {
            return (self, vec![]);
        };
        let mut before = HashMap::new();
        let mut order = vec![];
        for row in &previous {
            if let Some(id) = key(row)
                && before.insert(id.clone(), row).is_none()
            {
                order.push(id);
            }
        }
        let mut changes = vec![];
        let mut publish = |session, action| {
            if !self.recent.contains_key(&session) {
                changes.push(Transition {
                    session,
                    action,
                    source: "poll".into(),
                    messages: true,
                });
            }
        };
        let mut after = HashMap::new();
        let mut current = vec![];
        for row in rows {
            if let Some(id) = key(row)
                && after.insert(id.clone(), row).is_none()
            {
                current.push(id);
            }
        }
        for id in current {
            match before.remove(&id) {
                None => publish(id, Created),
                Some(old) if differs(old, after[&id]) => publish(id, Changed),
                _ => {}
            }
        }
        for id in order {
            if before.contains_key(&id) {
                publish(id, Deleted);
            }
        }
        (self, changes)
    }

    pub fn native(
        mut self,
        provider: &str,
        event: &Value,
        now_ms: u64,
        owner: Owner,
    ) -> (Self, Native) {
        let kind = event["kind"].as_str().unwrap_or_default();
        let connected = kind != "process.disconnected";
        let mut out = Native {
            connected,
            record_completion: !event["completionState"].is_null(),
            observe_permission: false,
            observe_compact: false,
            route: Ignore,
            clear_resume: false,
            turn: None,
            change: None,
        };
        let Some(id) = event["sessionId"].as_str().filter(|s| !s.is_empty()) else {
            if !connected && owner == Launcher {
                out.route = Forward;
            }
            return (self, out);
        };
        let session = (provider.to_owned(), id.to_owned());
        let native_type = event["nativeType"].as_str().filter(|s| !s.is_empty());
        out.observe_permission = kind == "permission.requested"
            || matches!(
                native_type,
                Some("item/tool/requestUserInput" | "agentMessage/questions" | "turn/completed")
            );
        out.observe_compact = true;
        let stop = &event["data"]["automationStop"];
        let held = ["id", "at", "reason"].iter().all(|k| stop[*k].is_string());
        out.clear_resume =
            held || matches!(kind, "turn.started" | "turn.completed" | "session.deleted");
        if out.clear_resume {
            self.scheduled.remove(&session);
        }
        if held {
            out.route = Hold;
            out.change = Some(Transition {
                session,
                action: Changed,
                source: "supervisor".into(),
                messages: true,
            });
            return (self, out);
        }
        out.route = match owner {
            Launcher => Forward,
            Fallback if kind == "turn.failed" && self.scheduled.insert(session.clone()) => Schedule,
            _ => Ignore,
        };
        out.turn = self.receipt(&session, kind, &event["data"]);
        self.recent.insert(session.clone(), now_ms);
        out.change = Some(Transition {
            session,
            action: match kind {
                "session.created" => Created,
                "session.deleted" => Deleted,
                _ => Changed,
            },
            source: format!("native:{provider}:{}", native_type.unwrap_or(kind)),
            messages: matches!(kind, "message.updated" | "turn.completed" | "turn.failed"),
        });
        (self, out)
    }

    fn receipt(&mut self, session: &Session, kind: &str, data: &Value) -> Option<String> {
        let (provider, id) = session;
        if !provider.as_bytes().first()?.is_ascii_lowercase()
            || !provider
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            || id.encode_utf16().count() > 512
        {
            return None;
        }
        let exact = data["turnId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let turn = match kind {
            "turn.started" => {
                let span = data["nativeEventId"].as_str().filter(|s| !s.is_empty());
                if let Some(span) = span {
                    self.spans.insert(session.clone(), span.into());
                }
                exact.or_else(|| span.map(str::to_owned))
            }
            "turn.completed" | "turn.failed" => exact.or(self.spans.remove(session)),
            _ => None,
        };
        turn.filter(|s| s.encode_utf16().count() <= 256)
    }
}
