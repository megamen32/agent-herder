use super::*;

#[test]
fn filters_sorts_newest_first_and_counts_omitted() {
    let rows = json!({"complete":true,"sessions":[
        {"id":"a","status":"idle","lastActivity":1000},
        {"id":"b","status":"running","lastActivity":"2026-12-06T00:00:00.000Z"},
        {"id":"c","status":"idle","lastActivity":3000},
        {"id":"d","status":"idle"},
    ]});
    let shape = ListShape {
        limit: Some(2),
        status: Some("idle".into()),
        children_now: Some(4000),
    };
    let CallToolResponse::Complete(out) = shape.apply(CallToolResult::structured(rows).into())
    else {
        panic!("complete expected");
    };
    let value = out.structured_content.unwrap();
    assert_eq!(value["children"]["text"], "2 children: done 2", "{value}");
    let ids: Vec<_> = value["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].clone())
        .collect();
    assert_eq!(ids, vec![json!("c"), json!("a")]);
    assert_eq!(value["matched"], 3);
    assert_eq!(value["omitted"], 1);
}
