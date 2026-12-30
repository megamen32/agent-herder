//! Whose account a limit or a chat belongs to: the owner's own name for it,
//! else the name its store gives, and its e-mail where a provider or a store
//! says it. One file beside `channels/`, readable by the owner alone.
//! E-mails leave it only through the owner's own page (`accounts`): plan
//! rows, logs and tool answers carry names.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

const MAX_ALIAS: usize = 40;

/// E-mails by account, one map per source: a source that reads anew replaces
/// all it said before.
pub type Found = BTreeMap<String, String>;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Names {
    pub emails: BTreeMap<String, Found>,
    pub aliases: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    /// What the owner's name is kept under.
    pub id: String,
    /// The name from a store or a settings file.
    pub own: Option<String>,
    pub alias: Option<String>,
    pub email: Option<String>,
}

impl Account {
    /// What everybody may see.
    pub fn name(&self) -> Option<&str> {
        self.alias.as_deref().or(self.own.as_deref())
    }
}

pub fn email(text: &str) -> Option<String> {
    let text = text.trim();
    let (user, host) = text.split_once('@')?;
    (!user.is_empty() && host.contains('.') && text.len() <= 254 && !text.contains(char::is_whitespace)).then(|| text.to_owned())
}

/// The row of a plan reading under the names known for it. `known` is the
/// account's name in the settings of the proxy, which outlives its keys.
pub fn identify(names: &Names, provider: &str, row: &Value, known: Option<&str>) -> Account {
    let key = |field: &str| Some(format!("{provider}:{}", row[field].as_str()?));
    let own_key = key("backend_id").unwrap_or_else(|| format!("{provider}:{provider}"));
    let id = known.map_or_else(|| own_key.clone(), |name| format!("{provider}:{name}"));
    let mail = |key: String| names.emails.values().find_map(|found| found.get(&key).cloned());
    Account {
        own: known.or(row["name"].as_str()).map(str::to_owned),
        alias: names.aliases.get(&id).cloned(),
        email: mail(own_key).or_else(|| key("also").and_then(mail)),
        id,
    }
}

/// The owner's own name for an account; an empty one takes it away.
pub fn with_alias(mut names: Names, id: &str, alias: &str) -> Result<Names, &'static str> {
    let alias = alias.split_whitespace().collect::<Vec<_>>().join(" ");
    if id.is_empty() || id.len() > 128 || !id.contains(':') || id.contains(char::is_control) {
        return Err("Такого аккаунта нет.");
    }
    if alias.chars().count() > MAX_ALIAS {
        return Err("Имя длиннее 40 знаков.");
    }
    if alias.is_empty() {
        names.aliases.remove(id);
    } else {
        names.aliases.insert(id.to_owned(), alias);
    }
    Ok(names)
}

/// Nothing when the source says what it said before.
fn with_emails(names: &Names, source: &str, found: &Found) -> Option<Names> {
    if names.emails.get(source).unwrap_or(&Found::new()) == found {
        return None;
    }
    let mut names = names.clone();
    names.emails.insert(source.to_owned(), found.clone());
    Some(names)
}

/// The account a chat's instance is signed in with: the instance carries the
/// account's name as a part of its own, as in `chatgpt-maha-srv`.
pub fn of_instance<'a>(instance: &str, known: &'a [(String, i64)]) -> Option<&'a str> {
    known.iter().map(|(name, _)| name.as_str()).find(|name| instance.split('-').any(|part| part == *name))
}

/// Accounts of one provider read in two ways are the same when their weeks end
/// together; the row then says under which other id it is known.
pub fn linked(rows: &[Value], others: &[Value]) -> Vec<Value> {
    let week = |row: &Value| {
        row["windows"].as_array()?.iter().filter(|w| w["window"] != "session").filter_map(|w| w["reset_at"].as_i64()).max()
    };
    rows.iter()
        .map(|row| {
            let mut row = row.clone();
            let mut same = others.iter().filter(|o| week(&row).zip(week(o)).is_some_and(|(a, b)| (a - b).abs() <= 60));
            if let (Some(only), None) = (same.next(), same.next()) {
                row["also"] = only["backend_id"].clone();
            }
            row
        })
        .collect()
}

fn state() -> Option<PathBuf> {
    let store = super::coordination::channel_store::ChannelStore::from_env()?;
    Some(store.root().parent()?.to_owned())
}

fn path(state: &Path) -> PathBuf {
    state.join("account-names.json")
}

/// A missing or broken file is no names.
pub fn load(state: &Path) -> Names {
    std::fs::read(path(state)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// The names of the proxy's accounts with the ends of their weeks, and the
/// owner's own.
pub fn known() -> (Vec<(String, i64)>, Names) {
    state().map(|state| (super::limit_history::account_names(&state), load(&state))).unwrap_or_default()
}

/// Read, decide, write, under a lock: two processes read the plans.
pub fn update<E>(state: &Path, change: impl FnOnce(Names) -> Result<Option<Names>, E>) -> io::Result<Result<(), E>> {
    std::fs::create_dir_all(state)?;
    let lock = std::fs::File::create(state.join("account-names.lock"))?;
    lock.lock()?;
    Ok(match change(load(state)) {
        Err(refused) => Err(refused),
        Ok(None) => Ok(()),
        Ok(Some(names)) => {
            crate::adapters::worker_usage::save(&path(state), &json!(names));
            Ok(())
        }
    })
}

/// Keeps the e-mails a source has just read. A failure only leaves the old ones.
pub(crate) fn remember(source: &str, found: Found) {
    let Some(state) = state() else { return };
    if with_emails(&load(&state), source, &found).is_some() {
        let _ = update(&state, |names| Ok::<_, ()>(with_emails(&names, source, &found)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Names {
        Names {
            emails: BTreeMap::from([
                ("glm/direct".into(), Found::from([("glm:key-1".into(), "a@one.example".into())])),
                ("glm/router".into(), Found::from([("glm:omni-2".into(), "b@two.example".into())])),
                ("codex/direct".into(), Found::from([("codex:key-3".into(), "c@three.example".into())])),
            ]),
            aliases: BTreeMap::from([("codex:maha".into(), "Маха".into())]),
        }
    }

    #[test]
    fn a_row_finds_its_names_and_its_mail() {
        for (provider, row, known, id, name, mail) in [
            ("glm", json!({"backend_id":"key-1","name":"max"}), None, "glm:key-1", Some("max"), Some("a@one.example")),
            ("glm", json!({"backend_id":"key-2","also":"omni-2"}), None, "glm:key-2", None, Some("b@two.example")),
            ("codex", json!({"backend_id":"key-3"}), Some("maha"), "codex:maha", Some("Маха"), Some("c@three.example")),
            ("codex", json!({"backend_id":"key-4"}), Some("pro100"), "codex:pro100", Some("pro100"), None),
            ("claude", json!({}), None, "claude:claude", None, None),
        ] {
            let got = identify(&names(), provider, &row, known);
            assert_eq!((got.id.as_str(), got.name(), got.email.as_deref()), (id, name, mail));
        }
    }

    #[test]
    fn the_owner_names_and_unnames_an_account() {
        let named = with_alias(names(), "glm:key-1", "  Большой \n GLM ").unwrap();
        assert_eq!(named.aliases["glm:key-1"], "Большой GLM");
        assert!(with_alias(named, "glm:key-1", " ").unwrap().aliases.get("glm:key-1").is_none());
        assert!(with_alias(names(), "nothing", "x").is_err());
        assert!(with_alias(names(), "glm:key-1", &"я".repeat(41)).is_err());
    }

    #[test]
    fn a_source_replaces_only_its_own_mails() {
        let found = Found::from([("glm:key-9".into(), "n@nine.example".into())]);
        let after = with_emails(&names(), "glm/direct", &found).unwrap();
        assert_eq!((&after.emails["glm/direct"], after.emails.len()), (&found, 3));
        assert!(with_emails(&after, "glm/direct", &found).is_none());
        assert!(with_emails(&after, "minimax/direct", &Found::new()).is_none());
    }

    #[test]
    fn only_an_address_is_an_email() {
        assert_eq!(email(" me@mail.example "), Some("me@mail.example".into()));
        for text in ["Z.AI", "@mail.example", "me@local", "me and@mail.example"] {
            assert_eq!(email(text), None);
        }
    }

    #[test]
    fn a_chat_belongs_to_the_account_in_its_instance() {
        let known = [("maha".to_owned(), 0), ("pro100".to_owned(), 0)];
        for (instance, expected) in [("chatgpt-maha-srv", Some("maha")), ("chatgpt-pro100", Some("pro100")), ("chatgpt-mahal", None), ("opencode", None)] {
            assert_eq!(of_instance(instance, &known), expected);
        }
    }

    #[test]
    fn one_account_read_twice_is_linked_by_the_end_of_its_week() {
        let row = |id: &str, reset: i64| json!({"backend_id":id,"windows":[{"window":"session","reset_at":5},{"window":"CREDIT_LIMIT","reset_at":reset}]});
        let others = [row("omni-a", 1_000), row("omni-b", 9_000), row("omni-c", 9_030)];
        let also: Vec<_> = linked(&[row("a", 1_020), row("two fit", 9_010), row("none", 5_000), json!({"backend_id":"unread"})], &others).iter().map(|r| r["also"].clone()).collect();
        assert_eq!(also, [json!("omni-a"), Value::Null, Value::Null, Value::Null]);
    }

    #[test]
    fn names_are_kept_in_a_file_of_the_owner_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        update(dir.path(), |n| with_alias(n, "glm:key-1", "Мой").map(Some)).unwrap().unwrap();
        assert!(update(dir.path(), |n| with_alias(n, "x", "y").map(Some)).unwrap().is_err());
        assert_eq!(load(dir.path()).aliases["glm:key-1"], "Мой");
        assert_eq!(std::fs::metadata(path(dir.path())).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
