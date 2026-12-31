use super::*;

impl NativeServer {
    /// Caller must come from a trusted authentication boundary, never MCP metadata.
    pub fn with_application(caller: Caller, application: Arc<dyn ApplicationPort>) -> Self {
        Self::with_connection_identity(ConnectionIdentity::new(caller, None), application)
    }

    /// The identity is verified externally and belongs only to this connection.
    pub fn with_connection_identity(
        identity: ConnectionIdentity,
        application: Arc<dyn ApplicationPort>,
    ) -> Self {
        Self {
            identity,
            application: Some(application),
            isolation: None,
            node_slots: None,
            node_read_slots: None,
            node_list_slots: None,
            create_queue_app: None,
            owner_label: None,
            saturated_stop_hold: false,
        }
    }

    /// Each trusted owner gets its own admission limit. Synchronous adapter I/O
    /// must never run on the MCP executor, including a current-thread runtime.
    pub fn with_owner_isolation(mut self) -> Self {
        self.set_owner_request_limit(DEFAULT_OWNER_REQUEST_LIMIT);
        self
    }
    pub fn set_owner_request_limit(&mut self, limit: usize) {
        assert!((1..=MAX_OWNER_REQUEST_LIMIT).contains(&limit));
        self.isolation = Some(Arc::new(OwnerIsolation {
            slots: Arc::new(Semaphore::new(limit)),
            active: Mutex::default(),
            retry_after: Default::default(),
            mutation_timeout: Duration::from_secs(135),
            read_timeout: Duration::from_secs(20),
            waiters: Arc::new(Semaphore::new(DEFAULT_OWNER_REQUEST_LIMIT)),
            create_preflights: Arc::new(Semaphore::new(DEFAULT_OWNER_REQUEST_LIMIT)),
            registry_reads: Arc::new(Semaphore::new(2)),
            coordination_reads: Arc::new(Semaphore::new(2)),
            workflow_saves: Arc::new(Semaphore::new(1)),
            workflow_controls: Arc::new(Semaphore::new(4)),
            stop_holds: Arc::new(Semaphore::new(1)),
            queued_creates: Mutex::default(),
        }));
    }

    pub fn set_node_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.node_slots = Some(slots);
    }
    /// How many of the node's slots reads may hold together; writes may take all.
    pub fn set_node_read_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.node_read_slots = Some(slots);
    }
    pub fn set_node_list_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.node_list_slots = Some(slots);
    }
    pub(crate) fn set_owner_label(&mut self, label: String) {
        self.owner_label = Some(Arc::from(label));
    }
    pub(crate) fn set_create_queue_application(&mut self, application: Arc<dyn ApplicationPort>) {
        self.create_queue_app = Some(application);
    }
    pub(crate) fn enable_saturated_stop_hold(&mut self) {
        self.saturated_stop_hold = true;
    }

    /// Narrow internal entry for a trusted application-internal caller.
    /// Same isolation, admission and fence as ordinary tool calls; never
    /// exposed through the public MCP surface.
    pub(crate) async fn call_application_entry(
        &self,
        request: catalog::Dispatched,
    ) -> Option<CallToolResult> {
        let application = self.application.as_ref()?;
        self.call_application(application, request).await
    }

    /// Effectful edge of `wait_await`: repeat the pure probe until the
    /// pure verdict ends it, the hold runs out, or the client cancels.
    pub(super) async fn await_target(
        &self,
        application: &Arc<dyn ApplicationPort>,
        target: &catalog::AwaitKind,
        timeout_ms: Option<u64>,
        cancelled: impl Future<Output = ()>,
    ) -> CallToolResult {
        tokio::pin!(cancelled);
        use crate::mcp::await_turn::{self, Progress, Verdict};
        let clock = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        };
        let limit = Duration::from_millis(await_turn::timeout_ms(timeout_ms));
        let begun = std::time::Instant::now();
        let deadline = tokio::time::Instant::now() + limit;
        let mut last = Value::Null;
        let mut progress = Progress {
            started_ms: clock(),
            saw_running: false,
        };
        loop {
            let probe = catalog::Dispatched {
                request: await_turn::probe(target),
                access: catalog::Access::Read,
            };
            let read = tokio::select! {
                _ = &mut cancelled => {
                    return CallToolResult::structured_error(json!({"code":"cancelled","effect":"none"}));
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return CallToolResult::structured(await_turn::timed_out(
                        target, begun.elapsed().as_millis() as u64, &last,
                    ));
                }
                read = self.call_application(application, probe) => read,
            };
            let (content, is_error) = match read {
                Some(result) => (
                    result.structured_content.unwrap_or(Value::Null),
                    result.is_error == Some(true),
                ),
                None => (json!({"code":"unsupported"}), true),
            };
            match await_turn::verdict(target, progress, &content, is_error, clock()) {
                Verdict::Done(outcome) if is_error => {
                    return CallToolResult::structured_error(outcome);
                }
                Verdict::Done(outcome) => return CallToolResult::structured(outcome),
                Verdict::Pending(next) => progress = next,
            }
            last = content;
            let left = limit.saturating_sub(begun.elapsed());
            if left.is_zero() {
                return CallToolResult::structured(await_turn::timed_out(
                    target,
                    begun.elapsed().as_millis() as u64,
                    &last,
                ));
            }
            tokio::select! {
                _ = &mut cancelled => {
                    return CallToolResult::structured_error(json!({"code":"cancelled","effect":"none"}));
                }
                _ = tokio::time::sleep(left.min(Duration::from_millis(await_turn::POLL_INTERVAL_MS))) => {}
            }
        }
    }

    pub(super) async fn call_application(
        &self,
        application: &Arc<dyn ApplicationPort>,
        request: catalog::Dispatched,
    ) -> Option<CallToolResult> {
        self.call_application_with_method(application, request, None)
            .await
    }
}
