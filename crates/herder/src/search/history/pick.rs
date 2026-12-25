//! Which sessions of a span answer a question, and by which words. Pure.
use super::{Entry, TOOL};
use crate::search::messages::{Plan, highlighted_excerpt};
use std::collections::{BTreeMap, BTreeSet};

const QUOTES: usize = 3;
const DEFAULT_MATCHES: usize = 12;
const DEFAULT_SESSIONS: usize = 50;
pub const MAX_RESULTS: usize = 200;

/// A whole day of sessions is a longer list than the best matches of a word.
pub fn result_limit(query: &str, limit: Option<usize>) -> Result<usize, &'static str> {
    let default = if query.trim().is_empty() { DEFAULT_SESSIONS } else { DEFAULT_MATCHES };
    let limit = limit.unwrap_or(default);
    if (1..=MAX_RESULTS).contains(&limit) { Ok(limit) } else { Err("invalid_limit") }
}

/// A question in the syntax of the index search. Each leaf is the words one message must hold.
#[derive(Debug)]
pub struct Query {
    plan: Plan,
    leaves: Vec<Vec<String>>,
}

impl Query {
    /// Nothing for a blank text. What is not valid syntax, such as `host:10000`, is looked for as it stands.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let literal = || Plan::all(vec![format!("\"{}\"", text.replace('"', "\"\""))]);
        let plan = crate::search::messages::global_plan(text).ok().or_else(literal)?;
        let leaves: Vec<_> = plan.terms.iter().map(|leaf| needles(leaf)).collect();
        if leaves.iter().any(Vec::is_empty) {
            return Some(Self { plan: literal()?, leaves: vec![vec![text.to_lowercase()]] });
        }
        Some(Self { plan, leaves })
    }

    /// The leaves this message satisfies.
    fn satisfied(&self, lower: &str) -> Vec<usize> {
        self.leaves
            .iter()
            .enumerate()
            .filter(|(_, needles)| needles.iter().all(|needle| lower.contains(needle)))
            .map(|(leaf, _)| leaf)
            .collect()
    }
}

/// The words of one leaf: `"error occurred"` is one, `NEAR(alpha beta, 2)` is two.
fn needles(leaf: &str) -> Vec<String> {
    let leaf = match leaf.split_once(": (") {
        Some(("content", rest)) => rest.strip_suffix(')').unwrap_or(rest),
        // There is no other column: `host:10000` is an address, not a filter.
        Some(_) => return Vec::new(),
        None => leaf,
    };
    let near = leaf.trim_start().strip_prefix("NEAR").map(|rest| rest.trim_start().trim_start_matches('('));
    let body = near.map_or(leaf, |rest| rest.rsplit_once(',').map_or(rest, |(words, _)| words));
    let mut found = Vec::new();
    let (mut word, mut quoted) = (String::new(), false);
    let mut characters = body.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' if quoted && characters.peek() == Some(&'"') => {
                characters.next();
                word.push('"');
            }
            '"' => {
                found.push(std::mem::take(&mut word));
                quoted = !quoted;
            }
            _ if quoted => word.push(character),
            '+' | '*' | '^' | '(' | ')' => found.push(std::mem::take(&mut word)),
            _ if character.is_whitespace() => found.push(std::mem::take(&mut word)),
            _ => word.push(character),
        }
    }
    found.push(word);
    found.into_iter().map(|word| word.trim().to_lowercase()).filter(|word| !word.is_empty()).collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quote {
    pub at_ms: i64,
    pub role: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub session: String,
    pub first_ms: i64,
    pub last_ms: i64,
    /// What people and the agent said, without tool calls.
    pub messages: usize,
    pub tools: usize,
    /// Messages and tool calls that hold a word of the question.
    pub matched: usize,
    pub quotes: Vec<Quote>,
}

/// The sessions in the order they began to work in the span. Without a question all of them, each
/// quoted by its first request and its last answer.
pub fn pick(entries: &[Entry], query: Option<&Query>) -> Vec<Found> {
    let mut sessions: BTreeMap<&str, Vec<&Entry>> = BTreeMap::new();
    for entry in entries {
        sessions.entry(&entry.session).or_default().push(entry);
    }
    let mut found: Vec<_> = sessions
        .into_iter()
        .filter_map(|(session, mut entries)| {
            entries.sort_by_key(|entry| entry.at_ms);
            let quotes = match query {
                Some(query) => matches(query, &entries)?,
                None => (0, outline(&entries)),
            };
            let tools = entries.iter().filter(|entry| entry.role == TOOL).count();
            Some(Found {
                session: session.to_owned(),
                first_ms: entries.first()?.at_ms,
                last_ms: entries.last()?.at_ms,
                messages: entries.len() - tools,
                tools,
                matched: quotes.0,
                quotes: quotes.1,
            })
        })
        .collect();
    found.sort_by(|a, b| a.first_ms.cmp(&b.first_ms).then_with(|| a.session.cmp(&b.session)));
    found
}

/// The words may stand in different messages of the session, as in the index search.
fn matches(query: &Query, entries: &[&Entry]) -> Option<(usize, Vec<Quote>)> {
    let mut present = BTreeSet::new();
    let mut hits = Vec::new();
    for entry in entries {
        let leaves = query.satisfied(&entry.text.to_lowercase());
        if let Some(first) = leaves.first() {
            hits.push((*entry, query.leaves[*first][0].as_str()));
        }
        present.extend(leaves);
    }
    if !query.plan.holds(&|leaf| present.contains(&leaf)) {
        return None;
    }
    let quotes = hits.iter().take(QUOTES).map(|(entry, needle)| quote(entry, needle)).collect();
    Some((hits.len(), quotes))
}

fn outline(entries: &[&Entry]) -> Vec<Quote> {
    let first = entries.iter().position(|entry| entry.role == "user");
    let last = entries.iter().rposition(|entry| entry.role == "assistant");
    BTreeSet::from([first, last]).into_iter().flatten().map(|index| quote(entries[index], "")).collect()
}

fn quote(entry: &Entry, needle: &str) -> Quote {
    Quote { at_ms: entry.at_ms, role: entry.role.clone(), text: highlighted_excerpt(&entry.text, needle) }
}
