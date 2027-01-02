//! Use the project's mailbox role, not the owner's question inbox. Mail
//! can reach a Claude thread even when the child runs in a different harness.

use super::*;

const RETRY_MS: u64 = 10_000;

fn post_args(topic: &str, run: &str, key: &str, item: &str, question: &Value) -> Value {
    // One nonce per parked question, stable even when the send receipt is lost.
    let nonce = digest(format!("{run}:{key}:{}", question["id"]).as_bytes());
    let text = question["text"].as_str().unwrap_or_default();
    let options = question["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" | ");
    let text = format!(
        "A worker in workflow run {run} needs your decision.\nItem: {item}\nReply to this letter with the decision (mailbox_post with replyTo, or Answer {topic}#<letter number>: …). Herder returns it to the same worker session. Do not treat this letter as owner approval.\n\nQuestion: {text}\nOptions: {options}",
    );
    json!({
        "topic": topic, "me": format!("herder-question-{nonce}"), "nonce": nonce,
        "to": ["coordinator"], "tag": "question", "text": text.chars().take(2400).collect::<String>(),
    })
}

fn reply(page: &Value, seq: u64, sender: &Value) -> Option<String> {
    let holder = page["roles"]["coordinator"]["holder"].as_str()?;
    page["posts"].as_array()?.iter().find_map(|post| {
        if post["from"] != holder || post["replyTo"].as_u64() != Some(seq) {
            return None;
        }
        let to = post["to"].as_array();
        if to.is_some_and(|to| !to.is_empty() && !to.contains(sender)) {
            return None;
        }
        post["text"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    })
}

async fn mailbox(host: &WorkflowHost, name: &str, args: Value) -> Option<Value> {
    let request = catalog::dispatch(name, args).ok()?.request;
    let reads = host.reads.get()?;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        reads.call(&host.identity, request),
    )
    .await
    .ok()??;
    (result.is_error != Some(true))
        .then_some(result.structured_content)
        .flatten()
}

impl WorkflowApplication {
    pub(super) fn drive_coordinator_question(
        &self,
        id: &str,
        call: &PendingCall,
        dispatch: &Value,
    ) {
        let Some(host) = self.host.clone() else {
            return;
        };
        let question = &dispatch["question"];
        if question["retry_at"]
            .as_u64()
            .is_some_and(|at| at > unix_ms())
        {
            return;
        }
        let key = format!("coordinatorq:{id}:{}", call.key);
        if !self.claim_ask_task(&key, id) {
            return;
        }
        let application = self.clone_for_task();
        let (id, call, dispatch) = (id.to_owned(), call.clone(), dispatch.clone());
        tokio::spawn(async move {
            application
                .check_coordinator_mail(&id, &call, &dispatch, &host)
                .await;
            application.finish_host_operation(&key);
        });
    }

    async fn check_coordinator_mail(
        &self,
        id: &str,
        call: &PendingCall,
        dispatch: &Value,
        host: &Arc<WorkflowHost>,
    ) {
        let Some(topic) = dispatch["coordinator_topic"].as_str() else {
            return;
        };
        let question = &dispatch["question"];
        let item = call.args["prompt"]
            .as_str()
            .and_then(|text| text.lines().next())
            .unwrap_or_default();
        let item = &item[..item.floor_char_boundary(item.len().min(300))];
        let args = post_args(topic, id, &call.key, item, question);
        let mut next = question.clone();
        next["retry_at"] = json!(unix_ms().saturating_add(RETRY_MS));

        if next["answer"].is_null() {
            self.observe_coordinator_question_model(id, &call.key, dispatch, host).await;
            if let Some(seq) = question["mail_seq"].as_u64() {
                let cursor = question["mail_cursor"].as_u64().unwrap_or(seq);
                if let Some(page) = mailbox(
                    host,
                    "mailbox_read",
                    json!({
                        "topic": topic, "me": args["me"], "cursor": cursor, "all": true, "help": true,
                    }),
                )
                .await
                {
                    if let Some(text) = reply(&page, seq, &args["me"]) {
                        next["answer"] = json!(text);
                    } else if page["roles"]["coordinator"]["holder"].is_string() {
                        next["mail_cursor"] = page["cursor"].clone();
                    }
                }
            } else if let Some(receipt) = mailbox(host, "mailbox_post", args).await
                && let Some(seq) = receipt["post"]["seq"].as_u64()
            {
                next["mail_seq"] = json!(seq);
                next["retry_at"] = json!(0);
            }
        }

        // Save the selected answer before sending. Even a retried send must use
        // the exact same text with the same wf-answer idempotency key.
        let mut current = false;
        let saved = self.jobs.update(id, |job| {
            if questions::current(job, &call.key, dispatch)
                && let Some(result) = job.result.as_mut()
            {
                result["dispatch"][&call.key]["question"] = next.clone();
                current = true;
            }
        });
        if saved.is_ok()
            && current
            && let Some(text) = next["answer"].as_str()
            && wall_timeout(call, dispatch).is_none()
        {
            let mut dispatch = dispatch.clone();
            dispatch["question"] = next.clone();
            if self
                .deliver_answer(
                    id,
                    call,
                    &dispatch,
                    &next,
                    "the project coordinator",
                    text,
                    host,
                )
                .await
            {
                self.push_event(
                    id,
                    json!({"kind": "answer", "value": {"id": next["id"], "source": "coordinator"}}),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_addresses_only_the_coordinator_and_reuses_its_nonce() {
        let question = json!({"id":"q1", "text":"Which route?", "options":["one", "two"]});
        let args = post_args("project", "run", "ask", "item", &question);
        assert_eq!(args["to"], json!(["coordinator"]));
        assert_eq!(args["tag"], "question");
        assert!(args["text"].as_str().unwrap().contains("Which route?"));
        assert_eq!(args, post_args("project", "run", "ask", "item", &question));
        assert_ne!(
            args["nonce"],
            post_args("project", "run", "other", "item", &question)["nonce"]
        );
    }

    #[test]
    fn only_a_correlated_coordinator_reply_resumes_the_worker() {
        let rows = json!({
            "roles":{"coordinator":{"holder":"claude"}},
            "posts":[
                {"from":"another", "replyTo":12, "text":"wrong writer"},
                {"from":"claude", "replyTo":11, "text":"wrong question"},
                {"from":"claude", "replyTo":12, "to":["another"], "text":"wrong recipient"},
                {"from":"claude", "replyTo":12, "text":"take route two"}
            ]
        });
        assert_eq!(
            reply(&rows, 12, &json!("worker")),
            Some("take route two".into())
        );
        assert_eq!(reply(&rows, 13, &json!("worker")), None);
    }
}
