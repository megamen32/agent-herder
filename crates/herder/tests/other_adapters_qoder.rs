#![allow(dead_code)]
#[path = "../src/bin/herder_native_stdio/owner_extra_harnesses/ports.rs"]
mod owner_extra_harnesses;
use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, NodeRef, SessionAddress},
};
use owner_extra_harnesses::qoder::QoderReader;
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
    address.instance.instance_id = "other".into();
    assert!(reader().read_messages(&address).is_err());
    fs::remove_dir_all(profile).unwrap();
}
