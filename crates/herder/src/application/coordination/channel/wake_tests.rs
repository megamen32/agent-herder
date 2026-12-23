use super::super::{Channel, fold};
use super::*;

fn wakes(lines: &[&str], now_ms: i64) -> Vec<(String, u64, Vec<String>)> {
    let channel: Channel = fold(&lines.join("\n"));
    assert!(channel.skipped.is_empty(), "{:?}", channel.skipped);
    due_wakes(&channel, now_ms)
        .into_iter()
        .map(|w| (w.member, w.up_to, w.senders))
        .collect()
}

const JOIN: &str = r#"{"type":"join","from":"b","session":"s-1"}"#;
const TO_B: &str = r#"{"from":"a","text":"x","to":["b"]}"#;
const WOKEN: &str = r#"{"type":"wake","from":"b","upTo":1,"atMs":1000}"#;
const READ: &str = r#"{"type":"read","from":"b","upTo":1}"#;

#[test]
fn only_a_called_member_with_a_session_is_woken() {
    let one = vec![("b".to_owned(), 1, vec!["a".to_owned()])];
    assert_eq!(wakes(&[JOIN, TO_B], 0), one);
    assert_eq!(wakes(&[TO_B], 0), vec![], "no session");
    assert_eq!(wakes(&[JOIN, r#"{"from":"a","text":"all"}"#], 0), vec![]);
    assert_eq!(
        wakes(&[JOIN, r#"{"from":"a","text":"x","to":["c"]}"#], 0),
        vec![]
    );
    assert_eq!(
        wakes(&[JOIN, r#"{"from":"b","text":"x","to":["b"]}"#], 0),
        vec![]
    );
    let stopped = r#"{"type":"join","from":"b","session":""}"#;
    assert_eq!(wakes(&[JOIN, stopped, TO_B], 0), vec![]);
    let own = r#"{"from":"b","text":"q"}"#;
    let reply = r#"{"from":"a","text":"x","replyTo":1}"#;
    assert_eq!(wakes(&[JOIN, own, reply], 0)[0].1, 2);
}

#[test]
fn one_wake_until_read_or_an_hour() {
    assert_eq!(wakes(&[JOIN, TO_B, WOKEN], 2000), vec![]);
    assert_eq!(
        wakes(&[JOIN, TO_B, WOKEN, TO_B], 2000),
        vec![],
        "not read yet"
    );
    assert_eq!(wakes(&[JOIN, TO_B, WOKEN, READ, TO_B], 2000)[0].1, 2);
    assert_eq!(wakes(&[JOIN, TO_B, WOKEN, TO_B], 1000 + REWAKE_MS)[0].1, 2);
    assert_eq!(
        wakes(&[JOIN, TO_B, WOKEN], 1000 + REWAKE_MS),
        vec![],
        "same letter"
    );
    assert_eq!(wakes(&[JOIN, TO_B, READ], 0), vec![], "already read");
}

#[test]
fn retries_grow_and_end() {
    assert_eq!(retry_after(0), None);
    assert_eq!(retry_after(1), Some(60_000));
    assert_eq!(retry_after(5), Some(3_600_000));
    assert_eq!(retry_after(6), None);
}
