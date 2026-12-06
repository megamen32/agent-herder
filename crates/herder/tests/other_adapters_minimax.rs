#![allow(dead_code)]
#[path = "../src/bin/herder_native_stdio/owner_extra_harnesses/ports.rs"]
mod ports;
use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, NodeRef, SessionAddress},
};
use ports::{BoundMessages, Profile};
use std::{fs, time::Duration};

#[test]
fn selected_store_restart() {
    let sessions = std::env::temp_dir().join(format!("hx-mcode-test-{}", std::process::id()));
    fs::create_dir(&sessions).unwrap();
    let dir = sessions.join("2026/11/30/1234-session_bXZzX3Fh");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("messages.jsonl"),
        r#"{"message_id":"msg-qa","turn_id":"turn-qa","message":{"role":"user","content":"marker"}}
{"#,
    )
    .unwrap();
    let instance = InstanceRef {
        node: NodeRef("local".into()),
        instance_id: "qa".into(),
    };
    let mut a = SessionAddress {
        instance: instance.clone(),
        native_session_id: "mvs_qa".into(),
    };
    let reader = || {
        BoundMessages::open(
            instance.clone(),
            Some(Profile::MiniMaxStore {
                sessions: sessions.clone(),
            }),
            Duration::from_secs(1),
        )
        .unwrap()
        .unwrap()
    };
    assert!(
        BoundMessages::open(instance.clone(), None, Duration::from_secs(1))
            .unwrap()
            .is_none()
    );
    assert!(
        ports::external::ExternalMessages::configured(instance.clone(), None)
            .unwrap()
            .is_none()
    );
    let page = reader().read_messages(&a).unwrap();
    assert_eq!(page["partial"], true);
    assert_eq!(page["messages"][0]["id"], "msg-qa");
    assert_eq!(page["messages"][0]["turn_id"], "turn-qa");
    assert_eq!(reader().read_messages(&a).unwrap(), page);
    a.instance.instance_id = "other".into();
    assert!(reader().read_messages(&a).is_err());
    fs::remove_dir_all(sessions).unwrap();
}
