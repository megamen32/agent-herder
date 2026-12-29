use super::*;
use herder::application::scoped_stop::registration::discovery::NativeActiveInventory;
use std::collections::BTreeSet;

pub(crate) struct Control {
    pub(crate) create: Arc<CodexCreateControl>,
    pub(crate) reader: Arc<Mutex<CodexReader>>,
    pub(crate) database: std::path::PathBuf,
    pub(crate) metadata_inventory_home: Option<std::path::PathBuf>,
}
impl BoundedFreshRootCreate for Control {
    fn instance(&self) -> &InstanceRef {
        self.create.native_control().instance()
    }
    fn model_in_catalog(&self, model: &str) -> Result<bool, String> {
        self.create.native_control().model_in_catalog(model)
    }
    fn create_root_with_options(
        &self,
        k: &str,
        s: &str,
        options: &herder::application::scoped_stop::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        self.create.create_root_with_options(k, s, options)
    }
    fn create_root_bounded(&self, k: &str, s: &str) -> Result<SessionAddress, SubmitError> {
        self.create.create_root_bounded(k, s)
    }
}
impl BoundedNativeHandoff for Control {
    fn supports_attachments(&self) -> bool {
        self.create.native_control().supports_attachments()
    }

    fn attachment_refusal_reason(&self) -> Option<&'static str> {
        self.create.native_control().attachment_refusal_reason()
    }

    fn preferred_delivery_mode(&self) -> Option<herder::domain::adapter::SendMode> {
        Some(herder::domain::adapter::SendMode::Start)
    }
    fn current_turn_settings(
        &self,
        address: &SessionAddress,
    ) -> Result<herder::domain::turn_settings::TurnSettings, SubmitError> {
        self.create.native_control().current_settings(address)
    }
    fn session_place(&self, address: &SessionAddress) -> herder::application::scoped_stop::SessionPlace {
        self.create.native_control().session_place(address)
    }
    fn codex_turn_settings(&self) -> bool {
        true
    }
    fn submit_bounded_payload(
        &self,
        plan: DispatchPlan,
        payload: herder::domain::adapter::SendPayload<'_>,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if plan.mode == herder::domain::adapter::SendMode::Queue {
            let input = herder::adapters::codex::control::turn_input(payload)?;
            let control = self.create.share_native_control();
            let target = plan.target.clone();
            let request_key = key.clone();
            let settings = payload.decided().cloned();
            let queued_plan = plan.clone();
            let native_id = format!("queued:{}", random_id().map_err(|_| SubmitError::DefinitelyNotSent {
                reason: "could not allocate queued delivery receipt".into(),
            })?);
            let ticket = native_id.clone();
            let database = self.database.clone();
            std::thread::Builder::new()
                .name("codex-queued-delivery".into())
                .spawn(move || {
                    let result = if control.wait_for_idle(&target).is_ok() {
                        let mut plan = queued_plan;
                        plan.mode = herder::domain::adapter::SendMode::Start;
                        plan.expected_turn = None;
                        control.submit_with_settings(
                            plan,
                            input,
                            &request_key,
                            settings.as_ref(),
                        )
                    } else {
                        Err(SubmitError::DefinitelyNotSent { reason: "Codex queued delivery did not become idle".into() })
                    };
                    queued::finish(&database, &target, &request_key.0, &ticket, result);
                })
                .map_err(|error| SubmitError::DefinitelyNotSent {
                    reason: format!("failed to start queued Codex delivery: {error}"),
                })?;
            return Ok(Admission::from(NativeReceipt {
                target: plan.target,
                native_id,
            }));
        }
        self.create
            .native_control()
            .submit_bounded_payload(plan, payload, key)
    }

    fn submit_bounded(
        &self,
        p: DispatchPlan,
        m: &str,
        k: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.create.native_control().submit_bounded(p, m, k)
    }
}
impl BoundedNativeInterrupt for Control {
    fn interrupt_exact(&self, target: &SessionAddress, native_turn_id: &str) -> InterruptAttempt {
        use herder::adapters::codex::control::InterruptOutcome;
        match self
            .create
            .native_control()
            .interrupt_exact(target, native_turn_id)
        {
            InterruptOutcome::Interrupted => InterruptAttempt::Interrupted,
            InterruptOutcome::DefinitelyNotSent { .. } => InterruptAttempt::DefinitelyNotSent,
            InterruptOutcome::OutcomeUnknown { .. } => InterruptAttempt::OutcomeUnknown,
        }
    }
}

impl BoundedSessionProbe for Control {
    fn instance(&self) -> &InstanceRef {
        self.create.native_control().instance()
    }

    fn harness(&self) -> &str {
        profiles::THREAD_OWNER
    }

    fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()> {
        let target = SessionAddress {
            instance: BoundedSessionProbe::instance(self).clone(),
            native_session_id: native_session_id.to_owned(),
        };
        let thread = self
            .create
            .native_control()
            .read_snapshot_thread(&target)
            .map_err(|_| ())?;
        Ok(super::super::native_reader::snapshot_from_metadata(
            &target, &thread,
        ))
    }
}
impl NativeActiveInventory for Control {
    fn active_ids(&self) -> Result<BTreeSet<String>, ReadError> {
        let Some(home) = &self.metadata_inventory_home else {
            return Err(ReadError("Codex metadata inventory is disabled".into()));
        };
        herder::adapters::codex::inventory::registerable_metadata_ids(home).map_err(ReadError)
    }
}
impl RecoveryListing for Control {
    fn confirms_absence(&self, native_id: &str) -> bool {
        self.create
            .native_control()
            .confirms_missing_recovery_thread(native_id)
    }

    fn list_recent(&self, cursor: Option<&str>, limit: u32) -> Result<RecoveryPage, ReadError> {
        let page = self
            .reader
            .lock()
            .map_err(|_| ReadError("Codex reader unavailable".into()))?
            .list_recent_threads(cursor, limit)
            .map_err(|e| ReadError(e.to_string()))?;
        Ok(RecoveryPage {
            sessions: page
                .data
                .into_iter()
                .filter_map(|t| Some((t.id, t.updated_at?.checked_mul(1000)?)))
                .collect(),
            next_cursor: page.next_cursor,
        })
    }
}
