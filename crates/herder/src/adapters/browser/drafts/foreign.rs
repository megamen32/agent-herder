//! A private, durable copy of a foreign home draft. No text in logs.
use super::*;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::adapters::browser) struct ForeignDraft {
    binding: String,
    key: String,
    pub text: String,
    sha256: String,
    prompt_sha256: String,
}

fn digest(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn valid(record: &ForeignDraft, key: &str, binding: &str) -> bool {
    record.key == key
        && record.binding == binding
        && !record.text.is_empty()
        && record.text.len() <= 128 * 1024
        && !record.text.contains(['\0', '\r'])
        && record.sha256 == digest(&record.text)
        && sha256_hex(&record.prompt_sha256)
}

impl ForeignDraft {
    pub(in crate::adapters::browser) fn matches_prompt(&self, prompt: &str) -> bool {
        self.prompt_sha256 == digest(prompt)
    }
}

// Atomic no-replace publication, without an nlink=2 crash window.
fn publish_noreplace(from: &std::path::Path, to: &std::path::Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let ret = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let ret = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return Err(io::Error::new(
        ErrorKind::Unsupported,
        "atomic no-replace unavailable",
    ));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

impl DraftStore {
    pub(in crate::adapters::browser) fn foreign_path(&self, key: &str) -> io::Result<PathBuf> {
        let (_, dir, _) = self.directory(false)?;
        Ok(dir.join(format!("foreign-draft-{}.json", digest(key))))
    }

    pub(in crate::adapters::browser) fn load_foreign(
        &self,
        key: &str,
    ) -> io::Result<Option<ForeignDraft>> {
        let path = self.foreign_path(key)?;
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.nlink() != 1
            || meta.mode() & 0o077 != 0
            || meta.len() > 1024 * 1024
        {
            return Err(invalid_record());
        }
        let record: ForeignDraft =
            serde_json::from_reader(file.take(1024 * 1024)).map_err(|_| invalid_record())?;
        if !valid(&record, key, &self.target_binding) {
            return Err(invalid_record());
        }
        Ok(Some(record))
    }

    fn foreign_memory(&self, key: &str, text: String, prompt: &str) -> ForeignDraft {
        ForeignDraft {
            binding: self.target_binding.clone(),
            key: key.into(),
            sha256: digest(&text),
            prompt_sha256: digest(prompt),
            text,
        }
    }

    // DOM readback is not proof of durable provider persistence. Move the
    // exact recovery file out of the active namespace, never delete it.
    // The archive is private, not replayed, and can be retrieved manually.
    pub(in crate::adapters::browser) fn archive_matching_foreign(
        &self,
        key: &str,
        copy: &ForeignDraft,
    ) -> io::Result<(PathBuf, bool)> {
        let saved = self.load_foreign(key)?.ok_or_else(invalid_record)?;
        if saved.sha256 != copy.sha256 || saved.prompt_sha256 != copy.prompt_sha256 {
            return Err(invalid_record());
        }
        let (_, dir, guard) = self.directory(false)?;
        let archive = dir.join(format!(
            "foreign-restored-{}-{}.json",
            digest(key),
            new_uuid()?
        ));
        publish_noreplace(&self.foreign_path(key)?, &archive)?;
        // Return the actual archive path even if directory sync fails;
        // reporting the obsolete active path would hide the recovery file.
        Ok((archive, guard.sync_all().is_ok()))
    }

    // Caller holds the home lease. create_new + fsync before any browser mutation,
    // and no replacement of an older unresolved copy.
    pub(in crate::adapters::browser) fn save_foreign(
        &self,
        key: &str,
        text: String,
        prompt: &str,
    ) -> io::Result<ForeignDraft> {
        let (_, dir, guard) = self.directory(false)?;
        let record = self.foreign_memory(key, text, prompt);
        if !valid(&record, key, &self.target_binding) {
            return Err(invalid_record());
        }
        let path = self.foreign_path(key)?;
        let temp = dir.join(format!(".{}.tmp", new_uuid()?));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let result = (|| {
            crate::json_file::to_writer(&mut file, &record).map_err(io::Error::other)?;
            file.sync_all()?;
            publish_noreplace(&temp, &path)?;
            guard.sync_all()
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result?;
        Ok(record)
    }
}

#[test]
fn record_validation_table() {
    assert_eq!(
        digest("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    for (key, binding, text, hash, expected) in [
        ("k", "b", "ёж\n—", digest("ёж\n—"), true),
        ("other", "b", "text", digest("text"), false),
        ("k", "wrong", "text", digest("text"), false),
        ("k", "b", "text", digest("changed"), false),
        ("k", "b", "", digest(""), false),
    ] {
        let record = ForeignDraft {
            key: key.into(),
            binding: binding.into(),
            text: text.into(),
            sha256: hash,
            prompt_sha256: digest("prompt"),
        };
        assert_eq!(valid(&record, "k", "b"), expected);
        for (prompt, matches) in [("prompt", true), ("changed", false)] {
            assert_eq!(record.matches_prompt(prompt), matches);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::adapters::browser) enum ForeignRecovery {
    Restore,
    RestoreConfirmed,
    Reconcile,
    Wait,
}

fn recovery_plan(state: DraftState, armed: bool) -> ForeignRecovery {
    match (state, armed) {
        (DraftState::Admitted, _) => ForeignRecovery::RestoreConfirmed,
        (DraftState::Sending, true) => ForeignRecovery::Reconcile,
        (DraftState::Uncertain, true) => ForeignRecovery::Wait,
        _ => ForeignRecovery::Restore,
    }
}

impl DraftStore {
    // Only called while the account's home lease is held. The raw record
    // distinguishes an actually unarmed attempt from a filtered foreign binding.
    pub(in crate::adapters::browser) fn foreign_recovery(
        &self,
        key: &str,
    ) -> io::Result<ForeignRecovery> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.lock_shared()?;
        let record = read_record(&dir, provider, key)?;
        Ok(recovery_plan(
            record.state,
            record.chatgpt_attempt.is_some(),
        ))
    }
}

#[test]
fn recovery_plan_table() {
    use DraftState::*;
    use ForeignRecovery::*;
    for (state, armed, expected) in [
        (Pending, false, Restore),
        (Sending, false, Restore),
        (Sending, true, Reconcile),
        (Uncertain, false, Restore),
        (Uncertain, true, Wait),
        (Admitted, true, RestoreConfirmed),
    ] {
        assert_eq!(recovery_plan(state, armed), expected);
    }
}

#[test]
fn durable_foreign_copy_is_private_and_survives_a_new_store() {
    let home = tempfile::tempdir().unwrap();
    let mut store = DraftStore::new(
        home.path(),
        "chatgpt",
        &"a".repeat(64),
        "endpoint",
        "node",
        "instance",
        "context",
    );
    store.root = home.path().join("browser-drafts");
    let key = store.create("test").unwrap().id;
    let lease = store.home_lease().unwrap();
    let saved = store
        .save_foreign(&key, "Кавычки «ёж» — …\nsecond".into(), "prompt")
        .unwrap();
    assert!(
        store
            .save_foreign(&key, "overwrite".into(), "prompt")
            .is_err()
    );
    let path = store.foreign_path(&key).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    drop(lease);
    let mut reopened = DraftStore::new(
        home.path(),
        "chatgpt",
        &"a".repeat(64),
        "endpoint",
        "node",
        "instance",
        "context",
    );
    reopened.root = home.path().join("browser-drafts");
    // A sibling test may fork a child that briefly inherits the released
    // flock until it execs, so tolerate a short WouldBlock.
    let _lease = (0..100)
        .find_map(|_| {
            reopened.home_lease().ok().or_else(|| {
                std::thread::sleep(std::time::Duration::from_millis(50));
                None
            })
        })
        .expect("home lease is released after drop");
    let copy = reopened.load_foreign(&key).unwrap().unwrap();
    assert_eq!(copy.text, saved.text);
    assert!(copy.matches_prompt("prompt"));
    assert_eq!(
        reopened.foreign_recovery(&key).unwrap(),
        ForeignRecovery::Restore
    );
    let wrong = reopened.foreign_memory(&key, "different".into(), "prompt");
    assert!(reopened.archive_matching_foreign(&key, &wrong).is_err());
    assert!(reopened.load_foreign(&key).unwrap().is_some());
    let (archive, synced) = reopened.archive_matching_foreign(&key, &copy).unwrap();
    assert!(synced);
    assert!(reopened.load_foreign(&key).unwrap().is_none());
    let meta = fs::metadata(&archive).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    let restored: ForeignDraft = serde_json::from_slice(&fs::read(&archive).unwrap()).unwrap();
    assert_eq!(restored.text, saved.text);
    assert!(restored.matches_prompt("prompt"));
    assert!(
        reopened
            .save_foreign(&key, "next".into(), "next prompt")
            .is_ok()
    );
    assert!(archive.is_file());
}
