use super::*;
use serde_json::json;

const TBO:&str="11111111-2222-4333-8444-555555555555~0123456789abcdef0123456789abcdef";
const ROOM:&str="0123456789abcdef0123456789abcdef";
fn document()->Value {json!({"id":TBO,"messaging_room_id":ROOM,"owner_account_user_id":"owner"})}
fn row(n:u32)->Value {json!({"id":format!("{ROOM}~m{n}"),"account_user_id":"owner","created_at":format!("2026-12-20T10:{n:02}:00Z"),"content":{"text":format!("row {n}")},"deleted_at":null})}
fn page(items:Vec<Value>)->Value {json!({"items":items,"prev_cursor":null,"next_cursor":null})}

#[test]
fn first_bad_shape_keeps_legacy_projection_under_verified_identity() {
    let mut bad_id=row(2); bad_id["id"]=Value::Null;
    let mut bad_time=row(2); bad_time["created_at"]=json!("bad");
    let mut conflict=row(1); conflict["content"]["text"]=json!("different");
    for (items,limit,expected) in [
        (vec![row(1),json!({"future":"shape"}),row(3)],30,vec![1,3]),
        (vec![row(1),bad_id,row(3)],30,vec![1,3]),
        (vec![row(1),bad_time,row(3)],2,vec![2,3]),
        (vec![row(3),row(1),row(2)],30,vec![3,1,2]),
        (vec![row(1),conflict,row(3)],30,vec![1,3]),
    ] {
        let FirstHistory::Legacy(messages)=first_history(TBO,&document(),&page(items),limit).unwrap() else {panic!("must not page older")};
        assert_eq!(messages.into_iter().map(|message|message.id).collect::<Vec<_>>(),expected.into_iter().map(|n|format!("{ROOM}~m{n}")).collect::<Vec<_>>());
    }
}

#[test]
fn absent_document_id_is_only_legacy_not_paging() {
    let mut doc=document(); doc.as_object_mut().unwrap().remove("id");
    assert!(matches!(first_history(TBO,&doc,&page(vec![row(1)]),30),Ok(FirstHistory::Legacy(_))));
    assert!(matches!(first_history(TBO,&document(),&page(vec![row(1)]),30),Ok(FirstHistory::Page(_))));
    doc["id"]=Value::Null;
    assert!(matches!(first_history(TBO,&doc,&page(vec![row(1)]),30),Err(history::HistoryError::ForeignRoom)));
}

#[test]
fn foreign_explicit_identity_never_falls_back() {
    for key in ["room_id","messaging_room_id","tbo_id","owner_account_user_id"] {
        let mut first=page(vec![row(1),Value::Null,row(3)]); first[key]=json!("foreign");
        assert!(matches!(first_history(TBO,&document(),&first,30),Err(history::HistoryError::ForeignRoom)));
    }
    let mut doc=document(); doc["id"]=json!("foreign");
    assert!(matches!(first_history(TBO,&doc,&page(vec![row(1)]),30),Err(history::HistoryError::ForeignRoom)));
}
