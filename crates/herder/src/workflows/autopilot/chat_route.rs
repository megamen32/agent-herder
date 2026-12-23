//! Which herder session holds a browser chat: the instance's session list is read page by page until a row's
//! page address is the chat. Pure decisions; `session_edge::session_of_chat` makes the calls.
use super::session_source::read_error;
use serde_json::Value;

/// The list pages read to find the session of one browser chat.
pub const CHAT_LIST_PAGES: usize = 10;

/// Pure: the session of a list page whose page address is the chat `/c/<chat>`, None when no row holds it.
fn session_of_route(list: &Value, chat: &str) -> Option<String> {
    let rows = list["sessions"].as_array()?;
    let holds = |row: &&Value| {
        let route = row["native"]["meta"]["sourceRoute"].as_str().unwrap_or_default();
        route.split(['?', '#']).next().and_then(|path| path.trim_end_matches('/').rsplit_once("/c/")).is_some_and(|(_, id)| id == chat)
    };
    rows.iter().find(holds)?["session_ref"].as_str().filter(|session| !session.is_empty()).map(str::to_owned)
}

/// What one page of the list means for the lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    Found(String),
    /// Read the page under this cursor.
    Next(String),
    /// The lookup ends without a session: the reason.
    Failed(String),
}

/// Pure: the step after the page number `page` (from 1) of the list.
pub fn after_page(list: &Value, chat: &str, page: usize) -> Lookup {
    if let Some(session) = session_of_route(list, chat) {
        return Lookup::Found(session);
    }
    if let Some(reason) = read_error(list) {
        return Lookup::Failed(format!("session list: {reason}"));
    }
    match list["next_cursor"].as_str().filter(|cursor| !cursor.is_empty() && page < CHAT_LIST_PAGES) {
        Some(cursor) => Lookup::Next(cursor.to_owned()),
        None => Lookup::Failed("the chat is not in the session list".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chat_route_session_table() {
        let row = |session: &str, route: &str| json!({"session_ref": session, "native": {"meta": {"sourceRoute": route}}});
        let list = json!({"sessions": [
            {"session_ref": "session:draft"},
            row("session:a", "https://chatgpt.com/c/abc-1"),
            row("session:b", "https://chatgpt.com/g/project/c/abc-2?model=x"),
            row("", "https://chatgpt.com/c/abc-3"),
        ]});
        for (chat, expected) in [("abc-1", Some("session:a")), ("abc-2", Some("session:b")), ("abc-3", None), ("abc", None)] {
            assert_eq!(session_of_route(&list, chat).as_deref(), expected, "{chat}");
        }
        assert_eq!(session_of_route(&json!({"code": "no_port"}), "abc-1"), None);
    }

    #[test]
    fn chat_route_after_page_table() {
        let page = |route: &str, cursor: Value| json!({"next_cursor": cursor, "sessions": [{"session_ref": "session:a", "native": {"meta": {"sourceRoute": route}}}]});
        let held = "https://chatgpt.com/c/abc";
        let missing = Lookup::Failed("the chat is not in the session list".into());
        let cases = [
            ("found", page(held, json!("p2")), 1, Lookup::Found("session:a".into())),
            ("continue", page("https://chatgpt.com/c/other", json!("p2")), 1, Lookup::Next("p2".into())),
            ("last page", page("https://chatgpt.com/c/other", Value::Null), 1, missing.clone()),
            ("page limit", page("https://chatgpt.com/c/other", json!("p2")), CHAT_LIST_PAGES, missing),
        ];
        for (name, list, number, expected) in cases {
            assert_eq!(after_page(&list, "abc", number), expected, "{name}");
        }
        assert!(matches!(after_page(&json!({"code": "owner_read_timeout"}), "abc", 1), Lookup::Failed(reason) if reason.contains("owner_read_timeout")));
    }
}
