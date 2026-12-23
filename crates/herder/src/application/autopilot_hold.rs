//! Chats the autopilot holds in this process. The autopilot and the stall watchdog of an owner run in
//! the same process, and the autopilot writes its own continuations into the sessions it holds: the
//! watchdog must not send «продолжи» there too. Each autopilot tick replaces the whole set before it
//! reads anything; with autopilot off the set is empty, and an unreadable set holds nothing (fail open).
//! After a restart the watchdog may come before the first tick: until a tick publishes, the roles of the
//! saved autopilot settings are held.
use crate::workflows::autopilot::{
    role_chats::{DraftRoutes, chat_of_native, draft_key_of_native},
    settings::{self, Settings},
};
use std::sync::Mutex;

/// The chats held for each autopilot profile.
pub type Holds = Vec<(String, Vec<String>)>;

/// `None` until the holds are first known in this process.
static HOLDS: Mutex<Option<Holds>> = Mutex::new(None);
static ROUTES: Mutex<Vec<DraftRoutes>> = Mutex::new(Vec::new());

/// Pure: the ids a session is held under. The session ref is the chat of a session account and the id of an
/// autopilot role reference; a browser account's chat is the chat id of the session's native id, or the chat
/// route of its sent draft (`route`, read by the caller only when `needs_route`).
pub fn candidates(session_ref: &str, native: Option<&str>, route: Option<String>) -> Vec<String> {
    let chat = native.and_then(chat_of_native).or(route).filter(|chat| chat != session_ref);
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

/// Pure: what the saved settings alone hold: the role sessions of each account while autopilot is on.
pub fn settings_holds(settings: &Settings) -> Holds {
    let accounts = settings.accounts.iter().filter(|_| settings.enabled);
    accounts
        .map(|account| {
            let roles = [account.summarizer.clone(), account.leader.clone()];
            (account.profile.clone(), profile_holds(&roles, &[]))
        })
        .collect()
}

/// Pure: whether a session's draft route must be read: only while something is held and the native id is a draft.
pub fn needs_route(holds: &Holds, native: &str) -> bool {
    holds.iter().any(|(_, chats)| !chats.is_empty()) && draft_key_of_native(native).is_some()
}

/// Pure: the watchdog continues a session only when it would by itself and the autopilot does not hold it.
pub fn continues(enabled: bool, held: bool) -> bool {
    enabled && !held
}

/// Effect: replaces the held chats of this process.
pub fn publish(holds: Holds) {
    let mut guard = HOLDS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(holds);
}

/// Effect: publishes the draft roots of this tick's browser accounts, read by the watchdog for held drafts.
pub fn publish_routes(routes: Vec<DraftRoutes>) {
    let mut guard = ROUTES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = routes;
}

/// Effect: the draft roots as last published. Unreadable roots hold nothing (fail open).
pub fn current_routes() -> Vec<DraftRoutes> {
    ROUTES.lock().map(|guard| guard.clone()).unwrap_or_default()
}

/// Effect: the held chats as last published; before the first tick of the process, the roles of the saved
/// settings, read once. A set or a settings file that cannot be read holds nothing.
pub fn current() -> Holds {
    let Ok(mut guard) = HOLDS.lock() else { return Holds::default() };
    guard.get_or_insert_with(|| settings::load().map(|saved| settings_holds(&saved)).unwrap_or_default()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(profile: &str, chats: &[&str]) -> Holds {
        vec![(profile.to_owned(), chats.iter().map(|chat| (*chat).to_owned()).collect())]
    }

    #[test]
    fn autopilot_hold_candidates_name_the_session_and_its_chat() {
        let chat = |id: &str| Some(id.to_owned());
        let cases = [
            ("session:a", None, None, vec!["session:a"]),
            ("session:a", Some("claude::x"), None, vec!["session:a"]),
            ("session:a", Some("chatgpt::abc-1"), None, vec!["session:a", "abc-1"]),
            ("abc-1", Some("chatgpt::abc-1"), None, vec!["abc-1"]),
            ("", Some("chatgpt::abc-1"), None, vec!["abc-1"]),
            ("", None, None, vec![]),
            ("session:a", Some("chatgpt::draft%3Aabc"), chat("route-1"), vec!["session:a", "route-1"]),
            ("session:a", Some("chatgpt::draft%3Aabc"), None, vec!["session:a"]),
            ("session:a", Some("chatgpt::abc-1"), chat("route-1"), vec!["session:a", "abc-1"]),
            ("route-1", Some("chatgpt::draft%3Aabc"), chat("route-1"), vec!["route-1"]),
        ];
        for (session, native, route, expected) in cases {
            assert_eq!(candidates(session, native, route.clone()), expected, "{session} {native:?} {route:?}");
        }
    }

    #[test]
    fn autopilot_hold_reads_a_draft_route_only_while_something_is_held() {
        let held_one: Holds = held("maha", &["c"]);
        let held_none: Holds = held("maha", &[]);
        let nothing: Holds = vec![];
        let cases = [
            (&held_one, "chatgpt::draft%3Aabc", true),
            (&held_one, "chatgpt::abc-1", false),
            (&held_one, "claude::x", false),
            (&held_none, "chatgpt::draft%3Aabc", false),
            (&nothing, "chatgpt::draft%3Aabc", false),
        ];
        for (holds_of, native, expected) in cases {
            assert_eq!(needs_route(holds_of, native), expected, "{holds_of:?} {native}");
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
    fn autopilot_hold_saved_settings_hold_the_roles_only_while_enabled() {
        let section = |enabled: bool| {
            serde_json::json!({"enabled": enabled, "accounts": [
                {"profile": "p", "account": "a", "worker": "w", "summarizer": "session:sum", "leader": "session:lead"},
                {"profile": "o", "instance": "i", "summarizer": "session:s2", "leader": "session:l2"},
            ]})
        };
        let on = settings_holds(&settings::parse(&section(true)));
        assert_eq!(on, [held("p", &["session:lead", "session:sum"]), held("o", &["session:l2", "session:s2"])].concat());
        assert!(settings_holds(&settings::parse(&section(false))).is_empty());
        assert!(settings_holds(&Settings::default()).is_empty());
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
