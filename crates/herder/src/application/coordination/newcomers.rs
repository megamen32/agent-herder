//! A letter or a shared item may name an agent that never opened this topic.
//! Herder then takes its session from another topic where the same id is known,
//! so the letter wakes it instead of waiting to be found.

use super::{
    channel::{Channel, JoinDecision, Member, Outcome, decide_join},
    channel_store::ChannelStore,
    mailbox::Context,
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

/// Writes the found agents down as members. Best effort: a letter goes out
/// whether or not its addressee can be found.
pub fn introduce(store: &ChannelStore, path: &Path, ids: &[String], ctx: &Context) -> io::Result<()> {
    let unknown = unknown_here(&store.read(path)?, ids);
    if unknown.is_empty() {
        return Ok(());
    }
    let others = store.topics()?.into_iter().filter_map(|topic| store.topic_path(&topic));
    let others: Vec<Channel> = others.filter(|other| other != path).filter_map(|other| store.read(&other).ok()).collect();
    for member in unknown.iter().filter_map(|id| known_elsewhere(&others, id)) {
        let member = Member { areas: None, via: Some("known-elsewhere".into()), at: Some(ctx.at.clone()), ..member };
        store.transact(path, |channel| {
            // Someone may have joined since: what it said itself stays.
            let missing = !unknown_here(channel, std::slice::from_ref(&member.from)).is_empty();
            let line = match missing.then(|| decide_join(channel, member.clone())) {
                Some(Ok(JoinDecision::Append(line))) => Some(line),
                _ => None,
            };
            Outcome { line, result: () }
        })?;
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
