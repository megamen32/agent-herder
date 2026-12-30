//! Only known argv at known locations are ours; a matching basename is not enough.
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Codex,
    Claude,
}

impl Profile {
    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
    pub fn directory(self, home: &Path) -> PathBuf {
        let (var, sub) = match self {
            Self::Codex => ("CODEX_HOME", ".codex"),
            Self::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
        };
        std::env::var_os(var)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(sub))
    }

    pub fn files(self, root: &Path) -> Vec<PathBuf> {
        match self {
            Self::Codex => vec![root.join("hooks.json")],
            Self::Claude => ["settings.json", "settings.local.json"]
                .map(|file| root.join(file))
                .into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Old {
    Account,
    Loop,
    Graphify,
    SharedSession,
}

/// Legacy commands use only words and double-quoted literal paths. Reject
/// expansion, operators, escape syntax and anything we can't recognise.
pub fn words(command: &str) -> Option<Vec<String>> {
    if command.contains(['$', ';', '&', '|', '>', '<', '\n', '\r', '\\', '`', '\'']) {
        return None;
    }
    let mut argv = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for ch in command.chars() {
        match ch {
            '"' => quoted = !quoted,
            c if c.is_ascii_whitespace() && !quoted => {
                if !word.is_empty() {
                    argv.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if quoted {
        return None;
    }
    if !word.is_empty() {
        argv.push(word);
    }
    Some(argv)
}

pub fn classify(argv: &[String], home: &Path, config: &Path) -> Option<Old> {
    let [first, second, rest @ ..] = argv else {
        return None;
    };
    match (first.as_str(), Path::new(second), rest) {
        ("python3", script, [])
            if (script == config.join("hooks/account-guard/account_guard.py")
                || script == home.join(".codex/hooks/account-guard/account_guard.py")) =>
        {
            Some(Old::Account)
        }
        ("python3", script, []) if script == home.join("opensource/traz/traz/loop_guard.py") => {
            Some(Old::Loop)
        }
        ("bash", script, [arg])
            if (script == config.join("hooks/shared_session_register.sh")
                || script == home.join(".claude/hooks/shared_session_register.sh")
                || script == home.join(".codex/hooks/shared_session_register.sh"))
                && matches!(arg.as_str(), "start" | "heart" | "end") =>
        {
            Some(Old::SharedSession)
        }
        (exe, action, rest)
            if Path::new(exe) == home.join(".local/bin/graphify")
                && matches!(
                    (action.to_str()?, rest),
                    ("hook-check", []) | ("hook-guard", [_])
                ) =>
        {
            Some(Old::Graphify)
        }
        _ => None,
    }
}

pub fn entries<'a>(
    doc: &'a Value,
    event: &str,
) -> impl Iterator<Item = (Option<&'a str>, &'a Value)> {
    doc["hooks"][event]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|group| {
            let matcher = group["matcher"]
                .as_str()
                .filter(|m| !m.is_empty() && *m != "*");
            group["hooks"]
                .as_array()
                .into_iter()
                .flatten()
                .map(move |hook| (matcher, hook))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_commands_are_exact_and_foreign_commands_stay() {
        let home = Path::new("/test with space");
        let conf = home.join(".codex");
        let argv =
            words("python3 \"/test with space/opensource/traz/traz/loop_guard.py\"").unwrap();
        assert_eq!(classify(&argv, home, &conf), Some(Old::Loop));
        let foreign = words("python3 /foreign/loop_guard.py").unwrap();
        assert_eq!(classify(&foreign, home, &conf), None);
        assert!(words("bash \"$HOME/cmd\"").is_none());
        assert_eq!(Profile::Codex.id(), "codex");
        assert_eq!(Profile::Claude.files(home).len(), 2);
        let doc = json!({"hooks":{"Stop":[{"matcher":"*","hooks":[{"type":"command"}]}]}});
        assert_eq!(entries(&doc, "Stop").next().unwrap().0, None);
    }
}
