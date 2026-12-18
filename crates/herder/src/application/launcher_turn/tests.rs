use super::*;
use serde_json::json;

#[test]
fn late_completion_only_cancels_matching_reserved_recovery() {
    let id = NativeIdentity::event(&json!({"turnId":"one","inputId":"i"}), None);
    let late = NativeIdentity::event(&json!({"turnId":"old","inputId":"i"}), None);
    let mut t = Turn::default();
    t.start(id.clone(), "a", "fp", 0);
    assert!(!t.fail(&late, Failure::Failed, true, 1));
    assert!(!t.fail(&id, Failure::Failed, false, 1));
    assert!(t.fail(&id, Failure::Failed, true, 1));
    t.attempts = 1;
    assert!(!t.completed(&late));
    assert!(t.completed(&id));
    assert_eq!(t.next("b", 2), Decision::Recover);
    t.accept("b", "fp", true, 2);
    let before = t.clone();
    t.cold(late, 3);
    t.cold(id, 3);
    assert_eq!(t, before);
    assert_eq!(t.next("b", 3), Decision::Wait);
}

#[test]
fn adoption_requires_two_switches_and_fresh_exact_running_turn() {
    let s = Snapshot {
        caps: &HarnessCaps { adopt_running: true, ..Default::default() },
        harness: "codex",
        session: "s",
        cwd: "/a",
        turn: "t",
        running: true,
        permission: false,
    };
    for fresh in [
        Snapshot { turn: "", ..s },
        Snapshot { turn: "new", ..s },
        Snapshot {
            permission: true,
            ..s
        },
        Snapshot {
            running: false,
            ..s
        },
        Snapshot { cwd: "/b", ..s },
        Snapshot { session: "b", ..s },
    ] {
        assert!(adopt(s, fresh, true, Some("/a")).is_none());
    }
    for (enabled, cwd) in [(false, Some("/a")), (true, None), (true, Some("/b"))] {
        assert!(adopt(s, s, enabled, cwd).is_none());
    }
    let id = adopt(s, s, true, Some("/b/../a")).unwrap();
    let mut t = Turn::default();
    t.start(id.clone(), "a", "fp", 1);
    assert!(t.fail(&id, Failure::Failed, true, 2));
    assert_eq!(t.recovery.unwrap().0.turn_id.as_deref(), Some("t"));
}

#[test]
fn answered_readmission_resets_budget_before_same_cycle_decision() {
    use Evidence::*;
    let mut t = Turn::default();
    t.accept("a", "fp", true, 1);
    t.terminal(1, true, 2);
    t.accept("a", "new", true, 3);
    t.terminal(1, false, 4);
    assert_eq!(t.accepted.as_ref().unwrap().retries, 1);
    assert_eq!(
        t.reconcile(&[NonemptyAssistant(Some(3))], false, 1, 4),
        Decision::Timeout
    );
    t.terminal(3, false, 4);
    assert_eq!(t.reconcile(&[], false, 1, 4), Decision::Exhausted);
    for events in [
        vec![AutoPrompt, NonemptyAssistant(None)],
        vec![AutoPrompt, NonemptyAssistant(Some(3))],
        vec![NonemptyAssistant(Some(4))],
    ] {
        let mut copy = t.clone();
        assert_eq!(copy.reconcile(&events, false, 1, 5), Decision::Assess);
        assert_eq!(copy.accepted.unwrap().retries, 0);
    }
}

#[test]
fn only_completed_human_cancel_suppresses_timeout_and_retry() {
    let mut t = Turn::default();
    t.accept("a", "fp", true, 5);
    t.progress(4, "stale", 8);
    t.progress(5, "new", 9);
    t.progress(5, "new", 10);
    assert_eq!(t.reconcile(&[], false, 2, 10), Decision::Wait);
    assert_eq!(t.reconcile(&[], true, 2, 11), Decision::Wait);
    for (completed, transport_lost) in [
        (None, false),
        (Some(4), false),
        (Some(12), false),
        (Some(9), true),
        (Some(9), false),
    ] {
        let event = Evidence::Cancelled {
            by_user: true,
            transport_lost,
            completed,
        };
        let result = t.reconcile(&[event], false, 2, 11);
        if completed == Some(9) && !transport_lost {
            assert_eq!(result, Decision::NeedsHuman);
        } else {
            assert_eq!(result, Decision::Timeout);
        }
    }
    assert_eq!(t.next("restart", 12), Decision::NeedsHuman);
    assert!(!t.accepted.unwrap().pending_delivery);
}

#[test]
fn only_ready_rebinds_and_unknown_never_replays() {
    let mut t = Turn::default();
    let id = NativeIdentity::event(&json!({"turnId":"t","inputId":"old"}), None);
    t.accept("a", "fp", true, 1);
    t.start(id, "a", "fp", 2);
    t.interrupted("s", "t", "u", 1, "a", 3);
    t.interrupted("s", "t", "u", 10002, "b", 3);
    assert!(t.reboot.is_none());
    t.interrupted("s", "t", "u", 10001, "b", 3);
    let stale = t.reboot.clone().unwrap();
    assert_ne!(stale.input, "old");
    t.interrupted("s", "t", "u", 1, "c", 4);
    assert_eq!(t.next("b", 4), Decision::Wait);
    assert_eq!(t.next("c", 4), Decision::Recover);
    assert!(!t.dispatch(&stale, "b", false));
    let ready = t.reboot.clone().unwrap();
    let mut answered = t.clone();
    answered.reconcile(&[Evidence::NonemptyAssistant(Some(4))], false, 1, 5);
    assert!(!answered.dispatch(&ready, "c", false));
    assert_eq!(ready.input, stale.input);
    assert!(t.dispatch(&ready, "c", false));
    let claimed = t.reboot.clone().unwrap();
    assert!(t.dispatch(&claimed, "c", true));
    assert!(t.dispatch(&ready, "c", false));
    t.interrupted("s", "t", "u", 1, "d", 5);
    assert_eq!(t.next("d", 5), Decision::Wait);
    assert_eq!(t.reboot, Some(claimed));
}

#[test]
fn reversible_exhaustion_preserves_recovery_through_restore() {
    use Exhausted::*;
    for reason in [Archived, Quota(10), Other] {
        let mut t = Turn::default();
        t.cold(NativeIdentity::event(&json!({"turnId":"t"}), None), 1);
        t.exhausted = Some(reason);
        t.attempts = 3;
        if reason == Quota(10) {
            assert_eq!(t.next("a", 9), Decision::Wait);
        }
        t.restored("b", 10);
        if reason == Other {
            assert_eq!(t.next("b", 10), Decision::Exhausted);
        } else {
            assert_eq!(t.next("b", 10), Decision::Recover);
            assert_eq!(t.attempts, 0);
        }
    }
}
