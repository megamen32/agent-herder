use super::*;
/// Caller holds the existing bindings.lock. This records a completed canonical
/// bind/renew attempt and its exact result. Its error MUST be discarded by the
/// caller: telemetry is not part of the ownership transaction.
pub(crate) fn record_renewal_attempt(
    execution_dir: &Path,
    execution_ref: &str,
    principal_ref: &str,
    binding: &ProcessLeaseBinding,
    stage: RenewalStage,
    result: Result<&ResourceClaim, &io::Error>,
    observed_at_unix_ms: u64,
) -> io::Result<()> {
    let mut telemetry = read_telemetry(execution_dir, execution_ref, principal_ref)?
        .unwrap_or_else(|| RenewalTelemetry {
            version: 1,
            execution_ref: execution_ref.into(),
            principal_ref: principal_ref.into(),
            observed_since_unix_ms: observed_at_unix_ms,
            history: RenewalHistory::default(),
            resources: Vec::new(),
        });
    let generation = ClaimGeneration::expected(binding, principal_ref);
    let attempt = RenewalAttempt {
        observed_at_unix_ms,
        generation: generation.clone(),
        stage,
        succeeded: result.is_ok(),
        reason: result.as_ref().err().map(|e| DiagnosticError::from_io(e)),
        renewed_expires_at: result.ok().and_then(|claim| claim.expires_at.clone()),
    };
    let resource = match telemetry
        .resources
        .iter()
        .position(|r| r.generation.resource_ref == binding.resource_ref)
    {
        Some(index) if telemetry.resources[index].generation == generation => {
            &mut telemetry.resources[index]
        }
        Some(_) => return Err(invalid_telemetry()),
        None if telemetry.resources.len() < MAX_BINDINGS => {
            telemetry.resources.push(ResourceRenewalHistory {
                generation,
                history: RenewalHistory::default(),
            });
            telemetry
                .resources
                .last_mut()
                .ok_or_else(invalid_telemetry)?
        }
        None => return Err(invalid_telemetry()),
    };
    resource.history.add(attempt.clone())?;
    telemetry.history.add(attempt)?;
    telemetry.validate(execution_ref, principal_ref)?;
    write_telemetry(execution_dir, &telemetry)
}

pub(super) fn invalid_telemetry() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid renewal observation")
}

pub(super) fn read_telemetry(
    dir: &Path,
    execution_ref: &str,
    principal_ref: &str,
) -> io::Result<Option<RenewalTelemetry>> {
    let path = dir.join(RENEWAL_OBSERVATIONS_FILE);
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(&path)?;
    if !opened.is_file()
        || opened.uid() != unsafe { libc::geteuid() }
        || opened.nlink() != 1
        || opened.mode() & 0o077 != 0
        || opened.len() > MAX_TELEMETRY_BYTES
        || (opened.dev(), opened.ino()) != (named.dev(), named.ino())
    {
        return Err(invalid_telemetry());
    }
    let mut bytes = Vec::new();
    file.take(MAX_TELEMETRY_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_TELEMETRY_BYTES {
        return Err(invalid_telemetry());
    }
    let telemetry: RenewalTelemetry =
        serde_json::from_slice(&bytes).map_err(|_| invalid_telemetry())?;
    telemetry.validate(execution_ref, principal_ref)?;
    Ok(Some(telemetry))
}

pub(super) fn write_telemetry(dir: &Path, telemetry: &RenewalTelemetry) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let bytes = serde_json::to_vec(telemetry).map_err(|_| invalid_telemetry())?;
    if bytes.len() as u64 > MAX_TELEMETRY_BYTES {
        return Err(invalid_telemetry());
    }
    let temporary = dir.join(format!(
        ".renewal-observations-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, dir.join(RENEWAL_OBSERVATIONS_FILE))?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}
