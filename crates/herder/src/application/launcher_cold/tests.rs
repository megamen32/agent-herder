use super::*;
fn caps(provider: &str) -> HarnessCaps {
    let mut caps = HarnessCaps::default();
    match provider {
        "codex" => {
            caps.cold_capacity_recovery = true;
            caps.cold_interrupted_recovery = true;
            caps.cold_busy_queue = true;
        }
        "zcode" => caps.cold_transport_recovery = true,
        "opencode" => caps.cold_error_recovery = true,
        _ => (),
    }
    caps
}
fn candidate(scan: Scan, row: Listing<'_>, reads: usize, now: i64) -> bool {
    super::candidate(&caps(row.source.provider), scan, row, reads, now)
}
fn discover<'a>(scan: Scan, row: Listing<'a>, n: Native<'a>, now: i64) -> Option<Boundary<'a>> {
    super::discover(&caps(row.source.provider), scan, row, n, now)
}
fn next<'a>(a: &Attempt<'a>) -> Step<'a> {
    super::next(&caps(a.claimed.map_or("", |b| b.source.provider)), a)
}

#[test]
fn cold_decisions_require_advertised_features() {
    let none = HarnessCaps::default();
    for scan in [
        Scan::Zcode,
        Scan::OpenCode,
        Scan::Capacity,
        Scan::Interrupted,
    ] {
        assert!(!super::candidate(&none, scan, ROW, 0, NOW));
    }
    let custom = Source {
        provider: "custom",
        ..CODEX
    };
    let row = Listing {
        source: custom,
        ..ROW
    };
    assert!(super::candidate(
        &caps("codex"),
        Scan::Capacity,
        row,
        0,
        NOW
    ));
    let a = Attempt {
        claimed: Some(B),
        fresh: Some(B),
        admitted: true,
        busy_writer: true,
        receipt: Some(Admission::NotSubmitted),
        ..Default::default()
    };
    assert_eq!(super::next(&none, &a), Step::Hold);
    assert_eq!(super::next(&caps("codex"), &a), Step::ReadInbox);
}

const NOW: i64 = 3 * DAY;
const CODEX: Source = Source {
    provider: "codex",
    session: "s",
    workspace: "/repo",
};
const B: Boundary = Boundary {
    source: CODEX,
    turn: "t",
    input: Input::Message("m"),
};
const ROW: Listing = Listing {
    source: CODEX,
    activity: NOW,
    status: "error",
    allowed: true,
    unchanged_since: None,
};
const N: Native = Native {
    boundary: B,
    model: "model",
    status: "error",
    at: NOW,
    eligible: true,
    exact_failure: true,
    proof: Proof::Capacity {
        provider: "codex",
        classification: "model_capacity",
        code: "serverOverloaded",
        model: "model",
        turn: "t",
        completed: NOW,
    },
};

#[test]
fn provider_windows_and_negative_evidence() {
    for (provider, scan, proof, limit) in [
        (
            "opencode",
            Scan::OpenCode,
            Proof::OpenCode {
                retryable: true,
                quota: false,
            },
            16,
        ),
        (
            "zcode",
            Scan::Zcode,
            Proof::Zcode {
                root: true,
                started: NOW,
                transport_lost: false,
            },
            0,
        ),
        ("codex", Scan::Capacity, N.proof, 32),
    ] {
        let source = Source { provider, ..CODEX };
        let row = Listing { source, ..ROW };
        let boundary = Boundary { source, ..B };
        let n = Native {
            boundary,
            proof,
            ..N
        };
        assert_eq!(discover(scan, row, n, NOW), Some(boundary));
        if limit > 0 {
            assert!(!candidate(scan, row, limit, NOW));
            assert!(!candidate(
                scan,
                Listing {
                    unchanged_since: Some(NOW),
                    ..row
                },
                0,
                NOW
            ));
        }
        for bad in [
            Native {
                eligible: false,
                ..n
            },
            Native { at: NOW + 1, ..n },
            Native { at: 0, ..n },
            Native {
                boundary: Boundary {
                    source: Source {
                        workspace: "/other",
                        ..source
                    },
                    ..boundary
                },
                ..n
            },
        ] {
            assert_eq!(discover(scan, row, bad, NOW), None);
        }
        assert_eq!(
            discover(
                scan,
                Listing {
                    allowed: false,
                    ..row
                },
                n,
                NOW
            ),
            None
        );
    }
    assert_eq!(
        discover(
            Scan::Capacity,
            ROW,
            Native {
                model: "different",
                ..N
            },
            NOW
        ),
        None
    );
}

#[test]
fn delayed_snapshot_and_continuation_use_distinct_boundaries() {
    let scan = Scan::Interrupted;
    let n = Native {
        status: "interrupted",
        proof: Proof::Interrupted {
            observed: NOW + 1000,
            messages: 1,
            has_user_input: true,
            reboot_owned: false,
        },
        ..N
    };
    assert_eq!(discover(scan, ROW, n, NOW + 1000), Some(B));
    assert_eq!(discover(scan, ROW, n, NOW + 1001 + FRESH), None);
    let boundary = Boundary {
        input: Input::Continuation {
            root: "r",
            activity: "a",
        },
        ..B
    };
    let n = Native {
        boundary,
        proof: Proof::Interrupted {
            observed: NOW,
            messages: 0,
            has_user_input: false,
            reboot_owned: false,
        },
        ..n
    };
    assert_eq!(discover(scan, ROW, n, NOW), Some(boundary));
    assert_eq!(discover(scan, ROW, Native { boundary: B, ..n }, NOW), None);
    let mut a = Attempt {
        claimed: Some(boundary),
        fresh: Some(boundary),
        admitted: true,
        resume: Resume::Ready,
        ..Default::default()
    };
    assert_eq!(
        next(&a),
        Step::Send {
            input_id: Some(continuation_input("s", "t", "r", "a"))
        }
    );
    a.fresh = Some(B);
    assert_eq!(next(&a), Step::Hold);
}

#[test]
fn archive_then_busy_writer_only_after_proven_refusal() {
    let mut a = Attempt {
        claimed: Some(B),
        fresh: Some(B),
        admitted: true,
        can_restore: true,
        recovery: true,
        handoff: Handoff::Check,
        ..Default::default()
    };
    for (resume, step) in [
        (Resume::Needed, Step::Resume),
        (Resume::Archived, Step::Unarchive),
        (Resume::Restored, Step::ResumeRestored),
        (Resume::Ready, Step::Send { input_id: None }),
    ] {
        a.resume = resume;
        assert_eq!(next(&a), step);
    }
    a.busy_writer = true;
    a.receipt = Some(Admission::Unknown);
    assert_eq!(next(&a), Step::Reconcile);
    a.receipt = Some(Admission::NotSubmitted);
    assert_eq!(next(&a), Step::ReadInbox);
    a.queued_continuation = Some(false);
    assert_eq!(next(&a), Step::Enqueue);
    a.admitted = false;
    assert_eq!(next(&a), Step::Hold);
    a.admitted = true;
    a.queued_continuation = Some(true);
    assert_eq!(next(&a), Step::Settle(Admission::Pending));
}

#[test]
fn admitted_handoff_settles_even_after_stop() {
    let mut a = Attempt {
        claimed: Some(B),
        fresh: Some(B),
        admitted: true,
        handoff: Handoff::Check,
        ..Default::default()
    };
    assert_eq!(next(&a), Step::Rollover);
    a.admitted = false;
    a.handoff = Handoff::Admitted {
        replacement: "new",
        failed: true,
        pending: false,
    };
    assert_eq!(
        next(&a),
        Step::SettleReplacement {
            replacement: "new",
            failed: true,
            pending: false
        }
    );
}

#[test]
fn unknown_survives_reload() {
    use crate::application::{launcher_identity::NativeIdentity, launcher_turn::Turn};
    let mut t = Turn::default();
    t.accept("old", "fp", true, 1);
    t.start(
        NativeIdentity {
            turn_id: Some("t".into()),
            input_id: Some("old".into()),
        },
        "old",
        "fp",
        2,
    );
    t.interrupted("s", "t", "m", 1, "new", 3);
    let marker = t.reboot.clone().unwrap();
    let mut a = Attempt {
        claimed: Some(B),
        fresh: Some(B),
        admitted: true,
        resume: Resume::Ready,
        reboot: Some((&marker, "new")),
        ..Default::default()
    };
    assert_eq!(
        next(&a),
        Step::Send {
            input_id: Some(marker.input.clone())
        }
    );
    assert!(t.dispatch(&marker, "new", false));
    t.interrupted("s", "t", "m", 1, "later", 4);
    a.reboot = Some((t.reboot.as_ref().unwrap(), "later"));
    assert_eq!(next(&a), Step::Reconcile);
    let restored = Attempt {
        receipt: Some(Admission::Unknown),
        ..Default::default()
    };
    assert_eq!(next(&restored), Step::Reconcile);
}
