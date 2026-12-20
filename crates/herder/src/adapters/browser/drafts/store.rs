use super::*;

#[derive(Clone)]
pub(in super::super) struct DraftStore {
    pub(in super::super) root: PathBuf,
    pub(in super::super) provider: Option<Provider>,
    pub(in super::super) account_scope: String,
    pub(in super::super) target_binding: String,
    pub(in super::super) legacy_target_binding: Option<String>,
    pub(in super::super) reset_owner: OnceLock<String>,
}

/// The draft root of one herder home: the `AGENT_HERDER_BROWSER_DRAFT_ROOT` override when it is set,
/// otherwise the default root under `home`.
pub(in super::super) fn root_in(home: &Path) -> PathBuf {
    env::var_os("AGENT_HERDER_BROWSER_DRAFT_ROOT")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(DEFAULT_ROOT))
}

impl DraftStore {
    pub(in super::super) fn new(
        home: &Path,
        harness: &str,
        account_scope: &str,
        endpoint: &str,
        node_id: &str,
        instance_id: &str,
        browser_context_id: &str,
    ) -> Self {
        Self::at_root(
            root_in(home),
            harness,
            account_scope,
            endpoint,
            node_id,
            instance_id,
            browser_context_id,
        )
    }

    /// The store over an explicit draft root; no environment is read here.
    pub(in super::super) fn at_root(
        root: PathBuf,
        harness: &str,
        account_scope: &str,
        endpoint: &str,
        node_id: &str,
        instance_id: &str,
        browser_context_id: &str,
    ) -> Self {
        let provider = match harness {
            "chatgpt" => Some(Provider::ChatGpt),
            "deepseek" => Some(Provider::DeepSeek),
            "zai" => Some(Provider::Zai),
            _ => None,
        };
        let target_binding = Self::target_binding(
            harness,
            account_scope,
            endpoint,
            node_id,
            instance_id,
            browser_context_id,
        );
        Self {
            root,
            provider,
            account_scope: account_scope.into(),
            target_binding,
            legacy_target_binding: None,
            reset_owner: OnceLock::new(),
        }
    }

    pub(in super::super) fn with_legacy_target_binding(mut self, binding: &str) -> Self {
        if binding != self.target_binding {
            self.legacy_target_binding = Some(binding.into());
        }
        self
    }

    pub(in super::super) fn target_binding(
        harness: &str,
        account_scope: &str,
        endpoint: &str,
        node_id: &str,
        instance_id: &str,
        browser_context_id: &str,
    ) -> String {
        let mut hash = Sha256::new();
        for field in [
            harness,
            account_scope,
            endpoint,
            node_id,
            instance_id,
            browser_context_id,
        ] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field.as_bytes());
        }
        hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(super) fn directory(&self, create: bool) -> io::Result<(Provider, PathBuf, File)> {
        let provider = self
            .provider
            .filter(|_| sha256_hex(&self.account_scope))
            .ok_or_else(|| {
                io::Error::new(ErrorKind::InvalidInput, "invalid browser draft scope")
            })?;
        let provider_dir = self.root.join(provider.name());
        let account_dir = provider_dir.join(&self.account_scope);
        owned_directory(&self.root, create, 0o022)?;
        owned_directory(&provider_dir, create, 0o022)?;
        let dir = owned_directory(&account_dir, create, 0o077)?;
        Ok((provider, account_dir, dir))
    }

    pub(in super::super) fn get(&self, id: &str) -> io::Result<Draft> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.lock_shared()?;
        Ok(read_record(&dir, provider, id)?.into_draft(
            provider,
            &self.target_binding,
            self.legacy_target_binding.as_deref(),
        ))
    }

    pub(in super::super) fn list(&self) -> io::Result<Vec<Draft>> {
        let (provider, dir, guard) = match self.directory(false) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        guard.lock_shared()?;
        let mut newest = BTreeMap::new();
        for entry in fs::read_dir(&dir)? {
            let name = entry?.file_name();
            let Some(suffix) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .filter(|s| uuid(s))
            else {
                continue;
            };
            let id = format!("draft:{suffix}");
            let record = match read_record(&dir, provider, &id) {
                Err(e)
                    if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::NotFound)
                        || e.raw_os_error() == Some(libc::ELOOP) =>
                {
                    continue;
                }
                result => result?,
            };
            let created = DateTime::parse_from_rfc3339(&record.created_at).ok();
            newest.insert(
                (created, id),
                record.into_draft(
                    provider,
                    &self.target_binding,
                    self.legacy_target_binding.as_deref(),
                ),
            );
            if newest.len() > MAX_DRAFTS {
                newest.pop_first();
            }
        }
        Ok(newest.into_values().rev().collect())
    }

    pub(in super::super) fn create(&self, title: &str) -> io::Result<Draft> {
        self.create_reserved(title, new_uuid()?)
    }

    pub(in super::super) fn create_reserved(&self, title: &str, id: String) -> io::Result<Draft> {
        let (provider, dir, guard) = self.directory(true)?;
        guard.lock()?;
        // Count under the same lock as the rename. A damaged record still occupies its slot.
        let mut count = 0;
        for entry in fs::read_dir(&dir)? {
            let name = entry?.file_name();
            if name
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .is_some_and(uuid)
            {
                count += 1;
                if count >= MAX_DRAFTS {
                    return Err(io::Error::other("browser account has 100 drafts"));
                }
            }
        }
        let record = Record::pending(provider, title, id, SystemTime::now());
        match fs::symlink_metadata(dir.join(filename(&record.id)?)) {
            Ok(_) => return Err(conflict()),
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        save(&dir, &guard, &record)?;
        Ok(record.into_draft(
            provider,
            &self.target_binding,
            self.legacy_target_binding.as_deref(),
        ))
    }

    pub(super) fn update(&self, id: &str, change: Transition<'_>) -> io::Result<()> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.lock()?;
        let record = read_record(&dir, provider, id)?;
        // A task read and the original sender can observe the same proof together.
        if let Transition::Confirm {
            remote,
            message,
            target,
            binding,
        } = &change
            && record.state == DraftState::Admitted
            && record.zai_attempt.is_some()
            && record.raw_remote(provider) == Some(*remote)
            && record
                .native_input_message_id
                .as_deref()
                .or(record.native_message_id.as_deref())
                == Some(*message)
            && record.target_id.as_deref() == Some(*target)
            && record.target_binding.as_deref() == Some(*binding)
        {
            return Ok(());
        }
        home::save_transition(&dir, &guard, provider, record, change)
    }

    pub(in super::super) fn begin(&self, id: &str) -> io::Result<()> {
        let owner = match self.reset_owner.get() {
            Some(owner) => owner,
            None => {
                let token = new_uuid()?;
                self.reset_owner.get_or_init(|| token)
            }
        };
        self.update(id, Transition::Reserve(owner))
    }

    pub(in super::super) fn reset(&self, id: &str) -> io::Result<()> {
        let owner = self.reset_owner.get().ok_or_else(conflict)?;
        self.update(id, Transition::ResetBeforeClick(owner))
    }

    pub(in super::super) fn arm_zai(
        &self,
        draft: &str,
        input: &str,
        target: &str,
        ticket: &str,
    ) -> io::Result<()> {
        let owner = self.reset_owner.get().ok_or_else(conflict)?;
        if !uuid(ticket) || !valid_route(target) {
            return Err(invalid_record());
        }
        self.update(
            draft,
            Transition::ArmZai(
                owner,
                ZaiAttempt {
                    key_sha256: ZaiAttempt::key_digest(input),
                    ticket: ticket.into(),
                    target: target.into(),
                    binding: self.target_binding.clone(),
                },
            ),
        )
    }

    pub(in super::super) fn arm_chatgpt(
        &self,
        draft: &str,
        input: &str,
        text: &str,
        ticket: &str,
        target: &str,
        boundary: Vec<String>,
    ) -> io::Result<()> {
        let owner = self.reset_owner.get().ok_or_else(conflict)?;
        if !valid_message(input)
            || text.len() > 16_000
            || text.contains('\0')
            || !valid_route(ticket)
            || !valid_route(target)
            || boundary.len() > 180
            || boundary.iter().any(|id| !valid_route(id))
        {
            return Err(invalid_record());
        }
        self.update(
            draft,
            Transition::ArmChatGpt(
                owner,
                ChatGptAttempt {
                    input: input.into(),
                    text: text.into(),
                    ticket: Some(ticket.into()),
                    remote: None,
                    target: target.into(),
                    boundary,
                    binding: self.target_binding.clone(),
                },
            ),
        )
    }

    pub(in super::super) fn uncertain_chatgpt(&self, draft: &str, remote: &str) -> io::Result<()> {
        self.update(draft, Transition::MarkChatGptUncertain(remote))
    }

    pub(in super::super) fn uncertain(&self, id: &str) -> io::Result<()> {
        self.update(id, Transition::MarkUncertain)
    }

    // The next inventory read may be throttled or served by a different runner.
    pub(in super::super) fn remember_title(&self, id: &str, remote: &str, title: &str) -> io::Result<()> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.try_lock().map_err(io::Error::from)?;
        let mut record = read_record(&dir, provider, id)?;
        if record.raw_remote(provider) == Some(remote) && record.title != title {
            record.title = title.to_owned();
            record.validate(provider, id)?;
            save(&dir, &guard, &record)?;
        }
        Ok(())
    }

    /// Point a confirmed ChatGPT chat at the Herder tab that now shows it, so
    /// a later owner process attaches to it for status and sends.
    pub(in super::super) fn retarget(
        &self,
        id: &str,
        expected: &str,
        target_id: &str,
    ) -> io::Result<()> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.try_lock().map_err(io::Error::from)?;
        let record = read_record(&dir, provider, id)?;
        if record.target_id.as_deref() != Some(expected)
            || !record.target_binding.as_deref().is_some_and(|binding| {
                binding == self.target_binding
                    || self.legacy_target_binding.as_deref() == Some(binding)
            })
        {
            return Err(conflict());
        }
        save(
            &dir,
            &guard,
            &record.transition(provider, Transition::Retarget(target_id))?,
        )
    }

    pub(in super::super) fn bind(
        &self,
        id: &str,
        remote: &str,
        native_message: &str,
        target_id: &str,
    ) -> io::Result<()> {
        self.bind_checked(id, remote, native_message, target_id, None)
    }
    pub(in super::super) fn bind_checked(
        &self,
        id: &str,
        remote: &str,
        native_message: &str,
        target_id: &str,
        approval: Option<&str>,
    ) -> io::Result<()> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.lock()?;
        let record = read_record(&dir, provider, id)?;
        let attempt_binding = match provider {
            Provider::ChatGpt => record
                .chatgpt_attempt
                .as_ref()
                .map(|attempt| attempt.binding.as_str()),
            Provider::DeepSeek => None,
            Provider::Zai => record
                .zai_attempt
                .as_ref()
                .map(|attempt| attempt.binding.as_str()),
        };
        let binding = attempt_binding
            .filter(|binding| {
                *binding == self.target_binding
                    || self.legacy_target_binding.as_deref() == Some(*binding)
            })
            .unwrap_or(&self.target_binding)
            .to_owned();
        let attempt_matches = match provider {
            Provider::ChatGpt => record
                .chatgpt_attempt
                .as_ref()
                .is_some_and(|attempt| attempt.binding == binding),
            Provider::DeepSeek => true,
            Provider::Zai => record
                .zai_attempt
                .as_ref()
                .is_some_and(|attempt| attempt.binding == binding),
        };
        if record.state == DraftState::Admitted
            && attempt_matches
            && record.raw_remote(provider) == Some(remote)
            && record
                .native_input_message_id
                .as_deref()
                .or(record.native_message_id.as_deref())
                == Some(native_message)
            && record.target_id.as_deref() == Some(target_id)
            && record.target_binding.as_deref() == Some(binding.as_str())
        {
            return Ok(());
        }
        if record.extra.get("bindingApproval").and_then(|v| v.as_str()) != approval {
            return Err(conflict());
        }
        let updated = record.transition(
            provider,
            Transition::Confirm {
                remote,
                message: native_message,
                target: target_id,
                binding: &binding,
            },
        )?;
        save(&dir, &guard, &updated)
    }
}
