//! Pure: provider answers and local request records into observations of
//! windows and spent tokens. Prompts, titles and contents are never read
//! into the result.
use super::{Observation, Spent, Tokens, minute};
use crate::application::account_use::{Name, Proxied, Session};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const WEEK_S: i64 = 604_800;

fn period(window: &Value, name: &str) -> i64 {
    if let Some(seconds) = window["limit_window_seconds"].as_i64() {
        return seconds;
    }
    if let Some(minutes) = window["window_minutes"].as_i64() {
        return minutes * 60;
    }
    match name {
        "weekly" | "seven_day" | "week" => WEEK_S,
        "five_hour" | "5h" | "session" => 18_000,
        "daily" | "day" => 86_400,
        _ => 0,
    }
}

/// The plan answers of `read_plans` as observations. An account whose
/// answer cannot be read gives nothing, so nothing is written for it.
pub fn plan_observations(plans: &Value, now_ms: i64) -> Vec<Observation> {
    let mut out = Vec::new();
    for row in plans.as_array().into_iter().flatten() {
        let Some(provider) = row["provider"].as_str() else { continue };
        let accounts = row["accounts"].as_array().filter(|a| !a.is_empty());
        let accounts: Vec<&Value> = accounts.map_or_else(|| vec![row], |a| a.iter().collect());
        for account in accounts {
            let unreadable = !account["error_class"].is_null()
                || matches!(account["state"].as_str(), Some("unknown" | "unavailable" | "error"));
            if unreadable {
                continue;
            }
            let id = account["backend_id"].as_str().unwrap_or(provider);
            let plan = account["plan_type"].as_str().or(row["plan_type"].as_str()).unwrap_or_default();
            for window in account["windows"].as_array().into_iter().flatten() {
                let Some(percent) = window["used_percent"].as_f64() else { continue };
                let name = window["window"].as_str().unwrap_or_default();
                out.push(Observation {
                    account: format!("{provider}:{id}"),
                    provider: provider.to_owned(),
                    plan: plan.to_owned(),
                    window: name.to_owned(),
                    period_s: period(window, name),
                    reset_at: window["reset_at"].as_i64().unwrap_or_default(),
                    percent,
                    at_ms: now_ms,
                });
            }
        }
    }
    out
}

fn time_ms(row: &Value) -> Option<i64> {
    let text = row["timestamp"].as_str()?;
    Some(chrono::DateTime::parse_from_rfc3339(text).ok()?.timestamp_millis())
}

fn whole(tokens: [f64; 4]) -> Tokens {
    tokens.map(|x| x.max(0.).round() as u64)
}

/// What a Codex rollout told so far; kept with the byte cursor of the file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CodexFile {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub effort: String,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub reset_at: Option<i64>,
    #[serde(default)]
    pub session: String,
}

/// The session a rollout begins with. A fork repeats older ones below it.
pub fn codex_session(state: &mut CodexFile, row: &Value) -> Option<(String, Session)> {
    let meta = &row["payload"];
    let id = meta["id"].as_str().filter(|_| row["type"] == "session_meta" && state.session.is_empty())?;
    state.session = id.to_owned();
    let parent = meta.pointer("/source/subagent/thread_spawn/parent_thread_id").and_then(Value::as_str);
    Some((id.to_owned(), session(parent, &meta["cwd"])))
}

fn session(parent: Option<&str>, directory: &Value) -> Session {
    Session { parent: parent.map(str::to_owned), directory: directory.as_str().unwrap_or_default().to_owned(), title: String::new() }
}

/// The session of a Claude Code line.
pub fn claude_session(row: &Value) -> Option<(String, Session)> {
    Some((row["sessionId"].as_str()?.to_owned(), session(None, &row["cwd"])))
}

/// A line of a proxy log copy (docs/limit-readings.md): a request, or the
/// name of an account.
#[derive(Debug, PartialEq)]
pub enum ProxyLine {
    Request(Proxied),
    Name(Name),
}

pub fn proxy_line(row: &Value, since_ms: i64) -> Option<ProxyLine> {
    let text = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
    let account = Some(text("account")).filter(|a| !a.is_empty())?;
    if let Some(reset_at) = row["reset_at"].as_i64() {
        return Some(ProxyLine::Name(Name { name: account, label: text("label"), reset_at }));
    }
    let at_ms = row["at_ms"].as_i64().filter(|at| *at >= since_ms)?;
    let count = |i: usize| row["tokens"][i].as_f64().unwrap_or_default();
    Some(ProxyLine::Request(Proxied {
        account,
        client: text("client"),
        conversation: text("conversation"),
        model: text("model"),
        at_ms,
        tokens: whole([count(0), count(1), count(2), count(3)]),
        refused: text("refused"),
    }))
}

/// The Codex account of a week: one CLI home can switch accounts, and the
/// reset moment of the week tells them apart.
pub fn codex_account(reset_at: Option<i64>) -> String {
    reset_at.map_or_else(|| "codex@unknown".to_owned(), |r| format!("codex@{r}"))
}

/// One rollout line. Lines before `since_ms` only move the state.
pub fn codex_line(state: &mut CodexFile, row: &Value, since_ms: i64) -> (Vec<Observation>, Option<Spent>) {
    let payload = &row["payload"];
    if row["type"] == "turn_context" {
        state.model = payload["model"].as_str().unwrap_or_default().to_owned();
        state.effort = payload["effort"].as_str().unwrap_or_default().to_owned();
        return (vec![], None);
    }
    if payload["type"] != "token_count" {
        return (vec![], None);
    }
    let Some(at_ms) = time_ms(row) else { return (vec![], None) };
    let limits = &payload["rate_limits"];
    let windows: Vec<(&str, &Value)> = ["primary", "secondary"]
        .into_iter()
        .map(|name| (name, &limits[name]))
        .filter(|(_, w)| w["used_percent"].is_number())
        .collect();
    let longest = windows.iter().max_by_key(|(name, w)| period(w, name));
    if let Some(reset) = longest.and_then(|(_, w)| w["resets_at"].as_i64()) {
        state.reset_at = Some(reset);
    }
    let account = codex_account(state.reset_at);
    let observations = if at_ms < since_ms || longest.is_none() {
        vec![]
    } else {
        windows
            .iter()
            .map(|(name, w)| Observation {
                account: account.clone(),
                provider: "codex".into(),
                plan: limits["plan_type"].as_str().unwrap_or_default().to_owned(),
                window: (*name).to_owned(),
                period_s: period(w, name),
                reset_at: w["resets_at"].as_i64().unwrap_or_default(),
                percent: w["used_percent"].as_f64().unwrap_or_default(),
                at_ms,
            })
            .collect()
    };
    let info = &payload["info"];
    let Some(total) = info["total_token_usage"]["total_tokens"].as_u64() else {
        return (observations, None);
    };
    // Codex repeats the last count; an unchanged total is no new request.
    if state.total.replace(total) == Some(total) || at_ms < since_ms || state.model.is_empty() {
        return (observations, None);
    }
    let tokens = whole(crate::adapters::worker_usage::codex::delta(info));
    let spent = (tokens != [0; 4]).then(|| Spent {
        account,
        model: state.model.clone(),
        effort: state.effort.clone(),
        minute_ms: minute(at_ms),
        tokens,
    });
    (observations, spent)
}

/// The last message id of a Claude Code file: one answer is written as
/// several lines with the same id and the same usage.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ClaudeFile {
    #[serde(default)]
    pub last_id: String,
}

pub fn claude_line(state: &mut ClaudeFile, row: &Value, account: &str, since_ms: i64) -> Option<Spent> {
    if row["type"] != "assistant" {
        return None;
    }
    let message = &row["message"];
    let id = message["id"].as_str()?;
    let model = message["model"].as_str().filter(|m| !m.is_empty() && !m.starts_with('<'))?;
    if state.last_id == id {
        return None;
    }
    state.last_id = id.to_owned();
    let at_ms = time_ms(row).filter(|at| *at >= since_ms)?;
    let usage = &message["usage"];
    let n = |key: &str| usage[key].as_f64().unwrap_or_default();
    let tokens = whole([
        n("input_tokens"),
        n("output_tokens"),
        n("cache_read_input_tokens"),
        n("cache_creation_input_tokens"),
    ]);
    (tokens != [0; 4]).then(|| Spent {
        account: account.to_owned(),
        model: model.to_owned(),
        effort: String::new(),
        minute_ms: minute(at_ms),
        tokens,
    })
}

/// Where an OpenCode model name leads: the account, the exact model id and
/// the effort it runs with.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Route {
    pub account: String,
    pub model: String,
    pub effort: String,
}

/// The OpenCode model name of an assistant message (`provider/id#variant`).
pub fn opencode_model(data: &Value) -> Option<String> {
    let model = &data["model"];
    let provider = model["providerID"].as_str()?;
    let id = model["id"].as_str()?;
    Some(match model["variant"].as_str().filter(|v| !v.is_empty() && *v != "default") {
        Some(variant) => format!("{provider}/{id}#{variant}"),
        None => format!("{provider}/{id}"),
    })
}

/// One OpenCode assistant message. It counts only when finished: before
/// that its tokens are not final.
pub fn opencode_message(data: &Value, route: impl Fn(&str) -> Route) -> Option<Spent> {
    let completed = data["time"]["completed"].as_i64()?;
    let model = opencode_model(data)?;
    let tokens = &data["tokens"];
    let n = |v: &Value| v.as_f64().unwrap_or_default();
    let tokens = whole([
        n(&tokens["input"]),
        n(&tokens["output"]) + n(&tokens["reasoning"]),
        n(&tokens["cache"]["read"]),
        n(&tokens["cache"]["write"]),
    ]);
    let route = route(&model);
    (tokens != [0; 4]).then(|| Spent {
        account: route.account,
        model: route.model,
        effort: route.effort,
        minute_ms: minute(completed),
        tokens,
    })
}

/// How long an unfinished OpenCode message may hold the cursor back.
pub const UNFINISHED_MS: i64 = 6 * 3_600_000;

/// The next OpenCode cursor (a creation moment): the oldest unfinished
/// message seen, else the newest message seen, never older than the
/// unfinished limit. Messages at or after it are read again and the ids
/// already counted are skipped.
pub fn opencode_cursor(old: i64, rows: &[(i64, bool)], now_ms: i64) -> i64 {
    let unfinished = rows.iter().filter(|(_, done)| !done).map(|(at, _)| *at).min();
    let newest = rows.iter().map(|(at, _)| *at).max();
    unfinished.or(newest).unwrap_or(old).max(old).max(now_ms - UNFINISHED_MS)
}

#[cfg(test)]
#[path = "parse_tests.rs"]
mod tests;
