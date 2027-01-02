//! Reading back a `goal_set` that a stop of herder cut: the item saved with the intent against the item now.
use super::*;

/// Pure: a `goal_set` call that changes a shared item with an id.
fn is_item_write(call: &PendingCall) -> bool {
    call.kind == "herder" && call.args["tool"] == "goal_set" && call.args["args"]["id"].is_string()
        // The explicit blocked-review operation reads back its own exact lease
        // and revision on replay, including the brief if the claim already landed.
        && !(call.args["onCut"] == "repeat" && call.args["args"]["blockedReview"].is_object())
}

/// Pure: the arguments of the `goal_list` that reads the one item of that call.
fn item_read(call: &PendingCall) -> PendingCall {
    let arguments = &call.args["args"];
    let mut read = json!({"id": arguments["id"]});
    for field in ["topic", "cwd"] {
        if arguments[field].is_string() {
            read[field] = arguments[field].clone();
        }
    }
    PendingCall { key: format!("{}:read-back", call.key), kind: "herder".into(), args: json!({"tool":"goal_list","args":read}), issued_rev: call.issued_rev }
}

impl WorkflowApplication {
    async fn read_goal_item(&self, run_id: &str, call: &PendingCall) -> Option<Value> {
        let answer = self.execute_immediate(run_id, &item_read(call)).await.ok()?;
        answer.get("item").filter(|item| item.is_object()).cloned()
    }

    /// The item as it is just before the intent of this call is saved; kept in the saved record by the call's key.
    pub(super) async fn goal_item_before(&self, run_id: &str, call: &PendingCall) -> Option<Value> {
        if is_item_write(call) { self.read_goal_item(run_id, call).await } else { None }
    }

    /// After a restart: every cut `goal_set` with an id is settled by the item, before the general rule reopens the rest.
    pub(super) async fn reconcile_cut_goal_sets(&self, run_id: &str, journal: &mut Journal, pending: &[PendingCall], saved: &Value) {
        for call in pending.iter().filter(|call| is_item_write(call)) {
            if !journal.get(&call.key).is_some_and(unconfirmed_external_effect) {
                continue;
            }
            let now = self.read_goal_item(run_id, call).await;
            let decision = cut_call::goal_set_after_cut(&call.args["args"], saved["goal_set_before"].get(&call.key), now.as_ref());
            if let Some(now) = &now {
                if decision == cut_call::GoalSetAfterCut::NewerChange {
                    eprintln!("goal_set {} was cut and the item was changed by somebody else meanwhile: not written again", call.key);
                }
                cut_call::settle_goal_set(journal, call, &decision, now);
            }
        }
    }
}
