use super::*;

#[derive(Clone)]
pub(super) struct NativeReader {
    pub(super) reader: OpenCodeSessionReader,
    pub(super) recovery: OpenCodeSessionControl,
    pub(super) index_owner: Option<(ConnectionIdentity, Arc<OwnerPolicy>)>,
}

impl NativeReader {
    pub(super) fn observation_revision(
        &self,
        native_session_id: &str,
    ) -> Option<(SessionRef, herder::search::messages::ObservationRevision)> {
        let (identity, policy) = self.index_owner.as_ref()?;
        let (session, _, _) = super::super::owner_reads::authorize_reference(
            identity,
            policy,
            &policy.instance,
            native_session_id,
        )
        .ok()?;
        let revision =
            super::super::owner_reads::observation_revision(identity, policy, &session).ok()?;
        Some((session, revision))
    }

    pub(super) fn observe_messages(
        &self,
        stamp: Option<&(SessionRef, herder::search::messages::ObservationRevision)>,
        messages: &[OpenCodeMessage],
    ) {
        let (Some((identity, policy)), Some((session, revision))) = (&self.index_owner, stamp)
        else {
            return;
        };
        let rows: Vec<_> = messages
            .iter()
            .filter_map(|message| serde_json::to_value(message).ok())
            .collect();
        let rows = herder::search::observation::message_observations(&rows);
        super::super::owner_reads::observe_messages_at(
            identity, policy, session, &rows, false, revision,
        );
    }

    pub(super) fn capability(name: &str, supported: Support) -> Capability {
        Capability {
            name: name.into(),
            version: CapabilityVersion {
                adapter_version: "rust-opencode".into(),
                capability_version: "1".into(),
            },
            supported,
            available: Availability::Available,
            authorized: Authorization::Authorized,
        }
    }

    pub(super) async fn messages(
        &self,
        target: &SessionAddress,
    ) -> Result<OpenCodeSessionMessages, ReadError> {
        self.reader
            .get_session_messages(target, "herder-owner-messages")
            .await
            .map_err(|error| ReadError(error.0))
    }
}

impl NativeSessionReader for NativeReader {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        let session = self
            .reader
            .get_session(target, "herder-owner-snapshot")
            .await
            .map_err(|error| ReadError(error.0))?;
        let activity = match session.time.is_busy() {
            Some(true) => SessionActivity::Busy {
                turn_id: "opencode-active".into(),
            },
            Some(false) => SessionActivity::Idle,
            None => SessionActivity::Unknown,
        };
        Ok(SessionSnapshot {
            address: target.clone(),
            human_stop: false,
            activity,
            capabilities: vec![
                Self::capability("deliver.current", Support::Supported),
                Self::capability("deliver.queue", Support::Supported),
                Self::capability("deliver.start", Support::Unsupported),
            ],
        })
    }

    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        let found = if receipt.native_id.starts_with("msg_herderauto") {
            self.recovery.reconcile_recovery_receipt(receipt).await?
        } else {
            let messages = self.messages(&receipt.target).await?;
            messages
                .messages
                .iter()
                .any(|message| message.id == receipt.native_id)
                || inbox::contains(&self.recovery, receipt).await?
        };
        Ok(if found {
            Observation::Confirmed {
                receipt: receipt.clone(),
            }
        } else {
            Observation::Unknown {
                receipt: receipt.clone(),
            }
        })
    }

    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        if !key.0.starts_with("opencode-recovery:")
            && !key.0.starts_with(WAIT_WAKE_PREFIX)
            && !key.0.starts_with(herder::domain::auto_continue::KEY)
            && !DeliveryKeyRegistry::applies(&key.0)
        {
            return Ok(None);
        }
        self.recovery.recover_recovery_admission(target, key).await
    }
}

impl herder::application::scoped_stop::wait_automation::NativeTurnReader for NativeReader {
    fn check_automatic_continuation(
        &self,
    ) -> Option<herder::application::scoped_stop::wait_automation::ContinuationCheck<'_>> {
        Some(Box::pin(async {
            self.recovery
                .connection()
                .read_api()
                .await
                .map(|api| api.has_synthetic_queue)
                .map_err(|_| "automatic_continuation_unavailable")
        }))
    }

    fn current_turn(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<herder::application::scoped_stop::NativeTurn>, ReadError> {
        let stamp = self.observation_revision(&target.native_session_id);
        let reader = self.reader.clone();
        let target = target.clone();
        let (session, messages) = thread_block_on(async move {
            let session = reader.get_session(&target, "herder-owner-turn").await?;
            let messages = reader.workflow_turn_messages(&target).await?;
            Ok::<_, ReadError>((session, messages))
        })?;
        self.observe_messages(stamp.as_ref(), &messages.messages);
        Ok(opencode_native_turn(
            &messages.messages,
            session.time.busy.is_some(),
            None,
        ))
    }

    fn recent_turns(
        &self,
        target: &SessionAddress,
        since_ms: u64,
    ) -> Result<Vec<herder::application::scoped_stop::NativeTurn>, ReadError> {
        let stamp = self.observation_revision(&target.native_session_id);
        let reader = self.reader.clone();
        let target = target.clone();
        let (session, messages) = thread_block_on(async move {
            let session = reader.get_session(&target, "herder-owner-recent-turns").await?;
            let messages = reader
                .workflow_recent_turn_messages(&target, since_ms)
                .await?;
            Ok::<_, ReadError>((session, messages))
        })?;
        self.observe_messages(stamp.as_ref(), &messages.messages);
        Ok(super::recent_turns::opencode_recent_turns(
            &messages.messages,
            session.time.busy.is_some(),
            since_ms,
        ))
    }

    fn next_turn(
        &self,
        target: &SessionAddress,
        baseline: &str,
    ) -> Result<Option<herder::application::scoped_stop::NativeTurn>, ReadError> {
        let reader = self.reader.clone();
        let target = target.clone();
        let baseline_id = baseline.to_owned();
        let (session, messages) = thread_block_on(async move {
            let session = reader.get_session(&target, "herder-owner-next-turn").await?;
            let messages = reader.workflow_messages_through(&target, Some(&baseline_id)).await?;
            Ok::<_, ReadError>((session, messages))
        })?;
        Ok(next_opencode_user(&messages.messages, baseline).and_then(|id| {
            opencode_native_turn(&messages.messages, session.time.busy.is_some(), Some(id))
        }))
    }

    fn observed_turn(
        &self,
        target: &SessionAddress,
        turn_id: &str,
    ) -> Result<Option<herder::application::scoped_stop::NativeTurn>, ReadError> {
        let stamp = self.observation_revision(&target.native_session_id);
        let reader = self.reader.clone();
        let target = target.clone();
        let enrolled_turn = turn_id.to_owned();
        let (session, messages) = thread_block_on(async move {
            let session = reader
                .get_session(&target, "herder-owner-observed-turn")
                .await?;
            let messages = reader
                .workflow_messages_through(&target, Some(&enrolled_turn))
                .await?;
            Ok::<_, ReadError>((session, messages))
        })?;
        self.observe_messages(stamp.as_ref(), &messages.messages);
        Ok(opencode_native_turn(
            &messages.messages,
            session.time.busy.is_some(),
            Some(turn_id),
        ))
    }
}

pub(super) fn next_opencode_user<'a>(messages: &'a [OpenCodeMessage], baseline: &str) -> Option<&'a str> {
    let old = messages.iter().find(|m| m.role == "user" && m.id == baseline)?;
    messages.iter().filter(|m| m.role == "user" &&
        m.created.total_cmp(&old.created).then_with(|| m.id.cmp(&old.id)).is_gt())
        .min_by(|a, b| a.created.total_cmp(&b.created).then_with(|| a.id.cmp(&b.id)))
        .map(|m| m.id.as_str())
}

pub(super) fn opencode_native_turn(
    messages: &[herder::adapters::opencode::read::OpenCodeMessage],
    busy: bool,
    enrolled_turn: Option<&str>,
) -> Option<herder::application::scoped_stop::NativeTurn> {
    use herder::application::scoped_stop::{NativeTurn, NativeTurnStatus};

    let user = messages
        .iter()
        .filter(|message| {
            message.role == "user" && enrolled_turn.is_none_or(|turn_id| message.id == turn_id)
        })
        .max_by(|a, b| {
            a.created
                .total_cmp(&b.created)
                .then_with(|| a.id.cmp(&b.id))
        })?;
    let next_user = messages
        .iter()
        .filter(|message| message.role == "user" && message.created > user.created)
        .map(|message| message.created)
        .min_by(f64::total_cmp);
    let belongs_to_turn = |message: &&herder::adapters::opencode::read::OpenCodeMessage| {
        message.created >= user.created
            && match message.parent_id.as_deref() {
                Some(parent) => parent == user.id,
                None => next_user.is_none_or(|created| message.created < created),
            }
    };
    let turn = messages.iter().filter(belongs_to_turn);
    let assistant = turn
        .clone()
        .filter(|message| message.role == "assistant")
        .max_by(|a, b| {
            a.created
                .total_cmp(&b.created)
                .then_with(|| a.id.cmp(&b.id))
        });
    let terminal = assistant.filter(|message| {
        (message.phase == Some("stop") || (message.completed.is_some() && message.error.is_some()))
            && !turn.clone().any(|message| message.running_tool)
    });
    let stopped = terminal
        .and_then(|message| message.error.as_ref())
        .is_some_and(super::recent_turns::aborted);
    let status = match terminal {
        Some(_) if stopped => NativeTurnStatus::Interrupted,
        Some(message) if message.error.is_some() => NativeTurnStatus::Failed,
        Some(_) => NativeTurnStatus::Completed,
        None if busy => NativeTurnStatus::Running,
        None => return None,
    };
    let failure = terminal
        .and_then(|message| message.error.as_ref())
        .filter(|_| !stopped)
        .map(opencode_failure);
    Some(NativeTurn {
        turn_id: user.id.clone(),
        completed_at_ms: terminal.and_then(|reply| reply.completed)
            .filter(|at| at.is_finite() && *at > 0.0)
            .map(|at| at as u64),
        status,
        last_assistant: terminal
            .map(|message| message.text.trim().to_owned())
            .filter(|text| !text.is_empty()),
        failure,
    })
}

pub(super) fn opencode_failure(error: &serde_json::Value) -> String {
    let details = herder::application::provider_failure::describe(error);
    let code = details["class"].as_str().unwrap_or("failed");
    let message = details["message"]
        .as_str()
        .filter(|message| !message.is_empty())
        .unwrap_or("failed");
    format!("FAILED ({code}): {message}")
}

impl WorkflowCompletionReader for NativeReader {
    fn harness(&self) -> &'static str {
        "opencode"
    }

    fn answer_form(&self, native_session_id: &str, form_id: &str, field: &str, text: &str) -> herder::workflows::FormReply {
        let target = SessionAddress {
            instance: self.reader.instance().clone(),
            native_session_id: native_session_id.into(),
        };
        thread_block_on(self.reader.answer_question(&target, form_id, field, text))
    }

    fn completion(
        &self,
        native_session_id: &str,
        last_message_id: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        let observation = self.observe(native_session_id, None, last_message_id);
        match observation.read_error {
            Some(error) => Err(error.summary().into()),
            None => observation.outcome,
        }
    }

    fn observe(
        &self,
        native_session_id: &str,
        turn_id: Option<&str>,
        last_message_id: Option<&str>,
    ) -> AskObservation {
        let target = SessionAddress {
            instance: self.reader.instance().clone(),
            native_session_id: native_session_id.into(),
        };
        let stamp = self.observation_revision(native_session_id);
        let prompt = turn_id.map(herder::workflows::opencode_prompt_id);
        let turn_id = prompt.as_deref();
        let (messages, has_job, question) = thread_block_on(async {
            let has_job = self.reader.has_job(native_session_id).await;
            let messages = self.reader.workflow_messages_through(&target, turn_id).await;
            // Do not inspect forms of unrelated, completed or unbound turns.
            let question = if let (Ok(page), Some(turn)) = (&messages, turn_id) {
                let active: Vec<_> = page.messages.iter().filter(|row| row.role == "assistant"
                    && row.running_tool && row.parent_id.as_deref() == Some(turn)).collect();
                match active.as_slice() {
                    [row] => self.reader.pending_workflow_question(&target, &row.id).await,
                    _ => None,
                }
            } else { None };
            (messages, has_job, question)
        });
        if let Ok(page) = &messages {
            self.observe_messages(stamp.as_ref(), &page.messages);
        }
        let mut observed = opencode_observation(messages, turn_id, last_message_id, has_job);
        if !observed.terminal_turn && observed.read_error.is_none() {
            observed.native_question = question;
        }
        observed
    }
}
