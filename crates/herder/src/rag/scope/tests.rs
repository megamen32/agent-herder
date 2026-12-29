use super::*;
use serde_json::json;

#[test]
fn optional_exclusions_are_component_aware_and_malformed_is_not_open_scope() {
    assert!(excluded_roots(&json!({})).unwrap().is_empty());
    let denied=excluded_roots(&json!({"excludedFolders":["/synthetic/blocked"]})).unwrap();
    assert!(excluded(&denied,Path::new("/synthetic/blocked/file"),Path::new("/synthetic/allowed")));
    assert!(excluded(&denied,Path::new("/synthetic/file"),Path::new("/synthetic/blocked/project")));
    assert!(!excluded(&denied,Path::new("/synthetic/blocked-other"),Path::new("/synthetic/allowed")));
    for bad in [json!({"excludedFolders":"relative"}),json!({"excludedFolders":["/synthetic/../other"]}),json!({"excludedFolders":["relative"]}),json!({"excludedFolders":[null]})] {
        assert!(excluded_roots(&bad).is_err());
    }
}

#[test]
fn only_native_search_harnesses_and_scopes_stay_distinct() {
    for harness in ["codex","opencode","zcode"] { assert!(supported(harness)); }
    for harness in ["chatgpt","claude","unknown"] { assert!(!supported(harness)); }
    let instance=InstanceRef{node:crate::domain::address::NodeRef("node".into()),instance_id:"instance".into()};
    assert_ne!(owner_scope("owner-a",&instance,"generation","codex"),owner_scope("owner-b",&instance,"generation","codex"));
    assert_ne!(owner_scope("owner-a",&instance,"generation","codex"),owner_scope("owner-a",&instance,"new-generation","codex"));
    assert_ne!(owner_scope("owner-a",&instance,"generation","codex"),owner_scope("owner-a",&instance,"generation","opencode"));
}
