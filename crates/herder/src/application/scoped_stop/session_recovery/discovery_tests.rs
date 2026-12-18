use super::decide::RecoveryScanStep;
use super::*;
use std::time::Duration;

#[test]
fn recovery_scan_plan_preserves_source_order_deadlines_and_limits() {
    let cases = [
        (
            false,
            false,
            5,
            RecoveryScanPlan::NativeOnly { start_limit: 5 },
        ),
        (
            false,
            true,
            0,
            RecoveryScanPlan::NativeOnly { start_limit: 0 },
        ),
        (
            true,
            true,
            5,
            RecoveryScanPlan::Split {
                first: RecoveryScanStep {
                    source: RecoveryScanSource::Native,
                    deadline: RecoveryScanDeadline::Halfway,
                    start_limit: 2,
                },
                second: RecoveryScanStep {
                    source: RecoveryScanSource::Cohort,
                    deadline: RecoveryScanDeadline::End,
                    start_limit: 3,
                },
                next_native_first: false,
            },
        ),
        (
            true,
            false,
            5,
            RecoveryScanPlan::Split {
                first: RecoveryScanStep {
                    source: RecoveryScanSource::Cohort,
                    deadline: RecoveryScanDeadline::Halfway,
                    start_limit: 3,
                },
                second: RecoveryScanStep {
                    source: RecoveryScanSource::Native,
                    deadline: RecoveryScanDeadline::End,
                    start_limit: 2,
                },
                next_native_first: true,
            },
        ),
        (
            true,
            true,
            0,
            RecoveryScanPlan::Split {
                first: RecoveryScanStep {
                    source: RecoveryScanSource::Native,
                    deadline: RecoveryScanDeadline::Halfway,
                    start_limit: 0,
                },
                second: RecoveryScanStep {
                    source: RecoveryScanSource::Cohort,
                    deadline: RecoveryScanDeadline::End,
                    start_limit: 0,
                },
                next_native_first: false,
            },
        ),
    ];
    for (has_cohort, native_first, limit, expected) in cases {
        assert_eq!(
            recovery_scan_plan(has_cohort, native_first, limit),
            expected
        );
    }
}

#[test]
fn recovery_candidate_decision_is_data_only_and_keeps_registered_reconciliation() {
    use RecoveryCandidateDecision as D;
    use RecoveryCandidateFacts as F;
    let session = || SessionRef("session".into());
    let cases = [
        (
            "foreign instance",
            F::SourceInstance { matches: false },
            D::Skip,
        ),
        (
            "same instance",
            F::SourceInstance { matches: true },
            D::Continue,
        ),
        (
            "foreign harness",
            F::SourceHarness { matches: false },
            D::Skip,
        ),
        (
            "same harness",
            F::SourceHarness { matches: true },
            D::Continue,
        ),
        ("foreign owner", F::Owner { owned: false }, D::Skip),
        ("owned", F::Owner { owned: true }, D::Continue),
        (
            "budget available",
            F::Budget {
                remaining: Duration::from_nanos(1),
                starts: 1,
                start_limit: 2,
            },
            D::Continue,
        ),
        (
            "deadline reached",
            F::Budget {
                remaining: Duration::ZERO,
                starts: 1,
                start_limit: 2,
            },
            D::Stop,
        ),
        (
            "starts exhausted",
            F::Budget {
                remaining: Duration::from_secs(1),
                starts: 2,
                start_limit: 2,
            },
            D::Stop,
        ),
        (
            "no starts",
            F::Budget {
                remaining: Duration::from_secs(1),
                starts: 0,
                start_limit: 0,
            },
            D::Stop,
        ),
        (
            "registered, before any held check",
            F::Registered(Some(session())),
            D::Recover(session()),
        ),
        ("unregistered", F::Registered(None), D::Continue),
        (
            "existing binding",
            F::Binding(Some(session())),
            D::Recover(session()),
        ),
        ("no binding", F::Binding(None), D::Continue),
        (
            "foreign ancestor",
            F::AncestorInstance { matches: false },
            D::Invalid,
        ),
        (
            "same ancestor",
            F::AncestorInstance { matches: true },
            D::Continue,
        ),
        (
            "missing ancestor",
            F::AncestorBinding { exists: false },
            D::Register,
        ),
        (
            "bound ancestor",
            F::AncestorBinding { exists: true },
            D::Continue,
        ),
        (
            "registration foreign owner",
            F::RegistrationOwner { owned: false },
            D::Unavailable,
        ),
        (
            "registration owner accepted",
            F::RegistrationOwner { owned: true },
            D::Continue,
        ),
        (
            "held registration",
            F::RegistrationHold { held: true },
            D::Unavailable,
        ),
        (
            "unheld registration",
            F::RegistrationHold { held: false },
            D::Register,
        ),
        (
            "explicit cohort uses its own cursor",
            F::NativeMembership { in_cohort: true },
            D::Skip,
        ),
        (
            "native candidate needs recency observation",
            F::NativeMembership { in_cohort: false },
            D::Continue,
        ),
        (
            "recent native candidate",
            F::NativeRecency { is_recent: true },
            D::Continue,
        ),
        (
            "native recency refused",
            F::NativeRecency { is_recent: false },
            D::Skip,
        ),
    ];
    for (name, facts, expected) in cases {
        assert_eq!(recovery_candidate_decision(facts), expected, "{name}");
    }
}

#[test]
fn only_an_entirely_old_native_page_ends_the_recent_window() {
    let now = MAX_AGE_MS + 100;
    let page = |times: &[u64]| {
        RecoveryPage {
            sessions: times.iter().map(|t| (t.to_string(), *t)).collect(),
            next_cursor: Some("next".into()),
        }
        .recent_window(now)
    };
    let mixed = page(&[now + 1, 100, 99]);
    assert_eq!(mixed.sessions, [("100".into(), 100)]);
    assert!(mixed.next_cursor.is_some());
    assert!(page(&[]).next_cursor.is_some());
    assert!(page(&[99, 98]).next_cursor.is_none());
}

#[test]
fn new_failure_is_revisited_on_the_first_due_tick_during_a_sweep() {
    let mut scan = NativePages::default();
    let mut admissions = Vec::new();
    let mut tail_visits = Vec::new();
    for now_seconds in [0, 15, 45] {
        scan.tick(
            |cursor| {
                let page = cursor.unwrap_or("0").parse::<u64>().unwrap();
                let sessions = match (page, now_seconds) {
                    (0, 0) => vec![("before-failure".into(), 1)],
                    (0, _) => vec![("overloaded".into(), 10)],
                    _ => vec![(format!("tail-{page}"), 1)],
                };
                Ok(RecoveryPage {
                    sessions,
                    next_cursor: Some((page + 1).to_string()),
                })
            },
            Instant::now() + Duration::from_secs(1),
            |id, _| {
                if id == "overloaded" && now_seconds >= 10 + 30 {
                    admissions.push(now_seconds);
                }
                if id.starts_with("tail-") {
                    tail_visits.push(id.to_owned());
                }
                false
            },
        );
    }
    assert_eq!(admissions, [45]);
    assert!(tail_visits.iter().any(|id| id == "tail-4"));
}

#[test]
fn busy_reader_and_start_limit_preserve_the_page_tail_while_new_activity_is_rechecked() {
    let mut scan = NativePages::default();
    let mut busy = true;
    let mut visited = Vec::new();
    for tick in 0..30 {
        scan.tick(
            |cursor| {
                let first = cursor.unwrap_or("0").parse::<u64>().unwrap();
                if first == 4 && busy {
                    busy = false;
                    return Err(ReadError("reader busy".into()));
                }
                // Return a page in tie-breaker order; the newer row must be tried first.
                let newest = if first == 0 && tick > 0 {
                    "fresh".into()
                } else {
                    first.to_string()
                };
                Ok(RecoveryPage {
                    sessions: vec![((first + 1).to_string(), 99 - first), (newest, 100 - first)],
                    next_cursor: (first < 16).then(|| (first + 2).to_string()),
                })
            },
            Instant::now() + Duration::from_secs(1),
            |id, _| {
                if visited.iter().any(|seen| seen == id) {
                    return false;
                }
                visited.push(id.to_owned());
                true // The tick's last available start.
            },
        );
        if visited.last().map(String::as_str) == Some("17") {
            break;
        }
    }
    let fresh = visited.iter().position(|id| id == "fresh").unwrap();
    assert!(fresh > 0 && fresh < visited.len() - 1);
    let numbered: Vec<_> = visited
        .iter()
        .filter_map(|id| id.parse::<u64>().ok())
        .collect();
    assert_eq!(numbered, (0..18).collect::<Vec<_>>());
}

#[test]
fn empty_pages_yield_at_the_page_budget_and_continue_with_the_saved_cursor() {
    let mut scan = NativePages::default();
    let mut requests = Vec::new();
    let mut found = Vec::new();
    for _ in 0..3 {
        scan.tick(
            |cursor| {
                let page = cursor.unwrap_or("0").parse::<usize>().unwrap();
                requests.push(page);
                Ok(RecoveryPage {
                    sessions: if page == 9 {
                        vec![("late".into(), 1)]
                    } else {
                        vec![]
                    },
                    next_cursor: (page < 9).then(|| (page + 1).to_string()),
                })
            },
            Instant::now() + Duration::from_secs(1),
            |id, _| {
                found.push(id.to_owned());
                false
            },
        );
    }
    assert_eq!(requests, [0, 1, 2, 3, 0, 4, 5, 6, 7, 0, 8, 9]);
    assert_eq!(found, ["late"]);
    assert!(!scan.in_progress());
}
