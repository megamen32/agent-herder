use super::super::super::{
    authority::registered_visible,
    metadata_paging::exact::tests::{fixture, instance},
    REGISTRY_LIMIT,
};
use super::*;
use std::path::Path;

#[test]
fn first_page_and_beyond_page_require_identical_revision_evidence() {
    let db = fixture();
    let instance = instance();
    // In-memory fictional metadata only. Deliberately no message table.
    db.execute_batch("PRAGMA query_only=OFF;
        CREATE TABLE session_search_state(session_ref TEXT PRIMARY KEY,snapshot_id TEXT,content_truncated INT);
        PRAGMA user_version=5;").unwrap();
    let address = |native: &str| SessionAddress {
        instance: instance.clone(),
        native_session_id: native.into(),
    };
    for (native, partial) in [("native-recent-2048", 0), ("native-old", 1)] {
        let key = canonical_session_ref(&address(native)).unwrap();
        db.execute(
            "INSERT INTO session_search_state VALUES(?1,'fixture-revision',?2)",
            rusqlite::params![key, partial],
        )
        .unwrap();
    }
    db.execute_batch("PRAGMA query_only=ON;").unwrap();
    let tx = db.unchecked_transaction().unwrap();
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
    for (native, partial) in [("native-recent-2048", false), ("native-old", true)] {
        let CandidatePreparation::PendingFreshResolution(candidate) =
            pager.prepare_candidate(native)
        else {
            panic!("fictional scoped candidate expected");
        };
        let metadata = candidate.registration();
        assert_eq!(
            visible
                .iter()
                .any(|(session, address)| session == &metadata.session
                    && address == &metadata.address),
            !partial
        );
        // Fictional observed canonical binding, not a real Writer or profile.
        // Production observe_exact obtains this from the real fresh Writer.
        let resolved = address(native);
        assert_eq!(
            observe_revision(&tx, metadata, Some(&resolved)),
            Ok(ObservedRevision {
                revision: "fixture-revision".into(),
                partial
            })
        );
        assert_eq!(
            observe_revision(&tx, metadata, None),
            Err("RAG source identity mismatch")
        );
        assert_eq!(
            observe_revision(&tx, metadata, Some(&address("wrong"))),
            Err("RAG source identity mismatch")
        );
        let missing_profile = SemanticOwner {
            profile: None,
            principal: "synthetic-owner",
            generation: "synthetic-generation",
            harness: "codex",
            db: Path::new("/fictional/db"),
            gate: Path::new("/fictional/gate"),
        };
        assert_eq!(
            observe_exact(&missing_profile, &candidate, &[]),
            Err("RAG current project unavailable")
        );
    }
    assert_eq!(
        pager.prepare_candidate("native-foreign-owner"),
        CandidatePreparation::Denied
    );
    assert_eq!(
        pager.prepare_candidate("native-foreign-generation"),
        CandidatePreparation::Denied
    );
    assert_eq!(
        pager.prepare_candidate("native-deleted"),
        CandidatePreparation::Denied
    );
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

#[test]
fn current_schema_and_exact_revision_are_mandatory_even_with_binding() {
    let db = fixture();
    db.execute_batch("PRAGMA query_only=OFF;
        CREATE TABLE session_search_state(session_ref TEXT PRIMARY KEY,snapshot_id TEXT,content_truncated INT);
        PRAGMA user_version=4;").unwrap();
    let instance = instance();
    {
        let tx = db.unchecked_transaction().unwrap();
        let pager = MetadataPager::new(
            &tx,
            "synthetic-owner",
            &instance,
            "synthetic-generation",
            "codex",
            &[],
        )
        .unwrap();
        let CandidatePreparation::PendingFreshResolution(candidate) =
            pager.prepare_candidate("native-old")
        else {
            panic!("fictional scoped candidate expected");
        };
        let metadata = candidate.registration();
        assert_eq!(
            observe_revision(&tx, metadata, Some(&metadata.address)),
            Err(corpus::WORD_INDEX_OLD)
        );
    }
    db.execute_batch("PRAGMA user_version=5; PRAGMA query_only=ON;")
        .unwrap();
    let tx = db.unchecked_transaction().unwrap();
    let pager = MetadataPager::new(
        &tx,
        "synthetic-owner",
        &instance,
        "synthetic-generation",
        "codex",
        &[],
    )
    .unwrap();
    let CandidatePreparation::PendingFreshResolution(candidate) =
        pager.prepare_candidate("native-old")
    else {
        panic!("fictional scoped candidate expected");
    };
    let metadata = candidate.registration();
    assert_eq!(
        observe_revision(&tx, metadata, Some(&metadata.address)),
        Err(corpus::NO_TEXT)
    );
}
