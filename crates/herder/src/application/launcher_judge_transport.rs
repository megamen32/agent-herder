//! Portable HTTP transport validation and bounded reads for both judges.
use reqwest::Url;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JudgeFailure {
    Unavailable,
    RateLimited,
    QuotaExhausted,
}

pub(crate) fn classify_429(reply: &Value) -> JudgeFailure {
    // OpenAI-compatible gateways can forward the upstream Z.AI error code verbatim.
    let error = &reply["error"];
    let code = &error["code"];
    let number = code.as_u64().or_else(|| code.as_str()?.parse().ok());
    if code == "insufficient_quota"
        || error["type"] == "insufficient_quota"
        || matches!(number, Some(1113 | 1308 | 1310 | 1316..=1321))
    {
        JudgeFailure::QuotaExhausted
    } else {
        JudgeFailure::RateLimited
    }
}

pub(crate) fn provider_endpoint(base: &str, path: &str) -> Option<Url> {
    let mut url = Url::parse(base).ok()?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !(url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))))
    {
        return None;
    }
    url.set_path(&format!("{}/{path}", url.path().trim_end_matches('/')));
    Some(url)
}

/// Apply the same classes of credential masking as the existing TypeScript judge.
pub(crate) async fn bounded_body(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, Option<reqwest::Error>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(Some)? {
        if chunk.len() > limit - bytes.len() {
            return Err(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) fn redact(text: &str) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static PATTERNS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
        [
        r"(?is)-----BEGIN [^\r\n-]*PRIVATE KEY-----.*?-----END [^\r\n-]*PRIVATE KEY-----",
        r#"(?i)\bBearer\s+[^\s"'\x60,;]+"#,
        r"(?i)\b(?:sk|pk|rk|ak|ghp|github_pat)[_-][A-Za-z0-9_-]{8,}\b",
        r#"(?i)\b(?:(?:[A-Za-z0-9]+[_-])?api[-_\s]*key|password|passwd|pwd|token|secret|client[_-]?secret|access[_-]?key|private[_-]?key|authorization)\b["']?\s*[:=]\s*["']?[^\s"'\x60,;}\]]+"#,
    ].map(|p|Regex::new(p).expect("static credential pattern"))
    });
    PATTERNS.iter().fold(text.to_owned(), |value, pattern| {
        pattern.replace_all(&value, "[REDACTED]").into_owned()
    })
}


#[cfg(test)]
mod portable_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_provider_route_and_quota_classification_remain_portable() {
        assert_eq!(provider_endpoint("https://example.invalid/v1", "chat/completions").unwrap().as_str(),
            "https://example.invalid/v1/chat/completions");
        for base in ["http://example.invalid/v1", "https://example.invalid/v1?token=x", "https://user:pass@example.invalid/v1"] {
            assert!(provider_endpoint(base,"chat/completions").is_none());
        }
        assert_eq!(classify_429(&json!({"error":{"code":"insufficient_quota"}})),JudgeFailure::QuotaExhausted);
        assert_eq!(classify_429(&json!({"error":{"message":"quota"}})),JudgeFailure::RateLimited);
        assert_eq!(redact("Bearer fixture-token-123"),"[REDACTED]");
    }
}
