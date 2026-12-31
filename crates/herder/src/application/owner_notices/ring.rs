//! Whose question rings, and when. Pure: the caller passes the facts, the
//! settings and nothing else.
//!
//! - The owner's session: at once.
//! - An unknown session: at once, once, with the mark «Чья сессия,
//!   неизвестно»; after «Не моя» never again.
//! - An agent's session goes to its lead first (owner's rule of 13.12): it
//!   rings only after `agent_minutes`, and only when herder knows the lead.
//!   Children of workflows and the hand-out never ring at once.
use super::model::{Settings, Whose};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuestionFacts {
    pub whose: Option<Whose>,
    /// Herder knows the lead session of this agent's session.
    pub lead_known: bool,
    /// A child of a workflow or of the hand-out.
    pub workflow_child: bool,
    /// The owner said «Не моя» about this session.
    pub silenced: bool,
    /// When the question was asked, seconds since the epoch.
    pub asked_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ring {
    /// Rings at this time; `marked` adds «Чья сессия, неизвестно».
    At { time: i64, marked: bool },
    /// Stands on the page only.
    Never,
}

pub fn question_ring(facts: &QuestionFacts, settings: &Settings) -> Ring {
    if !settings.questions || facts.silenced {
        return Ring::Never;
    }
    let later = || {
        if facts.lead_known {
            let wait = i64::from(settings.agent_minutes).saturating_mul(60);
            Ring::At {
                time: facts.asked_at.saturating_add(wait),
                marked: false,
            }
        } else {
            Ring::Never
        }
    };
    match facts.whose.unwrap_or(Whose::Unknown) {
        _ if facts.workflow_child => later(),
        Whose::Owner => Ring::At {
            time: facts.asked_at,
            marked: false,
        },
        Whose::Unknown => Ring::At {
            time: facts.asked_at,
            marked: true,
        },
        Whose::Agent => later(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_ring_table() {
        let s = Settings::default();
        let f = |whose, lead_known, workflow_child, silenced| QuestionFacts {
            whose: Some(whose),
            lead_known,
            workflow_child,
            silenced,
            asked_at: 1000,
        };
        let hour = 1000 + 60 * 60;
        for (case, facts, settings, want) in [
            (
                "owner's session rings at once",
                f(Whose::Owner, false, false, false),
                s.clone(),
                Ring::At {
                    time: 1000,
                    marked: false,
                },
            ),
            (
                "unknown rings at once with the mark",
                f(Whose::Unknown, false, false, false),
                s.clone(),
                Ring::At {
                    time: 1000,
                    marked: true,
                },
            ),
            (
                "unknown after «Не моя» never",
                f(Whose::Unknown, false, false, true),
                s.clone(),
                Ring::Never,
            ),
            (
                "agent with a known lead after agent_minutes",
                f(Whose::Agent, true, false, false),
                s.clone(),
                Ring::At {
                    time: hour,
                    marked: false,
                },
            ),
            (
                "agent without a known lead never",
                f(Whose::Agent, false, false, false),
                s.clone(),
                Ring::Never,
            ),
            (
                "workflow child never at once, even owner-marked",
                f(Whose::Owner, true, true, false),
                s.clone(),
                Ring::At {
                    time: hour,
                    marked: false,
                },
            ),
            (
                "workflow child without a lead never",
                f(Whose::Unknown, false, true, false),
                s.clone(),
                Ring::Never,
            ),
            (
                "agent_minutes read from the settings",
                f(Whose::Agent, true, false, false),
                Settings {
                    agent_minutes: 5,
                    ..s.clone()
                },
                Ring::At {
                    time: 1300,
                    marked: false,
                },
            ),
            (
                "questions off",
                f(Whose::Owner, false, false, false),
                Settings {
                    questions: false,
                    ..s.clone()
                },
                Ring::Never,
            ),
        ] {
            assert_eq!(question_ring(&facts, &settings), want, "{case}");
        }
        let none = QuestionFacts {
            asked_at: 7,
            ..QuestionFacts::default()
        };
        assert_eq!(
            question_ring(&none, &s),
            Ring::At {
                time: 7,
                marked: true
            },
            "no answer about whose is unknown"
        );
    }
}
