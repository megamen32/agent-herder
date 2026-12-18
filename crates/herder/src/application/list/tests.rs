use super::*;
use crate::domain::{
    adapter::SessionActivity,
    address::{NodeRef, SessionAddress},
};

fn instance(node: &str) -> InstanceRef {
    InstanceRef {
        node: NodeRef(node.into()),
        instance_id: "same-name".into(),
    }
}

fn record(project: &str, node: &str, native_id: &str) -> CachedSession {
    CachedSession {
        project_ref: Some(project.into()),
        observed_at: None,
        snapshot: SessionSnapshot {
            address: SessionAddress {
                instance: instance(node),
                native_session_id: native_id.into(),
            },
            human_stop: false,
            activity: SessionActivity::Unknown,
            capabilities: vec![],
        },
    }
}

#[test]
fn filters_full_identity_before_pagination_without_conflating_names() {
    let records = vec![
        record("p1", "a", "same"),
        record("p1", "b", "same"),
        record("p2", "a", "same"),
        record("p1", "a", "next"),
    ];
    let limit = NonZeroUsize::new(1).unwrap();
    let a = instance("a");
    let first = list_cached_sessions(&records, &[], Some("p1"), Some(&a), 0, limit);
    assert_eq!(first.sessions, vec![&records[0]]);
    assert_eq!(first.next_offset, Some(1));
    let second = list_cached_sessions(
        &records,
        &[],
        Some("p1"),
        Some(&a),
        first.next_offset.unwrap(),
        limit,
    );
    assert_eq!(second.sessions, vec![&records[3]]);
    assert_eq!(second.next_offset, None);
    assert!(
        list_cached_sessions(&records, &[], Some("p1"), Some(&a), usize::MAX, limit)
            .sessions
            .is_empty()
    );
    assert_eq!(
        list_cached_sessions(&records, &[], Some("p2"), None, 0, limit).sessions,
        vec![&records[2]]
    );
}

#[test]
fn availability_is_independent_of_cached_records_and_project() {
    let records = vec![record("p1", "a", "s")];
    let observations = vec![
        InstanceAvailability {
            instance: instance("a"),
            availability: Availability::Unavailable,
            observed_at: None,
            coverage: SourceCoverage::Unknown,
        },
        InstanceAvailability {
            instance: instance("b"),
            availability: Availability::Unknown,
            observed_at: None,
            coverage: SourceCoverage::Unknown,
        },
    ];
    let limit = NonZeroUsize::new(2).unwrap();
    let result = list_cached_sessions(&records, &observations, Some("p1"), None, 0, limit);
    assert_eq!(result.sessions, vec![&records[0]]);
    assert_eq!(
        result.availability,
        vec![&observations[0], &observations[1]]
    );
    let b = instance("b");
    let empty =
        list_cached_sessions(&records, &observations, Some("missing"), Some(&b), 0, limit);
    assert!(empty.sessions.is_empty());
    assert_eq!(empty.availability, vec![&observations[1]]);
    assert_eq!(empty.next_offset, None);
    assert!(
        list_cached_sessions(&records, &[], None, Some(&b), 0, limit)
            .availability
            .is_empty()
    );
}

#[test]
fn snapshot_pages_keep_cached_timestamps_and_report_offline_and_missing_sources() {
    let mut records = vec![record("p1", "a", "one"), record("p1", "a", "two")];
    records[0].observed_at = Some("old".into());
    let observations = vec![InstanceAvailability {
        instance: instance("a"),
        availability: Availability::Unavailable,
        observed_at: Some("offline-check".into()),
        coverage: SourceCoverage::Incomplete,
    }];
    let snapshot = SessionListSnapshot::new(
        &records,
        &observations,
        &[instance("a"), instance("b")],
        Some("p1"),
        None,
    );
    records.clear();
    let first = snapshot.page(0, NonZeroUsize::new(1).unwrap());
    assert_eq!(first.sessions[0].observed_at.as_deref(), Some("old"));
    assert_eq!(
        first.availability[0].availability,
        Availability::Unavailable
    );
    assert_eq!(
        first.availability[0].observed_at.as_deref(),
        Some("offline-check")
    );
    assert!(!first.coverage_complete);
    assert_eq!(first.missing_sources, vec![&instance("b")]);
    let next = snapshot.page(first.next_offset.unwrap(), NonZeroUsize::new(1).unwrap());
    assert_eq!(next.sessions[0].snapshot.address.native_session_id, "two");
    assert_eq!(next.next_offset, None);
    assert!(!next.coverage_complete);
}

#[test]
fn coverage_requires_explicit_complete_observations_for_filtered_inventory() {
    let records = vec![
        record("p1", "a", "one"),
        record("p1", "b", "two"),
        record("p2", "a", "three"),
    ];
    let mut observations = vec![InstanceAvailability {
        instance: instance("a"),
        availability: Availability::Available,
        observed_at: Some("now".into()),
        coverage: SourceCoverage::Complete,
    }];
    let sources = vec![instance("a"), instance("b")];
    let limit = NonZeroUsize::new(10).unwrap();
    let snapshot = SessionListSnapshot::new(
        &records,
        &observations,
        &sources,
        Some("p1"),
        Some(&instance("a")),
    );
    let page = snapshot.page(0, limit);
    assert!(page.coverage_complete);
    assert_eq!(page.sessions.len(), 1);
    assert_eq!(page.sessions[0].snapshot.address.native_session_id, "one");
    assert!(
        !SessionListSnapshot::new(&records, &observations, &sources, None, None)
            .page(0, limit)
            .coverage_complete
    );
    observations[0].observed_at = None;
    assert!(
        !SessionListSnapshot::new(
            &records,
            &observations,
            &sources,
            None,
            Some(&instance("a"))
        )
        .page(0, limit)
        .coverage_complete
    );
    assert!(
        !SessionListSnapshot::new(&[], &[], &[], None, None)
            .page(0, limit)
            .coverage_complete
    );
    assert!(snapshot.page(usize::MAX, limit).sessions.is_empty());
}
