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
    pub soft_exceeded: bool,
    pub budget_omitted: usize,
    pub current_turn_omitted: usize,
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

pub fn judge_context(
    user: &str,
    assistant: &str,
    history: &[HistoryMessage],
    soft: usize,
    hard: usize,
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
    for item in history.iter().skip(history.len().saturating_sub(4096)) {
        let mut item = item.clone();
        let oversized = item.content.len() > hard;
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
    turns = turns
        .into_iter()
        .zip(invalid)
        .filter_map(|(turn, invalid)| {
            (!invalid && turn.iter().any(|m| m.role == "assistant")).then_some(turn)
        })
        .collect();
    let mut duplicate = Vec::new();
    for (role, text) in [("user", &user), ("assistant", &assistant)] {
        if let Some((index, _)) = turns
            .iter()
            .enumerate()
            .rev()
            .find(|(_, turn)| turn.iter().any(|m| m.role == role && m.content == *text))
            && !duplicate.contains(&index)
        {
            duplicate.push(index);
        }
    }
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
    Ok(JudgeContext {
        last_user: user,
        last_assistant: assistant,
        messages: kept,
        bytes,
        soft_exceeded: mandatory > soft,
        budget_omitted,
        current_turn_omitted,
    })
}

pub fn evidence_fingerprint(evidence: &str) -> String {
    Sha256::digest(format!("3\0{evidence}"))
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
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
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= max {
        return value.to_owned();
    }
    if max == 0 {
        return String::new();
    }
    let divider = "\nПОСЛЕДНИЙ СМЫСЛОВОЙ КОНТЕКСТ:\n";
    if let Some(split) = value.find(divider) {
        let prefix_len = value[..split + divider.len()].chars().count();
        let prefix = prefix_len.min(max).min((max / 5).max(1));
        let suffix = max - prefix;
        return chars[..prefix]
            .iter()
            .chain(chars[chars.len() - suffix..].iter())
            .collect();
    }
    chars[chars.len() - max..].iter().collect()
}

fn trim_tokens(value: &str, cap: usize) -> String {
    if cap == 0 {
        return String::new();
    }
    let size = estimate_tokens(value);
    if size <= cap {
        return value.to_owned();
    }
    let mut max = (value.chars().count() * cap / size).max(1);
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
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mandatory_pair_survives_soft_limit_and_complete_turns_are_evicted() {
        let history = vec![
            message("user", "old"),
            message("assistant", "old answer"),
            message("user", "new"),
            message("assistant", "new answer"),
        ];
        let one = judge_context("latest", "answer", &history[2..], 10000, 10000).unwrap();
        let all = judge_context("latest", "answer", &history, one.bytes, 10000).unwrap();
        assert_eq!(all.messages, history[2..]);
        assert_eq!(all.budget_omitted, 2);
        let soft = judge_context("я🧭", "ответ", &history, 1, 10000).unwrap();
        assert!(soft.soft_exceeded);
        assert!(soft.messages.is_empty());
        assert_eq!(
            judge_context("", "answer", &history, 1, 10000),
            Err(ContextError::MissingUser)
        );
        assert_eq!(
            judge_context("latest", "answer", &history, 1, 10),
            Err(ContextError::TooLarge)
        );
    }

    fn message(role: &str, content: &str) -> HistoryMessage {
        HistoryMessage {
            role: role.into(),
            content: content.into(),
            id: None,
        }
    }

    #[test]
    fn current_turn_is_deduplicated_without_orphaning_reply() {
        let history = vec![
            message("user", "old"),
            message("assistant", "reply"),
            message("user", "latest"),
            message("assistant", "progress"),
            message("assistant", "answer"),
        ];
        let result = judge_context("latest", "answer", &history, 10000, 10000).unwrap();
        assert_eq!(result.messages, history[..2]);
        assert_eq!(result.current_turn_omitted, 3);
    }

    #[test]
    fn secrets_are_redacted_before_context_is_measured() {
        let result = judge_context(
            "password=not-a-real-password",
            "Bearer test-token",
            &[],
            1024,
            1024,
        )
        .unwrap();
        assert_eq!(result.last_user, "password=[REDACTED_PASSWORD]");
        assert_eq!(result.last_assistant, "[REDACTED_BEARER]");
    }

    #[test]
    fn tool_result_stays_with_its_turn_and_oversized_turn_is_excluded() {
        let history = vec![
            message("user", "old"),
            message("assistant", "answer"),
            message("user", "new"),
            message("tool", "data"),
            message("assistant", "x".repeat(1025).as_str()),
        ];
        let result = judge_context("latest", "answer now", &history, 1024, 1024).unwrap();
        assert_eq!(result.messages, history[..2]);
    }

    #[test]
    fn serialized_request_fits_with_nested_escaping() {
        let tail = format!(
            "ПЕРВЫЙ ПОЛЬЗОВАТЕЛЬСКИЙ ЗАПРОС:\nцель\n\nПОСЛЕДНИЙ СМЫСЛОВОЙ КОНТЕКСТ:\n{}конец",
            "\"\\\n".repeat(7000)
        );
        let sessions = vec![tail; 6];
        let build = |items: &[String]| json!({"model":"MiniMax", "messages":[{"content":serde_json::to_string(items).unwrap()}]});
        let (packed, request, tokens) = fit_serialized(&sessions, 48000, build).unwrap();
        assert_eq!(packed.len(), 6);
        assert_eq!(
            tokens,
            estimate_tokens(&serde_json::to_string(&request).unwrap())
        );
        assert!(tokens <= 48000);
        assert!(
            packed
                .iter()
                .all(|s| s.contains("ПЕРВЫЙ ПОЛЬЗОВАТЕЛЬСКИЙ ЗАПРОС")
                    && s.contains("ПОСЛЕДНИЙ СМЫСЛОВОЙ КОНТЕКСТ"))
        );
    }

    #[test]
    fn metadata_over_budget_is_an_error() {
        assert!(fit_serialized(&["tail".into()], 2, |_| json!({"metadata":"too long"})).is_err());
    }

    #[test]
    fn evidence_hash_is_versioned_and_stable() {
        assert_eq!(
            evidence_fingerprint("abc"),
            "4719e93f644e2b399049c5188952b4993bbbf55e866ca94a060d7d2e061aae92"
        );
        assert_ne!(evidence_fingerprint("abc"), evidence_fingerprint("abd"));
        assert_eq!(
            snapshot_fingerprint("tail", 1, "style"),
            snapshot_fingerprint("tail", 1, "style")
        );
        assert_ne!(
            snapshot_fingerprint("tail", 1, "style"),
            snapshot_fingerprint("tail", 2, "style")
        );
    }

    #[test]
    fn token_estimate_counts_unicode_scalars_and_ascii() {
        assert_eq!(estimate_tokens("abcdeя🧭"), 4);
    }
}
