//! Who started a session: the owner, an agent, or nobody knows.
//!
//! Pure. The adapters project what they know into [`StartFacts`]; nothing here
//! names a harness. A session is the owner's only on a positive sign of a
//! person; with no sign either way the answer is `unknown`, never `owner`
//! (owner's change of 29.12.2026: a script that played a user through a bare
//! API call left no trace and was not the owner's).
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum By {
    Owner,
    Agent,
    Unknown,
}

/// A trace only a program leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentTrace {
    /// Herder created it for another session.
    CreatedBySession,
    /// A workflow created it: a hand-out worker, a scheduled run, a step.
    Workflow,
    /// Herder's create API, called by a client with no person behind it.
    CreateApi,
    /// It has a parent session, recorded by herder or in the native row.
    ParentSession,
    /// A task inside a Dot, run by the Dot's own agents.
    DotTask,
    /// The first message herder delivered to it came from another session.
    FirstDeliveryFromAgent,
}

/// A sign only a person leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PersonSign {
    /// Created in herder's web panel by the signed-in owner.
    WebPanel,
    /// A thread of a claude.ai project: the owner starts and leads those.
    ProjectThread,
    /// A chat the vendor's own client lists and herder did not create.
    ClientChat,
    /// A Dot itself.
    Dot,
    /// Started in an interactive terminal client.
    Terminal,
}

impl AgentTrace {
    fn reason(self) -> &'static str {
        match self {
            Self::CreatedBySession => "created_by_session",
            Self::Workflow => "workflow",
            Self::CreateApi => "create_api",
            Self::ParentSession => "parent_session",
            Self::DotTask => "dot_task",
            Self::FirstDeliveryFromAgent => "first_delivery_from_agent",
        }
    }
}

impl PersonSign {
    fn reason(self) -> &'static str {
        match self {
            Self::WebPanel => "web_panel",
            Self::ProjectThread => "project_thread",
            Self::ClientChat => "client_chat",
            Self::Dot => "dot",
            Self::Terminal => "terminal",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartFacts {
    /// What the owner chose by hand on the row; wins over every rule.
    pub choice: Option<By>,
    pub agent: Vec<AgentTrace>,
    pub person: Vec<PersonSign>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct StartedBy {
    pub by: By,
    pub reason: &'static str,
}

/// The owner's own choice. An `unknown` choice is no choice.
pub fn chosen(choice: By) -> Option<StartedBy> {
    (choice != By::Unknown).then_some(StartedBy { by: choice, reason: "owner_choice" })
}

/// The choice by hand first, then any agent trace, then a person's sign.
pub fn started_by(facts: &StartFacts) -> StartedBy {
    if let Some(answer) = facts.choice.and_then(chosen) {
        return answer;
    }
    if let Some(trace) = facts.agent.first() {
        return StartedBy { by: By::Agent, reason: trace.reason() };
    }
    if let Some(sign) = facts.person.first() {
        return StartedBy { by: By::Owner, reason: sign.reason() };
    }
    StartedBy { by: By::Unknown, reason: "unknown" }
}

/// Reuse an owner's answer at a listing boundary. Older peers may not send
/// attribution at all. Never infer a person from that absence.
pub fn listing_answer(row: &serde_json::Value) -> serde_json::Value {
    let answer = &row["startedBy"];
    match (answer["by"].as_str(), answer["reason"].as_str()) {
        (Some("owner" | "agent" | "unknown"), Some(reason)) if !reason.trim().is_empty() => {
            answer.clone()
        }
        _ => serde_json::json!(started_by(&StartFacts::default())),
    }
}

/// What the owner's choice on a row is stored as.
pub fn parse_choice(text: &str) -> Option<By> {
    match text {
        "owner" => Some(By::Owner),
        "agent" => Some(By::Agent),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentTrace as A, PersonSign as P, *};

    #[test]
    fn started_by_table() {
        let facts = |choice, agent: &[A], person: &[P]| StartFacts {
            choice,
            agent: agent.to_vec(),
            person: person.to_vec(),
        };
        for (case, facts, by, reason) in [
            ("hand-out worker", facts(None, &[A::Workflow], &[]), By::Agent, "workflow"),
            ("scheduled run", facts(None, &[A::Workflow], &[]), By::Agent, "workflow"),
            ("child session", facts(None, &[A::CreatedBySession, A::ParentSession], &[]), By::Agent, "created_by_session"),
            ("native child", facts(None, &[A::ParentSession], &[]), By::Agent, "parent_session"),
            ("dot task", facts(None, &[A::DotTask], &[]), By::Agent, "dot_task"),
            ("agent's first message", facts(None, &[A::FirstDeliveryFromAgent], &[P::ClientChat]), By::Agent, "first_delivery_from_agent"),
            ("create api", facts(None, &[A::CreateApi], &[]), By::Agent, "create_api"),
            ("project thread", facts(None, &[], &[P::ProjectThread]), By::Owner, "project_thread"),
            ("chat opened by hand", facts(None, &[], &[P::ClientChat]), By::Owner, "client_chat"),
            ("dot", facts(None, &[], &[P::Dot]), By::Owner, "dot"),
            ("web panel", facts(None, &[], &[P::WebPanel]), By::Owner, "web_panel"),
            ("terminal", facts(None, &[], &[P::Terminal]), By::Owner, "terminal"),
            ("script through a bare api", facts(None, &[], &[]), By::Unknown, "unknown"),
            ("choice: mine over a workflow", facts(Some(By::Owner), &[A::Workflow], &[]), By::Owner, "owner_choice"),
            ("choice: not mine over a thread", facts(Some(By::Agent), &[], &[P::ProjectThread]), By::Agent, "owner_choice"),
            ("unknown choice is no choice", facts(Some(By::Unknown), &[], &[]), By::Unknown, "unknown"),
        ] {
            assert_eq!(started_by(&facts), StartedBy { by, reason }, "{case}");
        }
    }

    #[test]
    fn the_answer_reads_as_three_words_and_a_reason() {
        let answer = started_by(&StartFacts::default());
        assert_eq!(serde_json::to_value(answer).unwrap(), serde_json::json!({"by":"unknown","reason":"unknown"}));
        assert_eq!(parse_choice("owner"), Some(By::Owner));
        assert_eq!(parse_choice("agent"), Some(By::Agent));
        assert_eq!(parse_choice("unknown"), None);
    }
}

#[cfg(test)]
#[test]
fn listing_answer_keeps_a_choice_or_an_observation_but_never_invents_one() {
    use serde_json::json;

    for (wire, expected) in [
        (json!({"by":"owner","reason":"owner_choice"}), json!({"by":"owner","reason":"owner_choice"})),
        (json!({"by":"agent","reason":"workflow"}), json!({"by":"agent","reason":"workflow"})),
        (json!({"by":"owner","reason":""}), json!({"by":"unknown","reason":"unknown"})),
        (json!(null), json!({"by":"unknown","reason":"unknown"})),
    ] {
        assert_eq!(listing_answer(&json!({"startedBy":wire})), expected);
    }
}
