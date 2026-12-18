//! Provider keys that OpenCode keeps for the same user, as OpenChamber reads
//! them (https://github.com/btriapitsyn/openchamber, MIT): `auth.json` under
//! OpenCode's data directory, one entry per provider alias. Used only when
//! herder has no key of its own for the provider. The key is returned to the
//! caller and never logged or published.
use serde_json::Value;
use std::path::PathBuf;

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

fn file() -> Option<PathBuf> {
    data_dir(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))
        .map(|p| p.join("opencode/auth.json"))
}

/// Pure: XDG says an empty or relative `XDG_DATA_HOME` falls back to
/// `$HOME/.local/share`.
fn data_dir(xdg: Option<std::ffi::OsString>, home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    xdg.map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.map(|h| PathBuf::from(h).join(".local/share")))
        .filter(|p| p.is_absolute())
}

/// Effectful edge: read OpenCode's auth file through the bounded credential reader.
pub fn read(provider: &str, bounded: impl Fn(&std::path::Path) -> Option<Vec<u8>>) -> Option<String> {
    let auth: Value = serde_json::from_slice(&bounded(&file()?)?).ok()?;
    key(&auth, aliases(provider))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
