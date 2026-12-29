use super::*;

#[test]
fn only_leaf_starts_and_cancellation_is_reversible() {
    let file = item("plan",r#", "size":"S""#) + &item("leaf",r#", "parent":"plan","size":"S""#);
    assert_eq!(ids(&file,"p",4),["leaf"]);
    let cancelled = file + "{\"type\":\"task\",\"from\":\"lead\",\"id\":\"plan\",\"state\":\"cancelled\"}\n";
    assert!(ids(&cancelled,"p",4).is_empty());
    assert_eq!(ids(&(cancelled + r#"{"type":"task","from":"lead","id":"plan","state":"open"}"#),"p",4),["leaf"]);
}
