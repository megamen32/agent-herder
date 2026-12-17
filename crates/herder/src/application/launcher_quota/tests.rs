use super::*;

const MODEL: &str = "omniroute/a";
const ALT: &str = "omniroute/b";
static FULL: std::sync::LazyLock<HarnessCaps> = std::sync::LazyLock::new(|| HarnessCaps {
    quota_wait: true,
    quota_fallback: true,
    quota_operator: true,
    quota_continuation_prefix: Some("omniroute/".into()),
    ..Default::default()
});
static RETRY: std::sync::LazyLock<HarnessCaps> = std::sync::LazyLock::new(|| HarnessCaps {
    quota_wait: true,
    quota_retry_429: true,
    ..Default::default()
});

fn read(kind: Kind<'static>) -> Read<'static> {
    Read {
        snapshot: None,
        session: "s",
        cwd: "/p",
        harness: "opencode",
        caps: &FULL,
        model: MODEL,
        proof: Proof {
            kind,
            turn: "t",
            input: "user",
            route: MODEL,
        },
        completed: 0,
        safe: true,
        wait: true,
        fallback: true,
        allowed: &[ALT, MODEL],
    }
}

#[test]
fn unadvertised_capabilities_do_not_enable_recovery() {
    let caps = HarnessCaps::default();
    let mut r = read(Kind::Quota);
    r.caps = &caps;
    assert!(!valid(r.proof, r, 0));
}

#[test]
fn fallback_without_wait_never_retries_original() {
    let caps = HarnessCaps {
        quota_fallback: true,
        ..Default::default()
    };
    let mut r = read(Kind::Quota);
    r.caps = &caps;
    let q = enroll(None, r.proof, r, &[ALT], None, 0).unwrap();
    assert_eq!(q.models, [ALT]);
    assert!(!q.repeat_original);
}

#[test]
fn operator_capability_works_without_ordinary_fallback() {
    let caps = HarnessCaps {
        quota_operator: true,
        ..Default::default()
    };
    let mut r = read(Kind::Cohort {
        authorization: "approved-key",
        completed: 0,
    });
    r.caps = &caps;
    assert!(enroll(None, r.proof, r, &[ALT], None, 0).is_some());
}

#[test]
fn restart_competing_claims_expiry_and_late_receipt() {
    let mut r = read(Kind::Quota);
    let mut q = enroll(None, r.proof, r, &[ALT], None, 0).unwrap();
    assert!(claim(&mut q, 1, r, "early", 1).is_none());
    r.model = ALT;
    assert!(claim(&mut q, 1, r, "early", 29999).is_none());
    let ticket = claim(&mut q, 1, r, "one", 30000).unwrap();
    assert!(claim(&mut q, 1, r, "two", 30000).is_none());
    let key = after_commit(&mut q, ticket, || Some(r), 30000).unwrap();
    assert_eq!(key.input, "herder-quota:one");
    assert!(!unconfirmed(&mut q, &key, 59999));
    assert!(unconfirmed(&mut q, &key, 60000));
    assert!(claim(&mut q, 2, r, "two", 90000).is_none());
    let accepted = SendFacts {
        pending: true,
        ..Default::default()
    };
    assert!(settle(&mut q, &key, &accepted, false, 90000));
    assert_eq!(q.phase, Phase::Accepted);
    assert!(!settle(&mut q, &key, &accepted, false, 90000));
}

#[test]
fn provider_window_and_exact_lineage() {
    let mut r = read(Kind::Provider);
    let p = r.proof;
    assert!(valid(p, r, 86_400_000));
    assert!(!valid(p, r, 86_400_001));
    assert!(!valid(p, r, -1));
    r.proof.input = "different";
    assert!(!valid(p, r, 0));
    r.proof = p;
    r.fallback = false;
    assert!(!valid(p, r, 0));
}

#[test]
fn codex_cap_survives_successive_native_turns() {
    let mut r = read(Kind::RateLimit429);
    r.harness = "codex";
    r.caps = &RETRY;
    r.model = "gpt-6.1-terra";
    r.proof.route = r.model;
    r.allowed = &["gpt-6.1-terra"];
    let mut old = None;
    for turn in ["first", "second", "third"] {
        r.proof.turn = turn;
        let mut q = enroll(old.as_ref(), r.proof, r, &[ALT], Some(0), 0).unwrap();
        assert_eq!(q.models, [r.model]);
        assert!(enroll(Some(&q), r.proof, r, &[], None, 0).is_none());
        let rev = q.revision;
        let ticket = claim(&mut q, rev, r, turn, 0);
        if turn == "third" {
            assert_eq!(q.phase, Phase::Capped);
            assert!(ticket.is_none());
            break;
        }
        let key = dispatch(&mut q, ticket.unwrap(), r, 0).unwrap();
        assert_ne!(key.input, r.proof.input);
        assert!(settle(
            &mut q,
            &key,
            &SendFacts {
                ok: true,
                ..Default::default()
            },
            false,
            0
        ));
        old = Some(q);
    }
}

#[test]
fn only_definite_quota_refusal_advances() {
    let mut r = read(Kind::Quota);
    let mut q = enroll(None, r.proof, r, &[ALT], Some(0), 0).unwrap();
    r.model = ALT;
    let ticket = claim(&mut q, 1, r, "a", 0).unwrap();
    let key = dispatch(&mut q, ticket, r, 0).unwrap();
    for (native, unknown, quota, phase) in [
        (Some("msg"), false, true, Phase::Accepted),
        (None, true, true, Phase::Unknown),
        (None, false, false, Phase::Rejected),
        (None, false, true, Phase::Waiting),
    ] {
        let mut state = q.clone();
        let f = SendFacts {
            not_submitted: true,
            native_input_message_id: native,
            admission_unknown: unknown,
            ..Default::default()
        };
        assert!(settle(&mut state, &key, &f, quota, 0));
        assert_eq!(state.phase, phase);
        if phase == Phase::Waiting {
            assert_eq!(state.models[state.index], MODEL);
            assert_eq!(state.due, 30000);
        }
    }
}

#[test]
fn one_shot_continuation_archives_receipt_and_rereads_after_claim() {
    let mut r = read(Kind::Cohort {
        authorization: "cohort-1",
        completed: 0,
    });
    let mut old = enroll(None, r.proof, r, &[MODEL, ALT], None, 0).unwrap();
    assert_eq!(old.models, [ALT]);
    r.model = ALT;
    let ticket = claim(&mut old, 1, r, "old", 0).unwrap();
    let key = dispatch(&mut old, ticket, r, 0).unwrap();
    let f = SendFacts {
        native_input_message_id: Some("msg"),
        ..Default::default()
    };
    assert!(settle(&mut old, &key, &f, false, 0));
    let s = NativeSnapshot {
        session: "s",
        cwd: "/p",
        model: ALT,
        outcome: "failed",
        active: None,
        permissions: 0,
        inbox: 0,
        latest_actor: "user",
        message: "msg",
        input: "herder-quota:old",
        user_at: 1,
        failed_event: "idle",
        terminal_at: 2,
        token: "hash",
    };
    let mut fresh = Read {
        snapshot: Some(&s),
        wait: false,
        fallback: false,
        ..r
    };
    fresh.proof = Proof {
        kind: Kind::Continuation {
            authorization: "intent-2",
            native: "msg",
            token: "hash",
            terminal_at: 2,
        },
        turn: "idle",
        input: s.input,
        route: ALT,
    };
    assert!(reread(fresh, &s));
    assert!(enroll(Some(&old), fresh.proof, fresh, &[], None, 2).is_none());
    let mut q = enroll(Some(&old), fresh.proof, fresh, &[ALT], None, 2).unwrap();
    assert!(q.history[0].key.as_ref() == Some(&key));
    assert!(claim(&mut q, 4, fresh, "old", 2).is_none());
    let mut changed = q.clone();
    let t = claim(&mut changed, 4, fresh, "new", 2).unwrap();
    let drift = NativeSnapshot {
        token: "changed",
        ..s
    };
    assert!(
        dispatch(
            &mut changed,
            t,
            Read {
                snapshot: Some(&drift),
                ..fresh
            },
            2
        )
        .is_none()
    );
    assert_eq!(changed.phase, Phase::Changed);
    let t = claim(&mut q, 4, fresh, "new", 2).unwrap();
    let next = dispatch(&mut q, t, fresh, 2).unwrap();
    assert_ne!(next.input, key.input);
    assert!(!settle(&mut q, &key, &f, false, 2));
    assert!(settle(&mut q, &next, &f, false, 2));
    assert!(enroll(Some(&q), fresh.proof, fresh, &[ALT], None, 2).is_none());
}
