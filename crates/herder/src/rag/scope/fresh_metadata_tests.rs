use super::super::super::{
    authority::{
        bounded_candidate, read_selected, registered_visible, resolve_exact_for_test, resolve_with,
    },
    corpus,
    metadata_paging::exact::tests::{fixture, instance},
    REGISTRY_LIMIT,
};
use super::*;
use crate::{
    application::target::{RegistryUnavailable, SessionRegistry},
    domain::address::{InstanceRef, NodeRef, SessionRef},
    search::index::canonical_session_ref,
};
use rusqlite::OptionalExtension;
use std::path::Path;

// Test-only registry backed by the isolated fictional immutable bindings.
// The production resolver always passes the existing real Writer.
struct FixtureRegistry<'a>(&'a Connection);
impl SessionRegistry for FixtureRegistry<'_> {
    fn resolve(&self, session: &SessionRef) -> Result<Option<SessionAddress>, RegistryUnavailable> {
        self.0.query_row(
            "SELECT node_ref,instance_id,native_session_id FROM session_bindings WHERE session_ref=?1",
            [&session.0],
            |r| Ok(SessionAddress { instance: InstanceRef {
                node: NodeRef(r.get(0)?), instance_id: r.get(1)?,
            }, native_session_id: r.get(2)? }),
        ).optional().map_err(|_| RegistryUnavailable)
    }
}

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
    let registry = FixtureRegistry(&tx);
    let bounded = |native: &str| {
        bounded_candidate(
            &tx,
            &registry,
            "synthetic-owner",
            &instance,
            "synthetic-generation",
            "codex",
            native,
            &[],
        )
    };
    let (session, address_in_bound) = bounded("native-recent-2048").unwrap();
    let shared = current_revision(&tx, &session, &address_in_bound).unwrap();
    assert_eq!(shared.revision, "fixture-revision");
    assert_eq!(bounded("native-old"), Err("RAG scope denied"));
    assert_eq!(bounded("native-foreign-owner"), Err("RAG scope denied"));
    assert_eq!(
        bounded("native-foreign-generation"),
        Err("RAG scope denied")
    );
    assert_eq!(bounded("native-deleted"), Err("RAG scope denied"));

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
        // The isolated full strategy obtains this from the real fresh Writer.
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
        if !partial {
            assert_eq!(metadata.session, session);
            assert_eq!(metadata.address, address_in_bound);
            assert_eq!(metadata.project, shared.project);
        }
        let missing_profile = SemanticOwner {
            profile: None,
            principal: "synthetic-owner",
            generation: "synthetic-generation",
            harness: "codex",
            db: Path::new("/fictional/db"),
            gate: Path::new("/fictional/gate"),
        };
        assert_eq!(
            resolve_exact_for_test(&missing_profile, &candidate, &[], |_, _| {
                panic!("missing profile must not invoke callback");
                #[allow(unreachable_code)]
                Ok(())
            })
            .unwrap_err(),
            "RAG current project unavailable"
        );
        // Both actual entry points reject the same fictional relative
        // protected profile before any store/read callback can run.
        let relative = Path::new("fictional/owner.json");
        let bad_profile = SemanticOwner {
            profile: Some(relative),
            ..missing_profile
        };
        assert_eq!(
            resolve_exact_for_test(&bad_profile, &candidate, &[], |_, _| {
                panic!("invalid profile must not invoke exact callback");
                #[allow(unreachable_code)]
                Ok(())
            })
            .unwrap_err(),
            "RAG path not verified"
        );
        let bounded_error = resolve_with(relative, "codex", native, &[], |_, _| {
            panic!("invalid profile must not invoke callback");
            #[allow(unreachable_code)]
            Ok(())
        })
        .unwrap_err();
        assert_eq!(bounded_error, "RAG path not verified");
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
    let missing_revision = read_selected(
        &tx,
        metadata.session.clone(),
        metadata.address.clone(),
        Some(metadata.project.as_path()),
        |_, _| {
            panic!("missing revision must not invoke the shared callback");
            #[allow(unreachable_code)]
            Ok(())
        },
    )
    .err()
    .unwrap();
    assert_eq!(missing_revision, corpus::NO_TEXT);
}
