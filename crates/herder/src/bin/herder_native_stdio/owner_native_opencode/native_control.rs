use super::*;
use herder::application::session_search_budget::SearchBudget;

#[derive(Clone)]
pub(super) struct NativeControl {
    pub(super) automation: bool,
    pub(super) create: OpenCodeCreateControl,
    pub(super) control: OpenCodeSessionControl,
}

impl NativeControl {
    pub(super) fn block<T>(&self, future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("native OpenCode runtime")
            .block_on(future)
    }
}

pub(super) fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("native OpenCode runtime")
        .block_on(future)
}

pub(super) fn thread_block_on<T: Send>(future: impl Future<Output = T> + Send) -> T {
    std::thread::scope(|scope| {
        scope
            .spawn(|| block_on(future))
            .join()
            .expect("native OpenCode I/O thread")
    })
}

pub(super) fn search_read<T: Send>(
    budget: Option<&SearchBudget>,
    read: impl Future<Output = Result<T, ReadError>> + Send,
) -> Result<T, ReadError> {
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| ReadError(error.to_string()))?;
                runtime.block_on(async {
                    match budget {
                        Some(budget) => budget
                            .run_while_live(read)
                            .await
                            .ok_or_else(|| ReadError("search read stopped".into()))?,
                        None => read.await,
                    }
                })
            })
            .join()
            .map_err(|_| ReadError("search read unavailable".into()))?
    })
}

impl BoundedNativeHandoff for NativeControl {
    fn session_place(&self, address: &SessionAddress) -> herder::application::scoped_stop::SessionPlace {
        let reader = OpenCodeSessionReader::new(self.control.connection().clone());
        thread_block_on(reader.get_session(address, "herder-session-place"))
            .map(|session| herder::application::scoped_stop::SessionPlace { folder: Some(session.directory), model: session.model })
            .unwrap_or_default()
    }
    fn submit_bounded(
        &self,
        plan: herder::domain::adapter::DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, herder::domain::adapter::SubmitError> {
        // Scoped delivery invokes this synchronous handoff inside its snapshot runtime.
        // The gate has already checked the durable wait or canonical key binding.
        let automatic = key.0.starts_with(WAIT_WAKE_PREFIX)
            || (self.automation && key.0.starts_with(herder::domain::auto_continue::KEY))
            || DeliveryKeyRegistry::applies(&key.0);
        thread_block_on(async {
            herder::adapters::opencode::archive::restore_before_message(
                self.control.connection(), &plan.target,
            ).await;
            if automatic {
                self.control.submit_automatic_continuation(plan, message, key).await
            } else {
                self.control.submit(plan, message, key).await
            }
        })
    }
}

impl RecoveryControl for NativeControl {
    fn harness(&self) -> &'static str {
        "opencode"
    }

    fn instance(&self) -> &InstanceRef {
        self.control.connection().instance()
    }

    fn mode(&self) -> SendMode {
        SendMode::Queue
    }

    fn read_boundary(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<RecoveryBoundary>, ReadError> {
        self.block(self.control.read_recovery_boundary(target))
    }

    fn quota(&self, _provider: &str, _cwd: &str, _reserve: u8) -> Option<bool> {
        None
    }

    fn credential(&self, provider: &str, model: &str, cwd: &str) -> Option<RecoveryCredential> {
        self.block(self.control.recovery_credential(provider, model, cwd))
    }

    fn supports_alternate(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
        route: &RecoveryRoute,
    ) -> bool {
        target.instance == *self.control.connection().instance()
            && !route.provider.is_empty()
            && route
                .model
                .as_deref()
                .is_some_and(|model| !model.is_empty())
            && (route.provider != boundary.provider || route.model != boundary.model)
    }

    fn submit(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
        route: &RecoveryRoute,
        permit: RecoveryPermit<'_>,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.block(
            self.control
                .submit_recovery(target, boundary, route, permit, message, key),
        )
    }
}

impl BoundedSessionProbe for NativeControl {
    fn instance(&self) -> &InstanceRef {
        self.control.connection().instance()
    }

    fn harness(&self) -> &str {
        "opencode"
    }

    fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()> {
        let control = self.control.clone();
        let target = SessionAddress {
            instance: control.connection().instance().clone(),
            native_session_id: native_session_id.to_owned(),
        };
        thread_block_on(async move {
            let reader = NativeReader {
                reader: OpenCodeSessionReader::new(control.connection().clone()),
                recovery: control,
                index_owner: None,
            };
            reader.snapshot(&target).await
        })
        .map_err(|_| ())
    }
}

impl BoundedFreshRootCreate for NativeControl {
    fn default_create_folder(&self) -> Option<String> {
        self.create.profile_directory()?.to_str().map(str::to_owned)
    }

    fn account_create_models(&self) -> Vec<String> {
        thread_block_on(herder::application::models::opencode::read(self.create.connection()))
            .unwrap_or_default().into_iter().map(|model| model.id).collect()
    }

    fn create_root_with_options(
        &self,
        key: &str,
        _spec: &str,
        options: &herder::application::scoped_stop::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        let mut body = json!({});
        if let Some(name) = &options.name {
            body["title"] = json!(name);
            if let Some(permissions) = text_review_permissions(name) {
                body["permissions"] = permissions;
            }
        }
        if let Some(cwd) = &options.cwd {
            body["location"] = json!({"directory":cwd});
        }
        if let Some(model) = &options.model {
            let Some((provider, id)) = model.split_once('/') else {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "expected provider/model".into(),
                });
            };
            body["model"] = json!({"providerID":provider,"id":id});
        }
        self.create_root_bounded(key, &body.to_string())
    }
    fn instance(&self) -> &InstanceRef {
        self.create.instance()
    }

    fn create_root_bounded(
        &self,
        request_key: &str,
        specification: &str,
    ) -> Result<SessionAddress, herder::domain::adapter::SubmitError> {
        match thread_block_on(self.create.create_once(request_key, specification)) {
            NativeCreateOutcome::Confirmed {
                instance,
                native_session_id,
                ..
            } => Ok(SessionAddress {
                instance,
                native_session_id,
            }),
            NativeCreateOutcome::DefinitelyNotSent { reason } => {
                Err(herder::domain::adapter::SubmitError::DefinitelyNotSent { reason })
            }
            NativeCreateOutcome::Unknown => {
                Err(herder::domain::adapter::SubmitError::OutcomeUnknown {
                    receipt: None,
                    reason: "OpenCode create outcome is unknown".into(),
                })
            }
        }
    }
}

impl BoundedNativeInterrupt for NativeControl {
    fn supports_session_stop(&self) -> bool {
        self.control.supports_session_stop()
    }

    fn stop_native_session(&self, target: &SessionAddress) -> herder::application::scoped_stop::NativeSessionStop {
        self.control.stop_native_session(target)
    }

    // The library impl runs on its own thread: this is called while the MCP
    // dispatch already drives a runtime, where a nested block_on panics.
    fn interrupt_exact(&self, target: &SessionAddress, native_turn_id: &str) -> InterruptAttempt {
        self.control.interrupt_exact(target, native_turn_id)
    }
}


// The workflow owner creates this named child with a title issued by the workflow
// engine. A hand-made namesake is also tool-free, never more privileged.
fn text_review_permissions(title: &str) -> Option<serde_json::Value> {
    title.starts_with("memory-tidy-daily · ").then(|| json!([
        {"action":"*","resource":"*","effect":"deny"},
        {"action":"provider.use","resource":"*","effect":"allow"}
    ]))
}

#[cfg(test)]
#[test]
fn memory_text_review_can_only_use_its_provider() {
    assert_eq!(text_review_permissions("memory-tidy-daily · Review").unwrap(),
        json!([{"action":"*","resource":"*","effect":"deny"},
               {"action":"provider.use","resource":"*","effect":"allow"}]));
    assert!(text_review_permissions("Ordinary session").is_none());
}
