use super::*;
use serde_json::json;

const TBO: &str = "11111111-2222-4333-8444-555555555555~0123456789abcdef0123456789abcdef";
const ROOM: &str = "0123456789abcdef0123456789abcdef";
fn room() -> RoomBinding { RoomBinding::from_tbo(TBO, &json!({"id":TBO,"messaging_room_id":ROOM,"owner_account_user_id":"owner"})).unwrap() }
fn id(n:u32) -> String { format!("{ROOM}~message-{n}") }
fn page(numbers: impl IntoIterator<Item=u32>) -> Value {
    json!({"items": numbers.into_iter().map(|n| json!({"id":id(n),"created_at":format!("2026-12-20T10:{n:02}:00Z"),"account_user_id":"owner","content":{"text":format!("row {n}")},"deleted_at":null})).collect::<Vec<_>>(),"prev_cursor":null,"next_cursor":null})
}
#[test]
fn null_wire_cursors_do_not_hide_older_messages() {
    let mut history = RoomHistory::start(room(), &page(21..=40), 30).unwrap();
    assert_eq!(history.older_cursor(), Some(id(21).as_str()));
    history.accept_older(&id(21), &room(), &page(1..=20)).unwrap();
    assert_eq!(history.older_cursor(),None);
    let result=history.finish().unwrap();
    assert_eq!(result.messages.into_iter().map(|message|message.id).collect::<Vec<_>>(), (11..=40).map(id).collect::<Vec<_>>());
    assert!(result.omitted);
}
