//! A letter or a shared item may name an agent that never opened this topic.
//! Herder then takes its session from another topic where the same id is known,
//! so the letter wakes it instead of waiting to be found.

use super::{
    channel::{
        Channel, Entry, JoinDecision, Member, Outcome,
        address::{Address, AddressKind, AddressLine, normal_name, role_of},
        decide_join, render_entry,
    },
    channel_store::ChannelStore,
};
use std::{io, path::Path};

/// Named agents whose session this topic does not know. Notices switched off
/// (an empty session) are an answer, not a gap.
fn unknown_here(channel: &Channel, ids: &[String]) -> Vec<String> {
    let known = |id: &str| channel.members.get(id).is_some_and(|member| member.session.is_some());
    let ids = ids.iter().map(|id| id.trim());
    ids.filter(|id| !id.is_empty() && !known(id)).map(Into::into).collect()
}

/// The latest of what other topics know about the session of `id`; nothing
/// when that agent switched its notices off there.
fn known_elsewhere(channels: &[Channel], id: &str) -> Option<Member> {
    let told = channels.iter().filter_map(|channel| channel.members.get(id));
    told.filter(|member| member.session.is_some())
        .max_by(|a, b| a.session_at.cmp(&b.session_at))
        .filter(|member| member.session.as_deref() != Some(""))
        .cloned()
}

/// Whether `session` speaks here for another agent: it is known under a
/// different id, and `me` is an agent of its own that was never seen in it.
/// Such a caller may enter `me` somewhere, but must not take over its mail.
pub fn speaks_for_another(channels: &[Channel], me: &str, session: &str) -> bool {
    let bound = |id: &str| channels.iter().any(|channel| channel.members.get(id).is_some_and(|m| m.session.as_deref() == Some(session)));
    let known = channels.iter().any(|channel| channel.members.contains_key(me));
    let mut others = channels.iter().flat_map(|channel| channel.members.keys()).filter(|id| *id != me);
    known && !bound(me) && others.any(|id| bound(id))
}

/// Every topic, for a question about an agent rather than about one topic.
pub fn everywhere(store: &ChannelStore) -> Vec<Channel> {
    let paths = store.topics().unwrap_or_default().into_iter().filter_map(|topic| store.topic_path(&topic));
    paths.filter_map(|path| store.read(&path).ok()).collect()
}

/// The newest word of the other topics on the alias `id`; without a holder it was given up.
fn alias_elsewhere(others: &[Channel], id: &str) -> Option<Address> {
    let key = normal_name(id);
    others
        .iter()
        .filter_map(|other| other.addresses.get(&key))
        .filter(|address| address.kind == AddressKind::Alias)
        .max_by_key(|address| address.at_ms)
        .cloned()
}

/// The join line that makes `id` a member here, when it is missing here and known elsewhere.
fn member_line(here: &Channel, others: &[Channel], id: &str, at: &str) -> Option<String> {
    if unknown_here(here, &[id.to_owned()]).is_empty() {
        return None;
    }
    let member = Member { areas: None, via: Some("known-elsewhere".into()), at: Some(at.into()), ..known_elsewhere(others, id)? };
    match decide_join(here, member) {
        Ok(JoinDecision::Append(line)) => Some(line),
        _ => None,
    }
}

/// What makes an unknown id known here: its session, or its alias (newest copy wins) and its holder's session.
pub fn introduction(here: &Channel, others: &[Channel], id: &str, at: &str) -> Option<String> {
    if role_of(here, id).is_some() {
        return None;
    }
    let agent = others.iter().any(|other| other.members.contains_key(id));
    let Some(alias) = alias_elsewhere(others, id).filter(|_| !agent) else {
        return member_line(here, others, id, at);
    };
    let key = normal_name(id);
    let mut lines = Vec::new();
    // A release is news only where the name is still held.
    if here.addresses.get(&key).map_or(alias.holder.is_some(), |local| local.at_ms < alias.at_ms) {
        lines.push(render_entry(&Entry::Address(AddressLine {
            from: "known-elsewhere".into(),
            name: key,
            kind: AddressKind::Alias,
            holder: alias.holder.clone(),
            until_ms: None,
            names: vec![],
            owner_said: None,
            via: None,
            reason: None,
            at: alias.at.clone(),
            at_ms: alias.at_ms,
        })));
    }
    lines.extend(alias.holder.as_deref().and_then(|holder| member_line(here, others, holder, at)));
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Writes the found agents down as members, and the aliases of others as copies.
/// Best effort: a letter goes out whether or not its addressee can be found.
pub fn introduce(store: &ChannelStore, path: &Path, ids: &[String], at: &str) -> io::Result<()> {
    let unknown = unknown_here(&store.read(path)?, ids);
    if unknown.is_empty() {
        return Ok(());
    }
    let others = store.topics()?.into_iter().filter_map(|topic| store.topic_path(&topic));
    let others: Vec<Channel> = others.filter(|other| other != path).filter_map(|other| store.read(&other).ok()).collect();
    for id in &unknown {
        store.transact(path, |channel| Outcome { line: introduction(channel, &others, id, at), result: () })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::channel::fold;
    use super::*;

    fn join(id: &str, session: &str, at: &str) -> String {
        format!("{{\"type\":\"join\",\"from\":\"{id}\",\"session\":\"{session}\",\"at\":\"{at}\"}}\n")
    }

    #[test]
    fn only_agents_without_a_known_session_are_looked_for() {
        let here = fold(&format!("{}{}{{\"from\":\"plain\",\"text\":\"x\"}}\n", join("on", "s:1", "1"), join("off", "", "1")));
        let ids: Vec<String> = ["on", "off", "plain", " far ", ""].map(Into::into).into();
        assert_eq!(unknown_here(&here, &ids), ["plain", "far"]);
    }

    #[test]
    fn a_session_known_under_another_id_does_not_become_a_known_agent() {
        let topics = [
            fold(&format!("{}{}", join("lead", "s:1", "1"), join("peer", "s:2", "1"))),
            fold("{\"from\":\"quiet\",\"text\":\"x\"}\n"),
        ];
        for (me, session, other) in [
            ("peer", "s:1", true),
            ("quiet", "s:1", true),
            ("lead", "s:1", false),
            ("peer", "s:new", false), // the same agent in a new chat
            ("lead deploy", "s:1", false), // a second name of the caller itself
        ] {
            assert_eq!(speaks_for_another(&topics, me, session), other, "{me} {session}");
        }
    }

    #[test]
    fn an_alias_comes_with_its_holder_and_only_a_newer_copy_replaces_it() {
        let elsewhere = fold(&format!(
            "{}\n{}",
            join("b", "s:b", "2026-12-24T10:00:00Z"),
            r#"{"type":"address","from":"b","name":"gpt","kind":"alias","holder":"b","atMs":5}"#
        ));
        let others = [elsewhere];
        let copied = introduction(&Channel::default(), &others, "gpt", "at").expect("lines");
        assert!(copied.contains(r#""name":"gpt""#) && copied.contains(r#""type":"join""#), "{copied}");
        let older = fold(r#"{"type":"address","from":"x","name":"gpt","kind":"alias","holder":"c","atMs":1}"#);
        let replaced = introduction(&older, &others, "gpt", "at").expect("a newer copy");
        assert!(replaced.contains(r#""holder":"b""#), "{replaced}");
        let newer = fold(&format!(
            "{}\n{}",
            join("b", "s:b", "2026-12-24T10:00:00Z"),
            r#"{"type":"address","from":"x","name":"gpt","kind":"alias","holder":"b","atMs":9}"#
        ));
        assert_eq!(introduction(&newer, &others, "gpt", "at"), None, "already as new");
    }

    #[test]
    fn a_name_given_up_elsewhere_is_given_up_here_too() {
        let line = |holder: &str, at: i64| format!(r#"{{"type":"address","from":"b","name":"gpt","kind":"alias"{holder},"atMs":{at}}}"#);
        let (held, freed) = (fold(&line(r#","holder":"b""#, 5)), fold(&line("", 7)));
        let release = introduction(&held, &[held.clone(), freed.clone()], "gpt", "at").expect("the release");
        assert!(!release.contains("holder"), "{release}");
        assert_eq!(introduction(&Channel::default(), &[held, freed.clone()], "gpt", "at"), None, "an old copy does not spread");
        assert_eq!(introduction(&freed, &[fold(&line(r#","holder":"b""#, 5))], "gpt", "at"), None);
    }

    #[test]
    fn a_role_here_or_an_agent_elsewhere_wins_over_an_alias() {
        let alias = r#"{"type":"address","from":"b","name":"gpt","kind":"alias","holder":"b","atMs":5}"#;
        let others = [fold(&format!("{alias}\n{}", join("gpt", "s:gpt", "1")))];
        let line = introduction(&Channel::default(), &others, "gpt", "at").unwrap();
        assert!(line.contains("s:gpt") && !line.contains("alias"), "{line}");
        let role = fold(r#"{"type":"address","from":"o","name":"gpt","kind":"role","atMs":1}"#);
        assert_eq!(introduction(&role, &[fold(alias)], "gpt", "at"), None);
    }

    #[test]
    fn the_latest_word_of_the_agent_counts() {
        let old = fold(&join("a", "s:old", "2026-12-24T10:00:00Z"));
        let new = fold(&join("a", "s:new", "2026-12-24T11:00:00Z"));
        let off = fold(&join("a", "", "2026-12-24T12:00:00Z"));
        let silent = fold("{\"from\":\"a\",\"text\":\"x\"}\n");
        let found = |channels: &[Channel]| known_elsewhere(channels, "a").and_then(|member| member.session);
        assert_eq!(found(&[new.clone(), old.clone(), silent.clone()]).as_deref(), Some("s:new"));
        assert_eq!(found(&[old, off, new]), None, "it switched notices off last");
        assert_eq!(found(&[silent]), None);
        let changed_its_mind = fold(&(join("a", "s:first", "2026-12-24T09:00:00Z") + &join("a", "", "2026-12-24T13:00:00Z")));
        assert_eq!(found(&[changed_its_mind, fold(&join("a", "s:new", "2026-12-24T11:00:00Z"))]), None, "not the first join counts");
        let copied = r#"{"type":"join","from":"a","session":"s:old","at":"2026-12-24T14:00:00Z","sessionAt":"2026-12-24T10:00:00Z"}"#;
        assert_eq!(found(&[fold(copied), fold(&join("a", "s:new", "2026-12-24T11:00:00Z"))]).as_deref(), Some("s:new"), "a copy is as old as its source");
    }
}
