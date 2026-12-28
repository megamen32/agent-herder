use super::*;

pub(super) fn finalize_scratch(
    policy: &ScratchPolicy,
    allocation: &ScratchAllocation,
    receipt: &CompletionReceipt,
    execution_dir: &Path,
) -> io::Result<()> {
    let path = execution_dir.join("scratch-cleanup.json");
    let allocation_sha256 = digest(allocation)?;
    let completion_sha256 = digest(receipt)?;
    let mut cleanup: ScratchCleanup = match read_json(&path) {
        Ok(existing) => existing,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let pending_at_unix_ms = unix_millis()?;
            let retention_deadline_unix_ms = pending_at_unix_ms
                .checked_add(u64::from(policy.retention_hours) * 3_600_000)
                .ok_or_else(|| invalid("scratch retention deadline overflow"))?;
            let pending = ScratchCleanup {
                version: 1,
                allocation_sha256: allocation_sha256.clone(),
                completion_sha256: completion_sha256.clone(),
                state: ScratchCleanupState::Pending,
                pending_at_unix_ms,
                retention_deadline_unix_ms,
                marker_attempt: None,
                marker_sha256: None,
            };
            atomic_json(&path, &pending)?;
            pending
        }
        Err(e) => return Err(e),
    };
    if cleanup.version != 1
        || cleanup.allocation_sha256 != allocation_sha256
        || cleanup.completion_sha256 != completion_sha256
    {
        return Err(invalid("scratch cleanup receipt identity mismatch"));
    }
    match allocation.directory.verify() {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if cleanup.state == ScratchCleanupState::Pending {
                cleanup.state = ScratchCleanupState::AlreadyAbsent;
                atomic_json(&path, &cleanup)?;
            }
            return Ok(());
        }
        Err(e) => return Err(e),
    }
    let marker_owner = format!("{}:{}", allocation.execution_ref, completion_sha256);
    let existing = read_marker(&allocation.directory.path, &marker_owner)?;
    if cleanup.state != ScratchCleanupState::Pending {
        if cleanup.state == ScratchCleanupState::Marked
            && existing
                .as_ref()
                .is_some_and(|m| cleanup.marker_sha256.as_ref() == Some(&m.sha256))
        {
            return Ok(());
        }
        return Err(invalid(
            "finished scratch or marker changed after finalization",
        ));
    }
    let marker = if let Some(marker) = existing {
        // Crash after marker write but before acknowledgement: adopt the same
        // marker without extending its retention or invoking the command again.
        let attempt = cleanup
            .marker_attempt
            .as_ref()
            .ok_or_else(|| invalid("marker predates this cleanup attempt; refusing adoption"))?;
        if !marker_matches_attempt(&marker, attempt, receipt.finished_at_unix_ms) {
            return Err(invalid(
                "marker timing does not match the durable cleanup attempt",
            ));
        }
        marker
    } else {
        verify_marker_program(policy)?;
        let started_at_unix_ms = unix_millis()?;
        let expected_delete_after_unix_ms =
            cleanup.retention_deadline_unix_ms.max(started_at_unix_ms);
        cleanup.marker_attempt = Some(MarkerAttempt {
            started_at_unix_ms,
            expected_delete_after_unix_ms,
        });
        atomic_json(&path, &cleanup)?;
        let remaining_hours =
            (expected_delete_after_unix_ms - started_at_unix_ms) as f64 / 3_600_000.0;
        let output = Command::new("/usr/bin/python3")
            .arg(&policy.marker_program)
            .arg("mark")
            .arg(&allocation.directory.path)
            .arg("--root")
            .arg(&policy.scratch_root.path)
            .arg("--owner")
            .arg(&marker_owner)
            .arg("--hours")
            .arg(remaining_hours.to_string())
            .arg("--reproducible")
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "scratch cleanup pending: marker exited {}",
                output.status
            )));
        }
        allocation.directory.verify()?;
        let marker = read_marker(&allocation.directory.path, &marker_owner)?
            .ok_or_else(|| invalid("marker finalizer produced no valid marker"))?;
        if !marker_matches_attempt(
            &marker,
            cleanup.marker_attempt.as_ref().expect("persisted attempt"),
            receipt.finished_at_unix_ms,
        ) {
            return Err(invalid(
                "marker finalizer produced an incompatible retention deadline",
            ));
        }
        marker
    };
    // The installed CLI fsyncs its file before rename; make that rename durable
    // in the scratch directory before acknowledging it in ExecutionStore.
    allocation.directory.verify()?;
    fs::File::open(&allocation.directory.path)?.sync_all()?;
    cleanup.state = ScratchCleanupState::Marked;
    cleanup.marker_sha256 = Some(marker.sha256);
    atomic_json(&path, &cleanup)
}
