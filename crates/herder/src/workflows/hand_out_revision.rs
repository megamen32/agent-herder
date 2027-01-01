//! The brief read by a hand-out worker is part of the proof for its answer.
//! An edit gets a new turn of the same ask, in the same child, after the old
//! turn ends. Use normal ask admission and receipts rather than a live steer.

use super::*;
use crate::application::coordination::hand_out::brief_revision;

pub(super) struct Brief {
    pub(super) topic: String,
    pub(super) item: String,
    pub(super) revision: String,
}

pub(super) enum BriefCheck {
    Accept(Option<Brief>),
    AskingAgain,
}

fn start_revision<'a>(
    journal: &'a Journal,
    topic: &str,
    item: &str,
    holder: &str,
) -> Option<&'a str> {
    journal.values().find_map(|receipt| {
        let receipt = match receipt {
            JournalValue::Sequenced { settlement } => &*settlement.result,
            other => other,
        };
        let JournalValue::Ok { value, .. } = receipt else {
            return None;
        };
        value["start"].as_array()?.iter().find_map(|start| {
            (start["id"] == item
                && start["topic"] == topic
                && start["me"] == holder
                && start["planner"] != true)
                .then(|| start["briefRevision"].as_str())
                .flatten()
        })
    })
}

fn revised_brief(task: &Value, id: &str, holder: &str, expected: &str) -> Option<(String, String)> {
    if task["id"] != id || task["assignee"] != holder || task["state"] != "active" {
        return None;
    }
    let text = task["text"].as_str()?;
    let check = task["check"].as_str();
    let revision = brief_revision(text, check);
    if revision == expected {
        return None;
    }
    let check = check.filter(|check| !check.is_empty()).unwrap_or("(none)");
    Some((revision, format!("The shared item {id} changed while you held it. The text and check below replace the previous ones. Continue in this session from the work already done, check what the correction changes, then answer again.\n\n{text}\n\nDone when: {check}")))
}

/// Carry the child forward but not its completed delivery, receipt or poll
/// state. A new generation gets a distinct, durable delivery key.
fn redispatch(dispatch: &Value, revision: &str, prompt: &str, last_message: &str) -> Value {
    json!({
        "session_ref": dispatch["session_ref"],
        "native_session_id": dispatch["native_session_id"],
        "created_child": dispatch["created_child"],
        "started_at": dispatch["started_at"],
        "last_message_id": last_message,
        "brief_revision": revision,
        "revised_brief": prompt,
    })
}

impl WorkflowApplication {
    pub(super) async fn check_hand_out_brief(
        &self,
        run: &str,
        journal: &Journal,
        call: &PendingCall,
        dispatch: &Value,
        completion: &WorkflowCompletion,
        host: &WorkflowHost,
    ) -> BriefCheck {
        let Some((topic, item)) = call.args["prompt"].as_str().and_then(archive_policy::item)
        else {
            return BriefCheck::Accept(None);
        };
        let holder = format!("herder-hands-{run}");
        let Some(expected) = dispatch["brief_revision"]
            .as_str()
            .or_else(|| start_revision(journal, topic, item, &holder))
        else {
            return BriefCheck::Accept(None);
        };
        let accepted = || {
            BriefCheck::Accept(Some(Brief {
                topic: topic.into(),
                item: item.into(),
                revision: expected.into(),
            }))
        };
        let Some(reads) = host.reads.get() else {
            return accepted();
        };
        let request = catalog::Request::Coordination {
            name: "goal_list",
            arguments: json!({"topic": topic, "id": item}),
        };
        let current =
            tokio::time::timeout(HERDER_READ_TIMEOUT, reads.call(&host.identity, request))
                .await
                .ok()
                .flatten()
                .filter(|result| result.is_error != Some(true))
                .and_then(|result| result.structured_content);
        let Some(current) = current else {
            // The final goal_set still compares the revision under the topic lock.
            crate::application::log_queue::line(format!("[workflow {run}] could not refresh brief for {topic}/{item}; checking revision at acceptance"));
            return accepted();
        };
        let Some((revision, prompt)) = revised_brief(&current["item"], item, &holder, expected)
        else {
            return accepted();
        };
        let _ = self.jobs.update(run, |job| {
            if !poll_matches(job, &call.key, dispatch) {
                return;
            }
            let result = job.result.as_mut().expect("active poll has a result");
            let active = &result["dispatch"][&call.key];
            if active["delivery_key"] != dispatch["delivery_key"]
                || active["turn_id"] != dispatch["turn_id"]
            {
                return;
            }
            let generation = result["generations"][&call.key]
                .as_u64()
                .unwrap_or_default();
            result["dispatch"][&call.key] =
                redispatch(active, &revision, &prompt, &completion.message_id);
            result["generations"][&call.key] = json!(generation + 1);
        });
        // Even if the run stopped or saving failed, never publish this answer.
        // On a save failure the next poll can make the same decision again.
        BriefCheck::AskingAgain
    }

    pub(super) fn guard_hand_out_answer(&self, run: &str, args: &mut Value) {
        let holder = format!("herder-hands-{run}");
        if args["me"] != holder {
            return;
        }
        let (Some(topic), Some(item)) = (args["topic"].as_str(), args["id"].as_str()) else {
            return;
        };
        let Some(job) = self.jobs.get(run).ok().flatten() else {
            return;
        };
        let metadata = job.metadata.as_ref().unwrap_or(&Value::Null);
        let revision = metadata["hand_out_answers"][topic][item]
            .as_str()
            .map(str::to_owned)
            .or_else(|| {
                let journal =
                    serde_json::from_value::<Journal>(job.result?.get("journal")?.clone()).ok()?;
                start_revision(&journal, topic, item, &holder).map(str::to_owned)
            });
        if let Some(revision) = revision {
            args["answerRevision"] = json!(revision);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_matching_non_planner_start_binds_the_revision() {
        let mut journal = Journal::new();
        journal.insert("start".into(), JournalValue::Ok { ok: true, rev: 0, issued_rev: 0, value: json!({"start":[
            {"id":"a", "topic":"p", "me":"herder-hands-r", "briefRevision":"v1"},
            {"id":"b", "topic":"p", "me":"herder-hands-r", "briefRevision":"v2", "planner":true}
        ]}) });
        assert_eq!(
            start_revision(&journal, "p", "a", "herder-hands-r"),
            Some("v1")
        );
        assert_eq!(
            start_revision(&journal, "other", "a", "herder-hands-r"),
            None
        );
        assert_eq!(
            start_revision(&journal, "p", "a", "herder-hands-other"),
            None
        );
        assert_eq!(start_revision(&journal, "p", "b", "herder-hands-r"), None);
    }

    #[test]
    fn new_turn_tracks_the_same_child_but_not_its_old_delivery() {
        let dispatch = json!({"session_ref":"s", "native_session_id":"n", "created_child":true, "delivery_key":"old", "turn_id":"t1", "dispatched":true, "awaiting_receipt":true, "slot":{"old":true}, "started_at":10});
        let next = redispatch(&dispatch, "v2", "new brief", "m1");
        assert_eq!(
            next,
            json!({
                "session_ref":"s", "native_session_id":"n", "created_child":true, "started_at":10,
                "last_message_id":"m1", "brief_revision":"v2", "revised_brief":"new brief"
            })
        );
    }

    #[test]
    fn a_changed_check_or_text_replaces_the_brief_of_only_its_holder() {
        let v1 = brief_revision("old text", Some("old check"));
        let mut task = json!({"id":"a", "state":"active", "assignee":"r", "text":"old text", "check":"old check", "note":"new note"});
        assert_eq!(revised_brief(&task, "a", "r", &v1), None);
        task["check"] = json!("new check");
        let (v2, prompt) = revised_brief(&task, "a", "r", &v1).unwrap();
        assert!(
            prompt.contains("old text\n\nDone when: new check"),
            "{prompt}"
        );
        task["text"] = json!("new text");
        let (_, prompt) = revised_brief(&task, "a", "r", &v2).unwrap();
        assert!(
            prompt.contains("new text\n\nDone when: new check"),
            "{prompt}"
        );
        assert_eq!(revised_brief(&task, "a", "other", &v1), None);
    }
}
