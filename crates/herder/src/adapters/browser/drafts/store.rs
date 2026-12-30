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

/// One parsed record kept across `list()` calls; `mtime` and `size` re-validate it against the file.
struct Cached {
    mtime: SystemTime,
    size: u64,
    record: Record,
}

/// Parsed records per account directory, shared by every `DraftStore` of this process: `list()` opens
/// only the files whose mtime or size changed since the last pass (an account of ~1000 drafts was re-read
/// whole on every call). Writers never touch this cache: a save changes the file's mtime, which drops it.
fn record_cache() -> &'static Mutex<HashMap<PathBuf, HashMap<String, Cached>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, HashMap<String, Cached>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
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

    /// How long the record of a draft has not changed (its file's age); `None` when it cannot be told.
    pub(in super::super) fn idle_for(&self, id: &str) -> Option<std::time::Duration> {
        let (_, dir, _guard) = self.directory(false).ok()?;
        fs::metadata(dir.join(format!("{id}.json"))).ok()?.modified().ok()?.elapsed().ok()
    }

    /// Read only the local record, under its shared lock. Missing is unknown, not a send refusal.
    pub(in super::super) fn unknown_history(&self, id: &str) -> io::Result<bool> {
        let read: io::Result<bool> = (|| {
            let (provider, dir, guard) = self.directory(false)?;
            guard.lock_shared()?;
            let record = read_record(&dir, provider, id)?;
            let age = fs::metadata(dir.join(filename(id)?))?.modified()?.elapsed().ok();
            Ok(old_empty_pending(&record, age))
        })();
        match read {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
            other => other,
        }
    }

    /// Every record, the newest first. No window: recovery and the search by chat id read this list too, and a record
    /// outside a window would look like no record. A caller that shows the list cuts it itself.
    pub(in super::super) fn list(&self) -> io::Result<Vec<Draft>> {
        let (provider, dir, guard) = match self.directory(false) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        guard.lock_shared()?;
        // A stat per file instead of a read: the parsed record is reused while its mtime and size are unchanged.
        let mut cache = record_cache().lock().unwrap_or_else(|e| e.into_inner());
        let cached = cache.entry(dir.clone()).or_default();
        let mut newest = BTreeMap::new();
        let mut seen = HashSet::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(suffix) = name
                .to_str()
                .and_then(|s| s.strip_suffix(".json"))
                .filter(|s| uuid(s))
            else {
                continue;
            };
            let id = format!("draft:{suffix}");
            seen.insert(id.clone());
            let meta = entry.metadata().ok();
            let mtime = meta.as_ref().and_then(|m| m.modified().ok());
            let size = meta.as_ref().map_or(0, |m| m.len());
            let cached_hit = mtime.as_ref().is_some_and(|mtime| {
                cached
                    .get(&id)
                    .is_some_and(|hit| hit.mtime == *mtime && hit.size == size)
            });
            let record = if cached_hit {
                cached.get(&id).unwrap().record.clone()
            } else {
                match read_record(&dir, provider, &id) {
                    Err(e)
                        if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::NotFound)
                            || e.raw_os_error() == Some(libc::ELOOP) =>
                    {
                        continue;
                    }
                    result => {
                        let record = result?;
                        if let Some(mtime) = mtime {
                            cached.insert(
                                id.clone(),
                                Cached {
                                    mtime,
                                    size,
                                    record: record.clone(),
                                },
                            );
                        }
                        record
                    }
                }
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
        }
        cached.retain(|id, _| seen.contains(id));
        Ok(newest.into_values().rev().collect())
    }

    pub(in super::super) fn create(&self, title: &str) -> io::Result<Draft> {
        self.create_reserved(title, new_uuid()?)
    }

    pub(in super::super) fn create_reserved(&self, title: &str, id: String) -> io::Result<Draft> {
        let (provider, dir, guard) = self.directory(true)?;
        guard.lock()?;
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
            || !crate::domain::attachment::browser_message_fits(text)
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


// Pure: do not infer an empty record from an attempt filtered by a different binding.
fn old_empty_pending(record: &Record, age: Option<std::time::Duration>) -> bool {
    record.state == DraftState::Pending && record.remote_id.is_none()
        && record.chatgpt_attempt.is_none() && record.zai_attempt.is_none()
        && record.native_input_message_id.is_none() && record.native_message_id.is_none()
        && record.native_reservation.is_none() && record.target_id.is_none()
        && record.target_binding.is_none() && record.extra.is_empty()
        && age.is_some_and(|age| age.as_secs() > 24 * 3600)
}


#[test]
fn old_empty_pending_table_preserves_every_piece_of_send_evidence() {
    let age = std::time::Duration::from_secs(24 * 3600 + 1);
    let pending = || Record::pending(Provider::ChatGpt, "fixture",
        "00000000-0000-4000-8000-000000000001".into(), SystemTime::UNIX_EPOCH);
    assert!(old_empty_pending(&pending(), Some(age)));
    assert!(!old_empty_pending(&pending(), Some(age - std::time::Duration::from_secs(1))));
    assert!(!old_empty_pending(&pending(), None));
    let mut remote = pending(); remote.remote_id = Some("remote".into());
    let mut receipt = pending(); receipt.native_input_message_id = Some("input".into());
    let mut active = pending(); active.native_reservation = Some("in-flight".into());
    let mut legacy_text = pending(); legacy_text.extra.insert("text".into(), serde_json::json!("synthetic"));
    let mut uncertain = pending(); uncertain.state = DraftState::Uncertain;
    let mut target = pending(); target.target_id = Some("fixture-tab".into());
    let mut attempt = pending(); attempt.chatgpt_attempt = Some(ChatGptAttempt {input:"input".into(),text:"fixture".into(),ticket:None,remote:None,target:"tab".into(),boundary:vec![],binding:"old".into()});
    for record in [remote, receipt, active, legacy_text, uncertain, target, attempt] {
        assert!(!old_empty_pending(&record, Some(age)));
    }
}
