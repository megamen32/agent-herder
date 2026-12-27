use super::{Action, Backend, Journal, Phase, Step, Store, decide, fs, io};
use crate::cli::launcher::PanelLauncher;

impl Journal {
    pub fn http_starting(&self) -> bool {
        self.phase == Phase::Starting
            && self.owner == Backend::Rust
            && self.pending.is_none()
            && self.http_start.as_ref().is_some_and(|(generation, id)| {
                *generation != 0 && *generation == self.generation && !id.is_empty()
            })
    }
}

pub(super) fn replacement(
    current: &Journal,
    expected: &Journal,
    acquisition: &str,
) -> io::Result<Journal> {
    let mut next = if current.http_starting()
        && current.http_start.as_ref().is_some_and(|(_, id)| id != acquisition)
    {
        let stopped = decide(current, expected, Action::Observe(Step::PanelExited))?;
        decide(&stopped, &stopped, Action::Start(Backend::Rust))?
    } else {
        decide(current, expected, Action::Start(Backend::Rust))?
    };
    next.http_start = Some((next.generation, acquisition.to_owned()));
    Ok(next)
}

impl Store {
    /// Keep the native writer fence with the binding. Publish the replacement
    /// and its provenance in one rename, with no intermediate Stopped journal.
    pub fn start_http(
        &self,
        expected: &Journal,
        launcher: &PanelLauncher,
    ) -> io::Result<(Journal, fs::File)> {
        let acquisition = launcher.acquisition_for(&self.dir)?;
        let writer = self.writer_lock()?;
        crate::application::lock_blip::try_lock(&writer).map_err(|error| match error {
            fs::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::WouldBlock),
            fs::TryLockError::Error(other) => other,
        })?;
        self.locked(|current| {
            let next = replacement(&current, expected, acquisition)?;
            self.save(&next)?;
            Ok((next, writer))
        })
    }
}
