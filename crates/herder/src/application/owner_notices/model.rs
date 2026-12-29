//! What a notice is and what the owner set. Pure data and pure helpers:
//! no clock, no disk, no channel names.
use crate::application::started_by::By;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Question,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Open,
    Answered,
    Closed,
}

/// Who started the session the notice is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Whose {
    Owner,
    Agent,
    Unknown,
}

impl From<By> for Whose {
    fn from(by: By) -> Self {
        match by {
            By::Owner => Self::Owner,
            By::Agent => Self::Agent,
            By::Unknown => Self::Unknown,
        }
    }
}

/// One way to continue a finished session, offered on the page a tap opens.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    pub text: String,
}

/// One notice. The source knows nothing of channels: a channel reads these.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notice {
    pub id: String,
    pub kind: Kind,
    /// The session's `session_ref`.
    pub session: String,
    pub title: String,
    pub text: String,
    /// Where a tap leads, a path inside herder's page.
    pub address: String,
    /// Seconds since the epoch: when it was asked or when the turn ended.
    pub at: i64,
    pub state: State,
    pub whose: Whose,
    /// Several chats share a name: the project tells them apart.
    #[serde(default)]
    pub project: Option<String>,
    /// When it rings on the channels; `None` means it only stands on the page.
    #[serde(default)]
    pub ring_at: Option<i64>,
    #[serde(default)]
    pub options: Vec<Choice>,
    /// The option the owner chose, delivered once.
    #[serde(default)]
    pub chosen: Option<usize>,
}

pub const TITLE_CHARS: usize = 120;
pub const LINE_CHARS: usize = 200;
pub const UNKNOWN_MARK: &str = "Чья сессия, неизвестно";
pub const ALREADY_ANSWERED: &str = "Уже отвечено";

/// The first non-empty line, at most `limit` characters, control characters
/// turned into spaces. An item's whole text becomes its short title this way.
pub fn first_line(text: &str, limit: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let clean: String = line
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if clean.chars().count() <= limit {
        return clean;
    }
    let mut out: String = clean.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// What the owner set on the settings page. Read on every look, so a change
/// needs no restart. A missing or broken field takes its default.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Questions ring.
    pub questions: bool,
    /// Ends of the owner's sessions ring.
    pub finished: bool,
    /// A question of an agent's session rings after this many minutes.
    pub agent_minutes: u32,
    /// A finished turn must be quiet this long before it rings.
    pub quiet_minutes: u32,
    /// Instances whose sessions never give an end notice: their app notifies.
    pub finished_without: Vec<String>,
    /// Channel name -> on. A channel not listed is on.
    pub channels: BTreeMap<String, bool>,
    /// How long an end notice may wait for the summary and options.
    pub extra_wait_seconds: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            questions: true,
            finished: true,
            agent_minutes: 60,
            quiet_minutes: 3,
            finished_without: vec!["claude-web".to_owned()],
            channels: BTreeMap::new(),
            extra_wait_seconds: 0,
        }
    }
}

impl Settings {
    /// Lenient: broken text gives the defaults, never an error that would
    /// silence every notice.
    pub fn parse(text: &str) -> Self {
        serde_json::from_str(text).unwrap_or_default()
    }
    pub fn channel_on(&self, name: &str) -> bool {
        self.channels.get(name).copied().unwrap_or(true)
    }
    pub fn silent_instance(&self, instance: &str) -> bool {
        self.finished_without.iter().any(|i| i == instance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_line_table() {
        let long = "а".repeat(130);
        for (case, text, want) in [
            ("plain", "Ship it?", "Ship it?".to_owned()),
            (
                "first non-empty line",
                "\n\n  Title line  \nrest of the item",
                "Title line".to_owned(),
            ),
            (
                "cut to 120 with an ellipsis",
                long.as_str(),
                format!("{}…", "а".repeat(119)),
            ),
            ("empty", "", String::new()),
            ("tabs become spaces", "a\tb", "a b".to_owned()),
        ] {
            assert_eq!(first_line(text, TITLE_CHARS), want, "{case}");
        }
    }

    #[test]
    fn settings_defaults_partial_and_broken() {
        let d = Settings::default();
        assert_eq!((d.agent_minutes, d.quiet_minutes), (60, 3));
        assert_eq!(d.finished_without, vec!["claude-web".to_owned()]);
        for (case, text, want) in [
            ("empty object", "{}", d.clone()),
            ("broken text", "{not json", d.clone()),
            (
                "one field",
                r#"{"quiet_minutes":5}"#,
                Settings {
                    quiet_minutes: 5,
                    ..d.clone()
                },
            ),
            (
                "channel off",
                r#"{"channels":{"telegram":false}}"#,
                Settings {
                    channels: [("telegram".to_owned(), false)].into(),
                    ..d.clone()
                },
            ),
        ] {
            assert_eq!(Settings::parse(text), want, "{case}");
        }
        let s = Settings::parse(r#"{"channels":{"telegram":false}}"#);
        assert!(!s.channel_on("telegram"));
        assert!(s.channel_on("web_push"));
        assert!(s.silent_instance("claude-web"));
        assert!(!s.silent_instance("codex-local"));
    }
}
