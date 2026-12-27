use super::*;
use serde_json::json;

const TBO:&str="11111111-2222-4333-8444-555555555555~0123456789abcdef0123456789abcdef";
const ROOM:&str="0123456789abcdef0123456789abcdef";
fn binding() -> RoomBinding {
    RoomBinding::from_tbo(TBO,&json!({"id":TBO,"messaging_room_id":ROOM,"owner_account_user_id":"person"})).unwrap()
}
fn page(numbers:&[u32], prev:Option<&str>) -> Value {
    json!({"room_id":ROOM,"items":numbers.iter().map(|n|json!({
        "id":format!("m{n}"),"account_user_id":if n%2==1 {"person"} else {"dot"},
        "content":{"text":format!("row {n}")},"created_at":format!("2026-12-20T10:{n:02}:00Z"),
        "deleted_at":null
    })).collect::<Vec<_>>(),"prev_cursor":prev,"next_cursor":null})
}
fn ids(result:&HistoryResult) -> Vec<&str> {result.messages.iter().map(|row|row.id.as_str()).collect()}

#[test]
fn latest_limit_and_exact_opaque_older_cursor_stop_without_extra_read() {
    let room=binding();
    let first=page(&[5,6],Some("opaque /+ cursor"));
    let history=RoomHistory::start(room.clone(),&first,2).unwrap();
    assert_eq!(history.older_cursor(),None);
    let result=history.finish().unwrap();
    assert_eq!(ids(&result),["m5","m6"]);
    assert!(result.omitted);
    let mut history=RoomHistory::start(room.clone(),&first,5).unwrap();
    assert_eq!(history.older_cursor(),Some("opaque /+ cursor"));
    history.accept_older("opaque /+ cursor",&room,&page(&[3,4,5],Some("older 2"))).unwrap();
    assert_eq!(history.older_cursor(),Some("older 2"));
    history.accept_older("older 2",&room,&page(&[1,2,3],None)).unwrap();
    assert_eq!(history.older_cursor(),None);
    let result=history.finish().unwrap();
    assert_eq!(ids(&result),["m2","m3","m4","m5","m6"]);
    assert!(result.omitted); // oldest row trimmed to the requested limit
    assert_eq!(result.pages_read,3);
    let history=RoomHistory::start(room,&page(&[1,2],None),20).unwrap();
    assert!(!history.finish().unwrap().omitted);
}

#[test]
fn repeat_cap_and_partial_error_preserve_only_the_validated_suffix() {
    let room=binding();
    let mut repeated=RoomHistory::start(room.clone(),&page(&[5,6],Some("a")),20).unwrap();
    repeated.accept_older("a",&room,&page(&[3,4,5],Some("a"))).unwrap();
    assert_eq!(repeated.older_cursor(),None);
    let result=repeated.finish().unwrap();
    assert_eq!(ids(&result),["m3","m4","m5","m6"]);
    assert!(result.omitted);
    assert_eq!(result.pages_read,2);

    let mut capped=RoomHistory::start(room.clone(),&page(&[11],Some("older-10")),20).unwrap();
    for n in (2..=10).rev() {
        let cursor=format!("older-{n}");
        assert_eq!(capped.older_cursor(),Some(cursor.as_str()));
        capped.accept_older(&cursor,&room,&page(&[n],Some(&format!("older-{}",n-1)))).unwrap();
    }
    assert_eq!(capped.older_cursor(),None);
    let result=capped.finish().unwrap();
    assert_eq!(result.pages_read,MAX_PAGES);
    assert_eq!(ids(&result),["m2","m3","m4","m5","m6","m7","m8","m9","m10","m11"]);
    assert!(result.omitted);

    let mut failed=RoomHistory::start(room.clone(),&page(&[5,6],Some("a")),20).unwrap();
    failed.older_failed("a").unwrap();
    assert_eq!(failed.older_cursor(),None);
    let result=failed.finish().unwrap();
    assert_eq!(ids(&result),["m5","m6"]);
    assert!(result.omitted);
    let mut empty=RoomHistory::start(room,&page(&[],Some("a")),20).unwrap();
    empty.older_failed("a").unwrap();
    assert_eq!(empty.finish(),Err(HistoryError::IncompleteWithoutMessages));
}

#[test]
fn malformed_nontext_page_cannot_be_confused_with_a_complete_history() {
    let room=binding();
    let first=page(&[5,6],Some("a"));
    let malformed=json!({"room_id":ROOM,"items":[{}],"prev_cursor":null,"next_cursor":null});
    let mut history=RoomHistory::start(room.clone(),&first,20).unwrap();
    assert_eq!(history.accept_older("a",&room,&malformed),Err(HistoryError::MalformedPage));
    assert_eq!(history.older_cursor(),None);
    let result=history.finish().unwrap();
    assert_eq!(ids(&result),["m5","m6"]);
    assert!(result.omitted);

    for invalid in [
        json!({"id":"missing-attachment","account_user_id":"dot","created_at":"2026-12-20T10:03:00Z","content":{}}),
        json!({"id":"empty-attachment","account_user_id":"dot","created_at":"2026-12-20T10:03:00Z","content":{"attachments":[]}}),
        json!({"id":"invalid-time","account_user_id":"dot","created_at":"not-a-timestamp","content":{"text":"x"}}),
        json!({"id":"invalid-tombstone","deleted_at":true}),
        json!({"id":"wrong-content","account_user_id":"dot","created_at":"2026-12-20T10:03:00Z","content":{"text":5,"attachments":[{"id":"file"}]}}),
    ] {
        let malformed=json!({"room_id":ROOM,"items":[invalid],"prev_cursor":null,"next_cursor":null});
        assert!(matches!(RoomHistory::start(room.clone(),&malformed,20),Err(HistoryError::MalformedPage)));
    }

    let genuine_nontext=json!({"room_id":ROOM,"items":[
        {"id":"deleted","deleted_at":"2026-12-20T10:02:00Z","content":{}},
        {"id":"attachment","account_user_id":"dot","created_at":"2026-12-20T10:03:00Z",
         "content":{"attachments":[{"id":"fixture-file"}]}}
    ],"prev_cursor":null,"next_cursor":null});
    let mut history=RoomHistory::start(room.clone(),&first,20).unwrap();
    history.accept_older("a",&room,&genuine_nontext).unwrap();
    let result=history.finish().unwrap();
    assert_eq!(ids(&result),["m5","m6"]);
    assert!(!result.omitted);
}

#[test]
fn overlap_cannot_collapse_different_native_assistant_authors() {
    let room=binding();
    let first=page(&[4,5,6],Some("a"));
    let mut older=page(&[2,3,4],None);
    older["items"][2]["account_user_id"]=json!("another-assistant");
    let mut history=RoomHistory::start(room.clone(),&first,20).unwrap();
    assert_eq!(history.accept_older("a",&room,&older),Err(HistoryError::ConflictingOverlap));
    let result=history.finish().unwrap();
    assert_eq!(ids(&result),["m4","m5","m6"]);
    assert!(result.omitted);
}

#[test]
fn overlap_cannot_collapse_distinct_native_submillisecond_times() {
    let room=binding();
    let mut first=page(&[5,6],Some("a"));
    first["items"][0]["created_at"]=json!("2026-12-20T10:05:00.000001Z");
    let mut older=page(&[3,4,5],None);
    older["items"][2]["created_at"]=json!("2026-12-20T10:05:00.000002Z");
    let mut history=RoomHistory::start(room.clone(),&first,20).unwrap();
    assert_eq!(history.accept_older("a",&room,&older),Err(HistoryError::ConflictingOverlap));
    let result=history.finish().unwrap();
    assert_eq!(ids(&result),["m5","m6"]);
    assert!(result.omitted);
}

fn skipped_row(id:&str, deleted:bool) -> Value {
    if deleted { json!({"id":id,"deleted_at":"2026-12-20T10:09:00Z","content":{}}) }
    else { json!({"id":id,"account_user_id":"person","created_at":"2026-12-20T10:05:00Z",
        "content":{"attachments":[{"id":"fixture-file"}]}}) }
}

fn assert_newest_skipped_conflict(deleted:bool) {
    let room=binding();
    {
        let mut newest=page(&[5,6],Some("a"));
        newest["items"][0]=skipped_row("m5",deleted);
        let mut h=RoomHistory::start(room.clone(),&newest,20).unwrap();
        assert_eq!(h.accept_older("a",&room,&page(&[3,4,5],None)),Err(HistoryError::ConflictingOverlap),
            "skipped newest identity {deleted} must not become an older text row");
        let result=h.finish().unwrap();
        assert_eq!(ids(&result),["m6"]);
        assert!(result.omitted);
    }
}

#[test]
fn deleted_newest_identity_cannot_be_resurrected() { assert_newest_skipped_conflict(true); }

#[test]
fn attachment_only_newest_identity_cannot_become_older_text() { assert_newest_skipped_conflict(false); }

fn assert_older_skipped_conflict(deleted:bool) {
    let room=binding();
    {
        let mut older=page(&[3,4,5],None);
        older["items"][2]=skipped_row("m5",deleted);
        let mut h=RoomHistory::start(room.clone(),&page(&[5,6],Some("a")),20).unwrap();
        assert_eq!(h.accept_older("a",&room,&older),Err(HistoryError::ConflictingOverlap));
        let result=h.finish().unwrap();
        assert_eq!(ids(&result),["m5","m6"],"preserve only the newer validated suffix");
        assert!(result.omitted);
    }
}

#[test]
fn older_deleted_identity_conflicts_with_validated_live_text() { assert_older_skipped_conflict(true); }

#[test]
fn older_attachment_only_identity_conflicts_with_validated_live_text() { assert_older_skipped_conflict(false); }

fn assert_within_page_conflict(deleted:bool) {
    let room=binding();
    {
        for reverse in [true,false] {
            let mut mixed=page(&[5,5,6],None);
            mixed["items"][if reverse {1} else {0}]=skipped_row("m5",deleted);
            assert!(matches!(RoomHistory::start(room.clone(),&mixed,20),Err(HistoryError::ConflictingOverlap)));
        }
    }
}

#[test]
fn deleted_and_visible_identity_within_one_page_is_invalid() { assert_within_page_conflict(true); }

#[test]
fn attachment_only_and_visible_identity_within_one_page_is_invalid() { assert_within_page_conflict(false); }

#[test]
fn oversized_private_identity_page_stops_without_replacing_suffix() {
    let room=binding();
    let oversized=json!({"room_id":ROOM,"items":vec![skipped_row("same",true);MAX_PAGE_ITEMS+1],
        "prev_cursor":null,"next_cursor":null});
    let mut h=RoomHistory::start(room.clone(),&page(&[5,6],Some("a")),20).unwrap();
    assert_eq!(h.accept_older("a",&room,&oversized),Err(HistoryError::MalformedPage));
    let result=h.finish().unwrap();
    assert_eq!(ids(&result),["m5","m6"]);
    assert!(result.omitted);
}

#[test]
fn repeated_valid_skipped_boundary_does_not_leak_or_consume_message_limit() {
    let room=binding();
    for deleted in [true,false] {
        let mut newest=page(&[5,6],Some("a"));
        newest["items"][0]=skipped_row("m5",deleted);
        let mut older=page(&[3,4,5],None);
        older["items"][2]=skipped_row("m5",deleted);
        let mut h=RoomHistory::start(room.clone(),&newest,3).unwrap();
        assert_eq!(h.older_cursor(),Some("a"),"one displayed row is not a full limit");
        h.accept_older("a",&room,&older).unwrap();
        let result=h.finish().unwrap();
        assert_eq!(ids(&result),["m3","m4","m6"]);
        assert!(!result.omitted);
    }
}

#[test]
fn malformed_foreign_and_conflicting_older_pages_do_not_replace_the_suffix() {
    let room=binding();
    assert!(RoomBinding::from_tbo(TBO,&json!({"id":"foreign","messaging_room_id":ROOM,"owner_account_user_id":"person"})).is_none());
    let first=page(&[5,6],Some("a"));
    let mut changed=page(&[3,4,5],None);changed["items"][2]["content"]["text"]=json!("different");
    let mut foreign=page(&[3,4],None);foreign["room_id"]=json!("foreign");
    let mut malformed=page(&[3,4],None);malformed["items"]=Value::Null;
    let mut bad_cursor=page(&[3,4],None);bad_cursor["prev_cursor"]=json!("");
    let mut duplicate=page(&[3,3,4],None);duplicate["items"][1]["content"]["text"]=json!("conflict");
    for (older,error) in [(changed,HistoryError::ConflictingOverlap),(foreign,HistoryError::ForeignRoom),
        (malformed,HistoryError::MalformedPage),(bad_cursor,HistoryError::MalformedPage),
        (duplicate,HistoryError::ConflictingOverlap),(page(&[3,6],None),HistoryError::ConflictingOverlap),
        (page(&[7,8],None),HistoryError::ConflictingOverlap)] {
        let mut h=RoomHistory::start(room.clone(),&first,20).unwrap();
        assert_eq!(h.accept_older("a",&room,&older),Err(error));
        assert_eq!(h.older_cursor(),None);
        let result=h.finish().unwrap();
        assert_eq!(ids(&result),["m5","m6"]);
        assert!(result.omitted);
    }
    let mut foreign_binding=room.clone();foreign_binding.owner="other".into();
    let mut h=RoomHistory::start(room.clone(),&first,20).unwrap();
    assert_eq!(h.accept_older("a",&foreign_binding,&page(&[3,4],None)),Err(HistoryError::ForeignRoom));
    assert_eq!(ids(&h.finish().unwrap()),["m5","m6"]);
    let mut wrong_cursor=RoomHistory::start(room.clone(),&first,20).unwrap();
    assert_eq!(wrong_cursor.accept_older("wrong",&room,&page(&[3,4],None)),Err(HistoryError::UnexpectedCursor));
    assert!(wrong_cursor.finish().unwrap().omitted);
    assert!(matches!(RoomHistory::start(room.clone(),&json!({"items":null}),20),Err(HistoryError::MalformedPage)));
    let mut bad_first=first;bad_first["room_id"]=json!("other");
    assert!(matches!(RoomHistory::start(room,&bad_first,20),Err(HistoryError::ForeignRoom)));
}
