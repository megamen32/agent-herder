//! What herder knows and has tried, kept in one private file so that a restart
//! between the request and its answer never spends a second reset.
use super::{Reset, usage::Look};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub provider: String,
    pub label: String,
    /// The provider's own account id, when the sign-in does not tell it.
    pub owner: Option<String>,
    /// Last successful reading; 0 when there was none.
    pub read_at_ms: i64,
    /// No reading before this moment.
    pub retry_at_ms: i64,
    pub failing_since_ms: Option<i64>,
    pub failures: u32,
    pub failure: Option<String>,
    pub resets: Vec<Reset>,
    /// How much of the limits is used; looked up only while there is a reset.
    pub look: Look,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Unknown,
    Refused,
    Done,
    Gone,
}

impl State {
    pub fn settled(self) -> bool {
        matches!(self, Self::Done | Self::Gone)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Claim {
    pub state: State,
    pub last_at_ms: i64,
    /// When the reset it is about burns.
    pub expires_ms: i64,
    pub tries: u32,
    pub refusals: u32,
    pub manual: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Journal {
    pub accounts: BTreeMap<String, Account>,
    pub claims: BTreeMap<String, Claim>,
    /// Letters already sent, by key.
    pub told: BTreeMap<String, i64>,
}

pub fn path() -> Option<PathBuf> {
    std::env::var_os("AGENT_HERDER_LIMIT_RESETS_FILE").map(PathBuf::from).or_else(|| {
        Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state/agent-herder/limit-resets/journal.json"))
    })
}

/// A missing file is an empty journal; an unreadable one is an error, because
/// guessing that nothing was tried could spend a reset twice.
pub fn load(path: &Path) -> io::Result<Journal> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(io::Error::other),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Journal::default()),
        Err(error) => Err(error),
    }
}

pub fn save(path: &Path, journal: &Journal) -> io::Result<()> {
    let dir = path.parent().ok_or_else(|| io::Error::other("journal has no directory"))?;
    std::fs::create_dir_all(dir)?;
    // A temporary file is created with mode 0600 and replaces the old one whole.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(&serde_json::to_vec_pretty(journal)?)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    std::fs::File::open(dir)?.sync_all()
}

/// The quota lens: the last known resets and what is planned for them.
pub fn reading() -> Value {
    let settings = super::settings::load();
    match path().map(|path| load(&path)) {
        Some(Ok(journal)) => view(&journal, settings.enabled, settings.lead_ms),
        _ => json!({"enabled": settings.enabled, "error": "journal_unreadable"}),
    }
}

/// Pure: what the quota lens shows. Claim arguments stay out of it.
pub fn view(journal: &Journal, enabled: bool, lead_ms: i64) -> Value {
    let stamp = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).map(|at| at.to_rfc3339());
    let accounts: Vec<Value> = journal
        .accounts
        .iter()
        .map(|(id, account)| {
            let units = super::plan::units(id, &account.resets, lead_ms);
            json!({
                "provider": account.provider, "account": account.label,
                "read_at": (account.read_at_ms > 0).then(|| stamp(account.read_at_ms)).flatten(),
                "error": account.failure, "usage": account.look.usage, "usage_error": account.look.failure,
                "resets": units.iter().map(|unit| json!({
                    "window": unit.reset.window, "expires_at": stamp(unit.expires_ms),
                    "spend_at": enabled.then(|| stamp(unit.due_ms)).flatten(),
                    "attempt": journal.claims.get(&unit.key).map(|claim| json!({
                        "state": claim.state, "tries": claim.tries, "detail": claim.detail,
                    })),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({"enabled": enabled, "accounts": accounts})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_journal_is_an_error_and_a_missing_one_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("state/journal.json");
        assert_eq!(load(&file).unwrap(), Journal::default());
        let mut journal = Journal::default();
        journal.claims.insert("a".into(), Claim { tries: 2, ..Default::default() });
        save(&file, &journal).unwrap();
        assert_eq!(load(&file).unwrap(), journal);
        std::fs::write(&file, "{").unwrap();
        assert!(load(&file).is_err());
    }
}
