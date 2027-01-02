use super::*;
use herder::domain::address::NodeRef;

fn instance(index:usize)->InstanceRef {
    InstanceRef{node:NodeRef("node".into()),instance_id:format!("owner-{index}")}
}
fn peer(id:&str)->DeliveryPeer {
    DeliveryPeer{host_id:"node".into(),harness:"codex".into(),native_session_id:id.into()}
}
fn row(id:&str,parent:&str,recorded:bool)->ObservedChild {
    let child=TrackedChild {
        reference:id.into(),target:peer(id),parent:peer(parent),
        completion:Some(CloudCompletion{sender:peer(parent),turn_id:"turn".into(),name:None}),
    };
    ObservedChild{
        key:registration_key(std::path::Path::new("fixture"),"generation","owner",&child),
        child,stamp:None,recorded,readiness:false,sent:None,backoff:None,
    }
}
fn group(index:usize,children:Vec<ObservedChild>)->ObservedOwner {
    ObservedOwner{index,instance:instance(index),event_feed:false,callback_inputs:false,controlled:false,children}
}
fn callback_group(index:usize,children:Vec<ObservedChild>)->ObservedOwner {
    ObservedOwner{index,instance:instance(index),event_feed:false,callback_inputs:true,controlled:false,children}
}

#[test]
fn callback_input_age_due_rows_a_to_d() {
    let now=36_000_000;
    let mut a=row("a","root",false);
    a.sent=Some(0); a.backoff=Some((0, now-60_000));
    assert_eq!(plan_observed(vec![callback_group(0,vec![a])],&mut ScanState::default(),ScanKind::InputPolling,now).scheduled_reads(),0);

    let now=300_000;
    let mut b=row("b","root",false);
    b.sent=Some(0); b.backoff=Some((0, now-40_000));
    assert_eq!(plan_observed(vec![callback_group(0,vec![b])],&mut ScanState::default(),ScanKind::InputPolling,now).scheduled_reads(),1);

    let now=100_000;
    let mut c=row("c","root",false);
    c.sent=Some(70_000); c.backoff=Some((0, now-40_000));
    assert_eq!(plan_observed(vec![callback_group(0,vec![c])],&mut ScanState::default(),ScanKind::InputPolling,now).scheduled_reads(),1);

    let mut d=row("d","root",false);
    d.sent=None; d.backoff=None;
    assert_eq!(plan_observed(vec![callback_group(0,vec![d])],&mut ScanState::default(),ScanKind::InputPolling,1).scheduled_reads(),1);
}

#[test]
fn pure_pass_ignores_recorded_enrollments_before_selecting_pending_work() {
    let mut rows:Vec<_>=(0..630).map(|i|row(&format!("done-{i}"),"root",true)).collect();
    rows.push(row("pending","root",false));
    let mut state=ScanState::default();
    let plan=plan_observed(vec![group(0,rows)],&mut state,ScanKind::Full,1);
    assert_eq!((plan.registered,plan.pending,plan.scheduled_reads()),(631,1,1));
    assert_eq!(plan.work[0].child.reference,"pending");
    assert_eq!(state.busy,HashSet::from([0]));
}

#[test]
fn cycles_and_backoff_are_decisions_on_supplied_observations() {
    let mut state=ScanState::default();
    let plan=plan_observed(vec![group(0,vec![row("a","b",false),row("b","a",false),row("leaf","root",false)])],
        &mut state,ScanKind::Full,1);
    assert_eq!(plan.pending,1);
    assert_eq!(plan.work[0].child.reference,"leaf");

    for (at,sent,expected) in [(200,None,0),(200,Some(100),0),(200,Some(101),1),(30_100,None,1)] {
        let mut candidate=row("child","root",false);
        candidate.backoff=Some((1,100));
        candidate.sent=sent;
        let plan=plan_observed(vec![group(0,vec![candidate])],&mut ScanState::default(),ScanKind::Full,at);
        assert_eq!(plan.scheduled_reads(),expected);
    }
}

#[test]
fn a_controlled_stamp_requires_change_or_an_explicit_retry() {
    for retry in [false,true] {
        let mut candidate=row("child","root",true);
        candidate.stamp=Some(7);
        let key=candidate.key.clone();
        let mut owner=group(0,vec![candidate]);
        owner.controlled=true;
        let mut state=ScanState::default();
        state.seen.insert(key,CallbackStamp{retry_pending:retry,..CallbackStamp::settled(7)});
        assert_eq!(plan_observed(vec![owner],&mut state,ScanKind::Full,1).scheduled_reads(),usize::from(retry));
    }
    let mut state=ScanState::default();
    state.seen.insert(row("removed","root",false).key,CallbackStamp::settled(7));
    let dirty=HashSet::new();
    plan_observed(vec![],&mut state,ScanKind::Reactive(&dirty),1);
    assert_eq!(state.seen.len(),1);
    plan_observed(vec![],&mut state,ScanKind::Full,1);
    assert!(state.seen.is_empty());
}

#[test]
fn queued_events_survive_other_passes_and_global_busy_slots_bound_work() {
    let candidate=row("dirty","root",false);
    let key=candidate.key.clone();
    let mut owner=group(0,vec![candidate]);
    owner.event_feed=true;
    let mut state=ScanState::default();
    state.pending.push_back(key.clone());
    state.busy.insert(0);
    let plan=plan_observed(vec![owner],&mut state,ScanKind::Legacy,1);
    assert_eq!(plan.scheduled_reads(),0);
    assert!(state.pending == VecDeque::from([key.clone()]));
    state.busy.clear();
    let mut owner=group(0,vec![row("dirty","root",false)]);
    owner.event_feed=true;
    assert_eq!(plan_observed(vec![owner],&mut state,ScanKind::Legacy,2).scheduled_reads(),1);

    let mut state=ScanState{busy:(0..24).collect(),..Default::default()};
    let plan=plan_observed(vec![group(24,vec![row("one","root",false)]),group(25,vec![row("two","root",false)])],
        &mut state,ScanKind::Full,1);
    assert_eq!(plan.scheduled_reads(),1);
    assert_eq!(state.busy.len(),25);
}

#[test]
fn pending_readiness_needs_no_native_read_of_recorded_turn() {
    let mut candidate=row("child","root",true);
    candidate.readiness=true;
    let plan=plan_observed(vec![group(0,vec![candidate])],&mut ScanState::default(),ScanKind::Full,1);
    assert_eq!(plan.pending,1);
    assert_eq!(plan.work.len(),1);
    assert_eq!(plan.scheduled_reads(),0);
}


#[test]
fn observation_io_does_not_hold_the_selection_mutex() {
    let state=std::sync::Mutex::new(ScanState::default());
    let (entered_tx,entered_rx)=std::sync::mpsc::channel();
    let (release_tx,release_rx)=std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let state_ref=&state;
        let observer=scope.spawn(move || {
            plan_shared_with(state_ref,ScanKind::Full,1,|_| {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Vec::new()
            },||false)
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let unlocked=state.try_lock().is_ok();
        release_tx.send(()).unwrap();
        assert_eq!(observer.join().unwrap().scheduled_reads(),0);
        assert!(unlocked,"observation held selection state");
    });
}

#[test]
fn legacy_terminal_admission_outlives_the_watch_without_a_native_read() {
    let at = 8 * 3_600_000;
    let candidate = || {
        let mut row = row("terminal", "root", false);
        row.child.completion = None;
        row.key.completion = None;
        row.sent = Some(0);
        row.backoff = Some((read_backoff::SETTLED_FAILURES, at - 60_000));
        row
    };
    let key = candidate().key;
    let mut state = ScanState::default();
    let retry = legacy_admission(at);
    let outcome = |legacy_admission| WorkResult { legacy_admission, ..Default::default() };
    record_result(&mut state, &key, false, None, outcome(Some(retry)));
    plan_observed(vec![], &mut state, ScanKind::Full, at - 1);
    assert!(state.legacy_admissions.contains_key(&key), "an unavailable inventory is not a removal");

    let group = || vec![callback_group(0, vec![candidate()])];
    let plan = plan_observed(group(), &mut state, ScanKind::InputPolling, at - 1);
    assert!(plan.work.is_empty(), "a busy store must not be retried in a hot loop");

    let plan = plan_observed(group(), &mut state, ScanKind::InputPolling, at);
    assert_eq!(plan.work.len(), 1);
    assert_eq!(plan.scheduled_reads(), 0);
    assert_eq!(plan.work[0].legacy_admission.as_ref().unwrap().turns[0].turn_id, "terminal-turn");
    assert!(state.legacy_admissions.contains_key(&key));
    record_result(&mut state, &key, false, None, outcome(None));
    assert!(!state.legacy_admissions.contains_key(&key));
}

fn legacy_admission(at: u64) -> LegacyAdmission {
    LegacyAdmission {
        turns: Arc::new(vec![ObservedTurn {
            turn_id: "terminal-turn".into(),
            enrolled_turn: "terminal-turn".into(),
            status: "completed".into(),
            title: None,
            last_assistant: None,
            cause: None,
            failure: None,
        }]),
        instance: instance(0),
        child: herder::domain::address::SessionRef("terminal".into()),
        native_id: "terminal".into(),
        observed_at: at - 60_000,
        running: false,
        sent: Some(0),
        retry_at: at,
    }
}

#[test]
fn retry_transition_retains_only_unresolved_writes_and_settles_without_io() {
    use completion::{Admission, OutboxError};
    let retry = legacy_admission(60_000);
    let turn = |id: &str| ObservedTurn {
        turn_id: id.into(),
        ..retry.turns[0].clone()
    };
    let attempts = vec![
        (turn("veto"), None),
        (turn("accepted"), Some(Ok(Ok(Admission::Accepted)))),
        (turn("duplicate"), Some(Ok(Ok(Admission::Duplicate)))),
        (turn("gate-busy"), Some(Err("busy"))),
        (turn("store-unavailable"), Some(Ok(Err(OutboxError::StoreUnavailable)))),
        (turn("invalid-record"), Some(Ok(Err(OutboxError::InvalidRecord)))),
    ];
    let AdmissionTransition::Retry(pending) = after_admission_retry(retry.clone(), attempts) else {
        panic!("temporarily unresolved writes must be retained");
    };
    let ids: Vec<_> = pending.turns.iter().map(|turn| turn.turn_id.as_str()).collect();
    assert_eq!(ids, ["gate-busy", "store-unavailable", "invalid-record"]);
    assert_eq!(pending.retry_at, retry.retry_at);
    assert_eq!(pending.observed_at, retry.observed_at);

    for (running, expected) in [(false, read_backoff::Read::Settled), (true, read_backoff::Read::Active)] {
        let pending = LegacyAdmission { running, ..pending.clone() };
        let attempts = vec![
            (turn("gate-busy"), Some(Ok(Ok(Admission::Accepted)))),
            (turn("store-unavailable"), Some(Ok(Ok(Admission::Duplicate)))),
            (turn("invalid-record"), None),
        ];
        assert!(matches!(after_admission_retry(pending, attempts),
            AdmissionTransition::Settle(read) if read == expected));
    }
}
