//! A runner reads every session it keeps before it answers, so one read of a
//! session file must not cost a system call for each byte.
use super::*;

/// The read calls this thread has made.
fn read_calls() -> u64 {
    fs::read_to_string("/proc/thread-self/io")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("syscr: "))
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn a_session_is_read_in_a_few_calls_not_byte_by_byte() {
    let temp = tempfile::tempdir().unwrap();
    let row = json!({ "text": "x".repeat(200_000) });
    fs::write(temp.path().join("session"), row.to_string()).unwrap();
    let before = read_calls();
    let seen = read(temp.path()).unwrap();
    let calls = read_calls() - before;
    assert_eq!(seen, row);
    assert!(calls < 100, "{calls} read calls for one session");
}
