use super::*;

#[test]
fn optional_completion_read_preserves_short_circuit_policy() {
    for (page, changed, expected) in [
        (false, false, false),
        (false, true, false),
        (true, false, true),
        (true, true, false),
    ] {
        assert_eq!(should_read_index_completion(page, changed), expected);
    }
}

#[test]
fn optional_observation_scheduling_policy_is_pure() {
    for (page, changed, completion, expected) in [
        (false, false, false, false),
        (false, false, true, false),
        (false, true, false, false),
        (false, true, true, false),
        (true, false, false, false),
        (true, false, true, true),
        (true, true, false, true),
        (true, true, true, true),
    ] {
        assert_eq!(
            should_schedule_index_observation(page, changed, completion),
            expected,
            "page={page} changed={changed} completion={completion}"
        );
    }
}

#[tokio::test]
async fn optional_observation_has_one_pending_slot_and_does_not_queue_repeats() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let pending = Mutex::new(None);
    let calls = Arc::new(AtomicUsize::new(0));
    let (entered, started) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let first = Arc::clone(&calls);
    schedule_index_observation(&pending, move |_| {
        first.fetch_add(1, Ordering::SeqCst);
        entered.send(()).unwrap();
        blocked.recv_timeout(Duration::from_secs(30)).unwrap();
    });
    started.await.unwrap();
    let second = Arc::clone(&calls);
    schedule_index_observation(&pending, move |_| {
        second.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release.send(()).unwrap();
    let task = pending.lock().unwrap().take().unwrap();
    task.await.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn observation_receives_complete_native_text_before_fragment_presentation() {
    let session = SessionRef("fixture-session".into());
    let text = format!("{}tailneedle", "x".repeat(2 * 1024 * 1024));
    let page = json!({"messages":[{"id":"a","role":"user","text":text}],"next_cursor":null});
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&page).unwrap()));
    let cursor = FragmentCursor {
        session: session.0.clone(),
        native: None,
        index: 0,
        offset: 0,
        digest,
    };
    let observed = std::cell::RefCell::new(Vec::new());
    let result = observed_native_page(&session, page, None, Some(cursor), |page| {
        *observed.borrow_mut() =
            crate::search::observation::message_observations(page["messages"].as_array().unwrap());
    })
    .unwrap();
    assert!(observed.borrow()[0].message.text.ends_with("tailneedle"));
    assert!(
        !result["page"]["messages"][0]["text"]
            .as_str()
            .unwrap()
            .contains("tailneedle")
    );
    assert_eq!(result["page"]["messages"][0]["fragment"]["offset"], 0);
    assert!(
        result["page"]["next_cursor"]
            .as_str()
            .unwrap()
            .starts_with("message-fragment-v1:")
    );
}

#[test]
fn stale_fragment_does_not_observe_changed_native_page() {
    let session = SessionRef("fixture-session".into());
    let page = json!({"messages":[{"id":"a","role":"user","text":"changed"}],"next_cursor":null});
    let cursor = FragmentCursor {
        session: session.0.clone(),
        native: None,
        index: 0,
        offset: 0,
        digest: "stale".into(),
    };
    let observed = std::cell::Cell::new(false);
    assert!(
        observed_native_page(&session, page, None, Some(cursor), |_| observed.set(true)).is_err()
    );
    assert!(!observed.get());
}
