//! Pure guard: a chat that is bound to a configured role of its account (summarizer or leader
//! session) is never started as a working chat, because it would make itself its own leader.
//! The shell resolves each role reference to a chat id in `tick_edge.rs`; this file only decides.

/// Pure: the distinct chat ids among the resolved role references. `None` means the reference
/// did not resolve to a chat and cannot guard anything.
pub fn role_chats(resolved: &[Option<String>]) -> Vec<String> {
    let mut chats: Vec<String> = resolved.iter().flatten().cloned().collect();
    chats.sort();
    chats.dedup();
    chats
}

/// Pure: the warning for the role references that did not resolve to a chat, one reason each. None when
/// every reference resolved.
pub fn unresolved_warning(profile: &str, reasons: &[String]) -> Option<String> {
    (!reasons.is_empty()).then(|| {
        format!(
            "autopilot account {profile}: {} role session(s) not resolved to a chat; the role guard is inactive for them: {}",
            reasons.len(),
            reasons.join("; ")
        )
    })
}

/// Pure: `Skip` with the visible warning when `chat` is one of the role chats.
pub fn decide(chat: &str, role_chats: &[String]) -> Guard {
    if role_chats.iter().any(|role| role == chat) {
        Guard::Skip(format!("chat {chat} is a configured autopilot role; not started"))
    } else {
        Guard::Start
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Guard {
    Start,
    Skip(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autopilot_role_guard_collects_distinct_resolved_chats() {
        let cases: Vec<(Vec<Option<String>>, Vec<&str>)> = vec![
            (vec![], vec![]),
            (vec![None, None], vec![]),
            (vec![Some("b".into()), None, Some("a".into()), Some("b".into())], vec!["a", "b"]),
        ];
        for (resolved, expected) in cases {
            assert_eq!(role_chats(&resolved), expected, "{resolved:?}");
        }
    }

    #[test]
    fn autopilot_role_guard_warns_about_each_unresolved_role_reference() {
        assert_eq!(unresolved_warning("maha", &[]), None);
        let warning = unresolved_warning("maha", &["session:x has no binding in the session registry".into()])
            .expect("one unresolved role");
        assert!(warning.contains("maha"), "{warning}");
        assert!(warning.contains("role"), "{warning}");
        assert!(warning.contains("session:x has no binding"), "{warning}");
    }

    #[test]
    fn autopilot_role_guard_skips_exactly_the_role_chats_with_a_reason() {
        let roles = vec!["leader-chat".to_owned(), "summarizer-chat".to_owned()];
        let cases: Vec<(&str, &[String], Guard)> = vec![
            ("work-chat", &roles, Guard::Start),
            ("leader-chat", &roles, Guard::Skip("chat leader-chat is a configured autopilot role; not started".into())),
            ("summarizer-chat", &roles, Guard::Skip("chat summarizer-chat is a configured autopilot role; not started".into())),
            ("leader-chat", &[], Guard::Start),
        ];
        for (chat, role_chats, expected) in cases {
            assert_eq!(decide(chat, role_chats), expected, "chat={chat}");
        }
    }
}
