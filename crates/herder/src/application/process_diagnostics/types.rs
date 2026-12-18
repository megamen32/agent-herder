use super::*;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticError {
    PermissionDenied,
    NotFound,
    TimedOut,
    InvalidData,
    InvalidInput,
    WouldBlock,
    StorageFailure,
    SnapshotChanged,
}
impl DiagnosticError {
    pub(super) fn from_io(error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::PermissionDenied => Self::PermissionDenied,
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::TimedOut => Self::TimedOut,
            io::ErrorKind::InvalidData => Self::InvalidData,
            io::ErrorKind::InvalidInput => Self::InvalidInput,
            io::ErrorKind::WouldBlock => Self::WouldBlock,
            _ => Self::StorageFailure,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimGeneration {
    pub resource_ref: ResourceRef,
    pub claim_id: String,
    pub principal_ref: String,
    pub resource_revision: u64,
}
impl ClaimGeneration {
    pub(super) fn expected(binding: &ProcessLeaseBinding, principal: &str) -> Self {
        Self {
            resource_ref: binding.resource_ref.clone(),
            claim_id: binding.claim_id.clone(),
            principal_ref: principal.into(),
            resource_revision: binding.revision,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenewalStage {
    BindExecution,
    RenewLease,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewalAttempt {
    pub observed_at_unix_ms: u64,
    pub generation: ClaimGeneration,
    pub stage: RenewalStage,
    pub succeeded: bool,
    pub reason: Option<DiagnosticError>,
    /// The result returned by canonical renew, never a requested replacement TTL.
    pub renewed_expires_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewalHistory {
    pub attempt_count: u64,
    pub success_count: u64,
    pub failure_count: u64,
    pub last_attempt: Option<RenewalAttempt>,
    pub last_success: Option<RenewalAttempt>,
    pub last_failure: Option<RenewalAttempt>,
}
impl RenewalHistory {
    pub(super) fn add(&mut self, attempt: RenewalAttempt) -> io::Result<()> {
        self.attempt_count = self
            .attempt_count
            .checked_add(1)
            .ok_or_else(invalid_telemetry)?;
        if attempt.succeeded {
            self.success_count = self
                .success_count
                .checked_add(1)
                .ok_or_else(invalid_telemetry)?;
            self.last_success = Some(attempt.clone());
        } else {
            self.failure_count = self
                .failure_count
                .checked_add(1)
                .ok_or_else(invalid_telemetry)?;
            self.last_failure = Some(attempt.clone());
        }
        self.last_attempt = Some(attempt);
        Ok(())
    }
    pub(super) fn valid(&self) -> bool {
        self.success_count.checked_add(self.failure_count) == Some(self.attempt_count)
            && (self.attempt_count != 0) == self.last_attempt.is_some()
            && (self.success_count != 0) == self.last_success.is_some()
            && (self.failure_count != 0) == self.last_failure.is_some()
            && self
                .last_success
                .as_ref()
                .is_none_or(|a| a.succeeded && a.reason.is_none())
            && self
                .last_failure
                .as_ref()
                .is_none_or(|a| !a.succeeded && a.reason.is_some())
            && self
                .last_attempt
                .as_ref()
                .is_none_or(|a| a.succeeded == a.reason.is_none())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceRenewalHistory {
    pub generation: ClaimGeneration,
    pub history: RenewalHistory,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenewalTelemetry {
    pub version: u8,
    pub execution_ref: String,
    pub principal_ref: String,
    pub observed_since_unix_ms: u64,
    pub history: RenewalHistory,
    pub resources: Vec<ResourceRenewalHistory>,
}
impl RenewalTelemetry {
    pub(super) fn validate(&self, execution_ref: &str, principal_ref: &str) -> io::Result<()> {
        if self.version != 1
            || self.execution_ref != execution_ref
            || self.principal_ref != principal_ref
            || !self.history.valid()
            || self.resources.len() > MAX_BINDINGS
        {
            return Err(invalid_telemetry());
        }
        let mut seen = std::collections::HashSet::new();
        let mut totals = (0_u64, 0_u64, 0_u64);
        for resource in &self.resources {
            let g = &resource.generation;
            if g.principal_ref != principal_ref
                || g.claim_id.is_empty()
                || g.resource_revision == 0
                || !seen.insert(&g.resource_ref)
                || !resource.history.valid()
                || [
                    &resource.history.last_attempt,
                    &resource.history.last_success,
                    &resource.history.last_failure,
                ]
                .iter()
                .any(|attempt| attempt.as_ref().is_some_and(|a| &a.generation != g))
            {
                return Err(invalid_telemetry());
            }
            totals.0 = totals
                .0
                .checked_add(resource.history.attempt_count)
                .ok_or_else(invalid_telemetry)?;
            totals.1 = totals
                .1
                .checked_add(resource.history.success_count)
                .ok_or_else(invalid_telemetry)?;
            totals.2 = totals
                .2
                .checked_add(resource.history.failure_count)
                .ok_or_else(invalid_telemetry)?;
        }
        if totals
            != (
                self.history.attempt_count,
                self.history.success_count,
                self.history.failure_count,
            )
        {
            return Err(invalid_telemetry());
        }
        Ok(())
    }
}


#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationAvailability {
    Available,
    NoEvidence,
    Unavailable,
    Unauthorized,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenewalDiagnostics {
    pub availability: ObservationAvailability,
    pub coverage: String,
    pub history_complete: bool,
    pub recorded: Option<RenewalTelemetry>,
    pub error: Option<DiagnosticError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceDiagnostics {
    pub expected_generation: ClaimGeneration,
    pub observed_at_unix_ms: u64,
    pub availability: ObservationAvailability,
    pub error: Option<DiagnosticError>,
    pub resource: Option<ResourceDescriptor>,
    pub claim: Option<ResourceClaim>,
    pub claim_live: Option<bool>,
    pub execution_binding: Option<ExecutionBinding>,
    pub current_generation: Option<ClaimGeneration>,
    pub claim_generation_matches: Option<bool>,
    pub execution_binding_matches: Option<bool>,
    /// Null means no bounded expiry was observed, never infinite permission.
    pub remaining_ttl_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NextAction {
    EndTurn,
    ReconcileOriginal,
    InspectReceipt,
    WaitNativeIdle,
    FinalizeClaim,
    NoResendUnknown,
    StopHold,
    ExplicitResumeOrDelete,
    ResolveRejection,
    None,
}

/// Unknown facts stay None. Creating diagnostics must never perform native I/O
/// to fill these fields, or use unstructured error/detail strings as evidence.
#[derive(Debug, Clone, Copy)]
pub struct WaitDiagnosticContext<'a> {
    pub phase: &'a str,
    pub intent_state: Result<Option<&'a str>, ()>,
    pub hold_active: Option<bool>,
    pub native_idle_blocked: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessDiagnostics {
    pub version: u8,
    pub non_authoritative: bool,
    pub observed_at_unix_ms: u64,
    pub execution_state: ExecutionState,
    pub observation: ExecutionObservation,
    pub confirmed_live: bool,
    pub finalization_pending: bool,
    pub hold_active: Option<bool>,
    pub native_idle_blocked: Option<bool>,
    pub intent_readable: bool,
    pub intent_state: Option<String>,
    pub next_action: NextAction,
    pub renewal: RenewalDiagnostics,
    pub resources_scope: String,
    pub binding_set_availability: ObservationAvailability,
    pub binding_set_error: Option<DiagnosticError>,
    pub resources: Vec<ResourceDiagnostics>,
    pub resources_complete: bool,
    pub retention: RetentionPolicy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetentionPolicy {
    pub logs: String,
    pub receipts: String,
    pub deduplication: String,
    pub tombstones: String,
}
