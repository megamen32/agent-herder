use super::*;
/// The installed configuration and authenticated principal are supplied by the
/// caller. Persisted delegation/telemetry metadata never grants read access.
/// Reads are bounded and errors are projected; valid automation reads keep
/// working when diagnostic metadata is absent or damaged.
pub fn observe(
    store: &ExecutionStore,
    snapshot: &ExecutionSnapshot,
    config: &ProcessRuntimeConfig,
    principal: &PrincipalId,
    bindings: &[ProcessLeaseBinding],
    wait: WaitDiagnosticContext<'_>,
    observed_at_unix_ms: u64,
) -> ProcessDiagnostics {
    let authorized = config.authorizes_principal(principal)
        && snapshot.record.principal_ref == principal.0
        && config.node_ref == store.node_ref()
        && config.execution_root == store.root();
    let (availability, recorded, error) = if !authorized {
        (
            ObservationAvailability::Unauthorized,
            None,
            Some(DiagnosticError::PermissionDenied),
        )
    } else {
        match store
            .execution_directory(&snapshot.record.execution_ref)
            .and_then(|dir| read_telemetry(&dir, &snapshot.record.execution_ref, &principal.0))
        {
            Ok(Some(recorded)) => (ObservationAvailability::Available, Some(recorded), None),
            Ok(None) => (ObservationAvailability::NoEvidence, None, None),
            Err(e) => (
                ObservationAvailability::Unavailable,
                None,
                Some(DiagnosticError::from_io(&e)),
            ),
        }
    };
    let (binding_set_availability, binding_set_error, current_bindings) = if !authorized {
        (
            ObservationAvailability::Unauthorized,
            Some(DiagnosticError::PermissionDenied),
            Vec::new(),
        )
    } else {
        match read_delegation_for_diagnostics(
            store,
            &snapshot.record.execution_ref,
            principal,
            config,
        ) {
            Ok(d)
                if bindings.len() <= MAX_BINDINGS
                    && bindings.iter().all(|b| d.bindings.contains(b)) =>
            {
                (ObservationAvailability::Available, None, d.bindings)
            }
            Ok(_) => (
                ObservationAvailability::Unavailable,
                Some(DiagnosticError::InvalidData),
                Vec::new(),
            ),
            Err(error) => (
                if error.kind() == io::ErrorKind::NotFound {
                    ObservationAvailability::NoEvidence
                } else {
                    ObservationAvailability::Unavailable
                },
                Some(DiagnosticError::from_io(&error)),
                Vec::new(),
            ),
        }
    };
    let resources = current_bindings
        .iter()
        .map(|binding| {
            observe_resource(
                &config.resources,
                authorized,
                &snapshot.record.execution_ref,
                &principal.0,
                binding,
                observed_at_unix_ms,
            )
        })
        .collect::<Vec<_>>();
    ProcessDiagnostics {
        version: 1,
        non_authoritative: true,
        observed_at_unix_ms,
        execution_state: snapshot.record.state,
        observation: snapshot.observation,
        confirmed_live: snapshot.confirmed_live,
        finalization_pending: snapshot.record.finalization_pending,
        hold_active: wait.hold_active,
        native_idle_blocked: wait.native_idle_blocked,
        intent_readable: wait.intent_state.is_ok(),
        intent_state: wait.intent_state.ok().flatten().map(str::to_owned),
        next_action: next_action(snapshot, wait),
        renewal: RenewalDiagnostics {
            availability,
            coverage: "best_effort_since_first_recorded_result".into(),
            history_complete: false,
            recorded,
            error,
        },
        resources_scope: "current_validated_delegation".into(),
        binding_set_availability,
        binding_set_error,
        resources_complete: binding_set_availability == ObservationAvailability::Available
            && resources
                .iter()
                .all(|r| r.availability == ObservationAvailability::Available),
        resources,
        retention: RetentionPolicy {
            logs: "keep_all".into(),
            receipts: "indefinite".into(),
            deduplication: "indefinite".into(),
            tombstones: "indefinite".into(),
        },
    }
}


pub(super) type ResourceRead = (
    ResourceDescriptor,
    Option<ResourceClaim>,
    Option<ExecutionBinding>,
    bool,
);
pub(super) fn read_resource(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
) -> io::Result<ResourceRead> {
    let descriptor = resource::get(authority, resource_ref, Authorization::Authorized)?;
    let owner = claim::read_current(authority, resource_ref, Authorization::Authorized)?;
    let occupancy =
        claim::read_execution_binding(authority, resource_ref, Authorization::Authorized)?;
    let live = match &owner {
        Some(owner) => match claim::read_live_by_claim_id(
            authority,
            resource_ref,
            Authorization::Authorized,
            &owner.claim_id,
        ) {
            Ok(current) => current.as_ref() == Some(owner),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::PermissionDenied
                ) =>
            {
                false
            }
            Err(error) => return Err(error),
        },
        None => false,
    };
    Ok((descriptor, owner, occupancy, live))
}

pub(super) fn observe_resource(
    authority: &StorageAuthority,
    authorized: bool,
    execution_ref: &str,
    principal_ref: &str,
    binding: &ProcessLeaseBinding,
    now: u64,
) -> ResourceDiagnostics {
    let mut out = ResourceDiagnostics {
        expected_generation: ClaimGeneration::expected(binding, principal_ref),
        observed_at_unix_ms: now,
        availability: ObservationAvailability::Unavailable,
        error: None,
        resource: None,
        claim: None,
        claim_live: None,
        execution_binding: None,
        current_generation: None,
        claim_generation_matches: None,
        execution_binding_matches: None,
        remaining_ttl_ms: None,
    };
    if !authorized {
        out.availability = ObservationAvailability::Unauthorized;
        out.error = Some(DiagnosticError::PermissionDenied);
        return out;
    }
    let result = (|| {
        let first = read_resource(authority, &binding.resource_ref)?;
        let second = read_resource(authority, &binding.resource_ref)?;
        if first != second {
            return Ok(None);
        }
        let remaining = first
            .1
            .as_ref()
            .and_then(|c| c.expires_at.as_ref())
            .map(|expiry| {
                claim::parse_expiry_seconds(expiry)
                    .and_then(|seconds| seconds.checked_mul(1000).ok_or_else(invalid_telemetry))
                    .map(|deadline| deadline.saturating_sub(now))
            })
            .transpose()?;
        Ok(Some((first, remaining)))
    })();
    match result {
        Err(error) => out.error = Some(DiagnosticError::from_io(&error)),
        Ok(None) => out.error = Some(DiagnosticError::SnapshotChanged),
        Ok(Some(((descriptor, owner, occupancy, live), remaining))) => {
            out.current_generation = owner.as_ref().map(|owner| ClaimGeneration {
                resource_ref: binding.resource_ref.clone(),
                claim_id: owner.claim_id.clone(),
                principal_ref: owner.principal_ref.clone(),
                resource_revision: descriptor.revision,
            });
            out.claim_generation_matches =
                Some(out.current_generation.as_ref() == Some(&out.expected_generation));
            out.execution_binding_matches = Some(occupancy.as_ref().is_some_and(|b| {
                b.execution_ref == execution_ref
                    && b.claim_id == binding.claim_id
                    && b.principal_ref == principal_ref
                    && b.resource_revision == binding.revision
                    && b.resolved_receipt.is_none()
            }));
            out.resource = Some(descriptor);
            out.claim = owner;
            out.claim_live = Some(live);
            out.execution_binding = occupancy;
            out.remaining_ttl_ms = remaining;
            out.availability = ObservationAvailability::Available;
        }
    }
    out
}
