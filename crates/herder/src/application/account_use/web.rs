//! Count Claude Web project events without interpreting or retaining their text.
use crate::application::limit_history::Tokens;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub(crate) mod notice;
pub(crate) mod report;
#[cfg(test)]
mod tests;

pub(crate) const FILE: &str = "claude-web-usage.json";
pub(crate) const HOUR_MS: i64 = 3_600_000;
pub(crate) const WEEK_MS: i64 = 7 * 24 * HOUR_MS;

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct State {
    pub attempted: Option<i64>,
    pub reported: Option<i64>,
    pub pending: Option<notice::Pending>,
    pub accounts: BTreeMap<String, Account>,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Account {
    pub attempted: Option<i64>,
    pub inventory_unavailable: bool,
    pub week: Option<Week>,
    pub unread_projects: usize,
    pub unread_sessions: usize,
    pub threads: BTreeMap<String, Thread>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(crate) struct Week {
    pub reset: i64,
    pub used_percent: f64,
    pub observed: i64,
}

impl Week {
    pub(crate) fn from_oauth(body: &Value, observed: i64) -> Option<Self> {
        let week = &body["seven_day"];
        let reset = timestamp(&week["resets_at"])?;
        let used_percent = week["utilization"].as_f64()?;
        ((0.0..=100.0).contains(&used_percent)
            && (observed..=observed + WEEK_MS).contains(&reset)
            && reset > observed)
            .then_some(Self {
                reset,
                used_percent,
                observed,
            })
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Thread {
    pub project: String,
    pub from: i64,
    pub through: Option<i64>,
    pub calls: BTreeMap<String, Call>,
    pub results: BTreeMap<String, ResultUsage>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Call {
    pub at: i64,
    pub model: String,
    pub tokens: Tokens,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct ResultUsage {
    pub at: i64,
    pub output: u64,
}

pub(crate) fn due(attempted: Option<i64>, now: i64) -> bool {
    attempted.is_none_or(|at| now.saturating_sub(at) >= HOUR_MS)
}

/// A positive signal is required before requesting any thread or session
/// in the project. Do not use catalog discovery, which follows Duet links.
pub(crate) fn project_id(row: &Value) -> Option<&str> {
    let template = row["template"].as_str()?;
    if template.starts_with("aibo")
        || row["device_protected"] != false
        || !row["device_protected_at"].is_null()
    {
        return None;
    }
    row["id"]
        .as_str()
        .filter(|id| id.strip_prefix("chan_").is_some_and(identifier))
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 160
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}

fn timestamp(value: &Value) -> Option<i64> {
    Some(
        chrono::DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()?
            .timestamp_millis(),
    )
}

impl Thread {
    pub(crate) fn new(project: String, from: i64) -> Self {
        Self {
            project,
            from,
            through: None,
            calls: BTreeMap::new(),
            results: BTreeMap::new(),
        }
    }

    pub(crate) fn lower(&self, retained_from: i64) -> i64 {
        self.through
            .map_or(self.from, |at| at.saturating_add(1))
            .max(retained_from)
    }

    pub(crate) fn prune(&mut self, from: i64) {
        self.from = self.from.max(from);
        self.calls.retain(|_, call| call.at >= from);
        self.results.retain(|_, result| result.at >= from);
    }

    /// The caller commits this copy and advances the watermark only after
    /// reaching the old watermark or the end of the stream. A partial scan
    /// cannot be mistaken for a covered interval.
    pub(crate) fn read_page(&mut self, rows: &[Value], from: i64, to: i64) -> Result<bool, ()> {
        for row in rows {
            let at = timestamp(&row["created_at"]).ok_or(())?;
            if at < from {
                return Ok(true);
            }
            if at > to {
                continue;
            }
            let payload = &row["payload"];
            match payload["type"].as_str() {
                Some("assistant") => {
                    let message = &payload["message"];
                    let Some(id) = message["id"].as_str().filter(|id| identifier(id)) else {
                        continue;
                    };
                    let Some(model) = message["model"].as_str().filter(|model| identifier(model))
                    else {
                        continue;
                    };
                    let usage = &message["usage"];
                    if !usage.is_object() {
                        continue;
                    }
                    let n = |key: &str| usage[key].as_u64().unwrap_or(0);
                    let tokens = [
                        n("input_tokens"),
                        n("output_tokens"),
                        n("cache_read_input_tokens"),
                        n("cache_creation_input_tokens"),
                    ];
                    // The same API message sometimes appears more than once.
                    // Keep the highest output sample, as the reference reader does.
                    if self
                        .calls
                        .get(id)
                        .is_none_or(|old| (tokens[1], at) > (old.tokens[1], old.at))
                    {
                        self.calls.insert(
                            id.to_owned(),
                            Call {
                                at,
                                model: model.to_owned(),
                                tokens,
                            },
                        );
                    }
                }
                Some("result") => {
                    let Some(id) = row["event_id"].as_str().filter(|id| identifier(id)) else {
                        continue;
                    };
                    let Some(output) = payload["usage"]["output_tokens"].as_u64() else {
                        continue;
                    };
                    // modelUsage and total_cost_usd may be cumulative. The
                    // result's usage is per turn, not an additional API call.
                    let keep = self
                        .results
                        .get(id)
                        .is_none_or(|old| (output, at) > (old.output, old.at));
                    if keep {
                        self.results
                            .insert(id.to_owned(), ResultUsage { at, output });
                    }
                }
                _ => {}
            }
        }
        Ok(false)
    }
}
