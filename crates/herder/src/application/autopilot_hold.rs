//! Chats the autopilot holds in this process. The autopilot and the stall watchdog of an owner run in
//! the same process, and the autopilot writes its own continuations into the sessions it holds: the
//! watchdog must not send «продолжи» there too. Each autopilot tick replaces the whole set before it
//! reads anything; with autopilot off the set is empty, and an unreadable set holds nothing (fail open).
use crate::workflows::autopilot::role_chats::chat_of_native;
use std::sync::Mutex;

/// The chats held for each autopilot profile.
pub type Holds = Vec<(String, Vec<String>)>;

static HOLDS: Mutex<Holds> = Mutex::new(Vec::new());

/// Pure: the ids a session is held under. The session ref is the chat of a session account and the id of an
/// autopilot role reference; a browser account's chat is the chat id of the session's native id.
pub fn candidates(session_ref: &str, native: Option<&str>) -> Vec<String> {
    let chat = native.and_then(chat_of_native).filter(|chat| chat != session_ref);
    std::iter::once(session_ref.to_owned()).chain(chat).filter(|id| !id.is_empty()).collect()
}

/// Pure: whether any candidate is held by any profile.
pub fn holds(holds: &Holds, candidates: &[String]) -> bool {
    holds.iter().any(|(_, chats)| chats.iter().any(|chat| candidates.contains(chat)))
}

/// Pure: the chats one profile holds: its role references and the chats with a run, each once, sorted.
pub fn profile_holds(roles: &[String], runs: &[String]) -> Vec<String> {
    let mut chats: Vec<String> = roles.iter().chain(runs).filter(|chat| !chat.is_empty()).cloned().collect();
    chats.sort();
    chats.dedup();
    chats
}

/// Pure: the watchdog continues a session only when it would by itself and the autopilot does not hold it.
pub fn continues(enabled: bool, held: bool) -> bool {
    enabled && !held
}

/// Effect: replaces the held chats of this process.
pub fn publish(holds: Holds) {
    let mut guard = HOLDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = holds;
}

/// Effect: the held chats as last published. A set that cannot be read holds nothing.
pub fn current() -> Holds {
    HOLDS.lock().map(|guard| guard.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(profile: &str, chats: &[&str]) -> Holds {
        vec![(profile.to_owned(), chats.iter().map(|chat| (*chat).to_owned()).collect())]
    }

    #[test]
    fn autopilot_hold_candidates_name_the_session_and_its_chat() {
        let cases = [
            ("session:a", None, vec!["session:a"]),
            ("session:a", Some("claude::x"), vec!["session:a"]),
            ("session:a", Some("chatgpt::abc-1"), vec!["session:a", "abc-1"]),
            ("abc-1", Some("chatgpt::abc-1"), vec!["abc-1"]),
            ("", Some("chatgpt::abc-1"), vec!["abc-1"]),
            ("", None, vec![]),
        ];
        for (session, native, expected) in cases {
            assert_eq!(candidates(session, native), expected, "{session} {native:?}");
        }
    }

    #[test]
    fn autopilot_hold_matches_any_candidate_in_any_profile() {
        let ids = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect::<Vec<String>>();
        let cases = [
            (vec![], ids(&["s"]), false),
            (held("maha", &["s"]), ids(&["s"]), true),
            (held("maha", &["x"]), ids(&["s", "c"]), false),
            (held("maha", &["c"]), ids(&["s", "c"]), true),
            (vec![("a".into(), vec!["x".into()]), ("b".into(), vec!["s".into()])], ids(&["s"]), true),
            (held("maha", &["s"]), vec![], false),
        ];
        for (holds_of, candidates_of, expected) in cases {
            assert_eq!(holds(&holds_of, &candidates_of), expected, "{holds_of:?} {candidates_of:?}");
        }
    }

    #[test]
    fn autopilot_hold_profile_keeps_roles_and_runs_once_and_sorted() {
        let roles = vec!["session:sum".to_owned(), String::new(), "session:lead".to_owned()];
        let runs = vec!["session:sum".to_owned(), "chat-b".to_owned()];
        assert_eq!(profile_holds(&roles, &runs), vec!["chat-b", "session:lead", "session:sum"]);
        assert!(profile_holds(&[], &[]).is_empty());
    }

    #[test]
    fn autopilot_hold_continues_only_when_enabled_and_not_held() {
        for (enabled, held_now, expected) in [
            (true, false, true),
            (true, true, false),
            (false, false, false),
            (false, true, false),
        ] {
            assert_eq!(continues(enabled, held_now), expected, "{enabled} {held_now}");
        }
    }
}
