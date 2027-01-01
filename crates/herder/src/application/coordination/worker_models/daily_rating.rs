//! Daily, last-good cache shared by model rating adapters. A failed refresh
//! records a problem without changing the last good data or its date.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{fs, io, path::Path};

const DAY: u64 = 86_400;
pub(super) const CHECKING: &str = "Обновление не завершено.";

#[derive(Serialize, Deserialize)]
pub(super) struct Daily<T> {
    pub checked_at: u64,
    pub good: Option<T>,
    pub problem: Option<String>,
}

impl<T> Default for Daily<T> {
    fn default() -> Self {
        Self { checked_at: 0, good: None, problem: None }
    }
}

impl<T> Daily<T> {
    pub fn due(&self, now: u64) -> bool {
        self.checked_at == 0 || now < self.checked_at || now - self.checked_at >= DAY
    }

    pub fn finish(&mut self, result: Result<T, String>) {
        match result {
            Ok(good) => {
                self.good = Some(good);
                self.problem = None;
            }
            Err(problem) => self.problem = Some(problem),
        }
    }
}

pub(super) fn read<T: DeserializeOwned>(path: &Path) -> io::Result<Daily<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Daily::default()),
        Err(error) => Err(error),
    }
}

pub(super) fn write<T: Serialize>(path: &Path, cache: &Daily<T>) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut temp, cache)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_at_most_daily_even_after_failure() {
        let mut cache = Daily::default();
        assert!(cache.due(123));
        cache.checked_at = 123;
        cache.finish(Ok("last good"));
        cache.finish(Err("offline".into()));
        assert_eq!(cache.good, Some("last good"));
        assert_eq!(cache.problem.as_deref(), Some("offline"));
        assert!(!cache.due(123 + DAY - 1));
        assert!(cache.due(123 + DAY));
        assert!(cache.due(122));
        cache.finish(Ok("new"));
        assert_eq!(cache.good, Some("new"));
        assert_eq!(cache.problem, None);
    }
}
