//! A child that asks through its own question tool waits inside its turn. The
//! leader's answer goes into that open form, so the same turn continues.

use super::*;

/// What became of an answer to an open form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormReply {
    Answered,
    /// It takes no answer from us (any more): the person was faster, or it was refused.
    Closed,
    /// Nobody knows. A form takes one answer only, so the next try is safe.
    Unknown,
}

#[derive(Debug, PartialEq)]
enum Step<'a> {
    Nothing,
    Park(&'a NativeQuestion),
    /// The person answered in the child itself: the leader is no longer needed.
    Forget,
}

/// Pure: without a leader an open form stays with the person, as does one that
/// was handled before and one of a child on another machine.
fn step<'a>(dispatch: &Value, open: Option<&'a NativeQuestion>, activity: Option<&str>, leader: bool) -> Step<'a> {
    let parked = &dispatch["question"];
    if parked["form"].is_object() {
        // A read that failed shows no form either; only a turn that moved on proves it.
        let moved = activity.is_some_and(|now| parked["form"]["activity"] != now);
        return if open.is_none() && moved { Step::Forget } else { Step::Nothing };
    }
    match open {
        Some(open)
            if leader
                && dispatch["questions"] == true
                && dispatch["remote"] != true
                && !parked.is_object()
                && dispatch["form_seen"] != open.form_id.as_str() =>
        {
            Step::Park(open)
        }
        _ => Step::Nothing,
    }
}

impl WorkflowApplication {
    /// Whether this poll handed an open form to the leader and is done with it.
    pub(super) fn follow_form(&self, id: &str, call: &PendingCall, dispatch: &Value, observed: &AskObservation) -> bool {
        // The snapshot of this poll may be older than the parked question.
        let job = self.jobs.get(id).ok().flatten();
        let now = job.as_ref().and_then(|job| job.result.as_ref()).map_or(dispatch, |result| &result["dispatch"][&call.key]);
        let leader = job.as_ref().and_then(|job| job.metadata.as_ref()).is_some_and(|metadata| leader_config(metadata).is_some());
        match step(now, observed.native_question.as_ref(), observed.activity.as_deref(), leader) {
            Step::Nothing => false,
            Step::Park(open) => {
                let form = json!({"id": open.form_id, "field": open.field_key, "activity": observed.activity});
                self.record_child_question(id, call, dispatch, &open.message_id, open.question.clone(), form);
                true
            }
            Step::Forget => {
                // Should the form be open after all, the next poll parks it again.
                self.close_form(id, call, now, &now["question"], Value::Null);
                false
            }
        }
    }

    pub(super) async fn answer_form(
        &self,
        id: &str,
        call: &PendingCall,
        dispatch: &Value,
        question: &Value,
        source: &str,
        text: &str,
        host: &Arc<WorkflowHost>,
    ) -> bool {
        let named = |value: &Value| value.as_str().map(str::to_owned);
        let form = &question["form"];
        let (Some(native), Some(form_id), Some(field)) =
            (named(&dispatch["native_session_id"]), named(&form["id"]), named(&form["field"]))
        else {
            return false;
        };
        // The child's tool calls every answer the user's, so the words name who gave it.
        let (reader, answer) = (host.reader.clone(), format!("Answer from {source}: {text}"));
        let reply = tokio::task::spawn_blocking(move || reader.answer_form(&native, &form_id, &field, &answer)).await;
        let reply = reply.unwrap_or(FormReply::Unknown);
        if reply != FormReply::Unknown {
            self.close_form(id, call, dispatch, question, form["id"].clone());
        }
        reply == FormReply::Answered
    }

    fn close_form(&self, id: &str, call: &PendingCall, dispatch: &Value, question: &Value, handled: Value) {
        let _ = self.jobs.update(id, |job| {
            if !questions::current(job, &call.key, dispatch) {
                return;
            }
            if let Some(leader) = job.metadata.as_mut().and_then(|metadata| metadata["leader"].as_object_mut())
                && leader.get("inflight").is_some_and(|inflight| inflight["id"] == question["id"])
            {
                leader.remove("inflight");
            }
            if let Some(result) = job.result.as_mut().filter(|result| result.is_object()) {
                let dispatch = &mut result["dispatch"][&call.key];
                dispatch["form_seen"] = handled;
                dispatch["question"] = Value::Null;
                dispatch["last_activity_at"] = json!(unix_ms());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_form_goes_to_the_leader_once_and_is_forgotten_when_the_turn_moved_on() {
        let open = NativeQuestion {
            form_id: "f1".into(),
            field_key: "q0".into(),
            message_id: "m".into(),
            tool_id: "t".into(),
            question: ChildQuestion { question: "red or blue?".into(), options: vec![] },
        };
        let fresh = json!({"questions": true});
        let parked = json!({"questions": true, "question": {"form": {"id": "f1", "activity": "a"}}});
        for (dispatch, form, activity, leader, expected) in [
            (&fresh, Some(&open), "a", true, Step::Park(&open)),
            (&fresh, Some(&open), "a", false, Step::Nothing),
            (&fresh, None, "a", true, Step::Nothing),
            (&json!({"questions": false}), Some(&open), "a", true, Step::Nothing),
            (&json!({"questions": true, "remote": true}), Some(&open), "a", true, Step::Nothing),
            (&json!({"questions": true, "form_seen": "f1"}), Some(&open), "a", true, Step::Nothing),
            (&json!({"questions": true, "form_seen": "f0"}), Some(&open), "a", true, Step::Park(&open)),
            (&json!({"questions": true, "question": {"id": "q1"}}), Some(&open), "a", true, Step::Nothing),
            (&parked, Some(&open), "a", true, Step::Nothing),
            (&parked, None, "a", true, Step::Nothing),
            (&parked, None, "b", true, Step::Forget),
        ] {
            assert_eq!(step(dispatch, form, Some(activity), leader), expected, "{dispatch}");
        }
        assert_eq!(step(&parked, None, None, true), Step::Nothing, "a failed read proves nothing");
    }
}
