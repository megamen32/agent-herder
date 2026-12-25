//! Secrets recognised by their look, for keys that are in no store.

use regex::bytes::Regex;
use std::collections::BTreeSet;

/// Where the end of a key needs a look at the next character, the key itself is in the first group.
const RULES: &[(&str, &str)] = &[
    ("Telegram bot token", r"\b([0-9]{8,10}:AA[A-Za-z0-9_-]{33})(?:[^A-Za-z0-9_-]|$)"),
    ("GitHub token", r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{60,})"),
    ("OpenAI key", r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{16,}T3BlbkFJ[A-Za-z0-9_-]{16,}"),
    ("Anthropic key", r"\bsk-ant-[a-z0-9]+-[A-Za-z0-9_-]{80,}"),
    ("Google API key", r"\b(AIza[A-Za-z0-9_-]{35})(?:[^A-Za-z0-9_-]|$)"),
    ("AWS access key", r"\bAKIA[A-Z2-7]{16}\b"),
    ("Slack token", r"\bxox[abprs]-[0-9]{8,}-[A-Za-z0-9-]{20,}"),
    ("Yandex Cloud key", r"\b(AQVN[A-Za-z0-9_-]{35,38})(?:[^A-Za-z0-9_-]|$)"),
    ("PyPI token", r"\bpypi-AgEIcHlwaS5vcmc[A-Za-z0-9_-]{50,}"),
    ("private key", r"-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----\s+[A-Za-z0-9+/=\s]{100,}"),
];

pub struct Shapes(Vec<(&'static str, Regex)>);

impl Default for Shapes {
    fn default() -> Self {
        Self(RULES.iter().map(|(name, rule)| (*name, Regex::new(rule).expect("a tested rule"))).collect())
    }
}

/// `xxxxxxxx`, `1234567890…` and the like: examples in docs and tests.
fn placeholder(text: &[u8]) -> bool {
    let tail = &text[text.len().saturating_sub(24)..];
    let runs = tail.windows(2).filter(|w| w[0] == w[1] || w[1] == w[0].wrapping_add(1)).count();
    tail.iter().collect::<BTreeSet<_>>().len() < 9 || runs * 2 > tail.len()
}

impl Shapes {
    /// The kind of each key-like string and the string itself.
    pub fn find<'t>(&self, text: &'t [u8]) -> Vec<(&'static str, &'t [u8])> {
        self.0.iter().flat_map(|(name, rule)| rule.captures_iter(text).filter_map(|c| c.get(1).or(c.get(0))).map(|m| (*name, m.as_bytes()))).filter(|(_, m)| !placeholder(m)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_formats_are_found_and_placeholders_are_not() {
        let s = Shapes::default();
        // Built from pieces, so that no scanner takes the test itself for a leak.
        let telegram = format!("{}:AA{}", "8123456789", "Hq7Lz2Wn9Rk4Tb6Yc1Xv8Mj3Pd5Gs0FaU");
        let github = format!("ghp_{}", "q7Lz2Wn9Rk4Tb6Yc1Xv8Mj3Pd5Gs0FaUe2Ho");
        assert_eq!(s.find(format!("T={telegram}\n").as_bytes())[0].0, "Telegram bot token");
        assert_eq!(s.find(format!("\"{github}\"").as_bytes())[0].0, "GitHub token");
        for end in ["", "\n", "\""] {
            let hyphen = format!("{}-", &telegram[..telegram.len() - 1]);
            assert_eq!(s.find(format!("{hyphen}{end}").as_bytes()), [("Telegram bot token", hyphen.as_bytes())]);
        }
        assert!(s.find(format!("{telegram}A").as_bytes()).is_empty());
        assert!(s.find(format!("ghp_{}", "x".repeat(36)).as_bytes()).is_empty());
        assert!(s.find(format!("12345678:AA{}", "abcdefghijklmnopqrstuvwxyzabcdefg").as_bytes()).is_empty());
        assert!(s.find(b"plain text, sk-short, AKIA").is_empty());
    }
}
