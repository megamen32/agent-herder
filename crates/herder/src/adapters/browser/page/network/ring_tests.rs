use super::*;
use crate::application::completion::ParentSinkError;
use std::sync::Mutex;

#[derive(Default)]
struct State {
    rows: Vec<Value>,
    calls: Vec<u64>,
    fail: bool,
    fail_since: Option<u64>,
}
#[derive(Default)]
struct Ring(Mutex<State>);

impl BrowserMcp for Ring {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        assert_eq!(tool, "browser_script_events");
        let since = args["since"].as_u64().unwrap();
        let limit = args["limit"].as_u64().unwrap() as usize;
        let mut state = self.0.lock().unwrap();
        state.calls.push(since);
        if state.fail || state.fail_since == Some(since) {
            state.fail = false;
            state.fail_since = None;
            return Err(ParentSinkError::unknown("browser_chat_tool_error"));
        }
        let events: Vec<_> = state
            .rows
            .iter()
            .filter(|e| e["seq"].as_u64().unwrap() > since)
            .take(limit)
            .cloned()
            .collect();
        let next = events
            .last()
            .or_else(|| state.rows.last())
            .and_then(|e| e["seq"].as_u64())
            .unwrap_or(0);
        // Real PageScriptStore.select: an empty result cannot disclose a reset through next.
        Ok(json!({"events":events,"next":since.max(next)}))
    }
}

fn event(seq: u64, ts: u64, chat: &str) -> Value {
    json!({"seq":seq,"ts":ts,"name":"conversation","data":{"conversationId":chat}})
}
fn sequences(rows: &[Value]) -> Vec<u64> {
    rows.iter().map(|e| e["seq"].as_u64().unwrap()).collect()
}

#[tokio::test]
async fn two_chats_share_a_cursor_without_losing_retained_events() {
    let ring = Arc::new(Ring::default());
    ring.0.lock().unwrap().rows = vec![event(1, 10, "ring-a"), event(2, 20, "ring-b")];
    let first = ring_events(ring.clone(), "ring-two-chats", "ring-a")
        .await
        .unwrap();
    let second = ring_events(ring.clone(), "ring-two-chats", "ring-b")
        .await
        .unwrap();
    assert_eq!(sequences(&first), [1]);
    assert_eq!(sequences(&second), [2]);
    assert_eq!(ring.0.lock().unwrap().calls, [0, 1]);
    ring.0.lock().unwrap().rows.push(event(3, 30, "ring-a"));
    ring.0.lock().unwrap().fail = true;
    assert!(
        ring_events(ring.clone(), "ring-two-chats", "ring-a")
            .await
            .is_none()
    );
    let retry = ring_events(ring.clone(), "ring-two-chats", "ring-a")
        .await
        .unwrap();
    assert_eq!(sequences(&retry), [1, 3]);
    assert_eq!(ring.0.lock().unwrap().calls, [0, 1, 1, 1]);
}

#[tokio::test]
async fn changed_or_missing_overlap_restarts_the_ring() {
    for (browser, replacement, last) in [
        ("ring-lower", vec![event(1, 100, "ring-new")], 1),
        (
            "ring-restarted-past",
            vec![
                event(1, 100, "ring-new"),
                event(2, 101, "ring-new"),
                event(3, 102, "ring-new"),
            ],
            3,
        ),
        ("ring-evicted-overlap", vec![event(3, 30, "ring-new")], 3),
    ] {
        let ring = Arc::new(Ring::default());
        ring.0.lock().unwrap().rows = vec![event(1, 10, "ring-old"), event(2, 20, "ring-old")];
        assert_eq!(
            ring_events(ring.clone(), browser, "ring-old")
                .await
                .unwrap()
                .len(),
            2
        );
        ring.0.lock().unwrap().rows = replacement;
        let now = ring_events(ring.clone(), browser, "ring-new")
            .await
            .unwrap();
        assert_eq!(now.last().unwrap()["seq"], last);
        assert_eq!(ring.0.lock().unwrap().calls, [0, 1, 0]);
        assert!(
            ring_events(ring.clone(), browser, "ring-old")
                .await
                .unwrap()
                .is_empty()
        );
    }
}

#[tokio::test]
async fn concurrent_ring_reads_are_serialized_and_retention_is_bounded() {
    let ring = Arc::new(Ring::default());
    ring.0.lock().unwrap().rows = vec![event(1, 10, "ring-a"), event(2, 20, "ring-b")];
    let (a, b) = tokio::join!(
        ring_events(ring.clone(), "ring-concurrent", "ring-a"),
        ring_events(ring.clone(), "ring-concurrent", "ring-b")
    );
    assert_eq!(sequences(&a.unwrap()), [1]);
    assert_eq!(sequences(&b.unwrap()), [2]);
    assert_eq!(ring.0.lock().unwrap().calls, [0, 1]);

    let cap = RING_PAGE as usize * RING_PAGES;
    let ring = Arc::new(Ring::default());
    ring.0.lock().unwrap().rows = (1..=cap as u64 + 1)
        .map(|n| event(n, n, "ring-bound"))
        .collect();
    assert_eq!(
        ring_events(ring.clone(), "ring-bound", "ring-bound")
            .await
            .unwrap()
            .len(),
        cap
    );
    let second = ring_events(ring, "ring-bound", "ring-bound").await.unwrap();
    assert_eq!(second.len(), cap);
    assert_eq!(second.first().unwrap()["seq"], 2);
    assert_eq!(second.last().unwrap()["seq"], cap + 1);
}

#[tokio::test]
async fn raw_overlap_and_failed_later_page_preserve_exact_old_rows() {
    let ring = Arc::new(Ring::default());
    ring.0.lock().unwrap().rows = vec![
        event(1, 10, "ring-retained-a"),
        event(2, 20, "ring-retained-b"),
        json!({"seq":3,"ts":30,"name":"ready","data":{}}),
    ];
    assert_eq!(
        sequences(
            &ring_events(ring.clone(), "ring-raw", "ring-retained-b")
                .await
                .unwrap()
        ),
        [2]
    );
    {
        let mut state = ring.0.lock().unwrap();
        state
            .rows
            .push(json!({"seq":4,"ts":40,"name":"bezbrowser.dropped","data":{"count":1}}));
        state
            .rows
            .extend((5..=603).map(|n| event(n, n, "ring-retained-a")));
        state.fail_since = Some(501);
    }
    assert!(
        ring_events(ring.clone(), "ring-raw", "ring-retained-b")
            .await
            .is_none()
    );
    let rows = ring_events(ring.clone(), "ring-raw", "ring-retained-b")
        .await
        .unwrap();
    assert_eq!(
        sequences(&rows),
        [2, 4],
        "non-chat raw overlap is not cached, dropped notices are"
    );
    assert_eq!(ring.0.lock().unwrap().calls, [0, 2, 501, 2, 501]);
}
