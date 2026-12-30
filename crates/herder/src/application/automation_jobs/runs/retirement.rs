use super::{fs, io, Index, Path};
use std::collections::{HashMap, HashSet};

// Keep the last checkpoint for each changing run until a barrier succeeds.
pub(in crate::application::automation_jobs) type Pending = HashMap<String, String>;

fn remove(path: &Path, digest: &str) -> bool {
    match fs::remove_file(path.with_extension(format!("run-{digest}"))) {
        Ok(()) => true,
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

impl Index {
    fn digests(&self) -> HashSet<&str> {
        self.jobs
            .iter()
            .map(|entry| entry.digest.as_str())
            .collect()
    }

    // Called under the file lock, after publishing this index. On ordered ext4
    // an unlink cannot commit ahead of the preceding index replacement.
    pub fn supersede(&self, path: &Path, old: &Index, pending: &mut Pending) {
        let current = self.digests();
        for entry in &old.jobs {
            if current.contains(entry.digest.as_str()) {
                continue;
            }
            let checkpoint = pending
                .entry(entry.id.clone())
                .or_insert_with(|| entry.digest.clone());
            if *checkpoint != entry.digest {
                remove(path, &entry.digest);
            }
        }
    }

    pub fn retire(&self, path: &Path, synced: &Pending, pending: &mut Pending) {
        let current = self.digests();
        pending.retain(|id, digest| {
            synced.get(id) != Some(digest)
                || (!current.contains(digest.as_str()) && !remove(path, digest))
        });
    }

    pub fn sweep(&self, path: &Path) -> io::Result<()> {
        let current = self.digests();
        let prefix = path.with_extension("run-");
        let prefix = prefix.file_name().unwrap().as_encoded_bytes();
        for file in fs::read_dir(path.parent().unwrap_or(Path::new(".")))? {
            let name = file?.file_name();
            let Some(suffix) = name.as_encoded_bytes().strip_prefix(prefix) else {
                continue;
            };
            if suffix.len() == 64 && suffix.iter().all(u8::is_ascii_hexdigit) {
                let digest = std::str::from_utf8(suffix).unwrap();
                if !current.contains(digest) {
                    remove(path, digest);
                }
            }
        }
        Ok(())
    }
}
