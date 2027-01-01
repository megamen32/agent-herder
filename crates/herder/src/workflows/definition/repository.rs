use super::super::*;

#[derive(Debug, PartialEq, Eq)]
enum SaveDecision { Replay, Conflict, Write }

fn save_decision(same: bool, expected: Option<u64>, current: u64) -> SaveDecision {
    if same && (expected.is_none() || expected == Some(current)
        || expected.is_some_and(|value| value.saturating_add(1) == current)) {
        SaveDecision::Replay
    } else if expected.is_some_and(|value| value != current) {
        SaveDecision::Conflict
    } else {
        SaveDecision::Write
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_revision_decisions_cover_replay_conflict_and_write() {
        for (same, expected, current, decision) in [
            (true, None, 2, SaveDecision::Replay),
            (true, Some(2), 2, SaveDecision::Replay),
            (true, Some(1), 2, SaveDecision::Replay),
            (true, Some(0), 2, SaveDecision::Conflict),
            (false, Some(1), 2, SaveDecision::Conflict),
            (false, Some(2), 2, SaveDecision::Write),
            (false, None, 0, SaveDecision::Write),
        ] {
            assert_eq!(save_decision(same, expected, current), decision);
        }
    }
}

impl WorkflowRepository {
    pub(in crate::workflows) fn lock_file(&self) -> io::Result<fs::File> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let guard = options.open(self.path.with_extension("workflows.lock"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            guard.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        guard.lock()?;
        Ok(guard)
    }

    pub fn open(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        let repository = Self {
            store: definition::store_cache::shared(&path),
            path,
            lock: Arc::new(Mutex::new(())),
            clock: WorkflowClock::system(),
        };
        repository.migrate()?;
        Ok(repository)
    }

    /// Names under the built-in prefix belong to the binary, never to saved state.
    pub fn is_builtin_name(name: &str) -> bool {
        name.starts_with(BUILTIN_PREFIX)
    }

    pub fn save(&self, definition: WorkflowDefinition) -> io::Result<WorkflowDefinition> {
        self.save_source(&definition.name, &definition.source, None)
    }

    pub fn save_source(
        &self,
        name: &str,
        source: &str,
        expected_revision: Option<u64>,
    ) -> io::Result<WorkflowDefinition> {
        self.save_source_with_triggers(name, source, expected_revision, None, None)
    }

    pub(in crate::workflows) fn save_source_with_triggers(
        &self,
        name: &str,
        source: &str,
        expected_revision: Option<u64>,
        triggers: Option<Vec<crate::mcp::catalog::WorkflowTrigger>>,
        keep_days: Option<u32>,
    ) -> io::Result<WorkflowDefinition> {
        let explicit = triggers.is_some();
        let mut definition = WorkflowDefinition {
            name: name.to_owned(),
            source: source.to_owned(),
            triggers: triggers.or_else(|| workflow_triggers_from_source(source)),
            revision: 0,
            updated_at_ms: 0,
            builtin: false,
            keep_days: None,
            used_at_ms: None,
        };
        validate_definition(&definition)?;
        if Self::is_builtin_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow name is reserved for built-in definitions",
            ));
        }
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read_to_change()?;
        let now = self.now();
        let current = file.workflows.iter().find(|item| item.name == name).cloned();
        let marked_explicit = file.explicit_triggers.contains(name);
        // Older stores only distinguish explicit triggers when they differ from the source.
        let retain_explicit = marked_explicit || current.as_ref().is_some_and(|item| {
            item.triggers != workflow_triggers_from_source(&item.source)
        });
        if !explicit && retain_explicit {
            definition.triggers = current.as_ref().and_then(|item| item.triggers.clone());
        }
        let requested_kind = keep_days.is_some();
        let keep_days = workflows_core::lifetime::saved_keep_days(
            keep_days,
            current.as_ref().map(|item| item.keep_days),
            definition.triggers.as_ref().is_some_and(|triggers| !triggers.is_empty()),
        );
        let current_revision = current.as_ref().map_or(0, |item| item.revision.max(1));
        let same = current.as_ref().is_some_and(|current| current.source == source
            && current.triggers == definition.triggers && (!explicit || marked_explicit));
        match save_decision(same, expected_revision, current_revision) {
            SaveDecision::Replay => {
                let current = current.expect("matching definition exists");
                // Setting a kind on an archived workflow brings it back, even the same kind.
                if current.keep_days == keep_days && !(requested_kind && current.is_archived(now)) {
                    return Ok(current);
                }
                // The same source and triggers with another kind change only the kind.
                let index = file.workflows.iter().position(|item| item.name == name).expect("matching definition exists");
                let changed = super::kinds::apply_kind(&mut file, index, keep_days, now);
                self.write(&file)?;
                return Ok(changed);
            }
            SaveDecision::Conflict => return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow revision conflict",
            )),
            SaveDecision::Write => {}
        }
        if explicit || retain_explicit {
            file.explicit_triggers.insert(name.to_owned());
        }
        let was_archived = current.as_ref().is_some_and(|item| item.is_archived(now));
        let last_revision = file.revisions.iter().filter(|item| item.name == name).map(|item| item.revision).max().unwrap_or(0);
        let definition = WorkflowDefinition {
            revision: current_revision.max(last_revision) + 1,
            updated_at_ms: now,
            keep_days,
            used_at_ms: current.as_ref().and_then(|item| item.used_at_ms),
            ..definition
        };
        if let Some(existing) = file.workflows.iter_mut().find(|item| item.name == name) {
            *existing = definition.clone();
        } else {
            file.workflows.push(definition.clone());
        }
        file.revisions.push(WorkflowRevision {
            name: name.to_owned(),
            source: source.to_owned(),
            triggers: definition.triggers.clone(),
            revision: definition.revision,
            created_at_ms: now,
        });
        let known: Vec<String> = file
            .automations
            .iter()
            .filter(|item| item.workflow == name)
            .map(|item| item.automation_ref.clone())
            .collect();
        sync_automations(&mut file, &definition, now, false)?;
        if source_starts_disabled(source) {
            // Only a new schedule starts switched off; what the owner switched on the page stays.
            for automation in file
                .automations
                .iter_mut()
                .filter(|item| item.workflow == name && !known.contains(&item.automation_ref))
            {
                automation.enabled = false;
                automation.next_fire_at_ms = None;
            }
        }
        if was_archived {
            workflows_core::lifetime::reschedule_missed_cron(&mut file.automations, name, now, &next_workflow_cron);
        }
        file.workflows
            .sort_by(|left, right| left.name.cmp(&right.name));
        self.write(&file)?;
        Ok(definition)
    }

    pub fn delete(&self, name: &str, revision: u64) -> io::Result<WorkflowDefinition> {
        if Self::is_builtin_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "built-in workflow cannot be deleted",
            ));
        }
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read_to_change()?;
        let index = file
            .workflows
            .iter()
            .position(|item| item.name == name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "workflow not found"))?;
        if file.workflows[index].revision != revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow revision conflict",
            ));
        }
        let removed = file.workflows.remove(index);
        file.explicit_triggers.remove(name);
        file.deleted_workflow_revisions.insert(name.to_owned(), removed.revision);
        for automation in file.automations.iter().filter(|item| item.workflow == name) {
            file.automation_revisions.insert(automation.automation_ref.clone(), automation.revision);
        }
        file.automations.retain(|item| item.workflow != name);
        file.state.retain(|item| item.workflow != name);
        self.write(&file)?;
        Ok(removed)
    }

    pub fn revisions(&self, name: &str) -> io::Result<Vec<WorkflowRevision>> {
        let mut revisions: Vec<_> = self
            .read()?
            .revisions
            .iter()
            .filter(|item| item.name == name)
            .cloned()
            .collect();
        revisions.sort_by_key(|item| item.revision);
        Ok(revisions)
    }

    pub fn list_automations(&self, workflow: Option<&str>) -> io::Result<Vec<WorkflowAutomation>> {
        let mut automations: Vec<_> = self
            .read()?
            .automations
            .iter()
            .filter(|item| workflow.is_none_or(|name| item.workflow == name))
            .cloned()
            .collect();
        automations.sort_by(|left, right| left.automation_ref.cmp(&right.automation_ref));
        Ok(automations)
    }

    pub fn set_automation(
        &self,
        automation_ref: &str,
        revision: u64,
        enabled: bool,
    ) -> io::Result<WorkflowAutomation> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read_to_change()?;
        let automation = file
            .automations
            .iter_mut()
            .find(|item| item.automation_ref == automation_ref)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "workflow automation not found")
            })?;
        if automation.revision != revision {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow automation revision conflict",
            ));
        }
        if automation.enabled != enabled
            || (enabled && automation.trigger.cron.is_some() && automation.next_fire_at_ms.is_none())
        {
            let now = self.now();
            let next_fire = if enabled {
                next_workflow_cron(&automation.trigger, now).map_err(|error| error.to_string())
            } else {
                Ok(None)
            };
            let decision = automation_schedule_decision(
                enabled, automation.trigger.webhook.is_some(), automation.diagnostic.as_deref(), next_fire,
            ).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            automation.enabled = decision.enabled;
            automation.revision += 1;
            automation.updated_at_ms = now;
            automation.next_fire_at_ms = decision.next_fire_at_ms;
            automation.diagnostic = decision.diagnostic;
        }
        let result = automation.clone();
        self.write(&file)?;
        Ok(result)
    }

    /// Saved definitions plus the built-in ones; a saved name is never shadowed.
    pub fn list(&self) -> io::Result<Vec<WorkflowDefinition>> {
        let mut workflows = self.read()?.workflows.clone();
        for builtin in builtin_workflows() {
            if !workflows.iter().any(|item| item.name == builtin.name) {
                workflows.push(builtin);
            }
        }
        workflows.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(workflows)
    }

    pub(in crate::workflows) fn admit_selected<T>(
        &self,
        selected: WorkflowDefinition,
        event: Option<&Value>,
        admit: impl FnOnce(WorkflowDefinition) -> Result<T, &'static str>,
    ) -> Result<Option<T>, &'static str> {
        let _guard = self.lock.lock().map_err(|_| "workflow_store_unavailable")?;
        let _file_guard = self.lock_file().map_err(|_| "workflow_store_unavailable")?;
        let current = self.get(&selected.name).map_err(|_| "workflow_store_unavailable")?;
        let definition_matches = current.as_ref().is_some_and(|current| {
            current.revision == selected.revision && current.source == selected.source
        });
        let matching_enabled_webhook = if definition_matches {
            event.map(|event| self.read().map(|file| {
                has_enabled_webhook(&file.automations, &selected.name, event)
            })).transpose().map_err(|_| "workflow_store_unavailable")?
        } else {
            None
        };
        match selected_admission_decision(definition_matches, matching_enabled_webhook) {
            SelectedAdmissionDecision::DefinitionChanged => Err("workflow_revision_conflict"),
            SelectedAdmissionDecision::SkipDisabledWebhook => Ok(None),
            SelectedAdmissionDecision::Admit => admit(selected).map(Some),
        }
    }

    pub(in crate::workflows) fn webhook_workflows(&self, event: &Value) -> io::Result<Vec<WorkflowDefinition>> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let file = self.read()?;
        let now = self.now();
        // An archived workflow keeps its automations, but its webhooks do not fire.
        Ok(file.workflows.iter().filter(|workflow| {
            !workflow.is_archived(now) && has_enabled_webhook(&file.automations, &workflow.name, event)
        }).cloned().collect())
    }

    pub fn get(&self, name: &str) -> io::Result<Option<WorkflowDefinition>> {
        Ok(self.list()?.into_iter().find(|item| item.name == name))
    }

    /// The store as it is now, parsed once per change of its file.
    pub(in crate::workflows) fn read(&self) -> io::Result<Arc<WorkflowFile>> {
        self.store.lock().map_err(lock_error)?.read(&self.path)
    }

    /// A copy of the store for a writer, who holds the store lock.
    pub(in crate::workflows) fn read_to_change(&self) -> io::Result<WorkflowFile> {
        self.read().map(Arc::unwrap_or_clone)
    }

    #[cfg(test)]
    pub(in crate::workflows) fn parses(&self) -> usize {
        self.store.lock().unwrap().parses
    }

    /// Validate a rollback target's store without locking, migrating, or writing it.
    pub fn check_store(path: &Path) -> io::Result<()> {
        Self::read_with_format(path).map(|_| ())
    }

    pub(in crate::workflows) fn read_with_format(path: &Path) -> io::Result<(WorkflowFile, bool)> {
        match fs::read(path) {
            Ok(bytes) => {
                definition::file_format::decode(&bytes)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((WorkflowFile::default(), false)),
            Err(error) => Err(error),
        }
    }

    pub(in crate::workflows) fn migrate(&self) -> io::Result<()> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        #[cfg(unix)]
        if self.path.try_exists()? {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600))?;
        }
        let (mut file, legacy) = Self::read_with_format(&self.path)?;
        let previous = file.clone();
        workflows_core::state_write::drop_receipt_payloads(&mut file);
        let now = unix_ms();
        for workflow in file.workflows.clone() {
            let migrated_at = if workflow.updated_at_ms == 0 {
                now
            } else {
                workflow.updated_at_ms
            };
            if !file
                .revisions
                .iter()
                .any(|revision| revision.name == workflow.name && revision.revision == workflow.revision)
            {
                file.revisions.push(WorkflowRevision {
                    name: workflow.name.clone(),
                    source: workflow.source.clone(),
                    triggers: workflow.triggers.clone(),
                    revision: workflow.revision,
                    created_at_ms: migrated_at,
                });
            }
            sync_automations(&mut file, &workflow, migrated_at, true)?;
        }
        file.revisions
            .sort_by(|left, right| (&left.name, left.revision).cmp(&(&right.name, right.revision)));
        if legacy || file != previous {
            self.write(&file)?;
        }
        Ok(())
    }

    pub(in crate::workflows) fn write(&self, file: &WorkflowFile) -> io::Result<()> {
        let parent = self.path.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let mut output = tempfile::NamedTempFile::new_in(parent)?;
        let envelope = WorkflowEnvelope { workflows: (), herder_workflows_v2: file };
        crate::json_file::to_writer(&mut output, &envelope).map_err(invalid_data)?;
        std::io::Write::flush(&mut output)?;
        output.as_file().sync_all()?;
        output.persist(&self.path).map_err(|error| error.error)?;
        Ok(())
    }
}

