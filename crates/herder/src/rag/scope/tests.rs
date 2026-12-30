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
fn every_word_indexed_harness_is_indexed_and_scopes_stay_distinct() {
    for harness in ["codex","opencode","zcode","claude","chatgpt"] { assert!(supports_semantic(harness)); }
    for harness in ["zai","qoder","fast-agent","unknown"] { assert!(!supports_semantic(harness)); }
    let options=json!({"enabled":true,"harnesses":{"zcode":false}});
    assert!(switched_on(&options,"chatgpt") && !switched_on(&options,"zcode"));
    assert!(!switched_on(&json!({"enabled":false}),"codex"));
    let instance=InstanceRef{node:crate::domain::address::NodeRef("node".into()),instance_id:"instance".into()};
    assert_ne!(owner_scope("owner-a",&instance,"generation","codex"),owner_scope("owner-b",&instance,"generation","codex"));
    assert_ne!(owner_scope("owner-a",&instance,"generation","codex"),owner_scope("owner-a",&instance,"new-generation","codex"));
    assert_ne!(owner_scope("owner-a",&instance,"generation","codex"),owner_scope("owner-a",&instance,"generation","opencode"));
}

#[test]
fn with_exclusions_a_hit_keeps_only_the_session_s_current_workspace() {
    let registry=crate::store::unfenced_schema();
    let session=SessionRef("registered".into()); // no workspace declaration
    let denied=excluded_roots(&json!({"excludedFolders":["/synthetic/excluded"]})).unwrap();
    let none=Path::new("");
    assert!(project_allowed_with_current(&registry,&session,none,none,&denied));
    assert!(!project_allowed_with_current(&registry,&session,Path::new("/synthetic/allowed"),none,&denied));
    assert!(project_allowed_with_current(&registry,&session,Path::new("/synthetic/allowed"),Path::new("/synthetic/allowed"),&denied));
    assert!(project_allowed_with_current(&registry,&session,Path::new("/"),Path::new("/"),&denied));
    assert!(!project_allowed_with_current(&registry,&session,Path::new("/synthetic/excluded/p"),Path::new("/synthetic/excluded/p"),&denied));
    assert!(!project_allowed_with_current(&registry,&session,Path::new("/malformed/../path"),Path::new("/malformed/../path"),&denied));
    // Optional exclusions do not alter owner authorization when unset.
    let owner=SemanticOwner{profile:None,principal:"owner",generation:"generation",harness:"opencode",db:none,gate:none};
    let address=SessionAddress{instance:InstanceRef{node:crate::domain::address::NodeRef("node".into()),instance_id:"instance".into()},native_session_id:"native".into()};
    assert!(semantic_project_allowed(&registry,&session,&address,&owner,"/synthetic/allowed",&json!({})));
    assert!(!semantic_project_allowed(&registry,&session,&address,&owner,"",&json!({"excludedFolders":["/synthetic/excluded"]})));
}

#[test]
fn the_word_index_revision_alone_moves_the_witness() {
    let record=|project:&str|Record{harness:"codex".into(),source:"native".into(),project:PathBuf::from(project),
        owner_profile:PathBuf::from("/synthetic/owner.json"),principal:"fixture".into(),
        address:SessionAddress{instance:InstanceRef{node:crate::domain::address::NodeRef("node".into()),instance_id:"instance".into()},native_session_id:"native".into()},
        session_ref:SessionRef("registered".into())};
    let first=corpus_witness(&record(""),"generation","messages:v2:complete:1").unwrap();
    assert_eq!(first,corpus_witness(&record(""),"generation","messages:v2:complete:1").unwrap());
    assert_eq!(first.last_changed_ms,0);
    assert_ne!(first,corpus_witness(&record(""),"generation","messages:v2:complete:2").unwrap());
    assert_ne!(first,corpus_witness(&record("/synthetic/p"),"generation","messages:v2:complete:1").unwrap());
    assert_ne!(first,corpus_witness(&record(""),"new-generation","messages:v2:complete:1").unwrap());
}
