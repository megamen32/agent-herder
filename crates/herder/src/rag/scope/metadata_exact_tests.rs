use super::super::super::{authority::registered_visible, REGISTRY_LIMIT};
use super::*;
use crate::domain::address::NodeRef;
use serde_json::json;

pub(in super::super::super) fn instance() -> InstanceRef {
    InstanceRef {
        node: NodeRef("synthetic-node".into()),
        instance_id: "synthetic-instance".into(),
    }
}

pub(in super::super::super) fn fixture() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    // Fictional registration metadata only. No account, body/index or live
    // path. The relevant immutable unique key has the production shape.
    db.execute_batch("CREATE TABLE session_bindings(
        session_ref TEXT PRIMARY KEY,node_ref TEXT NOT NULL,instance_id TEXT NOT NULL,native_session_id TEXT NOT NULL,
        UNIQUE(node_ref,instance_id,native_session_id));
        CREATE TABLE lineage(session_ref TEXT PRIMARY KEY,creator_ref TEXT,parent_ref TEXT,sender_ref TEXT);
        CREATE TABLE humanstop_sessions(session_ref TEXT PRIMARY KEY,authority_generation TEXT);
        CREATE TABLE humanstop_authority(singleton INTEGER PRIMARY KEY,generation TEXT);
        CREATE TABLE humanstop_scopes(session_ref TEXT,scope_ref TEXT);
        CREATE TABLE intents(request_key TEXT,native_receipt TEXT,payload_hash TEXT,principal TEXT,target TEXT,state TEXT);
        CREATE TABLE settings(scope TEXT,setting_key TEXT,value_json TEXT,revision INTEGER,updated_at TEXT,PRIMARY KEY(scope,setting_key));
        INSERT INTO humanstop_authority VALUES(1,'synthetic-generation');
        INSERT INTO session_bindings VALUES('old','synthetic-node','synthetic-instance','native-old');
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<2048)
        INSERT INTO session_bindings SELECT printf('recent-%04d',i),'synthetic-node','synthetic-instance',printf('native-recent-%04d',i) FROM n;
        INSERT INTO session_bindings VALUES
        ('foreign-owner','synthetic-node','synthetic-instance','native-foreign-owner'),
        ('foreign-generation','synthetic-node','synthetic-instance','native-foreign-generation'),
        ('foreign-node','other-node','synthetic-instance','native-old'),
        ('foreign-instance','synthetic-node','other-instance','native-old'),
        ('unproved','synthetic-node','synthetic-instance','native-unproved');
        INSERT INTO lineage SELECT session_ref,CASE WHEN session_ref='foreign-owner' THEN 'other-owner' ELSE 'synthetic-owner' END,NULL,NULL FROM session_bindings;
        INSERT INTO humanstop_sessions SELECT session_ref,CASE WHEN session_ref='foreign-generation' THEN 'other-generation' ELSE 'synthetic-generation' END FROM session_bindings;
        INSERT INTO lineage VALUES('orphan','synthetic-owner',NULL,NULL);
        INSERT INTO humanstop_sessions VALUES('orphan','synthetic-generation');
        INSERT INTO humanstop_scopes SELECT session_ref,'global' FROM lineage;
        INSERT INTO humanstop_scopes SELECT session_ref,'session:'||session_ref FROM lineage;").unwrap();
    // Same fictional creation-receipt shape as existing ListingProofs tests.
    // Only two scoped rows carry a current membership witness; no real grant.
    let instance = instance();
    let target = serde_json::to_string(&instance).unwrap();
    for (session, native) in [
        ("old", "native-old"),
        ("recent-2048", "native-recent-2048"),
        ("orphan", "native-deleted"),
    ] {
        let key = format!("fixture-{session}");
        let receipt = json!({
            "version":1,"request_key":key,"instance":instance,
            "native_session_id":native,"session_ref":session,
        })
        .to_string();
        db.execute("INSERT INTO intents VALUES (?1,?2,'create-v1:fixture','synthetic-owner',?3,'confirmed')",
            params![key,receipt,target]).unwrap();
    }
    db.execute("INSERT INTO settings VALUES ('session:old','session.workspace.v1',?1,1,'fixture-time')",
        [json!({"node_ref":"synthetic-node","path":"/fixture/project/./nested","project_ref":null,"purpose":null}).to_string()]).unwrap();
    db.execute_batch("PRAGMA query_only=ON;").unwrap();
    db
}

#[test]
fn exact_metadata_matches_first_page_and_finds_beyond_bound_without_widening() {
    let db = fixture();
    let tx = db.unchecked_transaction().unwrap();
    let instance = instance();
    let pager = MetadataPager::new(
        &tx,
        "synthetic-owner",
        &instance,
        "synthetic-generation",
        "codex",
        &[],
    )
    .unwrap();
    let (visible, truncated) = registered_visible(
        &tx,
        "synthetic-owner",
        &instance,
        "synthetic-generation",
        "codex",
        REGISTRY_LIMIT,
    )
    .unwrap();
    assert!(truncated);
    assert_eq!(visible.len(), 1);
    let recent = pager.exact_metadata("native-recent-2048").unwrap().unwrap();
    assert_eq!((recent.session.clone(), recent.address.clone()), visible[0]);
    assert!(recent.project.as_os_str().is_empty());
    assert!(!visible.iter().any(|(s, _)| s.0 == "old"));
    let old = pager.exact_metadata("native-old").unwrap().unwrap();
    assert_eq!(old.session.0, "old");
    assert_eq!(old.address.native_session_id, "native-old");
    assert_eq!(old.project, PathBuf::from("/fixture/project/nested"));
    for native in [
        "native-foreign-owner",
        "native-foreign-generation",
        "native-unproved",
        "native-deleted",
        "unknown",
        "old",
    ] {
        assert!(pager.exact_metadata(native).unwrap().is_none(), "{native}");
    }
    assert!(matches!(pager.exact_metadata(""), Err(DENIED)));
    let denied = [PathBuf::from("/fixture/project")];
    let restricted = MetadataPager::new(
        &tx,
        "synthetic-owner",
        &instance,
        "synthetic-generation",
        "codex",
        &denied,
    )
    .unwrap();
    assert!(restricted.exact_metadata("native-old").unwrap().is_none());
    assert!(restricted
        .exact_metadata("native-recent-2048")
        .unwrap()
        .is_some());
    let wrong_owner = MetadataPager::new(
        &tx,
        "other-owner",
        &instance,
        "synthetic-generation",
        "codex",
        &[],
    )
    .unwrap();
    assert!(wrong_owner.exact_metadata("native-old").unwrap().is_none());
    let wrong_generation = MetadataPager::new(
        &tx,
        "synthetic-owner",
        &instance,
        "other-generation",
        "codex",
        &[],
    )
    .unwrap();
    assert!(wrong_generation
        .exact_metadata("native-old")
        .unwrap()
        .is_none());
    let other_node = InstanceRef {
        node: NodeRef("other-node".into()),
        instance_id: instance.instance_id.clone(),
    };
    let wrong_node = MetadataPager::new(
        &tx,
        "synthetic-owner",
        &other_node,
        "synthetic-generation",
        "codex",
        &[],
    )
    .unwrap();
    assert!(wrong_node.exact_metadata("native-old").unwrap().is_none());
    let other_instance = InstanceRef {
        node: instance.node.clone(),
        instance_id: "other-instance".into(),
    };
    let wrong_instance = MetadataPager::new(
        &tx,
        "synthetic-owner",
        &other_instance,
        "synthetic-generation",
        "codex",
        &[],
    )
    .unwrap();
    assert!(wrong_instance
        .exact_metadata("native-old")
        .unwrap()
        .is_none());
}

#[test]
fn lookup_uses_unique_key_and_refuses_bad_reverse_identity() {
    let db = fixture();
    let instance = instance();
    let mut statement = db
        .prepare(&format!("EXPLAIN QUERY PLAN {EXACT_SQL}"))
        .unwrap();
    let plan = statement
        .query_map(
            params![
                "synthetic-owner",
                instance.node.0,
                instance.instance_id,
                "synthetic-generation",
                "native-old"
            ],
            |r| r.get::<_, String>(3),
        )
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join("\n");
    assert!(
        plan.contains("node_ref=? AND instance_id=? AND native_session_id=?"),
        "{plan}"
    );
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
    let address = SessionAddress {
        instance: instance.clone(),
        native_session_id: "native-old".into(),
    };
    assert!(check_reverse_binding(&db, &SessionRef("old".into()), &address).is_ok());
    assert_eq!(
        check_reverse_binding(&db, &SessionRef("recent-2048".into()), &address),
        Err(MISMATCH)
    );
    assert_eq!(
        check_reverse_binding(&db, &SessionRef("orphan".into()), &address),
        Err(MISMATCH)
    );
}

#[test]
fn malformed_duplicate_exact_key_fails_closed() {
    let db = Connection::open_in_memory().unwrap();
    // Corrupt synthetic key shape deliberately has no canonical UNIQUE.
    db.execute_batch("CREATE TABLE session_bindings(session_ref TEXT,node_ref TEXT,instance_id TEXT,native_session_id TEXT);
        CREATE TABLE lineage(session_ref TEXT,creator_ref TEXT);
        CREATE TABLE humanstop_sessions(session_ref TEXT,authority_generation TEXT);
        INSERT INTO session_bindings VALUES('a','synthetic-node','synthetic-instance','native-old'),('b','synthetic-node','synthetic-instance','native-old');
        INSERT INTO lineage VALUES('a','synthetic-owner'),('b','synthetic-owner');
        INSERT INTO humanstop_sessions VALUES('a','synthetic-generation'),('b','synthetic-generation');
        PRAGMA query_only=ON;").unwrap();
    assert!(matches!(
        exact_candidate(
            &db,
            "synthetic-owner",
            &instance(),
            "synthetic-generation",
            "native-old"
        ),
        Err(MISMATCH)
    ));
}

#[test]
fn pending_candidate_identity_never_substitutes_for_the_fresh_resolver() {
    use super::super::super::authority::{registered_candidates, workspace_project};
    let db = fixture();
    let tx = db.unchecked_transaction().unwrap();
    let instance = instance();
    let pager = MetadataPager::new(
        &tx,
        "synthetic-owner",
        &instance,
        "synthetic-generation",
        "codex",
        &[],
    )
    .unwrap();
    // Existing direct resolver starts with exactly this bounded query; the
    // old key does not appear. This fixture has no protected profile, schema
    // for the word index or revision. Never call a real resolver or create a permit.
    let (bounded, truncated) = registered_candidates(
        &tx,
        "synthetic-owner",
        &instance,
        "synthetic-generation",
        REGISTRY_LIMIT,
    )
    .unwrap();
    assert!(truncated);
    assert!(!bounded.iter().any(|(_, native)| native == "native-old"));
    let (visible, _) = registered_visible(
        &tx,
        "synthetic-owner",
        &instance,
        "synthetic-generation",
        "codex",
        REGISTRY_LIMIT,
    )
    .unwrap();
    let (session, address) = &visible[0];
    let CandidatePreparation::PendingFreshResolution(candidate) =
        pager.prepare_candidate("native-recent-2048")
    else {
        panic!("pending metadata expected");
    };
    // Only a fictional identity value matching the direct resolver candidate
    // field shape. It provides no revision or verified profile.
    let identity = Record {
        harness: "codex".into(),
        source: address.native_session_id.clone(),
        project: workspace_project(&tx, session).unwrap(),
        owner_profile: PathBuf::from("/fictional/not-a-profile"),
        principal: "synthetic-owner".into(),
        address: address.clone(),
        session_ref: session.clone(),
    };
    assert_eq!(
        candidate.compare_fresh_identity(&identity, "synthetic-generation"),
        CandidateIdentity::MetadataMatchesOnly
    );
    for changed in [
        Record {
            principal: "other-owner".into(),
            ..identity.clone()
        },
        Record {
            harness: "other-harness".into(),
            ..identity.clone()
        },
        Record {
            project: PathBuf::from("/different/project"),
            ..identity.clone()
        },
        Record {
            source: "alias".into(),
            ..identity.clone()
        },
        Record {
            session_ref: SessionRef("other-registration".into()),
            ..identity.clone()
        },
        Record {
            address: SessionAddress {
                instance: InstanceRef {
                    node: NodeRef("other-node".into()),
                    instance_id: instance.instance_id.clone(),
                },
                native_session_id: address.native_session_id.clone(),
            },
            ..identity.clone()
        },
        Record {
            address: SessionAddress {
                instance: InstanceRef {
                    node: instance.node.clone(),
                    instance_id: "other-instance".into(),
                },
                native_session_id: address.native_session_id.clone(),
            },
            ..identity.clone()
        },
    ] {
        assert_eq!(
            candidate.compare_fresh_identity(&changed, "synthetic-generation"),
            CandidateIdentity::Changed
        );
    }
    assert_eq!(
        candidate.compare_fresh_identity(&identity, "other-generation"),
        CandidateIdentity::Changed
    );
    let CandidatePreparation::PendingFreshResolution(old) = pager.prepare_candidate("native-old")
    else {
        panic!("beyond-page key must remain pending");
    };
    assert_eq!(
        old.metadata.project,
        PathBuf::from("/fixture/project/nested")
    );
    assert_eq!(
        old.compare_fresh_identity(&identity, "synthetic-generation"),
        CandidateIdentity::Changed
    );
    for native in [
        "",
        "old",
        "unknown",
        "native-unproved",
        "native-deleted",
        "native-foreign-owner",
        "native-foreign-generation",
    ] {
        assert_eq!(
            pager.prepare_candidate(native),
            CandidatePreparation::Denied
        );
    }
    let denied = [PathBuf::from("/fixture/project")];
    let restricted = MetadataPager::new(
        &tx,
        "synthetic-owner",
        &instance,
        "synthetic-generation",
        "codex",
        &denied,
    )
    .unwrap();
    assert_eq!(
        restricted.prepare_candidate("native-old"),
        CandidatePreparation::Denied
    );
}
