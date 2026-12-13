use super::drafts::owned_directory;
use std::{collections::BTreeMap, fs::{File, OpenOptions}, io::{self, Read, Write}, os::unix::fs::{MetadataExt, OpenOptionsExt}, path::{Path, PathBuf}};

pub(super) struct TabMemory {
    dir: PathBuf,
    binding: String,
}

impl TabMemory {
    pub(super) fn new(home: &Path, account: &str, binding: String) -> Self {
        Self { dir: home.join(".local/state/agent-herder/browser-chat-drafts/chatgpt").join(account), binding }
    }

    fn directory(&self, create: bool) -> io::Result<File> {
        owned_directory(&self.dir, create, 0o077)
    }

    fn read(&self) -> io::Result<BTreeMap<String, u64>> {
        let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(self.dir.join(format!("tabs-{}.json", self.binding))) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(error) => return Err(error),
        };
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 || meta.len() > 65536 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "untrusted tab memory"));
        }
        let mut bytes = Vec::new();
        file.take(65537).read_to_end(&mut bytes)?;
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }

    pub(super) fn remembered_tab(&self, route: &str) -> io::Result<Option<u64>> {
        let guard = match self.directory(false) {
            Ok(guard) => guard,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        guard.lock_shared()?;
        Ok(self.read()?.get(route).copied())
    }

    pub(super) fn remember_tab(&self, route: &str, tab: u64) -> io::Result<()> {
        let guard = self.directory(true)?;
        guard.lock()?;
        let mut entries = self.read()?;
        entries.insert(route.to_owned(), tab);
        let bytes = serde_json::to_vec(&entries).map_err(io::Error::other)?;
        if bytes.len() > 65536 { return Err(io::Error::other("tab memory too large")); }
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(self.dir.join(format!("tabs-{}.json", self.binding))).map_err(io::Error::other)?;
        guard.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_binding_memory_survives_reopen_and_keeps_routes_separate() {
        let home = tempfile::tempdir().unwrap();
        let store = TabMemory::new(home.path(), &"a".repeat(64), "binding".into());
        assert_eq!(store.remembered_tab("anchor").unwrap(), None);
        store.remember_tab("anchor", 9).unwrap();
        store.remember_tab("conversation/a", 3).unwrap();
        let reopened = TabMemory::new(home.path(), &"a".repeat(64), "binding".into());
        assert_eq!(reopened.remembered_tab("anchor").unwrap(), Some(9));
        assert_eq!(reopened.remembered_tab("conversation/a").unwrap(), Some(3));
        let other = TabMemory::new(home.path(), &"a".repeat(64), "other".into());
        assert_eq!(other.remembered_tab("anchor").unwrap(), None);
    }
}
