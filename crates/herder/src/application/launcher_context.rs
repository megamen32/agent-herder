use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct HistoryMessage {
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ContextError {
    InvalidBudget,
    MissingUser,
    MissingAssistant,
    TooLarge,
}

#[derive(Debug, PartialEq, Eq)]
pub struct JudgeContext {
    pub last_user: String,
    pub last_assistant: String,
    pub messages: Vec<HistoryMessage>,
    pub bytes: usize,
    pub mandatory_bytes: usize,
    pub max_context_bytes: usize,
    pub hard_limit_bytes: usize,
    pub included_messages: usize,
    pub omitted_messages: usize,
    pub soft_exceeded: bool,
    pub budget_omitted: usize,
    pub current_turn_omitted: usize,
    pub input_messages: usize,
    pub duplicate_messages_removed: usize,
    pub history_truncated: bool,
    pub unsupported_messages_omitted: usize,
    pub oversized_messages_omitted: usize,
    pub incomplete_messages_omitted: usize,
    pub scan_limit_messages_omitted: usize,
}

fn redact(value: &str) -> String {
    let patterns = [
        (
            r"(?is)-----BEGIN [^\r\n-]*PRIVATE KEY-----.*?-----END [^\r\n-]*PRIVATE KEY-----",
            "[REDACTED_PRIVATE_KEY]",
        ),
        (r#"(?i)\bBearer\s+[^\s"'`,;]+"#, "[REDACTED_BEARER]"),
        (
            r"(?i)\b(?:sk|pk|rk|ak|ghp|github_pat)[_-][A-Za-z0-9_-]{8,}\b",
            "[REDACTED_API_KEY]",
        ),
        (
            r#"(?i)(\b(?:[A-Za-z0-9]+[_-])?api[-_\s]*key\b["']?\s*[:=]\s*)(["']?)[^\s"'`,;}\]]+"#,
            "${1}${2}[REDACTED_API_KEY]",
        ),
        (
            r#"(?i)(\b(?:password|passwd|pwd)\b["']?\s*[:=]\s*)(["']?)[^\s"'`,;}\]]+"#,
            "${1}${2}[REDACTED_PASSWORD]",
        ),
        (
            r#"(?i)(\b(?:token|secret|client[_-]?secret|access[_-]?key|private[_-]?key|authorization)\b["']?\s*[:=]\s*)(["']?)[^\s"'`,;}\]]+"#,
            "${1}${2}[REDACTED_SECRET]",
        ),
    ];
    patterns
        .iter()
        .fold(value.to_owned(), |text, (pattern, replacement)| {
            regex::Regex::new(pattern)
                .expect("valid redaction pattern")
                .replace_all(&text, *replacement)
                .into_owned()
        })
}

#[allow(clippy::too_many_arguments)]
pub fn judge_context_native(
    user: &str,
    assistant: &str,
    user_id: Option<&str>,
    assistant_id: Option<&str>,
    history: &[Value],
    soft: usize,
    hard: usize,
) -> Result<JudgeContext, ContextError> {
    let mut unsupported = 0;
    let start = history.len().saturating_sub(4096);
    let rows: Vec<_> = history
        .iter()
        .enumerate()
        .map(|(index, item)| {
            if index < start {
                return HistoryMessage {
                    role: String::new(),
                    content: String::new(),
                    id: None,
                };
            }
            let role = item.get("role").and_then(Value::as_str).unwrap_or("");
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| item.get("content").and_then(Value::as_str));
            let parts = item
                .get("content")
                .and_then(Value::as_array)
                .or_else(|| item.get("parts").and_then(Value::as_array));
            let content = text.map(str::to_owned).unwrap_or_else(|| {
                parts
                    .map(|parts| {
                        if parts.len() > 256 {
                            return "x".repeat(hard.saturating_add(1).min(512 * 1024 + 1));
                        }
                        parts
                            .iter()
                            .filter_map(|part| {
                                let kind = part.get("type")?.as_str()?;
                                if !["text", "input_text", "output_text", "markdown"]
                                    .contains(&kind)
                                {
                                    return None;
                                }
                                part.get("text")
                                    .and_then(Value::as_str)
                                    .or_else(|| part.get("content").and_then(Value::as_str))
                                    .filter(|s| !s.trim().is_empty())
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default()
            });
            if index >= start
                && (!["user", "assistant", "tool"].contains(&role) || content.trim().is_empty())
            {
                unsupported += 1;
            }
            HistoryMessage {
                role: role.into(),
                content,
                id: item.get("id").and_then(Value::as_str).map(str::to_owned),
            }
        })
        .collect();
    let mut result =
        judge_context_inner(user, assistant, &rows, soft, hard, [user_id, assistant_id])?;
    result.unsupported_messages_omitted = unsupported;
    result.history_truncated |= unsupported > 0;
    Ok(result)
}

pub fn judge_context(
    user: &str,
    assistant: &str,
    history: &[HistoryMessage],
    soft: usize,
    hard: usize,
) -> Result<JudgeContext, ContextError> {
    judge_context_inner(user, assistant, history, soft, hard, [None, None])
}

fn judge_context_inner(
    user: &str,
    assistant: &str,
    history: &[HistoryMessage],
    soft: usize,
    hard: usize,
    ids: [Option<&str>; 2],
) -> Result<JudgeContext, ContextError> {
    if hard == 0 || hard > 512 * 1024 || soft == 0 || soft > hard {
        return Err(ContextError::InvalidBudget);
    }
    if user.trim().is_empty() {
        return Err(ContextError::MissingUser);
    }
    if assistant.trim().is_empty() {
        return Err(ContextError::MissingAssistant);
    }
    let user = redact(user);
    let assistant = redact(assistant);
    let measure = |messages: &[HistoryMessage]| {
        serde_json::to_vec(&serde_json::json!({"lastUserMessage":user,"lastAssistantMessage":assistant,"messages":messages})).expect("strings serialize").len()
    };
    let mandatory = measure(&[]);
    if mandatory > hard {
        return Err(ContextError::TooLarge);
    }
    let mut turns: Vec<Vec<HistoryMessage>> = Vec::new();
    let mut invalid = Vec::new();
    let mut oversized_count = 0;
    for item in history.iter().skip(history.len().saturating_sub(4096)) {
        if !["user", "assistant", "tool"].contains(&item.role.as_str()) {
            continue;
        }
        let mut item = item.clone();
        let oversized = item.content.len() > hard;
        oversized_count += usize::from(oversized);
        item.content = redact(&item.content);
        item.id = item.id.map(|id| redact(&id));
        if item.role == "user" {
            invalid.push(oversized || item.content.trim().is_empty());
            turns.push(vec![item.clone()]);
        } else if (item.role == "assistant" || item.role == "tool")
            && let Some(turn) = turns.last_mut()
        {
            if oversized || item.content.trim().is_empty() {
                *invalid.last_mut().expect("turn has validity") = true;
            }
            if item.role == "tool" {
                item.role = "assistant".into();
                item.content = format!("[Инструментальный результат]\n{}", item.content);
            }
            turn.push(item.clone());
        }
    }
    let incomplete_count = turns
        .iter()
        .zip(&invalid)
        .filter(|(turn, bad)| **bad || !turn.iter().any(|m| m.role == "assistant"))
        .map(|(turn, _)| {
            turn.iter()
                .filter(|m| !m.content.trim().is_empty() && m.content.len() <= hard)
                .count()
        })
        .sum();
    turns = turns
        .into_iter()
        .zip(invalid)
        .filter_map(|(turn, invalid)| {
            (!invalid && turn.iter().any(|m| m.role == "assistant")).then_some(turn)
        })
        .collect();
    let mut duplicate = Vec::new();
    let mut duplicate_entries = Vec::new();
    for ((role, text), id) in [("user", &user), ("assistant", &assistant)]
        .into_iter()
        .zip(ids)
    {
        let matching = |by_id: bool| {
            turns.iter().enumerate().rev().find(|(_, turn)| {
                turn.iter().any(|m| {
                    m.role == role
                        && if by_id {
                            id.is_some() && m.id.as_deref() == id
                        } else {
                            m.content == *text
                        }
                })
            })
        };
        if let Some((index, _)) = matching(true).or_else(|| matching(false)) {
            let entry = turns[index]
                .iter()
                .rposition(|m| {
                    m.role == role
                        && if id.is_some() && m.id.as_deref() == id {
                            true
                        } else {
                            m.content == *text
                        }
                })
                .unwrap_or(0);
            if !duplicate_entries.contains(&(index, entry)) {
                duplicate_entries.push((index, entry));
            }
            if !duplicate.contains(&index) {
                duplicate.push(index);
            }
        }
    }
    let duplicate_count = duplicate_entries.len();
    let mut current_turn_omitted = 0;
    let mut budget_omitted = 0;
    let mut kept: Vec<HistoryMessage> = Vec::new();
    let mut full = false;
    for (index, turn) in turns.into_iter().enumerate().rev() {
        if duplicate.contains(&index) {
            current_turn_omitted += turn.len();
            continue;
        }
        let mut candidate = turn.clone();
        candidate.extend(kept.iter().cloned());
        if full || measure(&candidate) > soft {
            full = true;
            budget_omitted += turn.len();
        } else {
            kept = candidate;
        }
    }
    let bytes = measure(&kept);
    let included_messages = kept.len();
    Ok(JudgeContext {
        last_user: user,
        last_assistant: assistant,
        messages: kept,
        bytes,
        mandatory_bytes: mandatory,
        max_context_bytes: soft,
        hard_limit_bytes: hard,
        included_messages,
        omitted_messages: history.len() - included_messages,
        soft_exceeded: mandatory > soft,
        budget_omitted,
        current_turn_omitted,
        input_messages: history.len(),
        duplicate_messages_removed: duplicate_count,
        history_truncated: history.len() > 4096
            || oversized_count > 0
            || incomplete_count > 0
            || budget_omitted > 0
            || current_turn_omitted > duplicate_count,
        unsupported_messages_omitted: 0,
        oversized_messages_omitted: oversized_count,
        incomplete_messages_omitted: incomplete_count,
        scan_limit_messages_omitted: history.len().saturating_sub(4096),
    })
}

pub fn evidence_fingerprint(evidence: &str) -> String {
    Sha256::digest(format!("3\0{evidence}"))
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// shortcut: input rows are text projections, add native parts before runtime integration.
pub fn completion_evidence(messages: &[HistoryMessage], count: usize) -> String {
    let semantic: Vec<_> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| (m.role == "user" || m.role == "assistant") && !m.content.is_empty())
        .collect();
    let first = semantic.iter().find(|(_, m)| m.role == "user").copied();
    let tail_count = count.max(3) - usize::from(first.is_some());
    let mut selected: Vec<_> = first
        .into_iter()
        .chain(semantic.iter().rev().take(tail_count).copied())
        .chain(
            ["user", "assistant"]
                .into_iter()
                .filter_map(|role| semantic.iter().rev().find(|(_, m)| m.role == role).copied()),
        )
        .collect();
    selected.sort_by_key(|(i, _)| *i);
    selected.dedup_by_key(|(i, _)| *i);
    let mut bounded: Vec<_> = selected
        .iter()
        .rev()
        .filter(|(i, _)| Some(*i) != first.map(|(i, _)| i))
        .take(tail_count)
        .copied()
        .collect();
    if let Some(first) = first {
        bounded.push(first);
    }
    bounded.sort_by_key(|(i, _)| *i);
    for role in ["user", "assistant"] {
        if !bounded.iter().any(|(_, m)| m.role == role)
            && let Some(required) = selected.iter().rev().find(|(_, m)| m.role == role)
        {
            let replace = usize::from(first.is_some());
            if bounded.len() > replace {
                bounded.remove(replace);
            }
            bounded.push(*required);
        }
    }
    bounded.sort_by_key(|(i, _)| *i);
    bounded.dedup_by_key(|(i, _)| *i);
    let row = |m: &HistoryMessage| {
        let mut text = m.content.clone();
        for (pattern, replacement) in [
            (r"(?is)<think>.*?</think>|</?think>", ""),
            (
                r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
                "[СЕКРЕТ УДАЛЁН]",
            ),
            (
                r"(?i)\b(?:Bearer\s+)?(?:sk|ghp|glpat|xox[baprs])-[-A-Za-z0-9_]{12,}\b",
                "[СЕКРЕТ УДАЛЁН]",
            ),
            (
                r"(?i)\b(api[_-]?key|token|password|secret)\s*[:=]\s*([^\s,;]{8,})",
                "${1}=[СЕКРЕТ УДАЛЁН]",
            ),
        ] {
            text = regex::Regex::new(pattern)
                .expect("valid pattern")
                .replace_all(&text, replacement)
                .into_owned();
        }
        format!(
            "{}: {}",
            if m.role == "user" {
                "ПОЛЬЗОВАТЕЛЬ"
            } else {
                "АГЕНТ"
            },
            text.trim()
        )
    };
    let Some(first_text) = first
        .map(|(_, m)| row(m))
        .or_else(|| bounded.first().map(|(_, m)| row(m)))
    else {
        return String::new();
    };
    let tail = bounded
        .iter()
        .filter(|(i, _)| Some(*i) != first.map(|(i, _)| i))
        .map(|(_, m)| row(m))
        .collect::<Vec<_>>()
        .join("\n\n");
    trim_chars(
        &format!(
            "ПЕРВЫЙ ПОЛЬЗОВАТЕЛЬСКИЙ ЗАПРОС:\n{first_text}\n\nПОСЛЕДНИЙ СМЫСЛОВОЙ КОНТЕКСТ:\n{}",
            if tail.is_empty() { &first_text } else { &tail }
        ),
        120_000,
    )
}

pub fn snapshot_fingerprint(tail: &str, style_revision: u64, style_summary: &str) -> String {
    let snapshot = serde_json::json!([tail, style_revision, style_summary]);
    Sha256::digest(snapshot.to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn estimate_tokens(value: &str) -> usize {
    let ascii = value.chars().filter(char::is_ascii).count();
    ascii.div_ceil(3) + value.chars().count() - ascii
}

fn trim_chars(value: &str, max: usize) -> String {
    let chars: Vec<u16> = value.encode_utf16().collect();
    if chars.len() <= max {
        return value.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let divider = "\nПОСЛЕДНИЙ СМЫСЛОВОЙ КОНТЕКСТ:\n";
    if let Some(split) = value.find(divider) {
        let prefix_len = value[..split + divider.len()].encode_utf16().count();
        let prefix = prefix_len.min(max).min((max / 5).max(1));
        let suffix = max - prefix;
        // JavaScript slice(-0) returns the whole string, not an empty suffix.
        let suffix = if suffix == 0 { chars.len() } else { suffix };
        return String::from_utf16_lossy(
            &chars[..prefix]
                .iter()
                .chain(chars[chars.len() - suffix..].iter())
                .copied()
                .collect::<Vec<_>>(),
        );
    }
    String::from_utf16_lossy(&chars[chars.len() - max..])
}

fn trim_tokens(value: &str, cap: usize) -> String {
    if cap == 0 {
        return String::new();
    }
    let size = estimate_tokens(value);
    if size <= cap {
        return value.to_owned();
    }
    let mut max = (value.encode_utf16().count() * cap / size).max(1);
    let mut trimmed = trim_chars(value, max);
    while estimate_tokens(&trimmed) > cap && max > 1 {
        max = (max * 9 / 10).max(1);
        trimmed = trim_chars(value, max);
    }
    while estimate_tokens(&trimmed) > cap {
        trimmed.pop();
    }
    trimmed
}

/// The caller supplies a deterministic JSON request builder, including provider wrappers.
pub fn fit_serialized<F>(
    tails: &[String],
    budget: usize,
    build: F,
) -> Result<(Vec<String>, Value, usize), &'static str>
where
    F: Fn(&[String]) -> Value,
{
    let tokens = |request: &Value| estimate_tokens(&request.to_string());
    if tails.is_empty() {
        let request = build(&[]);
        let size = tokens(&request);
        return Ok((vec![], request, size));
    }
    let fixed = tokens(&build(&vec![String::new(); tails.len()]));
    if fixed > budget {
        return Err("serialized batch metadata exceeds token ceiling");
    }
    let available = budget - fixed;
    let sizes: Vec<_> = tails.iter().map(|tail| estimate_tokens(tail)).collect();
    let (mut low, mut high) = (0, *sizes.iter().max().unwrap_or(&0));
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        if sizes.iter().map(|size| (*size).min(mid)).sum::<usize>() <= available {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let mut cap = low;
    for _ in 0..8 {
        let packed: Vec<_> = tails.iter().map(|tail| trim_tokens(tail, cap)).collect();
        let request = build(&packed);
        let size = tokens(&request);
        if size <= budget {
            return Ok((packed, request, size));
        }
        let actual = size.saturating_sub(fixed).max(1);
        let next = ((cap as f64 * available as f64 / actual as f64) * 0.98).floor() as usize;
        cap = if next < cap {
            next
        } else {
            cap.saturating_sub(1)
        };
    }
    let packed = vec![String::new(); tails.len()];
    let request = build(&packed);
    let size = tokens(&request);
    if size > budget {
        Err("serialized request exceeds token ceiling")
    } else {
        Ok((packed, request, size))
    }
}

#[cfg(test)]
#[path = "launcher_context_tests.rs"]
mod tests;
