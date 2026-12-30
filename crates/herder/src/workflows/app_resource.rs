use super::*;

impl WorkflowApplication {
    pub(super) fn arm_resource(&self, id: &str, source: &str, call: &PendingCall) {
        let Some(transport) = self.resource_transport.clone() else {
            return;
        };
        let (Some(target), Some(uri)) = (call.args["target"].as_str(), call.args["uri"].as_str())
        else {
            return;
        };
        if target.is_empty() || uri.is_empty() {
            return;
        }
        let key = format!("resource:{id}:{}", call.key);
        {
            let mut inflight = self
                .inflight
                .lock()
                .expect("workflow dispatch state is not poisoned");
            if inflight.contains_key(&key) {
                return;
            }
            inflight.insert(key.clone(), id.to_owned());
        }
        let (id, source, target, uri, call_key) = (
            id.to_owned(),
            source.to_owned(),
            target.to_owned(),
            uri.to_owned(),
            call.key.clone(),
        );
        let app = self.clone_for_task();
        tokio::spawn(async move {
            let subscribed = tokio::select! {
                biased;
                _ = app.wait_resource_stopped(&id, &call_key) => None,
                result = transport.subscribe(&target, &uri) => Some(result),
            };
            if let Some(Ok(mut subscription)) = subscribed
                && !subscription.id.is_empty()
                && subscription
                    .accepted_uris
                    .iter()
                    .any(|accepted| accepted == &uri)
                && subscription
                    .accepted_uris
                    .iter()
                    .all(|accepted| accepted == &uri)
            {
                app.resource_status(&id, &call_key, "active");
                loop {
                    let outcome = tokio::select! {
                        biased;
                        _ = app.wait_resource_stopped(&id, &call_key) => None,
                        result = (subscription.read)() => Some(result),
                    };
                    match outcome {
                        Some(Ok(Some(value))) => {
                            let mut resume = None;
                            let persisted = app.jobs.update(&id, |job| {
                                if job.state != JobState::Waiting {
                                    return;
                                }
                                let Some(result) = job.result.as_mut() else {
                                    return;
                                };
                                if !result["pending"].as_array().is_some_and(|calls| {
                                    calls.iter().any(|call| call["key"] == call_key)
                                }) {
                                    return;
                                }
                                let Ok(mut journal) =
                                    serde_json::from_value::<Journal>(result["journal"].clone())
                                else {
                                    return;
                                };
                                if journal.contains_key(&call_key) {
                                    return;
                                }
                                let Some(pending_call) = result["pending"]
                                    .as_array()
                                    .and_then(|calls| {
                                        calls.iter().find(|entry| entry["key"] == call_key)
                                    })
                                    .and_then(|entry| {
                                        serde_json::from_value::<PendingCall>(entry.clone()).ok()
                                    })
                                else {
                                    return;
                                };
                                stamp_journal(
                                    &mut journal,
                                    &pending_call,
                                    JournalValue::Ok {
                                        ok: true,
                                        value: value.clone(),
                                        rev: 0,
                                        issued_rev: 0,
                                    },
                                );
                                result["journal"] = json!(journal);
                                resume = Some(journal);
                            });
                            if persisted.is_ok()
                                && let Some(journal) = resume
                            {
                                app.spawn_advance(id.clone(), source.clone(), journal);
                            }
                            break;
                        }
                        Some(Ok(None)) => {}
                        _ => break,
                    }
                    tokio::select! {
                        biased;
                        _ = app.wait_resource_stopped(&id, &call_key) => break,
                        notification = subscription.notifications.recv() => {
                            if notification.is_none() { break; }
                            while subscription.notifications.try_recv().is_ok() {}
                        }
                    }
                }
            }
            app.inflight
                .lock()
                .expect("workflow dispatch state is not poisoned")
                .remove(&key);
            app.resource_status(&id, &call_key, "reconnecting");
        });
    }

    pub(super) fn resource_status(&self, id: &str, key: &str, status: &str) {
        let _ = self.jobs.update(id, |job| {
            if job.state != JobState::Waiting {
                return;
            }
            if let Some(waits) = job
                .metadata
                .as_mut()
                .and_then(|m| m["armed_waits"].as_array_mut())
                && let Some(wait) = waits.iter_mut().find(|wait| wait["position"] == key)
            {
                wait["status"] = json!(status);
            }
        });
    }

    pub(super) async fn wait_resource_stopped(&self, id: &str, position: &str) {
        loop {
            if !self.jobs.get(id).ok().flatten().is_some_and(|job| {
                job.state == JobState::Waiting
                    && job.result.is_some_and(|result| {
                        result["journal"].get(position).is_none()
                            && result["pending"].as_array().is_some_and(|calls| {
                                calls.iter().any(|call| call["key"] == position)
                            })
                    })
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Claim a suspended run for exactly one advancing task; later ticks leave it alone.
    pub(super) fn spawn_advance(&self, id: String, source: String, journal: Journal) {
        self.spawn_advance_with_cursor(id, source, journal, None);
    }
    /// Whether this answer settled the ask; a stale poll changes nothing.
    pub(super) fn spawn_advance_from_poll(
        &self,
        id: String,
        source: String,
        journal: Journal,
        key: String,
        dispatch: Value,
        cursor: Option<String>,
    ) -> bool {
        let Some(answer) = journal.get(&key).cloned() else {
            return false;
        };
        let mut claimed_journal = None;
        let persisted = self.jobs.claim_workflow(&id, |job| {
            let Some(result) = job.result.as_ref() else {
                return false;
            };
            if job.state != JobState::Waiting
                || !result["pending"]
                    .as_array()
                    .is_some_and(|pending| pending.iter().any(|entry| entry["key"] == key))
                || result["dispatch"][&key]["native_session_id"] != dispatch["native_session_id"]
                || result["dispatch"][&key]["session_ref"] != dispatch["session_ref"]
            {
                return false;
            }
            let Ok(mut current) = serde_json::from_value::<Journal>(result["journal"].clone())
            else {
                return false;
            };
            if current.contains_key(&key) {
                return false;
            }
            let Some(call) = result["pending"]
                .as_array()
                .and_then(|pending| pending.iter().find(|entry| entry["key"] == key))
                .and_then(|entry| serde_json::from_value::<PendingCall>(entry.clone()).ok())
            else {
                return false;
            };
            stamp_journal(&mut current, &call, answer);
            if job
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata["stable_exec_order"] == true)
            {
                sequence_journal(&mut current);
            }
            // The chosen completion order must survive before guest continuations
            // can allocate their next step identities.
            if let Some(result) = job.result.as_mut() {
                result["journal"] = json!(current);
                if let Some(cursor) = &cursor {
                    result["dispatch"][&key]["last_message_id"] = json!(cursor);
                }
                if let Some(metadata) = &mut job.metadata {
                    if let Some(object) = metadata.as_object_mut() {
                        object.remove("journal"); // Older waiting runs may still carry both copies.
                    }
                    metadata["dispatch"] = result["dispatch"].clone();
                }
            }
            claimed_journal = Some(current);
            job.status_message = Some("workflow running".into());
            true
        });
        let Some(journal) = claimed_journal.filter(|_| matches!(persisted, Ok(true))) else {
            crate::application::log_queue::line(format!("[workflow {id}] discarded stale poll for {key}"));
            return false;
        };
        let application = self.clone_for_task();
        tokio::spawn(async move {
            application
                .advance_with_cursor(id, source, journal, cursor.map(|cursor| (key, cursor)))
                .await;
        });
        true
    }

    pub(super) fn spawn_advance_with_cursor(
        &self,
        id: String,
        source: String,
        mut journal: Journal,
        completion_cursor: Option<(String, String)>,
    ) {
        let result = self.jobs.claim_workflow(&id, |job| {
            if matches!(
                job.state,
                JobState::Queued | JobState::Waiting | JobState::Interrupted
            ) {
                let Ok(prepared) = workflows_core::journal::prepare_claimed_journal(
                    job.result.as_ref(), std::mem::take(&mut journal),
                ) else {
                    // An unreadable saved receipt cannot authorize a new claim.
                    // Returning false leaves the original durable snapshot intact.
                    return false;
                };
                journal = prepared;
                if let Some(result) = job.result.as_mut() {
                    result["resume_intent"] = json!(false);
                }
                if job
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata["stable_exec_order"] == true)
                {
                    sequence_journal(&mut journal);
                }
                // Every claim retains a replayable snapshot, including the
                // first claim of a workflow without native execution enabled.
                let result = job.result.get_or_insert_with(|| {
                    json!({"source": source, "pending": [], "dispatch": {}})
                });
                result["journal"] = json!(journal);
                if let Some(object) = job.metadata.as_mut().and_then(Value::as_object_mut) {
                    object.remove("journal");
                }
                job.status_message = Some("workflow running".into());
                return true;
            }
            false
        });
        if !matches!(result, Ok(true)) {
            return;
        }
        self.advance_claimed(id, source, journal, completion_cursor);
    }

    pub(super) fn advance_claimed(
        &self,
        id: String,
        source: String,
        journal: Journal,
        completion_cursor: Option<(String, String)>,
    ) {
        let application = self.clone_for_task();
        tokio::spawn(async move {
            application
                .advance_with_cursor(id, source, journal, completion_cursor)
                .await;
        });
    }

    pub(super) fn is_cancelling(&self, id: &str) -> bool {
        self.jobs
            .get(id)
            .ok()
            .flatten()
            .is_some_and(|job| matches!(job.state, JobState::Cancelling | JobState::Cancelled))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_saved_journal_cannot_claim_or_replace_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("synthetic.db")).unwrap();
        let job = application.jobs.start("workflow", "unreadable-journal", None).unwrap();
        application.jobs.update(&job.id, |job| {
            job.result = Some(json!({
                "source": "", "resume_intent": true, "pending": [],
                "journal": {"valid":{"ok":true,"value":null},"unreadable":false}
            }));
            job.metadata = Some(json!({"journal":{"valid":{"ok":true,"value":null}}}));
        }).unwrap().unwrap();
        let before = application.jobs.get(&job.id).unwrap().unwrap();
        // No Tokio runtime or guest source: starting an advance at all fails this test.
        application.spawn_advance(job.id.clone(), String::new(), Journal::new());
        assert_eq!(application.jobs.get(&job.id).unwrap().unwrap(), before);
    }
}
