use super::super::super::{
    authority::{
        exact_registered_candidate, bounded_workspace, read_selected, registered_visible,
        resolve_exact_for_test, resolve_with,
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
    let select = |native: &str| {
        exact_registered_candidate(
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
    let (session, address_in_bound, workspace) = select("native-recent-2048").unwrap();
    assert_eq!(workspace.project(&tx, &session).unwrap(), PathBuf::new());
    let shared = current_revision(&tx, &session, &address_in_bound).unwrap();
    assert_eq!(shared.revision, "fixture-revision");
    let (old, _, workspace) = select("native-old").unwrap();
    assert_eq!(old, SessionRef("old".into()));
    assert_eq!(workspace.project(&tx, &old).unwrap(), PathBuf::from("/fixture/project/nested"));
    assert_eq!(
        select("native-foreign-owner").err(),
        Some("RAG scope denied")
    );
    assert_eq!(
        select("native-foreign-generation").err(),
        Some("RAG scope denied")
    );
    assert_eq!(select("native-deleted").err(), Some("RAG scope denied"));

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

#[test]
fn filtered_workspace_reuse_is_same_snapshot_and_session_only() {
    let db = fixture();
    db.execute_batch("PRAGMA query_only=OFF;").unwrap();
    db.execute("INSERT INTO settings VALUES ('session:recent-2048','session.workspace.v1',?1,1,'fixture-time')",
        [r#"{"node_ref":"synthetic-node","path":"/fixture/project/./nested","project_ref":null,"purpose":null}"#]).unwrap();
    db.execute_batch("PRAGMA query_only=ON;").unwrap();
    let tx = db.unchecked_transaction().unwrap();
    let other = fixture();
    let other_tx = other.unchecked_transaction().unwrap();
    let registered = SessionRef("old".into());
    let undeclared = SessionRef("no-such-fixture-workspace".into());
    let allowed = [PathBuf::from("/fictional/not-project")];
    let blocked = [PathBuf::from("/fixture/project")];
    let registry = FixtureRegistry(&tx);
    let instance = instance();
    let select = |native: &str, denied: &[PathBuf]| {
        exact_registered_candidate(
            &tx,
            &registry,
            "synthetic-owner",
            &instance,
            "synthetic-generation",
            "codex",
            native,
            denied,
        )
    };
    let (session, address, workspace) = select("native-recent-2048", &allowed).unwrap();
    assert_eq!(session, SessionRef("recent-2048".into()));
    assert_eq!(address.native_session_id, "native-recent-2048");
    assert_eq!(
        workspace.project(&tx, &session).unwrap(),
        PathBuf::from("/fixture/project/nested")
    );
    assert_eq!(
        select("native-recent-2048", &blocked).err(),
        Some("RAG scope denied")
    );
    for native in [
        "native-foreign-owner",
        "native-foreign-generation",
        "native-deleted",
    ] {
        assert_eq!(select(native, &allowed).err(), Some("RAG scope denied"));
    }
    let witness = || {
        bounded_workspace(&tx, &registered, &allowed)
            .unwrap()
            .unwrap()
    };
    // These are fictional metadata observations, never a SourcePermit.
    assert_eq!(
        witness().project(&tx, &registered).unwrap(),
        PathBuf::from("/fixture/project/nested")
    );
    assert!(bounded_workspace(&tx, &registered, &blocked)
        .unwrap()
        .is_none());
    assert_eq!(
        witness().project(&tx, &undeclared),
        Err("RAG scope changed")
    );
    assert_eq!(
        witness().project(&other_tx, &registered),
        Err("RAG scope changed")
    );
    // Legacy undeclared workspace is intentionally allowed, not invented.
    assert_eq!(
        bounded_workspace(&tx, &undeclared, &allowed)
            .unwrap()
            .unwrap()
            .project(&tx, &undeclared)
            .unwrap(),
        PathBuf::new()
    );
    let outside = fixture();
    assert_eq!(
        bounded_workspace(&outside, &registered, &allowed).err(),
        Some("scope_unavailable")
    );
    let unavailable = Connection::open_in_memory().unwrap();
    let unavailable_tx = unavailable.unchecked_transaction().unwrap();
    // A missing workspace table is different from a valid absent declaration.
    assert_eq!(
        bounded_workspace(&unavailable_tx, &registered, &allowed).err(),
        Some("scope_unavailable")
    );
}
