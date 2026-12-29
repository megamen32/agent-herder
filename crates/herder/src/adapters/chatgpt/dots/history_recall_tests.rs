//! What one read of a room leaves for the next.
use super::*;
use serde_json::json;

const HEX: &str = "0123456789abcdef0123456789abcdef";

fn room(name: &str) -> RoomBinding {
    let tbo = format!("11111111-2222-4333-8444-555555555555~{HEX}");
    RoomBinding::from_tbo(&tbo, &json!({"id": tbo, "messaging_room_id": HEX, "owner_account_user_id": name})).unwrap()
}

fn id(n: u32) -> String { format!("{HEX}~m{n:04}") }

fn page(numbers: impl IntoIterator<Item = u32>) -> Value {
    let items: Vec<_> = numbers.into_iter().map(|n| json!({
        "id": id(n), "account_user_id": "person", "content": {"text": format!("row {n}")},
        "created_at": format!("2026-12-20T{:02}:{:02}:00Z", n / 60, n % 60), "deleted_at": null,
    })).collect();
    json!({"items": items, "prev_cursor": null, "next_cursor": null})
}

fn start(first: &Value, limit: usize) -> RoomHistory {
    RoomHistory::start_before(room("person"), first, limit).unwrap()
}

fn ids(history: RoomHistory) -> Vec<String> {
    history.finish().unwrap().messages.into_iter().map(|row| row.id).collect()
}

#[test]
fn child_answers_do_not_take_room_slots_even_after_recall() {
    let mut first = page(1..=4);
    first["items"][2]["reply_root_message_id"] = json!(id(1));
    first["items"][3]["reply_root_message_id"] = json!(id(2));
    let saved = start(&first, 4).remember().unwrap();
    let mut newest = page(4..=4);
    newest["items"][0]["reply_root_message_id"] = json!(id(2));
    for (roots, expected) in [
        (vec![], vec![3,4]), (vec![id(1)], vec![2,4]),
        (vec![id(2)], vec![2,3]), (vec![id(1),id(2)], vec![1,2]),
    ] {
        let mut history = start(&newest, 2);
        history.exclude_children(&roots);
        history.recall(&saved);
        assert_eq!(ids(history), expected.into_iter().map(id).collect::<Vec<_>>());
    }
}

#[test]
fn rows_seen_before_come_back_in_front_of_the_newest_page() {
    let seen = start(&page(1..=6), 6).remember().unwrap();
    let mut now = start(&page(5..=8), 8);
    now.recall(&seen);
    assert_eq!(now.older_cursor(), None, "nothing more to ask for");
    assert_eq!(ids(now), (1..=8).map(id).collect::<Vec<_>>());
    let mut more = start(&page(5..=8), 20);
    more.recall(&seen);
    assert_eq!(more.older_cursor(), Some(id(1).as_str()), "a longer read goes on from the oldest remembered row");
}

#[test]
fn a_gap_or_another_owner_recalls_nothing() {
    let seen = start(&page(1..=6), 6).remember().unwrap();
    let mut gap = start(&page(8..=9), 9);
    gap.recall(&seen);
    assert_eq!(gap.older_cursor(), Some(id(8).as_str()));
    let mut other = RoomHistory::start_before(room("someone"), &page(5..=8), 9).unwrap();
    other.recall(&seen);
    assert_eq!(ids(other), (5..=8).map(id).collect::<Vec<_>>());
}

#[test]
fn the_newest_page_wins_over_what_was_remembered() {
    let seen = start(&page(1..=6), 6).remember().unwrap();
    let mut first = page(5..=8);
    first["items"][1] = json!({"id": id(6), "deleted_at": "2026-12-21T00:00:00Z"});
    let mut now = start(&first, 8);
    now.recall(&seen);
    assert_eq!(ids(now), [1, 2, 3, 4, 5, 7, 8].map(id));
}

#[test]
fn the_beginning_of_the_room_is_remembered_and_the_memory_is_bounded() {
    let mut whole = start(&page(1..=3), 9);
    whole.accept_older(&id(1), &room("person"), &page([])).unwrap();
    let seen = whole.remember().unwrap();
    let mut again = start(&page(1..=3), 9);
    again.recall(&seen);
    assert_eq!(again.older_cursor(), None);

    // Remembered before anybody looked behind the first row: the read that finds nothing there is believed.
    let unsure = start(&page(1..=3), 3).remember().unwrap();
    let mut found = start(&page(2..=3), 9);
    found.recall(&unsure);
    found.accept_older(&id(1), &room("person"), &page([])).unwrap();
    found.recall(&unsure);
    assert_eq!(found.older_cursor(), None);
    assert!(!found.finish().unwrap().omitted);

    let mut long = start(&page(601..=1200), 1200);
    long.accept_older(&id(601), &room("person"), &page(1..=600)).unwrap();
    let kept = long.remember().unwrap();
    assert_eq!((kept.rows.len(), kept.next), (MAX_REMEMBERED, Some(id(201))));
}
