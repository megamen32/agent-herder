#![allow(dead_code)]
use herder::adapters::minimax_code::archive;
use std::fs;

#[test]
fn selected_store_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let sessions = tmp.path();
    let dir = sessions.join("2026/11/30/1234-session_bXZzX3Fh");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("messages.jsonl"),
        r#"{"message_id":"msg-qa","turn_id":"turn-qa","message":{"role":"user","content":"marker"}}
{"#,
    )
    .unwrap();
    let read = || archive::messages(sessions, "mvs_qa", 200).unwrap();
    let page = read();
    assert_eq!(page[0]["id"], "msg-qa");
    assert_eq!(page[0]["turn_id"], "turn-qa");
    assert_eq!(read(), page);
    assert!(archive::messages(sessions, "wrong", 200).is_err());
}
