use super::*;
use super::state::StateWritePlan;

pub(super) fn apply_write_plan(file: &mut WorkflowFile, plan: StateWritePlan) -> (WorkflowStateView, bool) {
    match plan {
        StateWritePlan::Replay(view) => (view, false),
        StateWritePlan::Write { index, entry, identity, receipt } => {
            let view = entry.view();
            file.state_revisions.insert(identity, entry.revision);
            if let Some(index) = index { file.state[index] = entry; } else { file.state.push(entry); }
            if let Some((receipt, fingerprint)) = receipt {
                file.state_receipt_fingerprints.insert(receipt.clone(), fingerprint);
                file.state_receipts.insert(receipt, view.clone());
            }
            (view, true)
        }
    }
}

impl WorkflowRepository {
    pub(super) fn apply_state_write(file: &mut WorkflowFile, workflow: &str, key: &str, value: Value, secret: bool, metadata: Option<Value>, expected_revision: Option<u64>, last_writer_run: Option<&str>, writer_key: &str, definition_revision: Option<u64>, record_receipt: bool) -> io::Result<(WorkflowStateView, bool)> {
        let plan = apply_state_write(file, workflow, key, value, secret, metadata, expected_revision, last_writer_run, writer_key, definition_revision, record_receipt, unix_ms())?;
        Ok(apply_write_plan(file, plan))
    }
    pub fn list_state(&self, workflow: &str) -> io::Result<Vec<WorkflowStateView>> {
        self.list_state_for_revision(workflow, None)
    }

    pub(super) fn list_state_for_revision(&self, workflow: &str, revision: Option<u64>) -> io::Result<Vec<WorkflowStateView>> {
        let mut state: Vec<_> = self
            .read_state_snapshot(workflow, revision)?
            .state
            .iter()
            .filter(|item| item.workflow == workflow)
            .map(WorkflowStateEntry::view)
            .collect();
        state.sort_by(|left, right| left.key.cmp(&right.key));
        Ok(state)
    }

    pub fn set_state(
        &self,
        workflow: &str,
        key: &str,
        value: Value,
        secret: bool,
        metadata: Option<Value>,
        expected_revision: Option<u64>,
        last_writer_run: Option<&str>,
        writer_key: &str,
    ) -> io::Result<WorkflowStateView> {
        self.set_state_for_revision(workflow, key, value, secret, metadata, expected_revision, last_writer_run, writer_key, None, true)
    }

    pub(super) fn set_state_for_revision(
        &self, workflow: &str, key: &str, value: Value, secret: bool,
        metadata: Option<Value>, expected_revision: Option<u64>, last_writer_run: Option<&str>,
        writer_key: &str, definition_revision: Option<u64>, record_receipt: bool,
    ) -> io::Result<WorkflowStateView> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        let plan = apply_state_write(&file, workflow, key, value, secret, metadata,
            expected_revision, last_writer_run, writer_key, definition_revision, record_receipt, unix_ms())?;
        let (state, changed) = apply_write_plan(&mut file, plan);
        if changed { self.write(&file)?; }
        Ok(state)
    }

    pub(super) fn capture_cookies(
        &self, workflow: &str, run_id: &str, call_key: &str, origin: &str, revision: Option<u64>,
        cookies: Vec<(usize, (String, String))>,
    ) -> io::Result<Vec<(String, Option<String>)>> {
        if cookies.is_empty() {
            return Ok(Vec::new());
        }
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        let mut captured = Vec::with_capacity(cookies.len());
        let mut changed = false;
        for (index, (name, value)) in cookies {
            let plan = apply_state_write(&file, workflow,
                &format!("__http_cookie/{run_id}/{call_key}/{index}"), json!(value), true,
                Some(json!({"kind":"http_cookie","httpOrigin":origin,"definitionRevision":revision})),
                None, Some(run_id), &format!("{run_id}:{call_key}:cookie:{index}"), revision, true, unix_ms())?;
            let (state, written) = apply_write_plan(&mut file, plan);
            captured.push((name, state.secret_ref));
            changed |= written;
        }
        if changed { self.write(&file)?; }
        Ok(captured)
    }

    pub fn delete_state(
        &self,
        workflow: &str,
        key: &str,
        revision: u64,
    ) -> io::Result<WorkflowStateView> {
        self.delete_state_with_receipt(workflow, key, revision, None)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "workflow state not found"))
    }

    pub(super) fn delete_state_with_receipt(&self, workflow: &str, key: &str, revision: u64, receipt: Option<&str>) -> io::Result<Option<WorkflowStateView>> {
        self.delete_state_for_revision(workflow, key, revision, receipt, None)
    }

    pub(super) fn delete_state_for_revision(&self, workflow: &str, key: &str, revision: u64, receipt: Option<&str>, definition_revision: Option<u64>) -> io::Result<Option<WorkflowStateView>> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read()?;
        check_state_lifetime(&file, workflow, definition_revision)?;
        if receipt.is_some_and(|receipt| file.state_deletions.contains(receipt)) {
            return Ok(None);
        }
        let index = file
            .state
            .iter()
            .position(|item| item.workflow == workflow && item.key == key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "workflow state not found"))?;
        if file.state[index].revision != revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow state revision conflict",
            ));
        }
        let removed = file.state.remove(index).view();
        let identity = serde_json::to_string(&(workflow, key)).map_err(invalid_data)?;
        file.state_revisions.insert(identity, removed.revision);
        if let Some(receipt) = receipt { file.state_deletions.insert(receipt.to_owned()); }
        self.write(&file)?;
        Ok(Some(removed))
    }

    pub(super) fn read_state_snapshot(&self, workflow: &str, revision: Option<u64>) -> io::Result<WorkflowFile> {
        // Atomic replacement gives the fence and state entries the same snapshot.
        let file = self.read()?;
        if revision == Some(0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "workflow run has no definition revision"));
        }
        check_state_lifetime(&file, workflow, revision)?;
        Ok(file)
    }

    pub(super) fn state_value(&self, workflow: &str, key: &str, revision: u64) -> io::Result<Option<Value>> {
        Ok(self
            .read_state_snapshot(workflow, Some(revision))?
            .state
            .into_iter()
            .find(|item| item.workflow == workflow && item.key == key)
            .map(|item| {
                item.secret_ref
                    .map_or(item.value, |secret_ref| json!({"secretRef":secret_ref}))
            }))
    }

    pub(super) fn resolve_secret(&self, workflow: &str, origin: &str, secret_ref: &str, revision: u64) -> io::Result<Option<String>> {
        let value = self
            .read_state_snapshot(workflow, Some(revision))?
            .state
            .into_iter()
            .find(|item| {
                item.workflow == workflow && item.secret && item.secret_ref.as_deref() == Some(secret_ref)
                    && item.metadata.as_ref().and_then(|metadata| metadata["httpOrigin"].as_str()) == Some(origin)
            })
            .map(|item| item.value);
        value
            .map(|value| {
                value.as_str().map(str::to_owned).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "secret workflow state must be a string",
                    )
                })
            })
            .transpose()
    }

}
