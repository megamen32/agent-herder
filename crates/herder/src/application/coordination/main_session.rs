//! Main-session decisions and the mailbox transaction. No session is created here.
//! Rows must come from an authorized owner listing. A home is the resolved
//! project checkout or declared workspace; exclusions are projected by adapters.
use super::{
    channel::{
        address::{
            decide_role, find_project, renewal, standing, RoleRequest, Standing, COORDINATOR,
            TERM_MS,
        },
        decide_join, key_hash, parse_line, render_entry,
        session::canonical,
        validate_member, Channel, Entry, JoinDecision, Member, Outcome, Parsed,
    },
    channel_store::ChannelStore,
    mailbox_notice::is_letter,
};
use crate::application::{session_children::activity_ms, started_by::By};
use serde_json::Value;
use std::{collections::BTreeMap, io};

#[derive(Clone, Debug)]
pub struct SessionRow {
    pub session: String,
    pub by: By,
    pub home: Option<String>,
    pub last_activity: i64,
    pub archived: bool,
    pub stopped: bool,
    /// True for a child or multi-project chat, regardless of harness.
    pub excluded: bool,
    pub owner: Option<OwnerActivity>,
}

#[derive(Clone, Debug)]
pub struct OwnerActivity {
    last_at: i64,
    main_at: Option<i64>,
}

/// Only the actual owner-message stream may be supplied. Delivered mailbox
/// letters share its user role, so exclude them before looking at commands.
pub fn owner_activity(page: &Value) -> Option<OwnerActivity> {
    let rows = page["page"]["messages"]
        .as_array()
        .or_else(|| page["messages"].as_array())?;
    let messages = rows.iter().filter_map(|row| {
        let text = row["text"].as_str()?;
        if row["role"] != "user" || is_letter(text.trim_start()) {
            return None;
        }
        let at = i64::try_from(activity_ms(&row["timestamp"])?).ok()?;
        Some((at, text.split_whitespace().next() == Some("/main")))
    });
    let mut last_at = None;
    let mut main_at = None;
    for (at, command) in messages {
        last_at = Some(last_at.map_or(at, |last: i64| last.max(at)));
        if command {
            main_at = Some(main_at.map_or(at, |last: i64| last.max(at)));
        }
    }
    Some(OwnerActivity {
        last_at: last_at?,
        main_at,
    })
}

#[derive(Clone, Debug)]
pub struct Candidate {
    session: String,
    topic: String,
    last_activity: i64,
    owner: Option<OwnerActivity>,
}

pub fn candidates(rows: &[SessionRow], topics: &[(String, Channel)], now: i64) -> Vec<Candidate> {
    let mut out: BTreeMap<(String, String), Candidate> = BTreeMap::new();
    for row in rows {
        if row.by != By::Owner
            || row.archived
            || row.stopped
            || row.excluded
            || row.last_activity > now
            || now.saturating_sub(row.last_activity) >= TERM_MS
        {
            continue;
        }
        let Some(topic) = row
            .home
            .as_deref()
            .filter(|home| !home.contains(['/', '\\']))
            .and_then(|home| find_project(topics, home))
        else {
            continue;
        };
        let session = canonical(&row.session);
        if session.trim().is_empty() || session.len() > 256 || session.chars().any(char::is_control)
        {
            continue;
        }
        let candidate = Candidate {
            session: session.clone(),
            topic: topic.clone(),
            last_activity: row.last_activity,
            owner: row.owner.clone(),
        };
        out.entry((topic, session))
            .and_modify(|old| {
                if candidate.last_activity > old.last_activity {
                    *old = candidate.clone();
                }
            })
            .or_insert(candidate);
    }
    out.into_values().collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Keep,
    Renew {
        member: String,
    },
    Assign {
        member: String,
        session: String,
        explicit: bool,
        reason: &'static str,
    },
}

fn member(channel: &Channel, session: &str) -> Option<String> {
    let mut known = channel.members.iter().filter(|(_, row)| {
        row.session
            .as_deref()
            .is_some_and(|bound| !bound.is_empty() && canonical(bound) == session)
    });
    if let Some((id, _)) = known.next() {
        return (known.next().is_none() && validate_member(id).is_ok() && id != COORDINATOR)
            .then(|| id.clone());
    }
    let id = format!("main-{}", key_hash(session));
    (!channel.members.contains_key(&id)).then_some(id)
}

/// Pure; the caller supplies candidates for one topic. Re-evaluated with the
/// freshly folded channel while applying, including a competing holder.
pub fn decide(channel: &Channel, candidates: &[Candidate], now: i64) -> Decision {
    decide_with_coverage(channel, candidates, now, true)
}

/// Unknown competing sources are not evidence of a single candidate.
/// An actual owner command and activity of a live holder still work.
pub fn decide_with_coverage(
    channel: &Channel,
    candidates: &[Candidate],
    now: i64,
    complete: bool,
) -> Decision {
    let role = channel.addresses.get(COORDINATOR);
    let known_at = role.map_or(0, |role| role.at_ms);
    let options: Vec<_> = candidates
        .iter()
        .filter_map(|c| member(channel, &c.session).map(|id| (c, id)))
        .collect();
    let assign = |(c, id): &(&Candidate, String), explicit, reason| Decision::Assign {
        session: c.session.clone(),
        member: id.clone(),
        explicit,
        reason,
    };
    let mut commands: Vec<_> = options
        .iter()
        .filter_map(|item| {
            let at = item.0.owner.as_ref()?.main_at?;
            (at > known_at && at <= now).then_some((at, item))
        })
        .collect();
    commands.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    if let Some((at, item)) = commands.first() {
        if commands.get(1).is_none_or(|(other, _)| other < at) {
            return assign(item, true, "owner_main");
        }
        return Decision::Keep;
    }
    if let Some(role) = role {
        if standing(role, now) == Standing::Live {
            if let Some((_, id)) = options
                .iter()
                .find(|(c, id)| role.holder.as_ref() == Some(id) && c.last_activity > role.at_ms)
            {
                return Decision::Renew { member: id.clone() };
            }
            return Decision::Keep;
        }
    }
    if !complete || options.len() != candidates.len() {
        return Decision::Keep;
    }
    let eligible: Vec<_> = options
        .iter()
        .filter(|(_, id)| {
            !role
                .and_then(|role| role.released.get(id))
                .is_some_and(|at| now.saturating_sub(*at) < TERM_MS)
        })
        .collect();
    match eligible.as_slice() {
        [] => Decision::Keep,
        [only] => assign(only, false, "only_active_owner_session"),
        many => {
            // Missing or tied owner timestamps establish no winner.
            let mut ranked: Vec<_> = many
                .iter()
                .filter_map(|item| Some((item.0.owner.as_ref()?.last_at, *item)))
                .collect();
            if ranked.len() != many.len() {
                return Decision::Keep;
            }
            ranked.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
            if ranked[0].0 > ranked[1].0 && ranked[0].0 <= now {
                assign(ranked[0].1, false, "latest_owner_message")
            } else {
                Decision::Keep
            }
        }
    }
}

fn stamp(line: &str, reason: &str) -> String {
    if let Parsed::Entry(Entry::Address(mut address)) = parse_line(line) {
        address.via = Some("herder".into());
        address.reason = Some(reason.into());
        return render_entry(&Entry::Address(address));
    }
    line.to_owned()
}

fn transaction(
    channel: &Channel,
    topic: &str,
    rows: &[Candidate],
    now: i64,
    at: &str,
    new_id: &str,
    complete: bool,
) -> Outcome<Decision> {
    let decision = decide_with_coverage(channel, rows, now, complete);
    let noop = || Outcome {
        line: None,
        result: Decision::Keep,
    };
    match &decision {
        Decision::Keep => noop(),
        Decision::Renew { member } => {
            let Some(line) = renewal(channel, COORDINATOR, member, now, at, true) else {
                return noop();
            };
            Outcome {
                line: Some(stamp(&line, "session_activity")),
                result: decision,
            }
        }
        Decision::Assign {
            member,
            session,
            explicit,
            reason,
        } => {
            let mut lines = Vec::new();
            if !channel.members.contains_key(member) {
                let join = Member {
                    from: member.clone(),
                    session: Some(session.clone()),
                    via: Some("herder".into()),
                    at: Some(at.into()),
                    ..Member::default()
                };
                match decide_join(channel, join) {
                    Ok(JoinDecision::Append(line)) => lines.push(line),
                    _ => return noop(),
                }
            }
            let request = RoleRequest {
                topic,
                role: COORDINATOR,
                me: member,
                release: false,
                owner_said: explicit.then_some("/main"),
                names: vec![],
            };
            let Ok(role) = decide_role(channel, request, now, at, new_id) else {
                return noop();
            };
            if role.holder.as_deref() != Some(member.as_str()) || role.lines.is_empty() {
                return noop();
            }
            lines.extend(role.lines.iter().map(|line| stamp(line, reason)));
            if channel
                .addresses
                .get(COORDINATOR)
                .and_then(|role| role.holder.as_deref())
                != Some(member.as_str())
            {
                lines.push(render_entry(&Entry::MainNotice(
                    super::channel::main_notice::Event::Create {
                        id: new_id.into(),
                        member: member.clone(),
                        session: session.clone(),
                    },
                )));
            }
            Outcome {
                line: Some(lines.join("\n")),
                result: decision,
            }
        }
    }
}

/// Existing channel log is the only role store. No notification or sweep is
/// started by this operation. The edge must have established owner scope.
pub fn apply(
    store: &ChannelStore,
    topic: &str,
    candidates: &[Candidate],
    now: i64,
    at: &str,
    new_id: &str,
) -> io::Result<Decision> {
    apply_with_coverage(store, topic, candidates, now, at, new_id, true)
}

pub fn apply_with_coverage(
    store: &ChannelStore,
    topic: &str,
    candidates: &[Candidate],
    now: i64,
    at: &str,
    new_id: &str,
    complete: bool,
) -> io::Result<Decision> {
    let Some(path) = store.topic_path(topic) else {
        return Ok(Decision::Keep);
    };
    let rows: Vec<_> = candidates
        .iter()
        .filter(|c| {
            c.topic == topic
                && c.last_activity <= now
                && now.saturating_sub(c.last_activity) < TERM_MS
        })
        .cloned()
        .collect();
    store.transact(&path, |channel| {
        transaction(channel, topic, &rows, now, at, new_id, complete)
    })
}

#[cfg(test)]
#[path = "main_session_tests.rs"]
mod tests;

/// Explicit opt-in; a missing or malformed setting cannot enable role effects.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    on: bool,
    off: Vec<String>,
}
impl Settings {
    pub fn from_document(document: &Value) -> Self {
        let section = &document["mail"]["main_session"];
        if section["on"] != true {
            return Self::default();
        }
        let off = match &section["off"] {
            Value::Null => vec![],
            Value::Array(values) => {
                let Some(off) = values
                    .iter()
                    .map(|value| value.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                else {
                    return Self::default();
                };
                off
            }
            _ => return Self::default(),
        };
        Self { on: true, off }
    }
    pub fn active(&self) -> bool {
        self.on
    }
    pub fn enabled(&self, topic: &str) -> bool {
        self.on && !self.off.iter().any(|name| name == topic)
    }
    /// Read the existing settings document every round; never write it.
    pub fn load() -> Self {
        let Some(path) = crate::workflows::autopilot::settings::document_path() else {
            return Self::default();
        };
        crate::workflows::autopilot::settings::read_section(&path, "mail")
            .ok()
            .map_or_else(Self::default, |mail| {
                Self::from_document(&serde_json::json!({"mail":mail}))
            })
    }
}
