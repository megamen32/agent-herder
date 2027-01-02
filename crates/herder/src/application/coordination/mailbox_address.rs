//! Role and alias addresses at the mailbox edge: a join that takes a role,
//! renewals while a holder works, letters copied from `role@project` into the
//! project's topic, and the answers that say where a letter went. The decisions
//! are pure; reads and writes are the thin functions at the bottom.

use super::{
    channel::{
        Channel, Code, Entry, JoinDecision, Kind, MAX_TEXT_BYTES, Member, Outcome, Post, PostDecision, PostInput,
        Tag, Wake, decide_join, decide_post_for, due_wakes, key_hash, render_entry,
        session::canonical,
        address::{
            Address, AddressKind, COORDINATOR, RoleDecision, RoleRequest, RoleStatus, Standing, decide_aliases,
            decide_role, find_project, normal_name, parse_address, renewal, role_of, standing,
        },
    },
    channel_store::ChannelStore,
    mailbox::Context,
    newcomers,
};
use serde_json::{Map, Value, json};
use std::{collections::{BTreeMap, BTreeSet}, io, time::SystemTime};

/// Time stamps of topic files seen by the forward pass.
pub type Stamps = std::collections::HashMap<String, (u64, Option<SystemTime>)>;

/// What a join may say beside the member itself.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinExtras {
    pub role: Option<String>,
    pub owner_said: Option<String>,
    pub release: bool,
    pub project_names: Vec<String>,
    pub aliases: Option<Vec<String>>,
}

const ASK: &str = "Only the owner replaces a live holder. If the owner said so, repeat this call with ownerSaid quoting the owner's words.";

fn status_name(status: RoleStatus) -> &'static str {
    match status {
        RoleStatus::Taken => "taken",
        RoleStatus::Renewed => "renewed",
        RoleStatus::Released => "released",
        RoleStatus::Held => "held",
        RoleStatus::Unchanged => "unchanged",
    }
}

fn standing_name(standing: Standing) -> &'static str {
    match standing {
        Standing::Live => "live",
        Standing::Lapsed => "lapsed",
        Standing::Empty => "empty",
    }
}

fn role_json(decision: &RoleDecision) -> Value {
    let mut role = json!({
        "status": status_name(decision.status),
        "holder": decision.holder,
        "until": decision.until_ms.map(super::timestamp),
    });
    if decision.status == RoleStatus::Held {
        role["ask"] = json!(ASK);
    }
    role
}

/// The whole result of a join: the member line, the role and alias lines, all for one write.
pub fn join_outcome(
    channel: &Channel,
    topic: &str,
    member: Member,
    extras: &JoinExtras,
    ctx: &Context,
) -> Outcome<Result<Value, Code>> {
    let me = member.from.clone();
    let mut lines = Vec::new();
    let mut fields = Map::new();
    match decide_join(channel, member) {
        Ok(JoinDecision::Append(line)) => {
            lines.push(line);
            fields.insert("joined".into(), json!(true));
        }
        Ok(JoinDecision::Unchanged) => {
            fields.insert("joined".into(), json!(false));
        }
        Err(code) => return Outcome { line: None, result: Err(code) },
    }
    if let Some(role) = &extras.role {
        let request = RoleRequest {
            topic,
            role,
            me: &me,
            release: extras.release,
            owner_said: extras.owner_said.as_deref(),
            names: extras.project_names.clone(),
        };
        match decide_role(channel, request, ctx.now_ms, &ctx.at, &ctx.new_id) {
            Ok(decision) => {
                fields.insert("role".into(), role_json(&decision));
                lines.extend(decision.lines);
            }
            Err(code) => return Outcome { line: None, result: Err(code) },
        }
    }
    if let Some(aliases) = &extras.aliases {
        let (alias_lines, taken) = decide_aliases(channel, &me, aliases, ctx.now_ms, &ctx.at);
        lines.extend(alias_lines);
        if !taken.is_empty() {
            fields.insert("aliasesTaken".into(), json!(taken));
        }
    }
    Outcome {
        line: (!lines.is_empty()).then(|| lines.join("\n")),
        result: Ok(Value::Object(fields)),
    }
}

/// The renewal lines for every role `me` holds in one topic.
pub fn renewal_lines(channel: &Channel, me: &str, now_ms: i64, at: &str, in_topic: bool) -> Vec<String> {
    channel
        .addresses
        .iter()
        .filter(|(_, address)| address.kind == AddressKind::Role && address.holder.as_deref() == Some(me))
        .filter_map(|(role, _)| renewal(channel, role, me, now_ms, at, in_topic))
        .collect()
}

/// Every role of a topic and where it stands: holder, term, state and letters waiting.
pub fn roles_json(channel: &Channel, now_ms: i64) -> Value {
    let roles: Map<String, Value> = channel
        .addresses
        .iter()
        .filter(|(_, address)| address.kind == AddressKind::Role)
        .map(|(name, address)| {
            let row = json!({
                "holder": address.holder,
                "until": address.until_ms.map(super::timestamp),
                "state": standing_name(standing(address, now_ms)),
                "waiting": address.waiting.len(),
            });
            (name.clone(), row)
        })
        .collect();
    Value::Object(roles)
}

/// A letter copied into another topic: who wrote it, to which roles there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Forward {
    pub target: String,
    pub author: String,
    pub text: String,
    pub tag: Option<Tag>,
    pub to: Vec<String>,
    pub audience: Option<Vec<String>>,
    pub nonce: String,
    /// The live holder, when the letter names it directly and it surely has the letter.
    pub given_to: Option<String>,
}

/// The live holder of the role in the target topic, when the source letter names it directly.
fn live_holder_named(target: &Channel, role: &str, post: &Post, now_ms: i64) -> Option<String> {
    target
        .addresses
        .get(&normal_name(role))
        .filter(|address| standing(address, now_ms) == Standing::Live)
        .and_then(|address| address.holder.clone())
        .filter(|holder| post.to.contains(holder))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handed {
    Yes,
    /// Its delivery in the source topic has no outcome yet.
    Pending,
    No,
}

/// Whether the session of `me` got a letter that names it, by the receipts of
/// the letter's own topic. Members of one session get it once, under one name.
fn handed(source: &Channel, me: &str, seq: u64, now_ms: i64) -> Handed {
    let session = |name: &str| {
        let session = source.members.get(name).and_then(|member| member.session.as_deref());
        session.filter(|session| !session.is_empty()).map(canonical)
    };
    let mine = session(me);
    let same = |name: &str| name == me || (mine.is_some() && session(name) == mine);
    let read = source.read.iter().any(|(name, read)| *read >= seq && same(name));
    let given = source.given.iter().any(|(name, given)| given.get(&seq) == Some(&true) && same(name));
    if read || given {
        return Handed::Yes;
    }
    let due = |wake: &Wake| same(&wake.member) && wake.letters.iter().any(|post| post.seq == seq);
    if due_wakes(source, now_ms).iter().any(due) { Handed::Pending } else { Handed::No }
}

/// The text of a copy: where it came from, and no longer than a letter may be.
fn copy_text(source: &str, post: &Post) -> String {
    let whole = format!("(Sent in topic {source}, letter #{})\n{}", post.seq, post.text);
    if whole.len() <= MAX_TEXT_BYTES {
        return whole;
    }
    let tail = format!("\n(cut here; the whole text is letter #{} in topic {source})", post.seq);
    let end = whole.floor_char_boundary(MAX_TEXT_BYTES - tail.len());
    format!("{}{tail}", &whole[..end])
}

/// The letters of one topic that must be copied into the project topic of their `role@project`.
pub fn forwards(source: &str, channel: &Channel, topics: &[(String, Channel)], now_ms: i64) -> Vec<Forward> {
    let mut out = Vec::new();
    for post in &channel.posts {
        let mut by_target: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for to in &post.to {
            // A screened cross-topic delivery names the exact member and
            // actual topic, never a role whose holder might change later.
            if let Some((member, target)) = to.rsplit_once('@')
                && post.audience.as_ref().is_some_and(|audience| audience.iter().any(|name| name == member))
            {
                if topics.iter().any(|(topic, _)| topic == target) {
                    by_target.entry(target.to_owned()).or_default().insert(member.to_owned());
                }
                continue;
            }
            let Some((role, project)) = parse_address(to) else {
                continue;
            };
            let Some(target) = find_project(topics, &project) else {
                continue;
            };
            by_target.entry(target).or_default().insert(role);
        }
        for (target, roles) in by_target {
            let there = topics.iter().find(|(topic, _)| *topic == target).map(|(_, channel)| channel);
            let named = |role: &String| there.and_then(|there| live_holder_named(there, role, post, now_ms));
            let holder = roles.iter().find_map(named);
            let given_to = match holder.as_deref().map(|holder| handed(channel, holder, post.seq, now_ms)) {
                // The wake line changes the file, so the outcome is looked at again.
                Some(Handed::Pending) => continue,
                Some(Handed::Yes) => holder,
                Some(Handed::No) | None => None,
            };
            out.push(Forward {
                target,
                // An address has no spaces, a hand-written name may.
                author: post.from.split_whitespace().collect::<Vec<_>>().join("-"),
                text: copy_text(source, post),
                tag: post.tag,
                given_to,
                to: roles.into_iter().collect(),
                audience: post.audience.clone(),
                nonce: format!("fwd:{}", &key_hash(&format!("{source}|{}", post.id))[..32]),
            });
        }
    }
    out
}

/// The copy of a forwarded letter, or nothing when the target already has it.
pub fn forward_outcome(channel: &Channel, forward: &Forward, now_ms: i64, at: &str, new_id: &str) -> Outcome<bool> {
    let input = PostInput {
        from: &forward.author,
        text: &forward.text,
        kind: Kind::Message,
        tag: forward.tag,
        to: forward.to.clone(),
        reply_to: None,
        paths: vec![],
        ttl_ms: None,
        nonce: Some(&forward.nonce),
        via: Some("forward"),
        verified: false,
    };
    match decide_post_for(channel, input, forward.audience.as_deref(), now_ms, at, new_id) {
        Ok(PostDecision::Append { post, line }) => {
            // `up_to` 0: only this letter is given, older ones still go out.
            let given = forward.given_to.as_ref().map(|holder| {
                render_entry(&Entry::Wake {
                    from: holder.clone(),
                    up_to: 0,
                    at_ms: now_ms,
                    failed: None,
                    unconfirmed: false,
                    given: vec![post.seq],
                })
            });
            let lines: Vec<String> = [Some(line), given].into_iter().flatten().collect();
            Outcome { line: Some(lines.join("\n")), result: true }
        }
        _ => Outcome { line: None, result: false },
    }
}

/// The topic a letter goes to: the first `role@project` that names a topic, else `agents`.
pub fn project_topic(topics: &[(String, Channel)], to: &[String]) -> String {
    to.iter()
        .filter_map(|address| parse_address(address))
        .find_map(|(_, project)| find_project(topics, &project))
        .unwrap_or_else(|| "agents".into())
}

fn row(written: &str, topic: &str, address: Option<&Address>, now_ms: i64) -> Value {
    let state = address.map_or(Standing::Empty, |a| standing(a, now_ms));
    let mut row = json!({
        "address": written,
        "topic": topic,
        "holder": address.and_then(|a| a.holder.clone()),
        "until": address.and_then(|a| a.until_ms).map(super::timestamp),
        "state": standing_name(state),
    });
    let note = match state {
        Standing::Lapsed => Some("its term is over; herder still gives the letter to it, and to the next one"),
        Standing::Empty => Some("nobody has this role now; the letter waits in the topic for the next one"),
        Standing::Live => None,
    };
    if let Some(note) = note {
        row["note"] = json!(note);
    }
    row
}

/// Where each addressed role is, for the writer of a letter.
pub fn address_rows(topics: &[(String, Channel)], here: &str, channel: &Channel, to: &[String], now_ms: i64) -> Vec<Value> {
    to.iter()
        .filter_map(|written| {
            if let Some((role, project)) = parse_address(written) {
                let Some(topic) = find_project(topics, &project) else {
                    let known: Vec<&String> = topics
                        .iter()
                        .filter(|(_, c)| c.addresses.get(COORDINATOR).is_some_and(|a| a.kind == AddressKind::Role))
                        .map(|(topic, _)| topic)
                        .collect();
                    return Some(json!({
                        "address": written,
                        "topic": null,
                        "holder": null,
                        "until": null,
                        "state": "unknown_project",
                        "note": "no topic has this project; the letter waits where it is",
                        "known": known,
                    }));
                };
                let found = topics.iter().find(|(name, _)| *name == topic).and_then(|(_, c)| c.addresses.get(&role));
                return Some(row(written, &topic, found, now_ms));
            }
            let role = role_of(channel, written)?;
            Some(row(written, here, channel.addresses.get(role), now_ms))
        })
        .collect()
}

pub(super) fn load_all(store: &ChannelStore, topics: &[String]) -> io::Result<Vec<(String, Channel)>> {
    topics
        .iter()
        .filter_map(|topic| store.topic_path(topic).map(|path| (topic.clone(), path)))
        .map(|(topic, path)| Ok((topic, store.read(&path)?)))
        .collect()
}

fn addressed_to(args: &Value) -> Vec<String> {
    args["to"]
        .as_array()
        .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

/// Fills in the topic of a letter that names none: the project of its `role@project`.
pub fn settle_topic(store: &ChannelStore, name: &str, args: &mut Value) -> io::Result<()> {
    if name != "mailbox_post" || args["topic"].as_str().is_some_and(|topic| !topic.is_empty()) {
        return Ok(());
    }
    let to = addressed_to(args);
    let topics = if to.iter().any(|address| address.contains('@')) {
        load_all(store, &store.topics()?)?
    } else {
        Vec::new()
    };
    args["topic"] = json!(project_topic(&topics, &to));
    Ok(())
}

/// The `addresses` answer of a post: where each role it names is.
pub fn post_addresses(store: &ChannelStore, here: &str, to: &[String], now_ms: i64) -> io::Result<Vec<Value>> {
    let topics = if to.iter().any(|address| address.contains('@')) {
        load_all(store, &store.topics()?)?
    } else {
        Vec::new()
    };
    let Some(path) = store.topic_path(here) else {
        return Ok(Vec::new());
    };
    let channel = store.read(&path)?;
    Ok(address_rows(&topics, here, &channel, to, now_ms))
}

/// Renews every role `me` holds, in every topic that has roles. Best effort for the caller.
pub fn renew_held(store: &ChannelStore, me: &str, topic: Option<&str>, now_ms: i64, at: &str) -> io::Result<()> {
    // Most callers hold nothing: they cost one look at the text, no fold and no lock.
    let holder = format!("\"holder\":{}", json!(me));
    for name in store.topics()? {
        let Some(path) = store.topic_path(&name) else {
            continue;
        };
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        if !raw.contains(&holder) {
            continue;
        }
        let in_topic = topic == Some(name.as_str());
        store.transact(&path, |channel| {
            let lines = renewal_lines(channel, me, now_ms, at, in_topic);
            Outcome {
                line: (!lines.is_empty()).then(|| lines.join("\n")),
                result: (),
            }
        })?;
    }
    Ok(())
}

/// Copies every letter of the topics that changed (all of them on a full scan) into
/// the project topic of its `role@project`. A copy is written once; a missing
/// project is tried again on the next full scan.
pub fn forward_letters(store: &ChannelStore, seen: &mut Stamps, full: bool, now_ms: i64) -> io::Result<()> {
    let topics = store.topics()?;
    let mut changed = Vec::new();
    for topic in &topics {
        let Some(path) = store.topic_path(topic) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let stamp = (meta.len(), meta.modified().ok());
        if full || seen.get(topic) != Some(&stamp) {
            changed.push((topic.clone(), path, stamp));
        }
    }
    let mut all: Option<Vec<(String, Channel)>> = None;
    for (topic, path, stamp) in changed {
        seen.insert(topic.clone(), stamp);
        let channel = store.read(&path)?;
        if !channel.posts.iter().any(|post| post.to.iter().any(|to| to.contains('@'))) {
            continue;
        }
        if all.is_none() {
            all = Some(load_all(store, &topics)?);
        }
        let others = all.as_deref().unwrap_or(&[]);
        let at = super::timestamp(now_ms);
        for forward in forwards(&topic, &channel, others, now_ms) {
            let Some(target) = store.topic_path(&forward.target) else {
                continue;
            };
            if !target.exists() {
                continue;
            }
            let new_id = format!("fwd-{}", &key_hash(&forward.nonce)[..16]);
            newcomers::introduce(store, &target, std::slice::from_ref(&forward.author), &at)?;
            store.transact(&target, |channel| forward_outcome(channel, &forward, now_ms, &at, &new_id))?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "mailbox_address_tests.rs"]
mod tests;
