//! Edge of the session autostart settings: the `session-autostart.json` state
//! file that the Rust recovery reads from the autopilot state directory. Reads
//! are plain; writes hold an advisory lock and replace the file atomically with
//! mode 0600. The rules themselves are in `model`.
use super::model::{self, Failure, File};
use serde_json::Value;
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// The stored settings, or the environment defaults when no file exists yet.
pub(super) struct Loaded {
    pub file: File,
    pub persisted: bool,
}

pub(super) fn state_path() -> PathBuf {
    let dir = env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".local/state/agent-herder/autopilot-live")
        });
    dir.join("session-autostart.json")
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(super) fn now_iso() -> String {
    chrono::DateTime::<chrono::Utc>::from(SystemTime::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn env_lookup(key: &str) -> Option<String> {
    env::var(key).ok()
}

pub(super) fn load(path: &Path) -> Result<Loaded, Failure> {
    match fs::read(path) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes).map_err(|_| Failure::Unavailable)?;
            Ok(Loaded {
                file: model::parse_file(&env_lookup, &value)?,
                persisted: true,
            })
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Loaded {
            file: model::defaults(&env_lookup),
            persisted: false,
        }),
        Err(_) => Err(Failure::Unavailable),
    }
}

/// Reads the settings under the lock, applies `change`, and writes the result.
/// A refused change writes nothing.
pub(super) fn update(
    path: &Path,
    change: impl FnOnce(File) -> Result<File, Failure>,
) -> Result<File, Failure> {
    let parent = path.parent().ok_or(Failure::Unavailable)?;
    fs::create_dir_all(parent).map_err(|_| Failure::Unavailable)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path.with_extension("json.lock"))
        .map_err(|_| Failure::Unavailable)?;
    lock.lock().map_err(|_| Failure::Unavailable)?;
    let next = change(load(path)?.file)?;
    let mut bytes = serde_json::to_vec_pretty(&next).map_err(|_| Failure::Unavailable)?;
    bytes.push(b'\n');
    write_atomic(path, &bytes).map_err(|_| Failure::Unavailable)?;
    Ok(next)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temporary = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_the_limit_saves_its_previous_cutoff_with_the_new_value() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session-autostart.json");
        fs::write(&path, br#"{"version":8,"enabled":true,"sessions":[],"recoverWithinMinutes":60}"#).unwrap();
        let at = 10 * 60 * 60_000u64;
        update(&path, |file| {
            let previous = file.recover_within_minutes;
            let options = model::GlobalOptions {
                enabled: None, wait_for_quota: None, fallback_for_quota: None,
                recover_within_minutes: Some(90),
            };
            Ok(model::remember_expired(model::set_global(file, &options), previous, at))
        }).expect("write");
        let saved = load(&path).expect("read back").file;
        assert_eq!(saved.recover_within_minutes, 90);
        assert_eq!(saved.recover_expired_before_ms, Some(at - 60 * 60_000));
    }

    #[test]
    fn update_then_load_round_trips_under_a_private_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("session-autostart.json");
        let missing = load(&path).expect("defaults when absent");
        assert!(!missing.persisted);
        let saved = update(&path, |file| {
            Ok(model::set_global(
                file,
                &model::GlobalOptions {
                    enabled: Some(false),
                    wait_for_quota: None,
                    fallback_for_quota: None,
                    recover_within_minutes: None,
                },
            ))
        })
        .expect("write");
        assert!(!saved.enabled);
        let loaded = load(&path).expect("read back");
        assert!(loaded.persisted);
        assert!(!loaded.file.enabled);
    }
}
