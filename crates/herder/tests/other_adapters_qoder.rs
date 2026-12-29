#![allow(dead_code)]
use herder::{
    adapters::qoder::QoderReader,
    domain::address::{InstanceRef, NodeRef, SessionAddress},
};
use std::fs;

#[test]
fn exact_profile_restart_and_partial_history() {
    let profile = std::env::temp_dir().join(format!("herder-qoder-test-{}", std::process::id()));
    fs::create_dir(&profile).unwrap();
    let project = profile.join("projects/one");
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("session.jsonl"), "{\"uuid\":\"marker\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n{").unwrap();
    let instance = InstanceRef {
        node: NodeRef("local".into()),
        instance_id: "qoder-qa".into(),
    };
    let mut address = SessionAddress {
        instance: instance.clone(),
        native_session_id: "session".into(),
    };
    let reader = || QoderReader {
        profile: profile.clone(),
        instance: instance.clone(),
    };
    let result = reader().read_messages(&address).unwrap();
    assert_eq!(result["messages"][0]["text"], "hello");
    assert_eq!(result["messages"][0]["id"], "marker");
    assert_eq!(result["partial"], true);
    assert_eq!(reader().read_messages(&address).unwrap(), result);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert_eq!(
        herder::application::scoped_stop::mcp_read::ScopedMessageReader::read_messages(
            &mut reader(), &address).unwrap(), result
    );
    address.instance.instance_id = "other".into();
    assert!(reader().read_messages(&address).is_err());
    address.instance = instance.clone();
    let duplicate = profile.join("projects/two");
    fs::create_dir_all(&duplicate).unwrap();
    fs::write(duplicate.join("session.jsonl"), b"fixture").unwrap();
    assert!(reader().read_messages(&address).is_err());
    fs::remove_dir_all(profile).unwrap();
}
