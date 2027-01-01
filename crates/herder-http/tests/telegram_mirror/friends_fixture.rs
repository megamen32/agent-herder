use serde_json::{json, Value};
use std::sync::atomic::{
    AtomicU8,
    Ordering::{Acquire, Release},
};

/// After the first reply, the history is truncated past the saved cursor.
/// Wait for the wide window and a subsequent poll before delivering the next input.
#[derive(Default)]
pub struct GapFixture(AtomicU8);

impl GapFixture {
    pub fn sent(&self, request: &Value) {
        if request["text"] == "ответ" {
            self.0.fetch_max(1, Release);
        }
    }

    pub fn ready(&self) -> bool {
        self.0.load(Acquire) >= 3
    }

    pub fn row() -> Value {
        json!({"id":"gap","role":"assistant","text":"unbound-gap-fixture"})
    }

    pub fn window(&self, args: &Value, next_delivered: bool) -> Option<Value> {
        if next_delivered || self.0.load(Acquire) == 0 {
            return None;
        }
        if args["last"] == 100 {
            self.0.fetch_max(2, Release);
        } else if self.0.load(Acquire) == 2 {
            self.0.store(3, Release);
        }
        // The old Telegram user is still visible, but the saved cursor is
        // missing. Seeing this stale anchor must not authorize the new output.
        let old = json!({"id":"u","role":"user","text":"Лев: привет"});
        Some(json!({"page":{"messages":[old,Self::row()],"ended_message_ids":["gap"]}}))
    }
}

pub fn assert_group_state(root: &std::path::Path) {
    let state: Value =
        serde_json::from_slice(&std::fs::read(root.join("telegram-mirror-state.json")).unwrap())
            .unwrap();
    let groups = state["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["place"]["chat"], -5);
    assert_eq!(groups[0]["child"], "session:child");
}

/// The fake bot's next history poll observes that the prior page was
/// consumed. Reading the disposable persisted cursor avoids a timer-based
/// negative assertion about a missing reply.
pub fn group_cursor_is(root: &std::path::Path, expected: &str) -> bool {
    std::fs::read(root.join("telegram-mirror-state.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|state| state["topics"].as_array().cloned())
        .is_some_and(|topics| topics.iter().any(|t| {
            t["session_ref"] == "session:child" && t["place"]["chat"] == -5
                && t["last"] == expected
        }))
}
