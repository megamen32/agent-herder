//! What the reader of a notice already knows and can do. Pure.

use super::model::{Channel, Member};
use super::session::canonical;
use std::collections::BTreeSet;

/// How a member can write when its plain words are not enough, by what it has done so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Way {
    /// It has not written yet, or only answered in plain words, which needs no tool.
    #[default]
    Unknown,
    /// Herder's tools are connected.
    Tools,
    /// It opens the address of the topic. One use is enough: such a chat may
    /// have a bridge to the tools and still write by address more easily.
    Link,
}

pub fn way(channel: &Channel, me: &str, session: &str) -> Way {
    // DeepSeek browser chats use GET even if a bridge posted via MCP
    // under the same member id.
    if session.starts_with("deepseek::") {
        return Way::Link;
    }
    let used = |start: &str| {
        let mut own = channel.posts.iter().filter(|post| post.from == me).filter_map(|post| post.via.as_deref());
        own.any(|via| via.starts_with(start))
    };
    match (used("link"), used("mcp")) {
        (true, _) => Way::Link,
        (_, true) => Way::Tools,
        _ => Way::Unknown,
    }
}

/// Sessions that surely got a notice here, and with their first one the how-to.
pub fn taught(channel: &Channel) -> BTreeSet<String> {
    let since = |member: &Member| {
        let at = member.session_at.as_deref().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
        at.map_or(i64::MIN, |at| at.timestamp_millis())
    };
    let members = channel.members.values().filter(|member| {
        // A notice from before the member moved here went to another chat.
        channel.told.get(&member.from).is_some_and(|told| *told >= since(member))
    });
    members.filter_map(|member| member.session.as_deref()).map(canonical).collect()
}

#[cfg(test)]
mod tests {
    use super::super::fold;
    use super::*;

    #[test]
    fn a_way_is_what_the_member_itself_has_used() {
        let post = |via: &str| format!(r#"{{"from":"a","text":"x","via":"{via}"}}"#);
        for (vias, expected) in [
            (vec![], Way::Unknown),
            (vec!["lead", "resource"], Way::Unknown),
            (vec!["mcp:local-owner"], Way::Tools),
            (vec!["said"], Way::Unknown),
            (vec!["link"], Way::Link),
            (vec!["link", "mcp:x"], Way::Link),
        ] {
            let file: Vec<String> = vias.iter().map(|via| post(via)).collect();
            let channel = fold(&file.join("\n"));
            assert_eq!(way(&channel, "a", "session:a"), expected, "{vias:?}");
            assert_eq!(way(&channel, "b", "session:b"), Way::Unknown);
            assert_eq!(way(&channel, "a", "deepseek::chat"), Way::Link, "{vias:?}");
            assert_eq!(way(&channel, "a", "deepseek:run:0:agent.ask"), expected, "{vias:?}");
        }
    }

    #[test]
    fn a_session_is_taught_by_a_notice_that_arrived_in_it() {
        let file = |session_at: &str, wake: &str| {
            fold(&format!(
                "{}\n{}\n{wake}",
                r#"{"from":"x","text":"hi","to":["a"]}"#,
                format_args!(r#"{{"type":"join","from":"a","session":"https://claude.ai/code/session_1","at":"{session_at}"}}"#),
            ))
        };
        let (before, after) = ("2026-12-29T00:00:00Z", "2026-12-31T00:00:00Z");
        let at = 1_798_600_000_000_i64;
        let sure = format!(r#"{{"type":"wake","from":"a","upTo":1,"atMs":{at},"given":[1]}}"#);
        let unsure = format!(r#"{{"type":"wake","from":"a","upTo":1,"atMs":{at},"unconfirmed":true}}"#);
        let failed = format!(r#"{{"type":"wake","from":"a","upTo":1,"atMs":{at},"failed":"no"}}"#);
        let known = |session_at, wake: &str| taught(&file(session_at, wake)).into_iter().collect::<Vec<_>>();
        assert_eq!(known(before, &sure), ["claude-web:session_1"]);
        for (session_at, wake) in [(after, &sure), (before, &unsure), (before, &failed)] {
            assert!(known(session_at, wake).is_empty(), "{session_at} {wake}");
        }
    }
}
