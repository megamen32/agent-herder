use super::*;

impl ExecutionStore {
    pub(crate) fn scratch_status(&self, record: &ExecutionRecord) -> Option<ScratchStatus> {
        let requested = request(record)?;
        let allocation = self.scratch_allocation(&record.execution_ref);
        let cleanup: io::Result<Option<ScratchCleanup>> = (|| match read_json(
            &self
                .execution_directory(&record.execution_ref)?
                .join("scratch-cleanup.json"),
        ) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        })();
        let observation_error = allocation
            .as_ref()
            .err()
            .or_else(|| cleanup.as_ref().err())
            .map(ToString::to_string);
        let allocation_exists = allocation.as_ref().ok().map(Option::is_some);
        let allocation = allocation.ok().flatten();
        let cleanup_state = cleanup.ok().flatten().map(|c| c.state);
        let cleanup_pending = cleanup_is_pending(
            allocation_exists,
            record.receipt.is_some(),
            cleanup_state.as_ref(),
        );
        Some(ScratchStatus {
            policy_ref: requested.policy_ref.clone(),
            peak_bytes: requested.peak_bytes,
            path: allocation.map(|a| a.directory.path),
            cleanup_state,
            cleanup_pending,
            detail: record
                .finalization_error
                .clone()
                .or(observation_error)
                .or_else(|| record.receipt.as_ref().and_then(|r| r.detail.clone())),
        })
    }
    /// Enrollment is immutable for this store. Other stores are not a shared
    /// reservation authority, even when they happen to use the same filesystem.
    pub fn install_scratch_policy(&self, policy: &ScratchPolicy) -> io::Result<()> {
        policy.verify(self)?;
        verify_marker_program(policy)?;
        let _guard = lock(&self.root().join("store.lock"), true)?.expect("blocking lock");
        let path = self.root().join("scratch-policy.json");
        match read_json::<ScratchPolicy>(&path) {
            Ok(existing) if existing == *policy => Ok(()),
            Ok(_) => Err(invalid(
                "execution store already enrolled with a different scratch policy",
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => atomic_json(&path, policy),
            Err(e) => Err(e),
        }
    }
    pub(super) fn scratch_policy(&self) -> io::Result<ScratchPolicy> {
        let policy: ScratchPolicy = read_json(&self.root().join("scratch-policy.json"))?;
        policy.verify(self)?;
        Ok(policy)
    }
    pub fn scratch_allocation(&self, execution_ref: &str) -> io::Result<Option<ScratchAllocation>> {
        match read_json(
            &self
                .execution_directory(execution_ref)?
                .join("scratch.json"),
        ) {
            Ok(value) => Ok(Some(value)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub(super) fn validate_allocation(
        &self,
        record: &ExecutionRecord,
        allocation: &ScratchAllocation,
        policy: &ScratchPolicy,
    ) -> io::Result<()> {
        let expected = request(record)
            .ok_or_else(|| invalid("scratch allocation without a local scratch request"))?;
        if allocation.version != 1
            || allocation.execution_ref != record.execution_ref
            || allocation.policy_sha256 != digest(policy)?
            || expected.policy_ref != policy.policy_ref
            || allocation.peak_bytes != expected.peak_bytes
            || allocation.directory.path.parent() != Some(policy.scratch_root.path.as_path())
            || !allocation
                .directory
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    scratch_policy::allocation_name_matches(&record.execution_ref, name)
                })
            || allocation.directory.device != policy.scratch_root.device
        {
            return Err(invalid("scratch allocation identity mismatch"));
        }
        Ok(())
    }
    pub(super) fn reserve_scratch(
        &self,
        record: &ExecutionRecord,
    ) -> io::Result<(ScratchPolicy, ScratchAllocation, FileLock)> {
        let _admission = lock(&self.root().join("store.lock"), true)?.expect("blocking lock");
        let policy = self.scratch_policy()?;
        let requested = request(record).ok_or_else(|| invalid("scratch request missing"))?;
        requested.validate()?;
        if requested.policy_ref != policy.policy_ref
            || self.scratch_allocation(&record.execution_ref)?.is_some()
        {
            return Err(invalid(
                "scratch policy mismatch or allocation already admitted; never replay",
            ));
        }
        let mut reserved_bytes = 0u64;
        for entry in fs::read_dir(self.root())? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !name.starts_with("exec-") {
                continue;
            }
            let Some(allocation) = self.scratch_allocation(&name)? else {
                continue;
            };
            let other = self.load_record(&name)?;
            self.validate_allocation(&other, &allocation, &policy)?;
            let durable = match read_json::<CompletionReceipt>(
                &self.execution_directory(&name)?.join("receipt.json"),
            ) {
                Ok(receipt) => Some(receipt),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(e),
            };
            let terminal = reservation_stopped(
                other.receipt.as_ref(),
                durable.as_ref(),
                &name,
                other.executor_node_ref(),
            )?;
            if !terminal {
                reserved_bytes = reserved_bytes
                    .checked_add(allocation.peak_bytes)
                    .ok_or_else(|| invalid("scratch reservation sum overflow"))?;
            }
        }
        let observation = Observation {
            available_bytes: available_bytes(&policy.scratch_root.path)?,
            reserved_bytes,
        };
        scratch_policy::admit(policy.budget(), observation, requested.peak_bytes).map_err(
            |reason| {
                invalid(format!(
                    "storage admission denied: {reason:?}; available={}, reserved={}, requested={}",
                    observation.available_bytes, reserved_bytes, requested.peak_bytes
                ))
            },
        )?;
        let name = scratch_policy::allocation_basename(&record.execution_ref)
            .ok_or_else(|| invalid("invalid execution reference for scratch"))?;
        let path = policy.scratch_root.path.join(name);
        // Existing paths, including interrupted pre-admission paths, are never
        // adopted or emptied. No payload starts before scratch.json is durable.
        DirBuilder::new().mode(0o700).create(&path)?;
        let directory = DirectoryIdentity::capture(&path)?;
        let guard =
            lock(&path.join(".cleanup.lock"), false)?.ok_or_else(|| invalid("scratch is busy"))?;
        let allocation = ScratchAllocation {
            version: 1,
            execution_ref: record.execution_ref.clone(),
            policy_sha256: digest(&policy)?,
            peak_bytes: requested.peak_bytes,
            admitted_at_unix_ms: unix_millis()?,
            directory,
        };
        self.validate_allocation(record, &allocation, &policy)?;
        atomic_json(
            &self
                .execution_directory(&record.execution_ref)?
                .join("scratch.json"),
            &allocation,
        )?;
        fs::File::open(&policy.scratch_root.path)?.sync_all()?;
        Ok((policy, allocation, guard))
    }
}
