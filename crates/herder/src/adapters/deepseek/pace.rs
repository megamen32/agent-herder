//! One rolling budget per account. Reserve before the browser effect, including uncertain presses.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs, io,
    num::NonZeroU32,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Limits {
    minute: NonZeroU32,
    hour: NonZeroU32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            minute: NonZeroU32::new(4).unwrap(),
            hour: NonZeroU32::new(40).unwrap(),
        }
    }
}

pub fn settings(home: &Path) -> PathBuf {
    home.join(".local/state/agent-herder/deepseek-pace.json")
}

pub fn read(path: &Path) -> io::Result<Limits> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Limits::default()),
        Err(e) => Err(e),
    }
}

pub fn save(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut tmp, value)?;
    tmp.persist(path)?;
    Ok(())
}

fn until(times: &[u64], now: u64, limits: Limits) -> Option<u64> {
    [(limits.minute, 60_000), (limits.hour, 3_600_000)]
        .into_iter()
        .filter_map(|(count, window)| {
            times
                .iter()
                .rev()
                .nth(count.get() as usize - 1)
                .map(|at| at.saturating_add(window))
        })
        .filter(|at| *at > now)
        .max()
}

pub(crate) fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) fn path(account: &str) -> io::Result<PathBuf> {
    super::valid_scope(account).map_err(|_| io::ErrorKind::InvalidInput)?;
    let home = std::env::var_os("HOME").ok_or(io::ErrorKind::NotFound)?;
    Ok(settings(Path::new(&home)).with_file_name(format!("deepseek-{account}.json")))
}

// Keep each account's owner setting separate when a runner serves more than one profile.
static LIVE: std::sync::LazyLock<std::sync::RwLock<HashMap<String, Limits>>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(HashMap::new()));

fn limits_for(account: &str, configured: &HashMap<String, Limits>) -> Limits {
    configured.get(account).copied().unwrap_or_default()
}

fn live_limits(account: &str) -> io::Result<Limits> {
    let configured = LIVE
        .read()
        .map_err(|_| io::Error::other("pace settings lock poisoned"))?;
    Ok(limits_for(account, &configured))
}

pub(crate) fn configure(account: &str, value: &serde_json::Value) -> io::Result<()> {
    super::valid_scope(account).map_err(|_| io::ErrorKind::InvalidInput)?;
    let limits = serde_json::from_value(value.clone())?;
    LIVE.write()
        .map_err(|_| io::ErrorKind::Other)?
        .insert(account.to_owned(), limits);
    Ok(())
}

pub(super) fn reserve(account: &str) -> io::Result<Option<u64>> {
    let path = path(account)?;
    fs::create_dir_all(path.parent().unwrap())?;
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open(path.with_extension("lock"))?;
    lock.try_lock().map_err(io::Error::other)?;
    let limits = live_limits(account)?;
    let mut times: Vec<u64> = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let now = now();
    times.retain(|at| now.saturating_sub(*at) < 3_600_000);
    times.sort_unstable();
    let wait = until(&times, now, limits);
    if wait.is_none() {
        // The bridge posts the result shortly after Enter. Keep a margin for its delayed key event.
        times.push(now.saturating_add(1_000));
        save(&path, &times)?;
    }
    Ok(wait)
}

pub(crate) fn current_until(account: &str) -> io::Result<Option<u64>> {
    let path = path(account)?;
    let limits = live_limits(account)?;
    let times: Vec<u64> = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let now = now();
    Ok(until(&times, now, limits))
}

#[test]
fn configured_limits_are_isolated_per_account() {
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let configured = std::collections::HashMap::from([
        (
            a.clone(),
            Limits {
                minute: NonZeroU32::new(1).unwrap(),
                hour: NonZeroU32::new(10).unwrap(),
            },
        ),
        (
            b.clone(),
            Limits {
                minute: NonZeroU32::new(2).unwrap(),
                hour: NonZeroU32::new(20).unwrap(),
            },
        ),
    ]);

    assert_eq!(limits_for(&a, &configured).minute.get(), 1);
    assert_eq!(limits_for(&b, &configured).minute.get(), 2);
    assert_eq!(limits_for(&"c".repeat(64), &configured), Limits::default());
}

#[test]
fn rolling_windows_and_lowered_limits() {
    for (times, minute, hour, expected) in [
        (vec![], 4, 40, None),
        (vec![40000], 1, 40, None),
        (vec![40001, 70000, 80000], 2, 40, Some(130000)),
        (vec![40001, 70000, 80000], 4, 40, None),
        (vec![1, 2, 90000], 1, 2, Some(3600002)),
    ] {
        let limits = Limits {
            minute: NonZeroU32::new(minute).unwrap(),
            hour: NonZeroU32::new(hour).unwrap(),
        };
        assert_eq!(until(&times, 100000, limits), expected);
    }
}
