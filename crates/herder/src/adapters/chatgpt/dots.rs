//! ChatGPT "Dots": a messaging room, not a `/c/<id>` conversation. The page is
//! `/dots/<uuid>~<id>` (title "Dot"); its transcript comes from
//! `GET /backend-api/messaging/rooms/<messaging_room_id>/messages` (the room id is the
//! `messaging_room_id` of `GET /backend-api/tbo/<uuid>~<id>`). Both sides of a room are `role:"user"`:
//! the author is told apart by `account_user_id`. Everything here is a pure function over JSON the
//! page already loaded; nothing makes a request.
use super::{NormalizedMessage, Role};
use serde_json::Value;

/// The `<uuid>~<id>` of a Dot page path, `None` for anything else (including a classic `/c/<id>`).
pub fn parse_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/dots/")?;
    let (uuid, id) = rest.split_once('~')?;
    let hex = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    let uuid_ok = uuid.len() == 36
        && uuid.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        && uuid.bytes().all(|b| b == b'-' || (b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    (uuid_ok && hex(id, 32)).then_some(rest)
}

/// The room id of the `tbo` document of a Dot.
pub fn room_id(tbo: &Value) -> Option<&str> {
    tbo["messaging_room_id"].as_str().filter(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Room messages (oldest first, as the endpoint answers) as transcript rows. `own` is the
/// `account_user_id` of the person: their rows are `user`, the Dot's rows are `assistant`. Deleted
/// rows and rows without text or id are skipped; unknown shapes never fail the read.
pub fn messages(page: &Value, own: &str) -> Vec<NormalizedMessage> {
    let Some(items) = page["items"].as_array() else { return Vec::new() };
    items
        .iter()
        .filter(|item| item["deleted_at"].is_null())
        .filter_map(|item| {
            let (id, text) = (item["id"].as_str()?, item["content"]["text"].as_str()?);
            let role = if item["account_user_id"].as_str() == Some(own) { Role::User } else { Role::Assistant };
            Some(NormalizedMessage {
                id: id.to_owned(),
                role,
                text: text.to_owned(),
                attachments: Vec::new(),
                create_time: item["created_at"].as_str().and_then(seconds),
                model: None,
                phase: None,
                completion_status: None,
                end_turn: None,
            })
        })
        .collect()
}

/// `2026-12-19T14:32:11.123456Z` as Unix seconds (None when it does not parse).
fn seconds(stamp: &str) -> Option<f64> {
    let date = chrono::DateTime::parse_from_rfc3339(stamp).ok()?;
    Some(date.timestamp_millis() as f64 / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const UUID: &str = "11111111-2222-4333-8444-555555555555";
    const TAIL: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn table_only_a_dots_path_names_a_dot() {
        let ok = format!("/dots/{UUID}~{TAIL}");
        for (path, expected) in [
            (ok.clone(), Some(format!("{UUID}~{TAIL}"))),
            ("/dots/home".to_owned(), None),
            (format!("/dots/{UUID}"), None),
            (format!("/dots/{UUID}~short"), None),
            (format!("/dots/{UUID}~{}", TAIL.to_uppercase()), None),
            (format!("/c/{UUID}"), None),
            (format!("/dots/{UUID}~{TAIL}/extra"), None),
            ("/".to_owned(), None),
        ] {
            assert_eq!(parse_path(&path).map(str::to_owned), expected, "{path}");
        }
    }

    #[test]
    fn the_room_id_comes_from_the_tbo_document_only() {
        assert_eq!(room_id(&json!({"messaging_room_id": TAIL})), Some(TAIL));
        assert_eq!(room_id(&json!({"messaging_room_id": "nope"})), None);
        assert_eq!(room_id(&json!({"id": TAIL})), None);
    }

    fn item(id: &str, author: &str, text: &str) -> Value {
        json!({"id": id, "created_at": "2026-12-19T14:00:01.500000Z", "role": "user", "account_user_id": author,
               "content": {"text": text, "attachments": []}, "deleted_at": null})
    }

    #[test]
    fn table_room_messages_become_a_transcript_by_author() {
        let page = json!({"items": [
            item("m1", "person", "hello"),
            item("m2", "dot", "hi there"),
            {"id": "m3", "account_user_id": "dot", "content": {"text": "gone"}, "deleted_at": "2026-12-19T14:01:00Z"},
            {"id": "m4", "account_user_id": "dot", "content": {}},
            item("m5", "person", "again"),
        ], "prev_cursor": null, "next_cursor": null});
        let rows = messages(&page, "person");
        let got: Vec<_> = rows.iter().map(|m| (m.id.as_str(), m.role.clone(), m.text.as_str())).collect();
        assert_eq!(got, vec![("m1", Role::User, "hello"), ("m2", Role::Assistant, "hi there"), ("m5", Role::User, "again")]);
        assert_eq!(rows[0].create_time, Some(1_797_688_801.5));
        for bad in [json!({}), json!({"items": null}), json!({"items": "x"})] {
            assert!(messages(&bad, "person").is_empty(), "{bad}");
        }
    }
}
