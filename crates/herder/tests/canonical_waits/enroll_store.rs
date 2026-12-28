// A callback enrollment is written once, right after a create is admitted. The write gate is
// shared with every other owner, so a try-lock lost the enrollment whenever it was busy.
use super::*;

#[test]
fn enrollment_queues_behind_a_busy_gate_where_the_try_lock_gives_up() {
    let o = Owner::new("enroll");
    let authority = o.store.authority();
    let (gate, writer) = authority.lock_bounded(Duration::ZERO).unwrap();
    let holder = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop((gate, writer));
    });
    assert_eq!(authority.callback_store(|_| ()), Err("callback_store_busy"));
    assert_eq!(authority.enroll_store(|_| 7), Ok(7));
    holder.join().unwrap();
}

#[tokio::test]
async fn admitted_delivery_reports_callback_conflict_without_resubmission() {
    use herder::application::claude_web_parent::CloudCompletion;
    use serde_json::json;

    for (cloud, conflict) in [(true, false), (false, false), (false, true), (true, true)] {
        let o = Owner::new("deliver-enroll");
        let authority = o.store.authority();
        let sender = if cloud {
            catalog::DeliveryPeer {
                host_id: "claude-web".into(),
                harness: "claude".into(),
                native_session_id: "session_parent".into(),
            }
        } else {
            catalog::DeliveryPeer {
                host_id: "node".into(),
                harness: "codex".into(),
                native_session_id: "parent".into(),
            }
        };
        let scope = json!(["cloud-completion", o.session]).to_string();
        let turn_id = "fixture-delivery";
        if conflict {
            let existing = CloudCompletion {
                sender: catalog::DeliveryPeer {
                    host_id: "claude-web".into(),
                    harness: "claude".into(),
                    native_session_id: "session_other".into(),
                },
                turn_id: turn_id.into(),
                name: None,
            };
            authority.enroll_store(|mut writer| {
                existing.enroll(&mut writer, &SessionRef(o.session.clone()), "now")
            }).unwrap().unwrap();
        }
        let deliver = ScopedDeliverApplication::new(
            authority.clone(),
            o.instance.clone(),
            Owner::grants_for(&o.instance),
            o.native.clone(),
            o.native.clone(),
            "9999-12-31T23:59:59Z".into(),
        ).unwrap().with_delivery_mode(SendMode::Start).unwrap().with_policy(o.policy.clone());
        let request = || catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            attachments: None,
            session_ref: o.session.clone(),
            message: "start".into(),
            mode: catalog::DeliveryMode::Start,
            request_key: "delivery".into(),
            sender: Some(sender.clone()),
            expected_turn: None,
        });
        let result = deliver.call(&identity(), request()).await.unwrap();
        let body = result.structured_content.unwrap();
        let task = body["_herder_delivery_task"].as_str().expect("accepted delivery");
        assert_eq!(o.native.submits.load(Ordering::SeqCst), 1);
        let repeat = deliver.call(&identity(), request()).await.unwrap().structured_content.unwrap();
        assert_eq!(repeat["_herder_delivery_task"], task);
        assert_eq!(o.native.submits.load(Ordering::SeqCst), 1);
        let record = authority.read_snapshot().unwrap()
            .get_setting_versioned(&scope, turn_id).unwrap();
        if cloud || conflict {
            let (_, value) = record.expect("callback record");
            let saved: Value = serde_json::from_str(&value).unwrap();
            assert_eq!(saved["sender"]["nativeSessionId"], if conflict { "session_other" } else { "session_parent" });
        } else {
            assert!(record.is_none());
        }
        if cloud && conflict {
            assert_eq!(body["warnings"][0]["code"], "callback_enrollment_failed");
            assert!(body["warnings"][0]["message"].as_str().is_some_and(|s| s.contains("callback")));
        } else {
            assert_eq!(body, json!({"_herder_delivery_task":task}));
        }
    }
}

#[test]
fn enrollment_times_out_when_the_write_gate_stays_busy() {
    let o = Owner::new("enroll-busy");
    let authority = o.store.authority();
    let _held = authority.lock_bounded(Duration::ZERO).unwrap();
    assert_eq!(
        authority.enroll_store(|_| -> () { panic!("busy gate must not enter enrollment") }),
        Err("callback_store_busy"),
    );
}
