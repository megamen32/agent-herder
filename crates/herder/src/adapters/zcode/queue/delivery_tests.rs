//! Unit tests of the Writer's pure decisions (draft, stop, envelope, receipts, recovery).
use super::*;
#[test]
fn draft_requires_exact_empty_runtime_and_queue() {
    let v = json!({"session":{"sessionId":"s","traceId":"t","workspace":{"workspacePath":"/w"},"status":"idle"},
        "messages":[],"runtime":{"eventSeq":0,"stateRevision":1,"pendingRequestIds":[]},
        "settings":{"model":{"current":{"providerId":"p","modelId":"m"}},"permission":{"mode":"build"}}});
    let proof = draft(&v, "s", "/w").unwrap();
    for (path, value) in [
        ("/session/traceId", json!("other")),
        ("/messages", json!([{}])),
        ("/runtime/eventSeq", json!(1)),
        ("/settings/model/current/modelId", json!("other")),
        ("/settings/permission/mode", json!("yolo")),
        ("/session/workspace/workspacePath", json!("/x")),
    ] {
        let mut changed = v.clone();
        *changed.pointer_mut(path).unwrap() = value;
        assert_ne!(draft(&changed, "s", "/w").as_ref(), Some(&proof));
    }
    let mut q:Snapshot=serde_json::from_value(json!({"sessionId":"s","revision":1,"seq":0,"logEpoch":"e",
        "control":{"phase":"draft","activeWorks":[],"apiRetry":null,"stopState":"idle","canStop":false,"sessionEnded":false},
        "queue":{"autoDrain":false,"items":[]}})).unwrap();
    assert!(empty(&q));
    let active = json!({"runtime":{"activeTurnId":"t"}});
    assert!(!cancellable(&active, &active, &q, None));
    q.control.extra["canStop"] = json!(true);
    assert!(cancellable(&active, &active, &q, None));
    assert!(!cancellable(&v, &active, &q, None));
    q.control.extra["canStop"] = json!(false);
    q.control.extra["activeWorks"] = json!([{}]);
    assert!(!empty(&q));
}

#[test]
fn exact_modes_and_origin() {
    let b = json!({"turnId":"t","userMessageId":"u","completedAt":3});
    let mut c = Crash {
        input: "i".into(),
        invocation: "a".into(),
        killed_invocation: "a".into(),
        observed: 1,
        killed_at: 2,
        controller_sdk_and_tree_gone: true,
    };
    assert!(qualifies(&c, &b, 4));
    assert!(!qualifies(&c, &b, 2));
    c.controller_sdk_and_tree_gone = false;
    assert!(!qualifies(&c, &b, 4));
    let mut o = json!({"inputId":"i","message":"body","queue":true});
    assert_eq!(envelope(&o, "s", true, 1).unwrap()["commandId"], "agent-herder:auto:i");
    o["origin"] = json!("human");
    assert!(envelope(&o, "s", true, 1).is_none());
    assert_eq!(envelope(&o, "s", false, 1).unwrap()["commandId"], "i");
    o["steer"] = json!(true);
    assert!(envelope(&o, "s", false, 1).is_none());
    o["queue"] = json!(false);
    assert_eq!(envelope(&o, "s", false, 1).unwrap()["payload"]["requestedDelivery"], "guide");
    for invalid in [json!(" "), json!("x\n"), json!(false), json!("a".repeat(4097))] {
        assert!(id(&invalid).is_none());
    }
}

#[test]
fn collision_or_foreign_anchor_is_not_delivery() {
    let k = key("i", "/w", &json!("i"), &json!("body"), &json!("queue"));
    assert_eq!(hash(json!("i")).len(), 64);
    let row = json!({"status":"promoted","mid":"m","message":{"role":"user","anchor":{"sourceCommandId":"i"}},
        "payload":{"text":"body","intent":{"kind":"sendText","clientId":"agent-herder",
            "queueItemId":"queue_i","sourceCommandId":"i","requestedDelivery":"queue"},"conversationInputIntent":{"sourceCommandId":"i"}}});
    assert_eq!(history(&row, "i", "/w", &k).unwrap()["receipt"]["nativeInputMessageId"], "m");
    assert!(history(&row, "i", "/other", &k).is_none());
    let with_mode = |mode: &str| {
        let mut other = row.clone();
        other["payload"]["intent"]["requestedDelivery"] = json!(mode);
        history(&other, "i", "/w", &k).is_some()
    };
    // The native word for a queued send that starts at once; a steer is another command.
    assert!(with_mode("startNow"));
    assert!(!with_mode("guide"));
    for path in ["/payload/text", "/payload/intent/clientId", "/message/anchor/sourceCommandId", "/message/role"] {
        let mut bad = row.clone();
        *bad.pointer_mut(path).unwrap() = json!("foreign");
        assert!(history(&bad, "i", "/w", &k).is_none());
    }
}

#[test]
fn restart_reconciles_exact_native_row_without_second_write() {
    use crate::adapters::ahap_dispatch::{Action, Phase};
    use crate::domain::address::{InstanceRef, NodeRef};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(r#"create table session(id,directory,parent_id); insert into session values('s','/w',null);
        create table message(session_id,id,data,sequence); create table session_input(session_id,id,kind,status,payload,promoted_message_id);
        insert into session_input values('s','queue_agent-herder:auto:i','sendText','admitted',
        '{"text":"body","intent":{"kind":"sendText","sourceCommandId":"agent-herder:auto:i","clientId":"agent-herder","queueItemId":"queue_agent-herder:auto:i","requestedDelivery":"queue"},"conversationInputIntent":{"sourceCommandId":"agent-herder:auto:i"}}',null);"#).unwrap();
    let store = || Store::new(dir.path(), "h", "p").unwrap();
    let lease = store();
    let j = lease
        .lifecycle(&lease.load().unwrap(), || {
            Ok(Step::Drained { turn_idle: true, permissions_clear: true, queue_empty: true, cursor: 0 })
        })
        .unwrap();
    let j = lease
        .lifecycle(&j, || {
            Ok(Step::Stopped { unsubscribed: true, exited: true, children_gone: true, tab_released: true })
        })
        .unwrap();
    let j = lease.start(&j, Backend::Rust, |_| Ok(())).unwrap();
    let j =
        lease.lifecycle(&j, || Ok(Step::Checked { capabilities: true, exact_read: true, subscriptions: 1 })).unwrap();
    let k = key("i", "/w", &json!("agent-herder:auto:i"), &json!("body"), &json!("queue"));
    assert!(lease.send(&j, "s", &k, || Err(io::Error::other("lost"))).is_err());
    let restarted = store();
    let writer = Writer {
        instance: ZcodeInstance::new(InstanceRef { node: NodeRef("h".into()), instance_id: "p".into() },dir.path().into()).unwrap(),
        cwd: "/w", native: &path,
        lease: &restarted, generation: j.generation,
        pin: None,
        stopped: &|_| false,
        crash: &|_, _| Some(Crash{input:"i".into(),invocation:"a".into(),killed_invocation:"a".into(),observed:2,killed_at:3,controller_sdk_and_tree_gone:true}),
    };
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let profile = Profile::new("zcode", &["init", "getMessageAdmission"]).unwrap();
    let invoke = |sid| {
        let line = json!({"jsonrpc":"2.0","id":1,"method":"getMessageAdmission","params":{"id":sid,"inputId":"i"}});
        let Action::Invoke(call) = profile.dispatch(Phase::Ready, line.to_string().as_bytes()).1.unwrap() else {
            panic!()
        };
        call.finish(writer.invoke(&rt, &mut Drafts::new(), &call)).unwrap()
    };
    assert_eq!(invoke("foreign")["state"], "unknown");
    assert!(lease.load().unwrap().pending.is_some());
    assert_eq!(invoke("s")["state"], "admitted");
    let settled = lease.load().unwrap();
    assert!(settled.pending.is_none());
    assert!(lease.send(&settled, "s", &k, || panic!("replay")).is_err());
    db.execute_batch(r#"create table turn_usage(session_id,turn_id,user_message_id,status,started_at,completed_at);
        insert into turn_usage values('s','t','u','cancelled',1,4); create table part(session_id,data,time_created);
        update session_input set status='promoted',promoted_message_id='u';
        insert into message values('s','u','{"role":"user","anchor":{"sourceCommandId":"agent-herder:auto:i","turnId":"t"}}',1),
        ('s','a','{"role":"assistant","parentID":"u","anchor":{"turnId":"t"}}',2);"#).unwrap();
    let b=json!({"turnId":"t","userMessageId":"u","completedAt":4});
    assert!(writer.interrupted(&rt,&settled,"s",&b,5).is_some());
    db.execute_batch(r#"insert into message values('s','x','{"role":"user"}',3)"#).unwrap();
    assert!(writer.interrupted(&rt,&settled,"s",&b,5).is_none());
}

#[test]
fn only_exact_positive_receipts_settle() {
    let ack = json!({"commandId":"c","status":"accepted","result":{
        "type":"inputAccepted","inputId":"native","delivery":"queue"}});
    assert_eq!(receipt(&ack, "c", "s", "i").unwrap()["inputId"], "i");
    assert!(receipt(&ack, "other", "s", "i").is_none());
    for (key, value) in [("sessionId", "other"), ("status", "duplicate"), ("status", "rejected")] {
        let mut bad = ack.clone();
        bad[key] = json!(value);
        assert!(receipt(&bad, "c", "s", "i").is_none());
    }
}

#[test]
fn only_a_message_id_or_a_dropped_input_ends_the_wait() {
    let cases = [
        (None, false),
        (Some(json!({"state":"admitted","pending":true})), false),
        (Some(json!({"state":"failed"})), true),
        (Some(json!({"state":"admitted","pending":false,"receipt":{"nativeInputMessageId":"m"}})), true),
    ];
    for (read, want) in cases {
        assert_eq!(settled(read.as_ref()), want, "{read:?}");
    }
}

#[test]
fn the_message_id_is_read_again_until_it_is_stored_or_the_pauses_run_out() {
    let stored = json!({"state":"admitted","pending":false,"receipt":{"nativeInputMessageId":"m"}});
    for (stored_on_read, reads, found) in [(1, 1, true), (3, 3, true), (99, 21, false)] {
        let count = std::cell::Cell::new(0);
        let read = || {
            count.set(count.get() + 1);
            (count.get() >= stored_on_read).then(|| stored.clone())
        };
        assert_eq!(stored_admission(read, || (), 20).is_some(), found, "{stored_on_read}");
        assert_eq!(count.get(), reads, "{stored_on_read}");
    }
}

#[test]
fn a_started_input_is_waited_for_longer_than_a_queued_one() {
    let (started, queued) = (pauses(&json!({"pending":false})), pauses(&json!({"pending":true})));
    // Real promotions took up to 4.4 seconds, in pauses of 100 ms; the owner's call ends at 20 s.
    assert!((45..150).contains(&started) && queued < 45, "{started} {queued}");
}

#[test]
fn only_a_proven_native_refusal_is_a_rejection() {
    let ack = |status: &str| json!({"commandId":"c","status":status,"reasonCode":"modelUnavailable","message":"gone"});
    let with = |key: &str, value: Value| {
        let mut other = ack("rejected");
        other[key] = value;
        other
    };
    let cases = [
        (ack("rejected"), false, true),
        (ack("failed"), true, true),
        (ack("failed"), false, false),
        (ack("accepted"), true, false),
        (ack("new-word"), true, false),
        (with("commandId", json!("other")), true, false),
        (with("admissionUnknown", json!(true)), true, false),
        (with("result", json!({"type":"inputAccepted","inputId":"i"})), true, false),
        (with("result", json!({})), true, true),
    ];
    for (ack, dropped, want) in cases {
        let got = rejection(&ack, "c", || dropped);
        assert_eq!(got.is_some(), want, "{ack} {dropped}");
        assert!(got.is_none_or(|r| r.contains("modelUnavailable (gone)")), "{ack}");
    }
}
