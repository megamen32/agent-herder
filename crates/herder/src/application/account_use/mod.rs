//! What ran on one subscription account: projects, sessions, models, how the
//! work was started and its share of the week. Answers `discover_model_quotas`
//! when it is asked for an `account`, and in brief for every named account
//! (`accountUse`) when it is not.
//!
//! Pure core: `ask` (names and periods), `link` (which session sent which
//! request of the proxy), `report` (sums). Thin edge: `read` (the request rows
//! of `limit-history.sqlite` and the titles kept by the harnesses).
use crate::application::limit_history::{Spent, Tokens, minute};
use std::collections::BTreeMap;

mod ask;
mod link;
mod read;
mod report;
pub(crate) mod web;

pub use read::{Places, answer, answer_at, week, week_at};

/// Whose every Codex week was, by the log of the proxy, and the tokens every
/// named account spent.
pub(crate) fn weeks_and_spent(facts: &Facts) -> (BTreeMap<String, String>, BTreeMap<String, Vec<Spent>>) {
    let links = link::link(&facts.proxied, &facts.requests);
    let spent = |account: &str| {
        report::uses(facts, &links, account)
            .into_iter()
            .map(|u| Spent { account: account.to_owned(), model: u.model.to_owned(), effort: String::new(), minute_ms: minute(u.at_ms), tokens: u.tokens })
            .collect()
    };
    let spent = facts.names.iter().map(|n| (n.name.clone(), spent(&n.name))).collect();
    (link::weeks(&facts.proxied, &facts.requests, &links), spent)
}

/// One request a harness on this machine recorded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Request {
    pub source: String,
    pub session: String,
    /// As in `limit_history`: a plan account, `codex@<reset>` or a route.
    pub account: String,
    pub model: String,
    pub at_ms: i64,
    pub tokens: Tokens,
}

/// One request in the log of a proxy that serves several accounts. The log
/// knows the account for certain, but not the session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Proxied {
    pub account: String,
    pub client: String,
    pub conversation: String,
    pub model: String,
    pub at_ms: i64,
    pub tokens: Tokens,
    /// Empty when answered, else the refusal code.
    pub refused: String,
}

/// The owner's name of an account and how the records tell it apart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Name {
    pub name: String,
    pub label: String,
    pub reset_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub parent: Option<String>,
    pub directory: String,
    pub title: String,
}

/// The newest reading of the longest window of the account.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Limit {
    pub used_percent: f64,
    pub reset_at: i64,
    pub period_s: i64,
    pub plan: String,
    pub seen_ms: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub requests: Vec<Request>,
    pub proxied: Vec<Proxied>,
    pub names: Vec<Name>,
    pub sessions: BTreeMap<String, Session>,
}
