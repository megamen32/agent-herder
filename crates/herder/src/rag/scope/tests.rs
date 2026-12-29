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
    for harness in ["codex","opencode","zcode"] { assert!(supports_native(harness)); }
    for harness in ["chatgpt","claude","qoder","fast-agent","unknown"] { assert!(!supports_native(harness)); }
    let instance=InstanceRef{node:crate::domain::address::NodeRef("node".into()),instance_id:"instance".into()};
    assert_ne!(owner_scope("owner-a",&instance,"generation","codex"),owner_scope("owner-b",&instance,"generation","codex"));
    assert_ne!(owner_scope("owner-a",&instance,"generation","codex"),owner_scope("owner-a",&instance,"new-generation","codex"));
    assert_ne!(owner_scope("owner-a",&instance,"generation","codex"),owner_scope("owner-a",&instance,"generation","opencode"));
}

#[test]
fn moved_native_sqlite_project_revokes_old_vector_without_workspace() {
    use crate::domain::address::NodeRef;
    use std::{fs,os::unix::fs::PermissionsExt};
    // Real metadata-only SQLite store with no message/part table; reading a
    // transcript would fail. Private synthetic native home under current home.
    let temporary=tempfile::tempdir_in(std::env::home_dir().unwrap()).unwrap();
    fs::set_permissions(temporary.path(),fs::Permissions::from_mode(0o700)).unwrap();
    let home=temporary.path().canonicalize().unwrap();
    let allowed=home.join("allowed");
    let excluded_project=home.join("excluded");
    fs::create_dir(&allowed).unwrap();fs::create_dir(&excluded_project).unwrap();
    let native_db=home.join(".local/share/opencode/opencode.db");
    fs::create_dir_all(native_db.parent().unwrap()).unwrap();
    let native=rusqlite::Connection::open(&native_db).unwrap();
    native.execute_batch("CREATE TABLE session(id TEXT PRIMARY KEY,directory TEXT NOT NULL)").unwrap();
    native.execute("INSERT INTO session VALUES('native',?1)",[allowed.to_str().unwrap()]).unwrap();
    let address=SessionAddress{instance:InstanceRef{node:NodeRef("node".into()),instance_id:"instance".into()},native_session_id:"native".into()};
    let registry=crate::store::unfenced_schema();
    let session=SessionRef("registered".into()); // no workspace declaration
    let options=json!({"excludedFolders":[excluded_project]});
    let denied=excluded_roots(&options).unwrap();
    let (_,current,pin)=authority::source_metadata_at(&home,"opencode",&address,&denied).unwrap();
    drop(pin);
    assert!(project_allowed_with_current(&registry,&session,&allowed,&current,&denied));
    let owner=SemanticOwner{profile:None,principal:"owner",generation:"generation",harness:"opencode",db:&native_db,gate:&native_db};
    assert!(!semantic_project_allowed(&registry,&session,&address,&owner,allowed.to_str().unwrap(),&options));
    native.execute("UPDATE session SET directory=?1 WHERE id='native'",[excluded_project.to_str().unwrap()]).unwrap();
    assert!(authority::source_metadata_at(&home,"opencode",&address,&denied).is_err());
    assert!(!project_allowed_with_current(&registry,&session,&allowed,&excluded_project,&denied));
    assert!(!project_allowed_with_current(&registry,&session,&allowed,Path::new("/malformed/../path"),&denied));
    // Optional exclusions do not alter owner authorization when unset.
    assert!(semantic_project_allowed(&registry,&session,&address,&owner,allowed.to_str().unwrap(),&json!({})));
}

#[test]
fn rollout_fingerprint_metadata_detects_append_edit_and_replacement() {
    use std::{fs::{self,File,FileTimes,OpenOptions},io::Write,time::Duration};
    let temp=tempfile::tempdir().unwrap();
    let path=temp.path().join("rollout.jsonl");
    fs::write(&path,b"first fake line\n").unwrap();
    let pin=File::open(&path).unwrap();
    let initial=paths::stamp(&pin).unwrap().fingerprint().unwrap();
    assert_eq!(initial,paths::stamp(&pin).unwrap().fingerprint().unwrap());
    let prior_mtime=pin.metadata().unwrap().modified().unwrap();
    // A same-size edit with restored mtime must still differ through ctime.
    std::thread::sleep(Duration::from_millis(20));
    let mut writer=OpenOptions::new().write(true).open(&path).unwrap();
    writer.write_all(b"other fake line\n").unwrap();
    writer.set_times(FileTimes::new().set_modified(prior_mtime)).unwrap();
    let edited=paths::stamp(&pin).unwrap().fingerprint().unwrap();
    assert_ne!(initial,edited);
    assert_eq!(pin.metadata().unwrap().modified().unwrap(),prior_mtime);
    drop(writer);
    let mut writer=OpenOptions::new().append(true).open(&path).unwrap();
    writer.write_all(b"append\n").unwrap();
    assert_ne!(edited,paths::stamp(&pin).unwrap().fingerprint().unwrap());
    writer.set_len(3).unwrap();
    let shortened=paths::stamp(&pin).unwrap().fingerprint().unwrap();
    assert_ne!(edited,shortened);
    drop(writer);
    let other=temp.path().join("new.jsonl");
    fs::write(&other,b"new").unwrap();
    fs::rename(other,&path).unwrap();
    let replacement=File::open(&path).unwrap();
    assert_ne!(shortened,paths::stamp(&replacement).unwrap().fingerprint().unwrap());
}
