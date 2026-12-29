//! Provider keys that OpenCode keeps for the same user: the table `credential`
//! of its database, several per provider with one of them in use, and for an
//! older OpenCode `auth.json`, one entry per provider alias, as OpenChamber
//! reads it (https://github.com/btriapitsyn/openchamber, MIT). The keys are
//! returned to the caller and never logged or published.
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// One key of OpenCode under the name the owner gave it there.
#[derive(Clone, Debug, PartialEq)]
pub struct Stored {
    pub integration: String,
    pub label: String,
    pub key: String,
    /// OpenCode sends its requests with this one.
    pub active: bool,
}

/// Pure: the keys of a provider, those in use first, then in the order of
/// `aliases`; a key stored twice counts once.
pub fn pick(rows: &[Stored], aliases: &[&str]) -> Vec<Stored> {
    let place = |row: &Stored| aliases.iter().position(|alias| *alias == row.integration);
    let mut own: Vec<_> = rows.iter().filter(|row| place(row).is_some() && !row.key.is_empty()).cloned().collect();
    own.sort_by_key(|row| (!row.active, place(row)));
    let mut seen = std::collections::HashSet::new();
    own.retain(|row| seen.insert(row.key.clone()));
    own
}

fn stored(path: &Path) -> rusqlite::Result<Vec<Stored>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_millis(300))?;
    db.prepare("SELECT integration_id, label, value, active FROM credential ORDER BY time_created")?
        .query_map([], |r| {
            let value: Value = serde_json::from_str(&r.get::<_, String>(2)?).unwrap_or_default();
            Ok(Stored {
                integration: r.get(0)?,
                label: r.get::<_, Option<String>>(1)?.unwrap_or_default().trim().to_owned(),
                key: value["key"].as_str().unwrap_or_default().trim().to_owned(),
                active: r.get::<_, Option<i64>>(3)? == Some(1),
            })
        })?
        .collect()
}

/// Pure: the first usable key among `aliases`, in order. An API entry carries
/// `key`; an OAuth entry carries `access`.
pub fn key(auth: &Value, aliases: &[&str]) -> Option<String> {
    aliases.iter().find_map(|alias| {
        let entry = auth.get(*alias)?;
        entry
            .get("key")
            .or_else(|| entry.get("access"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_owned)
    })
}

/// The OpenCode aliases each quota adapter accepts, as OpenChamber names them.
pub fn aliases(provider: &str) -> &'static [&'static str] {
    match provider {
        "glm" => &["zai-coding-plan", "zai", "z.ai", "zhipuai-coding-plan"],
        "minimax" => &["minimax-coding-plan", "minimax"],
        "openrouter" => &["openrouter"],
        _ => &[],
    }
}

fn file(name: &str) -> Option<PathBuf> {
    data_dir(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME")).map(|p| p.join("opencode").join(name))
}

/// Effectful edge: every key OpenCode has for the provider, the one in use
/// first. `auth.json` speaks only where the database has nothing.
pub fn accounts(provider: &str, bounded: impl Fn(&Path) -> Option<Vec<u8>>) -> Vec<Stored> {
    let db = std::env::var_os("OPENCODE_DB_PATH").map(PathBuf::from).or_else(|| file("opencode.db"));
    let rows = db.filter(|path| path.is_file()).and_then(|path| stored(&path).ok()).unwrap_or_default();
    let found = pick(&rows, aliases(provider));
    if !found.is_empty() {
        return found;
    }
    let old = || key(&serde_json::from_slice(&bounded(&file("auth.json")?)?).ok()?, aliases(provider));
    old().map(|key| Stored { integration: provider.to_owned(), label: String::new(), key, active: true }).into_iter().collect()
}

/// Pure: XDG says an empty or relative `XDG_DATA_HOME` falls back to
/// `$HOME/.local/share`.
fn data_dir(xdg: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    xdg.map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.map(|h| PathBuf::from(h).join(".local/share")))
        .filter(|p| p.is_absolute())
}

/// The key OpenCode uses for the provider now.
pub fn read(provider: &str, bounded: impl Fn(&Path) -> Option<Vec<u8>>) -> Option<String> {
    accounts(provider, bounded).into_iter().next().map(|row| row.key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_key_of_a_provider_once_the_one_in_use_first() {
        let row = |integration: &str, label: &str, key: &str, active: bool| Stored { integration: integration.into(), label: label.into(), key: key.into(), active };
        let rows = [
            row("zhipuai-coding-plan", "copy", "k2", true),
            row("zai-coding-plan", "old", "k1", false),
            row("zai-coding-plan", "main", "k2", true),
            row("zai-coding-plan", "empty", "", false),
            row("minimax-coding-plan", "other", "k9", true),
            row("zai-coding-plan", "third", "k3", false),
        ];
        let labels: Vec<_> = pick(&rows, aliases("glm")).into_iter().map(|r| r.label).collect();
        assert_eq!(labels, ["main", "old", "third"]);
        assert!(pick(&rows, aliases("codex")).is_empty());
    }

    #[test]
    fn the_database_of_opencode_is_read_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE credential(id TEXT, integration_id TEXT, label TEXT, value TEXT, connector_id TEXT, method_id TEXT, active INTEGER, time_created INTEGER, time_updated INTEGER);
            INSERT INTO credential VALUES('1','zai-coding-plan',' Big ','{\"type\":\"key\",\"key\":\"k1\"}',NULL,NULL,1,1,1),
                ('2','mcp_x','m','{\"type\":\"oauth\",\"access\":\"t\"}',NULL,NULL,NULL,2,2);").unwrap();
        let rows = stored(&path).unwrap();
        assert_eq!((rows[0].label.as_str(), rows[0].key.as_str(), rows[0].active), ("Big", "k1", true));
        assert_eq!((rows[1].key.as_str(), rows[1].active), ("", false));
    }

    #[test]
    fn first_usable_alias_wins() {
        let auth = json!({
            "zai": {"type":"api","key":"second"},
            "zai-coding-plan": {"type":"api","key":"  "},
            "minimax-coding-plan": {"type":"oauth","access":"tok"},
            "openrouter": {"type":"api"}
        });
        assert_eq!(key(&auth, aliases("glm")).as_deref(), Some("second"));
        assert_eq!(key(&auth, aliases("minimax")).as_deref(), Some("tok"));
        assert_eq!(key(&auth, aliases("openrouter")), None);
        assert_eq!(key(&auth, aliases("codex")), None);
        assert_eq!(key(&json!([]), aliases("glm")), None);
    }

    #[test]
    fn empty_or_relative_xdg_falls_back_to_home() {
        let home = Some("/home/u".into());
        let want = Some(PathBuf::from("/home/u/.local/share"));
        assert_eq!(data_dir(Some("".into()), home.clone()), want);
        assert_eq!(data_dir(Some("rel".into()), home.clone()), want);
        assert_eq!(data_dir(None, home.clone()), want);
        assert_eq!(data_dir(Some("/x".into()), home), Some(PathBuf::from("/x")));
        assert_eq!(data_dir(None, Some("rel".into())), None);
    }
}
