use super::*;
use serde_json::json;

const NOW: u64 = 45 * 86_400_000;
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FIX: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn job(id: u64, state: &str, end: u64) -> Job {
    Job {
        id,
        run: id + 100,
        workflow: LANES[0].0,
        name: LANES[0].1.into(),
        state: state.into(),
        start: end - 120_000,
        end,
    }
}

fn scan(at: u64, complete: bool, head: &str, checks: Vec<Job>) -> Scan {
    Scan {
        at,
        complete,
        pulls: vec![Pull {
            number: 42,
            head: head.into(),
            complete,
            checks,
        }],
    }
}

#[test]
fn fade_requires_coverage_cost_and_no_recent_catch() {
    for (gap, result, want) in [
        (false, Some(false), true),
        (false, Some(true), false),
        (true, Some(false), false),
        (false, None, false),
    ] {
        let start = NOW - WINDOW;
        let mut ledger = Ledger::default();
        for at in (start..=NOW).step_by(SLOT as usize) {
            if gap && at == start + 10 * SLOT {
                continue;
            }
            let checks = match at {
                t if t == NOW - 2 * SLOT => vec![job(1, "FAILURE", t)],
                t if t == NOW - SLOT => vec![job(2, "SUCCESS", t)],
                _ => vec![],
            };
            ledger.record(scan(
                at,
                true,
                if at < NOW - SLOT { HEAD } else { FIX },
                checks,
            ));
        }
        let receipt = result.map(|changed| {
            (
                Some(Green {
                    head: FIX.into(),
                    run: 102,
                    end: NOW - SLOT,
                }),
                changed,
            )
        });
        assert!(ledger.reconcile(&[("42:1".to_owned(), receipt)], NOW));
        let report = ledger.report(NOW);
        assert_eq!(report.contains(LANES[0].1), want, "{report}");
        if want {
            assert!(report.contains("4.0 мин работы CI / 2"));
            assert!(report.contains("нет подтверждённой в журнале"));
        }
    }
}

#[test]
fn old_catch_is_named_with_cost_and_link_then_one_new_catch_renews() {
    let old = NOW - WINDOW - 5 * SLOT;
    let mut ledger = Ledger::default();
    ledger.record(scan(old, true, HEAD, vec![job(1, "FAILURE", old)]));
    ledger.record(scan(
        old + SLOT,
        true,
        FIX,
        vec![job(2, "SUCCESS", old + SLOT)],
    ));
    let green = ledger.stops["42:1"].green.clone();
    assert!(ledger.reconcile(&[("42:1".to_owned(), Some((green, true)))], old + SLOT));
    for at in (NOW - WINDOW..=NOW).step_by(SLOT as usize) {
        ledger.record(scan(
            at,
            true,
            FIX,
            if at == NOW {
                vec![job(3, "SUCCESS", at)]
            } else {
                vec![]
            },
        ));
    }
    let report = ledger.report(NOW);
    assert!(report.contains("2.0 мин работы CI / 1"));
    assert!(report.contains("https://github.com/megamen32/agent-herder/actions/runs/101/job/1"));
    assert!(report.contains("#42"));
    ledger.record(scan(
        NOW + SLOT,
        true,
        FIX,
        vec![job(4, "FAILURE", NOW + SLOT)],
    ));
    ledger.record(scan(
        NOW + 2 * SLOT,
        true,
        HEAD,
        vec![job(5, "SUCCESS", NOW + 2 * SLOT)],
    ));
    let green = ledger.stops["42:4"].green.clone();
    assert!(ledger.reconcile(&[("42:4".to_owned(), Some((green, true)))], NOW + 2 * SLOT));
    assert!(!ledger.report(NOW + 2 * SLOT).contains(LANES[0].1));
}

#[test]
fn replay_same_head_and_partial_scan_are_not_catches() {
    let mut ledger = Ledger::default();
    ledger.record(scan(NOW, true, HEAD, vec![job(1, "FAILURE", NOW)]));
    ledger.record(scan(NOW, true, HEAD, vec![job(1, "FAILURE", NOW)]));
    ledger.record(scan(
        NOW + SLOT,
        true,
        HEAD,
        vec![job(2, "SUCCESS", NOW + SLOT)],
    ));
    assert_eq!(ledger.stops.len(), 1);
    assert_eq!(ledger.stops["42:1"].changed, Some(false));
    ledger.record(scan(NOW + 2 * SLOT, false, HEAD, vec![]));
    assert_eq!(ledger.since, None);
    assert!(!ledger.report(NOW + 2 * SLOT).contains(LANES[0].1));
}

#[test]
fn only_known_product_paths_in_a_complete_linear_comparison_count() {
    for (status, parents, file, expected) in [
        ("ahead", 1, "crates/herder/src/lib.rs", Some(true)),
        ("ahead", 1, ".github/workflows/test.yml", Some(false)),
        ("ahead", 1, "unknown-path", None),
        ("ahead", 2, "crates/herder/src/lib.rs", None),
        ("diverged", 1, "crates/herder/src/lib.rs", None),
    ] {
        let c = serde_json::from_value(json!({
            "status":status,"total_commits":1,"commits":[{"parents":vec![json!({});parents]}],
            "files":[{"filename":file}]
        }))
        .unwrap();
        assert_eq!(product_change(&c), expected);
    }
    assert!(valid_sha(HEAD));
    assert!(!valid_sha("../../main"));
    assert!(!valid_sha(&"g".repeat(40)));
}
