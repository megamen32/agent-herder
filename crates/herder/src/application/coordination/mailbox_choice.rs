//! Cost estimates and the opt-in mail experiment.
pub mod live;
use super::mailbox_cold;
use crate::{application::session_children::activity_ms, workflows::autopilot::failure_text::sanitize};
use Action::*;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

#[derive(Debug, PartialEq)]
pub enum Action {
    Wake,
    HandOver,
}
pub struct Estimate {
    pub action: Action,
    pub old: Option<f64>,
    pub new: Option<f64>,
}

fn prices(section: &Value, catalog: &Value, model: &str) -> Option<(f64, f64)> {
    let model = model.to_lowercase();
    let entry = section["prices"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !key.is_empty() && model.contains(&key.to_lowercase()))
        .max_by_key(|(key, _)| key.len());
    let Some((_, value)) = entry else {
        let quote = |id: &str| crate::adapters::worker_usage::price(catalog, &format!("claude/{id}"));
        let quoted = quote(&model).or_else(|| {
            (!model.starts_with("claude-")).then(|| format!("claude-{model}")).and_then(|id| quote(&id))
        });
        // Without a price list the one model the experiment began with keeps its price.
        let Some([_, _, read, write]) = quoted else {
            return model.contains("opus-5-6").then_some((8., 0.2));
        };
        return (write > 0. && read >= 0.).then_some((write, read));
    };
    let (write, read) = (value["write"].as_f64()?, value["read"].as_f64()?);
    (write > 0. && read >= 0.).then_some((write, read))
}

fn base(section: &Value) -> u64 {
    section["fresh_base_tokens"].as_u64().unwrap_or(40_000)
}

/// `cooling` is the model's threshold in milliseconds; None disables cooling.
pub fn choice(
    context_tokens: Option<u64>,
    idle_ms: Option<i64>,
    cooling: Option<i64>,
    cut_chars: usize,
    prices: Option<(f64, f64)>,
    base_tokens: u64,
) -> Estimate {
    use crate::application::claude_usage_advice::{Advice, ContextPrices, Plan, advise};
    // Keep the experiment's existing 60% policy. A warm chat is not moved
    // by this caller, even if a different plan would recommend a brief.
    let estimate = advise(Plan {
        context_tokens,
        idle_ms,
        cooling_ms: cooling,
        context_limit: None,
        step_tokens: 0,
        brief_tokens: Some(base_tokens as f64 + 6000. + cut_chars as f64 / 2.9),
        prices: prices.map(|(write, read)| ContextPrices { write, read }),
        fresh_max_fraction: 0.6,
        smaller_quote_usd: None,
        max_step_usd: None,
        can_file: false,
    });
    let cold = idle_ms.zip(cooling).is_some_and(|(idle, threshold)| idle >= threshold);
    Estimate {
        action: if cold && context_tokens.is_some() && estimate.advice == Advice::FreshBrief { HandOver } else { Wake },
        old: estimate.continue_usd,
        new: estimate.fresh_usd,
    }
}

fn idle_before(status: &Value, started_ms: i64) -> Option<i64> {
    let times = status["meta"]["turnTimes"].as_array().filter(|times| !times.is_empty());
    let candidates = times.map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(&status["lastActivityAt"]));
    candidates.iter().filter_map(activity_ms)
        .filter_map(|at| i64::try_from(at).ok())
        .filter(|&at| at <= started_ms)
        .max().map(|at| started_ms - at)
}

pub fn journal(topic: &str, member: &str, status: &Value, started_ms: i64) -> String {
    let section = mailbox_cold::settings().unwrap_or_default();
    let catalog = super::channel_store::ChannelStore::from_env()
        .map_or(Value::Null, |store| live::load_prices(&store));
    journal_at(topic, member, status, started_ms, &section, &catalog)
}

fn journal_at(topic: &str, member: &str, status: &Value, started_ms: i64, section: &Value, catalog: &Value) -> String {
    let model = status["model"].as_str().unwrap_or_default();
    let context = status["meta"]["contextTokens"].as_u64();
    let idle = idle_before(status, started_ms);
    let threshold = mailbox_cold::parse(section).0.after_ms(model);
    let chars = status["meta"]["cutChars"].as_u64();
    let known = if mailbox_cold::is_quiet(status)
        || (status["status"] == "running" && status["status_authoritative"] != false)
    {
        idle
    } else {
        None
    };
    let estimate = choice(
        context,
        known,
        threshold,
        chars.unwrap_or_default() as usize,
        prices(section, catalog, model),
        base(section),
    );
    let action = if chars.is_some() { estimate.action } else { Wake };
    let show = |v: Option<f64>| v.map_or_else(|| "unknown".to_string(), |n| n.to_string());
    format!(
        "mailbox wake choice topic={topic} member={member} choice={action:?} old={} new={} context={} idle_minutes={}",
        show(estimate.old),
        show(chars.and(estimate.new)),
        show(context.map(|n| n as f64)),
        show(idle.map(|n| (n / 60000) as f64))
    )
}

// Sanitize individual credentials: sanitize on a whole message caps it and folds whitespace.
fn mask(text: &str) -> String {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b(?:[\w.-]*(?:token|secret|password|passwd|authorization|cookie|bearer|key|credential)[\w.-]*["']?\s*[:=]\s*(?:(?:bearer|basic)\s+)?(?:"[^"]*"|'[^']*'|[^\s,}<>]+)|bearer\s+\S+|(?:token|secret|password|key)\s+[\w.-]{20,}|(?:sk-|ghp_|github_pat_)[\w-]{12,})"#).unwrap()
    });
    SECRET
        .replace_all(text, |c: &regex::Captures<'_>| {
            let clean = sanitize(&c[0]);
            if clean.ends_with("<redacted>") {
                clean
            } else {
                "<redacted>".into()
            }
        })
        .into_owned()
}

fn tool(block: &Value) -> String {
    let name = block["name"]
        .as_str()
        .unwrap_or_default()
        .rsplit("__")
        .next()
        .unwrap_or_default();
    let long = matches!(
        name,
        "post_message"
            | "message_coordinator"
            | "message_thread"
            | "send_message"
            | "update_progress_checklist"
            | "memory_append"
            | "memory_write"
            | "mailbox_post"
            | "request_decision"
            | "project_memory_write"
            | "project_memory_append"
    );
    let input = &block["input"];
    let text = ["text", "message", "content"]
        .iter()
        .find_map(|&key| input[key].as_str())
        .map_or_else(|| input.to_string(), str::to_owned);
    let one = mask(&text).split_whitespace().collect::<Vec<_>>().join(" ");
    format!(
        "DID {}: {}",
        name.replace(['\r', '\n'], " "),
        one.chars().take(if long { 1500 } else { 160 }).collect::<String>()
    )
}

/// What a fresh chat can be given besides the letters. Twenty replayed wakes were judged on cuts of about this size.
pub const CUT_CHARS: usize = 60_000;
/// The part of it that the owner's own words may take.
const OWNER_CHARS: usize = 20_000;

/// The newest lines that fit, in their order. The oldest of them may be given in part.
fn newest(lines: &[String], room: usize) -> String {
    let mut left = room;
    let mut kept = Vec::new();
    for line in lines.iter().rev() {
        let part: String = line.chars().take(left).collect();
        left = left.saturating_sub(part.chars().count() + 1);
        kept.push(part);
        if left == 0 {
            break;
        }
    }
    kept.reverse();
    kept.join("\n")
}

/// Whether older events could still add to this cut: it has room and does not begin with the chat's own summary.
pub fn wants_more(cut: &str) -> bool {
    cut.chars().count() < CUT_CHARS * 9 / 10 && !cut.contains("SUMMARY: This session is being continued")
}

/// Events in chronological order. Owner quotes survive even a later summary.
pub fn cut(events: &[Value]) -> String {
    static OWNER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?s)<cited\b[^>]*\bauthor="user"[^>]*>(.*?)</cited>|<message\b[^>]*(?:\bfrom="human"[^>]*\btrust="principal"|\btrust="principal"[^>]*\bfrom="human")[^>]*>(.*?)</message>"#).unwrap()
    });
    static SYSTEM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<system-(?:note|reminder)>.*?</system-(?:note|reminder)>").unwrap());
    let mut owners = Vec::new();
    let mut lines = Vec::new();
    for event in events {
        let p = &event["payload"];
        let user = p["type"] == "user";
        if !user && (p["type"] != "assistant" || !p["parent_tool_use_id"].is_null()) {
            continue;
        }
        let content = &p["message"]["content"];
        let mut words = Vec::new();
        for b in content
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(content))
        {
            if !user && b["type"] == "tool_use" {
                lines.push(tool(b));
                continue;
            }
            let Some(s) = b
                .as_str()
                .or_else(|| (b["type"] == "text").then(|| b["text"].as_str()).flatten())
            else {
                continue;
            };
            if user {
                words.push(s);
            } else {
                let clean = mask(&SYSTEM.replace_all(s, ""));
                if !clean.trim().is_empty() {
                    lines.push(format!("AGENT: {}", clean.chars().take(2500).collect::<String>()));
                }
            }
        }
        if !user {
            continue;
        }
        let text = words.join("\n");
        for quote in OWNER.captures_iter(&text) {
            if let Some(body) = quote.get(1).or_else(|| quote.get(2)) {
                let owner = mask(body.as_str());
                if !owners.contains(&owner) {
                    owners.push(owner);
                }
            }
        }
        let text = mask(&SYSTEM.replace_all(&text, ""));
        let text = text.trim();
        if text.starts_with("This session is being continued") {
            lines.clear();
            lines.push(format!("SUMMARY: {text}"));
        } else if !text.is_empty() {
            lines.push(format!("INCOMING: {}", text.chars().take(3000).collect::<String>()));
        }
    }
    let owner = match newest(&owners, OWNER_CHARS) {
        words if words.is_empty() => words,
        words => format!("OWNER:\n{words}\n"),
    };
    let said = newest(&lines, CUT_CHARS - owner.chars().count());
    format!("{owner}{said}").trim_end().to_owned()
}

#[cfg(test)]
mod tests;
