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
    let mut history = RoomHistory::start_before(room(), &page(21..=40), 30).unwrap();
    assert_eq!(history.older_cursor(), Some(id(21).as_str()));
    history.accept_older(&id(21), &room(), &page(1..=20)).unwrap();
    assert_eq!(history.older_cursor(),None);
    let result=history.finish().unwrap();
    assert_eq!(result.messages.into_iter().map(|message|message.id).collect::<Vec<_>>(), (11..=40).map(id).collect::<Vec<_>>());
    assert!(result.omitted);
}

#[test]
fn short_pages_are_not_an_end_marker_but_an_empty_page_is() {
    let mut history=RoomHistory::start_before(room(), &page([5,6]), 10).unwrap();
    history.accept_older(&id(5), &room(), &page([3,4,5])).unwrap();
    assert_eq!(history.older_cursor(),Some(id(3).as_str()));
    history.accept_older(&id(3), &room(), &page([])).unwrap();
    assert_eq!(history.older_cursor(),None);
    let result=history.finish().unwrap();
    assert_eq!(result.messages.into_iter().map(|message|message.id).collect::<Vec<_>>(),(3..=6).map(id).collect::<Vec<_>>());
    assert!(!result.omitted);
    assert!(RoomHistory::start_before(room(),&page([]),10).unwrap().finish().unwrap().messages.is_empty());
}

#[test]
fn enough_visible_rows_do_not_trigger_an_extra_page() {
    let history=RoomHistory::start_before(room(),&page(21..=40),10).unwrap();
    assert_eq!(history.older_cursor(),None);
    let result=history.finish().unwrap();
    assert_eq!(result.pages_read,1);
    assert_eq!(result.messages.into_iter().map(|message|message.id).collect::<Vec<_>>(),(31..=40).map(id).collect::<Vec<_>>());
    assert!(result.omitted);
}

#[test]
fn skipped_native_oldest_row_is_the_anchor_and_does_not_consume_limit() {
    for deleted in [false,true] {
        let mut first=page([5,6]);
        if deleted { first["items"][0]["deleted_at"]=json!("2026-12-20T10:09:00Z"); }
        else { first["items"][0]["content"]=json!({"attachments":[{}]}); }
        let mut history=RoomHistory::start_before(room(),&first,2).unwrap();
        assert_eq!(history.older_cursor(),Some(id(5).as_str()));
        let mut older=page([4,5]);older["items"][1]=first["items"][0].clone();
        history.accept_older(&id(5),&room(),&older).unwrap();
        assert_eq!(history.older_cursor(),None);
        assert_eq!(history.finish().unwrap().messages.into_iter().map(|m|m.id).collect::<Vec<_>>(),[id(4),id(6)]);
    }
}

#[test]
fn invalid_or_repeating_boundary_and_later_error_preserve_only_known_suffix() {
    let first=page([5,6]);
    let mut malformed=page([3,4]);malformed["items"][0]["id"]=json!("missing-prefix");
    let mut foreign=page([3,4]);foreign["room_id"]=json!("different");
    for (older,expected) in [(page([5,6]),HistoryError::UnexpectedCursor),(malformed,HistoryError::MalformedPage),(foreign,HistoryError::ForeignRoom),(page([7,8]),HistoryError::ConflictingOverlap)] {
        let mut history=RoomHistory::start_before(room(),&first,10).unwrap();
        assert_eq!(history.accept_older(&id(5),&room(),&older),Err(expected));
        assert_eq!(history.older_cursor(),None);
        let result=history.finish().unwrap();
        assert_eq!(result.messages.into_iter().map(|m|m.id).collect::<Vec<_>>(),[id(5),id(6)]);
        assert!(result.omitted);
    }
    let mut history=RoomHistory::start_before(room(),&first,10).unwrap();
    history.older_failed(&id(5)).unwrap();
    assert_eq!(history.finish().unwrap().messages.into_iter().map(|m|m.id).collect::<Vec<_>>(),[id(5),id(6)]);
}

#[test]
fn before_mode_is_capped_even_when_every_short_page_progresses() {
    let mut history=RoomHistory::start_before(room(),&page([11]),20).unwrap();
    for n in (2..=10).rev() {
        history.accept_older(&id(n+1),&room(),&page([n])).unwrap();
    }
    assert_eq!(history.older_cursor(),None);
    let result=history.finish().unwrap();
    assert_eq!(result.pages_read,MAX_PAGES);
    assert!(result.omitted);
}

#[test]
fn newest_twenty_of_ten_pages_requires_only_the_first_page() {
    let page = |first:u32, last:u32| json!({
        "items":(first..=last).map(|n|json!({
            "id":id(n),"created_at":format!("2026-12-20T10:{:02}:{:02}Z",n/60,n%60),
            "account_user_id":"owner","content":{"text":format!("row {n}")},"deleted_at":null
        })).collect::<Vec<_>>(),"prev_cursor":null,"next_cursor":null
    });
    let mut full=RoomHistory::start_before(room(), &page(181,200), 200).unwrap();
    for first in [161,141,121,101,81,61,41,21,1] {
        let before=id(first+20);
        assert_eq!(full.older_cursor(),Some(before.as_str()));
        full.accept_older(&before,&room(),&page(first,first+19)).unwrap();
    }
    assert_eq!(full.older_cursor(),None);
    let full=full.finish().unwrap();
    assert_eq!(full.pages_read,10);
    let short=RoomHistory::start_before(room(), &page(181,200), 20).unwrap();
    assert_eq!(short.older_cursor(),None);
    let short=short.finish().unwrap();
    assert_eq!(short.pages_read,1);
    assert_eq!(short.messages,full.messages[180..]);
}

#[test]
fn a_picker_answered_on_a_newer_page_reads_closed_and_its_answer_row_stays_hidden() {
    let mut older = page([1, 2]);
    older["items"][1]["account_user_id"] = json!("dot");
    older["items"][1]["content"] = json!({"ask_question": {"question": "Which?", "options": ["A", "B"]}});
    older["items"][0]["content"] = json!({"text": "row 1"});
    let mut newer = page([2, 3, 4]);
    newer["items"][0] = older["items"][1].clone();
    newer["items"][1]["content"] = json!({"ask_question_response": {"message_id": id(2), "selected_index": 1}});
    let mut history = RoomHistory::start_before(room(), &newer, 10).unwrap();
    history.accept_older(&id(2), &room(), &older).unwrap();
    let messages = history.finish().unwrap().messages;
    assert_eq!(messages.iter().map(|m| m.id.clone()).collect::<Vec<_>>(), vec![id(1), id(2), id(4)]);
    let picker = messages[1].question.clone().expect("the picker");
    assert_eq!((picker.question.as_str(), picker.open, picker.chosen), ("Which?", false, Some(1)));
    assert_eq!(messages[1].text, "Which?");
}
