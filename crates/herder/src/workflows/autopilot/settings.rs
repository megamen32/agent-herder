//! Autopilot settings: the `autopilot` section of the runtime settings document that the
//! operator already writes (`harness-runtime-settings.json`). `parse` is pure: it turns the
//! section into the enabled flag, the valid accounts and the warnings for everything it had to
//! skip. `load` and `document_path` are the only effects and sit at the process edge.
use super::{roles, tick_loop::Account};
use serde_json::Value;
use std::{io, path::PathBuf};

/// Key of the autopilot section inside the runtime settings document.
pub const SECTION: &str = "autopilot";
/// Same file the operator's runtime settings writer uses.
pub const FILE_NAME: &str = "harness-runtime-settings.json";

const FIELDS: [&str; 2] = ["enabled", "accounts"];
/// The longest model label the browser adapter takes.
const MODEL_BYTES: usize = 200;
const ACCOUNT_FIELDS: [&str; 9] = ["profile", "account", "worker", "summarizer", "leader", "callback", "instance", "mention", "model"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    pub accounts: Vec<Account>,
    /// One line per ignored field or skipped account. Unknown fields keep the account.
    pub warnings: Vec<String>,
}

/// Pure: `section` is the value under `autopilot` (or `Null` when absent). Anything malformed is
/// skipped with a warning; a broken section keeps autopilot off, never a crash.
pub fn parse(section: &Value) -> Settings {
    let Some(object) = section.as_object() else {
        let warnings = match section {
            Value::Null => vec![],
            _ => vec![format!("{SECTION} must be an object; autopilot stays off")],
        };
        return Settings { enabled: false, accounts: vec![], warnings };
    };
    let mut warnings = unknown_fields(object, &FIELDS, SECTION);
    let enabled = match object.get("enabled") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => {
            warnings.push(format!("{SECTION}.enabled must be a boolean; autopilot stays off"));
            false
        }
    };
    let entries = match object.get("accounts") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(items)) => items.as_slice(),
        Some(_) => {
            warnings.push(format!("{SECTION}.accounts must be an array; no chats are watched"));
            &[][..]
        }
    };
    let mut accounts: Vec<Account> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let label = format!("{SECTION}.accounts[{index}]");
        match account(entry, &label) {
            Ok((account, unknown)) => {
                warnings.extend(unknown);
                match accounts.iter().any(|kept| kept.profile == account.profile) {
                    false => accounts.push(account),
                    true => warnings.push(format!("{label}: profile {} is listed twice; skipped", account.profile)),
                }
            }
            Err(reason) => warnings.push(format!("{label}: {reason}; skipped")),
        }
    }
    Settings { enabled, accounts, warnings }
}

/// Pure: one account entry. Every role-bearing field must be a non-empty string, and the three
/// roles must differ. Returns the account and the warnings for unknown fields.
fn account(entry: &Value, label: &str) -> Result<(Account, Vec<String>), String> {
    let object = entry.as_object().ok_or("not an object")?;
    let text = |name: &str| -> Result<String, String> {
        object
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| format!("missing {name}"))
    };
    let callback = match object.get("callback") {
        None | Some(Value::Null) => None,
        Some(_) => Some(text("callback")?),
    };
    let instance = match object.get("instance") {
        None | Some(Value::Null) => None,
        Some(_) => Some(text("instance")?),
    };
    let (mention, mention_warning) = mention(object.get("mention"), instance.is_none(), label);
    let (model, model_warning) = model(object.get("model"), label);
    // A session-transport account (`instance`) reads herder sessions: its chats are the session refs and
    // its worker is the chat itself, so `account` and `worker` are not needed there.
    let (account_name, worker) = match instance {
        Some(_) => (object.get("account").and_then(Value::as_str).unwrap_or_default().trim().to_owned(), String::new()),
        None => (text("account")?, text("worker")?),
    };
    let account = Account {
        profile: text("profile")?,
        account: account_name,
        worker,
        summarizer: text("summarizer")?,
        leader: text("leader")?,
        callback,
        instance,
        mention,
        model,
    };
    let roles_ok = match account.instance {
        Some(_) => account.summarizer != account.leader,
        None => roles::roles_available(&account.reservation().roles(), &[]),
    };
    if !roles_ok {
        return Err("worker, summarizer and leader must be three distinct roles".into());
    }
    let warnings = unknown_fields(object, &ACCOUNT_FIELDS, label).into_iter().chain(mention_warning).chain(model_warning).collect();
    Ok((account, warnings))
}

/// Pure: an omitted app name defaults to GPT Admin for browser accounts only. An explicit null opts out.
/// Invalid names warn without discarding the account.
fn mention(value: Option<&Value>, browser_account: bool, label: &str) -> (Option<String>, Option<String>) {
    let Some(value) = value else {
        return (browser_account.then(|| "GPT Admin".to_owned()), None);
    };
    let name = value.as_str().map(|name| name.trim().trim_start_matches('@').trim());
    match name {
        Some(name) if !name.is_empty() && !name.contains(char::is_control) => (Some(name.to_owned()), None),
        _ if value.is_null() => (None, None),
        _ => (None, Some(format!("{label}: mention must be the name of an app; corrections go without it"))),
    }
}

/// Pure: the model label as the picker shows it, model and level. Anything else is ignored with a warning: the messages
/// then go out on herder's default model and the account stays.
fn model(value: Option<&Value>, label: &str) -> (Option<String>, Option<String>) {
    let value = value.unwrap_or(&Value::Null);
    match value.as_str().map(str::trim) {
        Some(name) if !name.is_empty() && name.len() <= MODEL_BYTES && !name.contains(char::is_control) => (Some(name.to_owned()), None),
        _ if value.is_null() => (None, None),
        _ => (None, Some(format!("{label}: model must be a label of the model picker; messages go out on the default model"))),
    }
}

/// Pure: a warning per field the code does not know. Unknown fields never change a decision.
fn unknown_fields(object: &serde_json::Map<String, Value>, known: &[&str], label: &str) -> Vec<String> {
    let mut names: Vec<&String> = object.keys().filter(|name| !known.contains(&name.as_str())).collect();
    names.sort();
    names.into_iter().map(|name| format!("{label}: unknown field {name} ignored")).collect()
}

/// Edge: where the runtime settings document lives. The precedence matches the operator writer:
/// an explicit runtime path, then the autopilot state directory, then the default state home.
pub fn document_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AGENT_HERDER_RUNTIME_SETTINGS_PATH") {
        return Some(PathBuf::from(path));
    }
    let dir = match std::env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".local/state/agent-herder/autopilot-live"),
    };
    Some(dir.join(FILE_NAME))
}

/// Edge: a section of the file. A missing file means no section; a corrupt file is an error
/// so the tick reports it instead of silently changing what is watched.
pub fn read_section(path: &std::path::Path, section: &str) -> io::Result<Value> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Value::Null),
        Err(error) => return Err(error),
    };
    let document: Value = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
    Ok(document.get(section).cloned().unwrap_or(Value::Null))
}

/// Edge: parsed settings from the current document. No document path means autopilot is off.
pub fn load() -> Result<Settings, String> {
    let Some(path) = document_path() else { return Ok(Settings::default()) };
    read_section(&path, SECTION).map(|section| parse(&section)).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn account_json(profile: &str) -> Value {
        json!({"profile": profile, "account": "a1", "worker": "w", "summarizer": "s", "leader": "l"})
    }

    #[test]
    fn autopilot_settings_section_table() {
        // (section, enabled, accounts kept, warnings)
        let cases: Vec<(Value, bool, usize, usize)> = vec![
            (Value::Null, false, 0, 0),
            (json!("text"), false, 0, 1),
            (json!({}), false, 0, 0),
            (json!({"enabled": true}), true, 0, 0),
            (json!({"enabled": "yes"}), false, 0, 1),
            (json!({"enabled": true, "accounts": [account_json("p1")]}), true, 1, 0),
            (json!({"enabled": true, "accounts": {}}), true, 0, 1),
            (json!({"enabled": true, "accounts": [account_json("p1")], "extra": 1}), true, 1, 1),
            (json!({"enabled": true, "accounts": [{"profile": "p1", "account": "a1", "worker": "w", "summarizer": "s"}]}), true, 0, 1),
            (json!({"enabled": true, "accounts": [{"profile": " ", "account": "a", "worker": "w", "summarizer": "s", "leader": "l"}]}), true, 0, 1),
            (json!({"enabled": true, "accounts": [{"profile": "p", "account": "a", "worker": "w", "summarizer": "w", "leader": "l"}]}), true, 0, 1),
            (json!({"enabled": true, "accounts": ["text"]}), true, 0, 1),
            (json!({"enabled": true, "accounts": [account_json("p1"), account_json("p1")]}), true, 1, 1),
            (json!({"enabled": true, "accounts": [account_json("p1"), account_json("p2")]}), true, 2, 0),
        ];
        for (section, enabled, kept, warnings) in cases {
            let parsed = parse(&section);
            assert_eq!(parsed.enabled, enabled, "{section}");
            assert_eq!(parsed.accounts.len(), kept, "{section}");
            assert_eq!(parsed.warnings.len(), warnings, "{section} -> {:?}", parsed.warnings);
        }
    }

    #[test]
    fn autopilot_settings_callback_is_optional_and_trimmed() {
        let with = json!({"enabled": true, "accounts": [{"profile": "p", "account": "a", "worker": "w", "summarizer": "s", "leader": "l", "callback": " thread-1 "}]});
        assert_eq!(parse(&with).accounts[0].callback.as_deref(), Some("thread-1"));
        let blank = json!({"enabled": true, "accounts": [{"profile": "p", "account": "a", "worker": "w", "summarizer": "s", "leader": "l", "callback": "  "}]});
        let parsed = parse(&blank);
        assert!(parsed.accounts.is_empty());
        assert_eq!(parsed.warnings.len(), 1);
    }

    #[test]
    fn omitted_mention_defaults_only_for_chatgpt_browser_accounts() {
        let browser = account_json("browser");
        let mut session = account_json("session");
        session["instance"] = json!("claude");
        let parsed = parse(&json!({"enabled": true, "accounts": [browser, session]}));
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(parsed.accounts[0].mention.as_deref(), Some("GPT Admin"));
        assert_eq!(parsed.accounts[1].mention, None);
    }

    #[test]
    fn autopilot_settings_mention_table() {
        for (value, name, warnings) in [
            (Value::Null, None, 0),
            (json!("gptadmin"), Some("gptadmin"), 0),
            (json!(" @GPT Admin "), Some("GPT Admin"), 0),
            (json!("@"), None, 1),
            (json!(""), None, 1),
            (json!("a\nb"), None, 1),
            (json!(7), None, 1),
        ] {
            let mut entry = account_json("p");
            entry["mention"] = value.clone();
            let parsed = parse(&json!({"enabled": true, "accounts": [entry]}));
            assert_eq!(parsed.accounts.len(), 1, "{value}: the account stays");
            assert_eq!((parsed.accounts[0].mention.as_deref(), parsed.warnings.len()), (name, warnings), "{value}");
        }
    }

    #[test]
    fn autopilot_settings_model_table() {
        let long = "x".repeat(201);
        for (value, model, warnings) in [
            (Value::Null, None, 0),
            (json!(" 6.2 Sol Medium "), Some("6.2 Sol Medium"), 0),
            (json!(""), None, 1),
            (json!(long), None, 1),
            (json!("a\nb"), None, 1),
            (json!(7), None, 1),
        ] {
            let mut entry = account_json("p");
            entry["model"] = value.clone();
            let parsed = parse(&json!({"enabled": true, "accounts": [entry]}));
            assert_eq!(parsed.accounts.len(), 1, "{value}: the account stays");
            assert_eq!((parsed.accounts[0].model.as_deref(), parsed.warnings.len()), (model, warnings), "{value}");
        }
    }

    #[test]
    fn autopilot_settings_instance_account_needs_no_account_or_worker() {
        let session = json!({"profile": "oc", "instance": "opencode-noticeplace-local", "summarizer": "session:sum", "leader": "session:lead"});
        let parsed = parse(&json!({"enabled": true, "accounts": [session]}));
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(parsed.accounts.len(), 1);
        assert_eq!(parsed.accounts[0].instance.as_deref(), Some("opencode-noticeplace-local"));
        assert_eq!(parsed.accounts[0].worker, "");
        // A browser account keeps its required account and worker.
        let browser = json!({"profile": "p", "summarizer": "s", "leader": "l"});
        assert_eq!(parse(&json!({"enabled": true, "accounts": [browser]})).accounts.len(), 0);
        // The three roles of a session account must still differ between summarizer and leader.
        let same = json!({"profile": "oc", "instance": "i", "summarizer": "session:x", "leader": "session:x"});
        let parsed = parse(&json!({"enabled": true, "accounts": [same]}));
        assert!(parsed.accounts.is_empty());
        assert_eq!(parsed.warnings.len(), 1);
        // A blank instance is an error, not a browser account.
        let blank = json!({"profile": "oc", "instance": " ", "summarizer": "a", "leader": "b", "account": "x", "worker": "w"});
        let parsed = parse(&json!({"enabled": true, "accounts": [blank]}));
        assert!(parsed.accounts.is_empty());
        assert_eq!(parsed.warnings.len(), 1);
    }

    #[test]
    fn autopilot_settings_read_section_absent_and_present() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(FILE_NAME);
        assert_eq!(read_section(&path, SECTION).unwrap(), Value::Null);
        std::fs::write(&path, r#"{"version":1,"pollingEnabled":true,"autopilot":{"enabled":true}}"#).unwrap();
        assert_eq!(read_section(&path, SECTION).unwrap(), json!({"enabled": true}));
        std::fs::write(&path, "not json").unwrap();
        assert!(read_section(&path, SECTION).is_err());
    }
}
