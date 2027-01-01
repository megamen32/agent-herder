//! Keep the small per-instance outage record independently of archived workflow runs.
use super::JobRegistry;
use crate::workflows::owner_outage::{Observation, Outages};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};

impl JobRegistry {
    pub(crate) fn owner_outages(&self) -> io::Result<Outages> {
        match fs::read(self.path.with_extension("owner-outages.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Outages::default()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn observe_owner_start(&self, event: Observation) -> io::Result<()> {
        let path = self.path.with_extension("owner-outages.json");
        if event.reason.is_none() && !path.try_exists()? {
            return Ok(());
        }
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false)
            .open(self.path.with_extension("owner-outages.lock"))?;
        lock.lock()?;
        let mut state = self.owner_outages()?;
        if state.observe(event) {
            let temporary = self.path.with_extension("owner-outages.tmp");
            let mut opts = OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            let mut file = opts.open(&temporary)?;
            file.write_all(&serde_json::to_vec(&state).map_err(io::Error::other)?)?;
            file.sync_all()?;
            fs::rename(temporary, &path)?;
            #[cfg(unix)]
            File::open(path.parent().unwrap_or(std::path::Path::new(".")))?.sync_all()?;
        }
        Ok(())
    }
}
