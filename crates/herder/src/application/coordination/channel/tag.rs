//! What a letter is worth to its reader. A tag never hides or refuses a
//! letter: without one, or with an unknown one, it is an ordinary letter.

use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tag {
    /// Something is broken or concerns everyone.
    Important,
    /// The writer waits for an answer.
    Question,
    /// A risky step is about to happen.
    Plan,
    /// What was done and how to undo it.
    Report,
    /// Progress nobody has to read.
    Log,
}

/// For tool descriptions, guides and answers alike.
pub const TAGS: &str = "important (broken, concerns everyone, or somebody waits for it), question (you wait for an answer), \
plan (you are about to restart, deploy or do something risky, and until when), report (what you did and how to undo it; wakes nobody unless it answers a letter of its reader by replyTo), \
log (progress nobody has to read; wakes nobody)";

impl Tag {
    /// Accepts the English and the Russian name in any case.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim().to_lowercase().as_str() {
            "important" | "важно" => Self::Important,
            "question" | "вопрос" => Self::Question,
            "plan" | "план" => Self::Plan,
            "report" | "отчёт" | "отчет" => Self::Report,
            "log" | "лог" => Self::Log,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Important => "important",
            Self::Question => "question",
            Self::Plan => "plan",
            Self::Report => "report",
            Self::Log => "log",
        }
    }

    /// These need not wake a chat that has gone cold; a report or a log (`folds`)
    /// wakes none.
    pub fn can_wait(self) -> bool {
        matches!(self, Self::Plan | Self::Report | Self::Log)
    }

    /// Reports and logs are counted instead of shown, unless asked for.
    pub fn folds(self) -> bool {
        matches!(self, Self::Report | Self::Log)
    }
}

/// A hand-written line keeps its letter whatever stands in `tag`.
pub(super) fn lenient<'de, D: Deserializer<'de>>(from: D) -> Result<Option<Tag>, D::Error> {
    let value = Option::<serde_json::Value>::deserialize(from)?;
    Ok(value.as_ref().and_then(|v| v.as_str()).and_then(Tag::parse))
}

#[cfg(test)]
mod tests {
    use super::super::fold;
    use super::*;

    #[test]
    fn names_in_both_languages_and_unknown_ones() {
        for tag in [Tag::Important, Tag::Question, Tag::Plan, Tag::Report, Tag::Log] {
            assert_eq!(Tag::parse(tag.name()), Some(tag));
            assert_eq!(serde_json::to_value(tag).unwrap(), tag.name());
            assert!(TAGS.contains(tag.name()));
        }
        assert_eq!(Tag::parse(" Отчет "), Some(Tag::Report));
        assert_eq!(Tag::parse("срочно"), None);
    }

    #[test]
    fn a_hand_written_line_survives_any_tag() {
        let channel = fold(
            "{\"from\":\"a\",\"text\":\"1\",\"tag\":\"Лог\"}\n{\"from\":\"a\",\"text\":\"2\",\"tag\":7}\n{\"from\":\"a\",\"text\":\"3\",\"tag\":\"x\"}\n{\"from\":\"a\",\"text\":\"4\"}\n",
        );
        assert!(channel.skipped.is_empty());
        let tags: Vec<_> = channel.posts.iter().map(|post| post.tag).collect();
        assert_eq!(tags, [Some(Tag::Log), None, None, None]);
    }
}
