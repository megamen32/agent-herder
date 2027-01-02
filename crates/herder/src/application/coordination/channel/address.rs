//! Addresses of a channel. A role (`coordinator@bezhands`) is one place that one
//! member holds for a term; an alias is an extra name of one member. Pure: the
//! fold rules, the decisions and the lookups. This is a convention, not
//! protection: ids are self-chosen, so holding a role gives no right that the
//! mailbox does not already give everyone.

use super::decide::{Code, PostDecision, PostInput, decide_post, validate_member};
use super::model::{Channel, Entry, Kind, Post};
use super::parse::render_entry;
use super::tag::Tag;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// How long a role term lasts from the moment it was taken or renewed.
pub const TERM_MS: i64 = 24 * 60 * 60 * 1000;
/// A holder renews a live term with less than this left, while it works.
const RENEW_BELOW_MS: i64 = 23 * 60 * 60 * 1000;
/// The role every project has; it needs no line to exist.
pub const COORDINATOR: &str = "coordinator";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AddressKind {
    #[default]
    Role,
    Alias,
}

/// One `address` line: who wrote it, and the state it sets for `name`. No
/// holder means the address is given up.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressLine {
    pub from: String,
    pub name: String,
    pub kind: AddressKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_said: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    #[serde(default)]
    pub at_ms: i64,
}

/// The folded state of one address: its holder and the letters it still owes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Address {
    pub kind: AddressKind,
    pub holder: Option<String>,
    pub until_ms: Option<i64>,
    /// When the current holder took it.
    pub since: Option<String>,
    pub at: Option<String>,
    pub at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Release by the holder, retained for the main-session cooldown.
    #[serde(skip)]
    pub released: BTreeMap<String, i64>,
    /// What people call the project this role belongs to.
    pub names: Vec<String>,
    /// Letters addressed to the role that nobody handled yet.
    pub waiting: BTreeSet<u64>,
    /// Letters the current holder was already told about.
    pub told: BTreeSet<u64>,
    /// Letters given to a holder whose term had ended.
    pub offered: BTreeSet<u64>,
}

/// Lower case, letters and digits only: `GPT Admin` is `gptadmin`. The owner
/// speaks Russian, so the coordinator has its Russian name as well.
pub fn normal_name(name: &str) -> String {
    let plain: String =
        name.chars().flat_map(char::to_lowercase).filter(|c| c.is_alphanumeric()).collect();
    if plain == "координатор" { COORDINATOR.into() } else { plain }
}

/// `role@project` as two normal names; `None` for a bare name or an empty half.
pub fn parse_address(address: &str) -> Option<(String, String)> {
    let (role, project) = address.rsplit_once('@')?;
    let (role, project) = (normal_name(role), normal_name(project));
    (!role.is_empty() && !project.is_empty()).then_some((role, project))
}

/// `role@project` written as the bare role when that project is this very topic.
pub fn local_to(channel: &Channel, topic: &str, to: &str) -> String {
    match parse_address(to) {
        Some((role, project)) if is_called(topic, channel, &project) => role,
        _ => to.to_owned(),
    }
}

/// Whether people call this topic's project `key` (a normal name).
fn is_called(topic: &str, channel: &Channel, key: &str) -> bool {
    let roles = channel.addresses.values().filter(|a| a.kind == AddressKind::Role);
    normal_name(topic) == key || roles.flat_map(|a| &a.names).any(|name| normal_name(name) == key)
}

/// The role a bare `to` names. `coordinator` always is one; others once a line declared them.
pub fn role_of<'a>(channel: &'a Channel, to: &'a str) -> Option<&'a str> {
    if to.contains('@') {
        return None;
    }
    let key = normal_name(to);
    if key == COORDINATOR {
        return Some(COORDINATOR);
    }
    channel
        .addresses
        .get_key_value(&key)
        .filter(|(_, address)| address.kind == AddressKind::Role)
        .map(|(name, _)| name.as_str())
}

/// The member a bare role or an alias resolves to. A member with that id wins over an alias.
pub fn holder_of(channel: &Channel, to: &str) -> Option<String> {
    if let Some(role) = role_of(channel, to) {
        return channel.addresses.get(role)?.holder.clone();
    }
    if to.contains('@') || channel.members.contains_key(to) {
        return None;
    }
    channel
        .addresses
        .get(&normal_name(to))
        .filter(|address| address.kind == AddressKind::Alias)
        .and_then(|address| address.holder.clone())
}

/// Where a role stands at `now_ms`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Live,
    Lapsed,
    Empty,
}

pub fn standing(address: &Address, now_ms: i64) -> Standing {
    match (&address.holder, address.until_ms) {
        (None, _) => Standing::Empty,
        (Some(_), Some(until)) if now_ms >= until => Standing::Lapsed,
        (Some(_), _) => Standing::Live,
    }
}

/// A line that cannot apply: no sender or name, or a role held without a term.
pub fn valid_line(line: &AddressLine) -> bool {
    let role_term_missing =
        line.kind == AddressKind::Role && line.holder.is_some() && line.until_ms.is_none();
    !line.from.trim().is_empty()
        && !normal_name(&line.name).is_empty()
        && !role_term_missing
        && line.holder.as_deref().is_none_or(|h| validate_member(h).is_ok())
}

fn holds(address: &Address, me: &str) -> bool {
    address.kind == AddressKind::Role && address.holder.as_deref() == Some(me)
}

fn held_mut<'a>(channel: &'a mut Channel, me: &str) -> impl Iterator<Item = &'a mut Address> {
    channel
        .addresses
        .values_mut()
        .filter(move |address| holds(address, me))
}

/// A letter addressed to a role waits there; the holder's own letters too, for the successor.
pub fn fold_post(channel: &mut Channel, post: &Post) {
    let roles: Vec<String> = {
        let known: &Channel = channel;
        post.to
            .iter()
            .filter_map(|to| role_of(known, to))
            .map(str::to_owned)
            .collect()
    };
    for role in roles {
        let address = channel.addresses.entry(role).or_default();
        address.waiting.insert(post.seq);
    }
    if let Some(answered) = post.reply_to {
        for address in held_mut(channel, &post.from) {
            address.waiting.remove(&answered);
        }
    }
}

/// A holder that read up to `up_to` has seen the letters waiting for it.
pub fn fold_read(channel: &mut Channel, me: &str, up_to: u64) {
    for address in held_mut(channel, me) {
        address.waiting.retain(|seq| *seq > up_to);
    }
}

/// A notice to the holder: what it covers is told; a notice that surely arrived
/// hands over the letters it carried, unless the holder's term had ended by then.
pub fn fold_wake(channel: &mut Channel, me: &str, up_to: u64, at_ms: i64, given: &[u64], sure: bool) {
    for address in held_mut(channel, me) {
        let covered: Vec<u64> = address.waiting.iter().copied().filter(|seq| *seq <= up_to).collect();
        address.told.extend(covered);
        if !sure {
            continue;
        }
        let lapsed = address.until_ms.is_some_and(|until| at_ms >= until);
        let handed: Vec<u64> = given.iter().copied().filter(|seq| address.waiting.contains(seq)).collect();
        for seq in handed {
            if lapsed {
                address.offered.insert(seq);
            } else {
                address.waiting.remove(&seq);
            }
        }
    }
}

/// Folds one address line. The last valid line wins, so there is one holder by construction.
/// An alias never takes the name of a role.
pub fn fold_address(channel: &mut Channel, line: AddressLine) {
    if line.kind == AddressKind::Alias && role_of(channel, &line.name).is_some() {
        return;
    }
    let slot = channel.addresses.entry(normal_name(&line.name)).or_default();
    let same = slot.holder.is_some() && slot.holder == line.holder;
    if normal_name(&line.name) == COORDINATOR && !same {
        channel.main_notice = None;
    }
    if line.kind == AddressKind::Role && line.holder.is_none()
        && slot.holder.as_deref() == Some(line.from.as_str())
    {
        slot.released.insert(line.from.clone(), line.at_ms);
    }
    if !same || line.via.is_some() {
        slot.via = line.via.clone();
        slot.reason = line.reason.clone();
    }
    let lapsed_before = slot.holder.is_some() && slot.until_ms.is_some_and(|until| line.at_ms >= until);
    if same {
        for seq in std::mem::take(&mut slot.offered) {
            slot.waiting.remove(&seq);
        }
        if lapsed_before {
            slot.told.clear();
        }
    } else {
        slot.told.clear();
        slot.offered.clear();
        slot.since = line.holder.as_ref().and(line.at.clone());
    }
    slot.kind = line.kind;
    slot.holder = line.holder;
    slot.until_ms = line.until_ms;
    slot.at = line.at;
    slot.at_ms = line.at_ms;
    if !line.names.is_empty() {
        slot.names = line.names;
    }
}

/// Whether a letter waits in a role `me` holds: `Some(told)`, all of those roles told it.
pub fn role_wait(channel: &Channel, me: &str, seq: u64) -> Option<bool> {
    let flags: Vec<bool> = channel
        .addresses
        .values()
        .filter(|address| holds(address, me) && address.waiting.contains(&seq))
        .map(|address| address.told.contains(&seq))
        .collect();
    (!flags.is_empty()).then(|| flags.iter().all(|told| *told))
}

/// Whether `me` holds a role with a letter waiting at or below `up_to`.
pub fn waits_upto(channel: &Channel, me: &str, up_to: u64) -> bool {
    channel
        .addresses
        .values()
        .any(|address| holds(address, me) && address.waiting.iter().any(|seq| *seq <= up_to))
}

/// Who asks for a role, and what they say about it.
pub struct RoleRequest<'a> {
    pub topic: &'a str,
    pub role: &'a str,
    pub me: &'a str,
    pub release: bool,
    pub owner_said: Option<&'a str>,
    pub names: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoleStatus {
    Taken,
    Renewed,
    Released,
    Held,
    Unchanged,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RoleDecision {
    pub status: RoleStatus,
    pub holder: Option<String>,
    pub until_ms: Option<i64>,
    /// Lines to append: the address line, and a letter to a replaced holder.
    pub lines: Vec<String>,
}

fn decided(status: RoleStatus, holder: Option<String>, until_ms: Option<i64>, lines: Vec<String>) -> RoleDecision {
    RoleDecision { status, holder, until_ms, lines }
}

/// What the holder must read to find its way back after being replaced by the owner's word.
fn takeover_text(me: &str, old: &str, role: &str, topic: &str, said: &str) -> String {
    format!(
        "{me} took the place of {role} in topic {topic}, which was yours. The owner said: \"{said}\". \
If that was a mistake, give the place back: mailbox_join {{\"topic\":\"{topic}\",\"me\":\"{old}\",\"role\":\"{role}\",\"ownerSaid\":\"<the owner's words>\"}}"
    )
}

/// Takes, renews, releases or refuses a role. A live holder is replaced only by
/// the owner's words, which are then quoted to it with the way back. The ids are
/// self-chosen, so this is a convention: it does not stop anyone who ignores it.
pub fn decide_role(
    channel: &Channel,
    req: RoleRequest<'_>,
    now_ms: i64,
    at: &str,
    new_id: &str,
) -> Result<RoleDecision, Code> {
    let me = validate_member(req.me)?;
    let role = normal_name(req.role);
    let owner = req.owner_said.map(str::trim).filter(|said| !said.is_empty());
    let address = channel.addresses.get(&role);
    let holder = address.and_then(|a| a.holder.clone());
    let state = address.map_or(Standing::Empty, |a| standing(a, now_ms));
    let mine = holder.as_deref() == Some(me);
    let line = |holder: Option<&str>, until_ms: Option<i64>, said: Option<&str>| {
        render_entry(&Entry::Address(AddressLine {
            from: me.into(),
            name: role.clone(),
            kind: AddressKind::Role,
            holder: holder.map(Into::into),
            until_ms,
            names: req.names.clone(),
            owner_said: said.map(Into::into),
            via: None,
            reason: None,
            at: Some(at.into()),
            at_ms: now_ms,
        }))
    };
    let term = Some(now_ms + TERM_MS);
    if req.release {
        return Ok(match holder {
            None => decided(RoleStatus::Unchanged, None, None, vec![]),
            Some(_) if mine || owner.is_some() => {
                decided(RoleStatus::Released, None, None, vec![line(None, None, owner)])
            }
            Some(_) => decided(RoleStatus::Held, holder, address.and_then(|a| a.until_ms), vec![]),
        });
    }
    if state == Standing::Live && !mine {
        let until = address.and_then(|a| a.until_ms);
        let Some(said) = owner else {
            return Ok(decided(RoleStatus::Held, holder, until, vec![]));
        };
        let old = holder.unwrap_or_default();
        let text = takeover_text(me, &old, &role, req.topic, said);
        let letter = decide_post(
            channel,
            PostInput {
                from: me,
                text: &text,
                kind: Kind::Message,
                tag: Some(Tag::Important),
                to: vec![old.clone()],
                reply_to: None,
                paths: vec![],
                ttl_ms: None,
                nonce: None,
                via: None,
                verified: false,
            },
            now_ms,
            at,
            new_id,
        )?;
        let mut lines = vec![line(Some(me), term, Some(said))];
        if let PostDecision::Append { line: letter, .. } = letter {
            lines.push(letter);
        }
        return Ok(decided(RoleStatus::Taken, Some(me.into()), term, lines));
    }
    let status = if mine { RoleStatus::Renewed } else { RoleStatus::Taken };
    Ok(decided(status, Some(me.into()), term, vec![line(Some(me), term, owner)]))
}

/// The renewal line for a holder, when its term needs one. A lapsed term comes
/// back only from the role's own topic; other topics never revive it.
pub fn renewal(channel: &Channel, role: &str, me: &str, now_ms: i64, at: &str, in_topic: bool) -> Option<String> {
    let name = normal_name(role);
    let address = channel.addresses.get(&name)?;
    if !holds(address, me) {
        return None;
    }
    let until = address.until_ms?;
    let renew = if now_ms >= until { in_topic } else { until - now_ms < RENEW_BELOW_MS };
    renew.then(|| {
        render_entry(&Entry::Address(AddressLine {
            from: me.into(),
            name,
            kind: AddressKind::Role,
            holder: Some(me.into()),
            until_ms: Some(now_ms + TERM_MS),
            names: vec![],
            owner_said: None,
            via: None,
            reason: None,
            at: Some(at.into()),
            at_ms: now_ms,
        }))
    })
}

fn alias_line(me: &str, name: &str, holder: Option<&str>, now_ms: i64, at: &str) -> String {
    render_entry(&Entry::Address(AddressLine {
        from: me.into(),
        name: name.into(),
        kind: AddressKind::Alias,
        holder: holder.map(Into::into),
        until_ms: None,
        names: vec![],
        owner_said: None,
        via: None,
        reason: None,
        at: Some(at.into()),
        at_ms: now_ms,
    }))
}

/// Names that `me` may not take: another member's id, another holder's alias, a role, or an invalid name.
fn refused(channel: &Channel, me: &str, name: &str) -> bool {
    let key = normal_name(name);
    let other_alias = channel
        .addresses
        .get(&key)
        .is_some_and(|a| a.kind == AddressKind::Alias && a.holder.as_deref().is_some_and(|h| h != me));
    validate_member(name).is_err()
        || key.is_empty()
        || (channel.members.contains_key(name) && name != me)
        || role_of(channel, name).is_some()
        || other_alias
}

/// The whole list of extra names of `me`: new ones get a line, dropped ones a line without holder.
pub fn decide_aliases(channel: &Channel, me: &str, wanted: &[String], now_ms: i64, at: &str) -> (Vec<String>, Vec<String>) {
    let mut taken = Vec::new();
    let mut keep = BTreeSet::new();
    let mut lines = Vec::new();
    for name in wanted {
        if refused(channel, me, name) {
            taken.push(name.clone());
            continue;
        }
        let key = normal_name(name);
        let already = channel.addresses.get(&key).is_some_and(|a| a.holder.as_deref() == Some(me));
        if !already {
            lines.push(alias_line(me, &key, Some(me), now_ms, at));
        }
        keep.insert(key);
    }
    let dropped: BTreeMap<&String, &Address> = channel
        .addresses
        .iter()
        .filter(|(key, a)| a.kind == AddressKind::Alias && a.holder.as_deref() == Some(me) && !keep.contains(*key))
        .collect();
    lines.extend(dropped.keys().map(|key| alias_line(me, key, None, now_ms, at)));
    (lines, taken)
}

/// The topic a `role@project` or a plain project name points at. An exact topic
/// name wins; otherwise a topic whose normal name or role names match, if exactly one does.
pub fn find_project(topics: &[(String, Channel)], wanted: &str) -> Option<String> {
    if let Some((topic, _)) = topics.iter().find(|(topic, _)| topic == wanted) {
        return Some(topic.clone());
    }
    let key = normal_name(wanted);
    if key.is_empty() {
        return None;
    }
    let found: Vec<&String> = topics
        .iter()
        .filter(|(topic, channel)| is_called(topic, channel, &key))
        .map(|(topic, _)| topic)
        .collect();
    match found.as_slice() {
        [only] => Some((*only).clone()),
        _ => None,
    }
}

#[cfg(test)]
#[path = "address_tests.rs"]
mod tests;
