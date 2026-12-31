//! Thin adapter for the public, read-only MCP `get_model` method. The site's
//! bulk JSON cannot be downloaded reliably on the deployment network, and
//! the category leaderboard is capped at 50 (Luna and GLM Flash rank lower).
use super::{FILE, Score, Snapshot, daily_rating, valid_score};
use futures_util::{StreamExt, TryStreamExt, stream};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const ENDPOINT: &str = "https://api.llmbenchmark.ai/mcp";
const BOARD: &str = "Vibe Coding Index";

// Public enrollment, independent of any installation. The matcher on the
// source is fuzzy: verify both returned identifiers before trusting a score.
pub(super) const MODELS: &[(&str, &str)] = &[
    ("gpt-6-3-astra", "openai/gpt-6.3-astra"),
    ("gpt-6-2-astra", "openai/gpt-6.2-astra"),
    ("gpt-6-2-sol", "openai/gpt-6.2-sol"),
    ("gpt-6-1-terra", "openai/gpt-6.1-terra"),
    ("gpt-6-luna", "openai/gpt-6-luna"),
    ("deepseek-v4-1-flash-1017", "deepseek/deepseek-v4.1-flash-1017"),
    ("deepseek-v4-1-flash-1214", "deepseek/deepseek-v4.1-flash-1214"),
    ("minimax-minimax-m4", "minimax/minimax-m4"),
    ("minimax-minimax-m3-1-flash", "minimax/minimax-m3.1-flash"),
    ("glm-5-4", "z-ai/glm-5.4"),
    ("glm-5-3-flash", "z-ai/glm-5.3-flash"),
    ("claude-opus-5-6", "anthropic/claude-opus-5.6"),
    ("claude-opus-5-5", "anthropic/claude-opus-5.5"),
    ("claude-sonnet-5-6", "anthropic/claude-sonnet-5.6"),
    ("claude-haiku-5-5", "anthropic/claude-haiku-5.5"),
    ("claude-haiku-4-5", "anthropic/claude-haiku-4.5"),
];

/// Resolve an installed model identifier only within its known source provider.
/// Harness/provider aliases are confined to this source adapter; an unrelated
/// provider with the same model suffix must not inherit its rating.
pub(super) fn model_key(resolved: &str) -> Option<String> {
    let lower = resolved.to_ascii_lowercase();
    let (provider, id) = lower.rsplit_once('/')?;
    MODELS.iter().find_map(|(_, key)| {
        let (canonical_provider, canonical_id) = key.rsplit_once('/')?;
        let provider_matches = provider == canonical_provider || matches!(
            (provider, canonical_provider),
            ("opencodex" | "codex" | "ocx", "openai")
                | ("claude-code" | "claude", "anthropic")
                | ("zai-coding-plan" | "zhipuai-coding-plan" | "zhipuai" | "zhipu" | "zai" | "z-ai" | "glm", "z-ai")
                | ("minimax-coding-plan", "minimax")
        );
        let id_matches = canonical_id == id || canonical_id.replace('.', "-") == id;
        (provider_matches && id_matches).then(|| (*key).to_owned())
    })
}

pub(super) fn snapshot(
    previous: Option<&Snapshot>,
    replies: Vec<(String, Value)>,
) -> Result<Snapshot, String> {
    let bad = |detail: &str| format!("Ответ LLMBenchmark.ai не принят: {detail}.");
    let mut scores = BTreeMap::new();
    let mut date = None;
    for (slug, reply) in replies {
        let (_, key) = MODELS.iter().find(|(known, _)| *known == slug.as_str())
            .ok_or_else(|| bad("неизвестный идентификатор"))?;
        let data = &reply["result"]["structuredContent"];
        if reply["result"]["isError"] != false
            || data["slug"].as_str() != Some(slug.as_str())
            || data["openrouter_id"].as_str() != Some(*key)
            || data["source"] != "LLMBenchmark.ai"
            || !data["license"].as_str().is_some_and(|license| license.starts_with("CC BY 4.0,"))
        {
            return Err(bad("другая модель, версия или неподтверждённый источник"));
        }
        let stamp = data["data_date"].as_str()
            .filter(|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok())
            .ok_or_else(|| bad("нет даты"))?;
        if date.as_deref().is_some_and(|prior| prior != stamp)
            || previous.is_some_and(|prior| prior.date.as_str() > stamp)
        {
            return Err(bad("даты не совпадают или ответ старее копии"));
        }
        date = Some(stamp.to_owned());
        let Some(coding) = data["scores_by_category"].get("coding") else {
            if data["missing_categories"].as_array().is_some_and(|categories| categories.iter().any(|name| name == "coding")) {
                continue;
            }
            return Err(bad("нет поля рейтинга"));
        };
        let score = coding["score"].as_f64().filter(|score| valid_score(*score))
            .ok_or_else(|| bad("оценка вне шкалы 0–100"))?;
        if coding["board"] != BOARD || coding["unit"] != "points" {
            return Err(bad("другая шкала рейтинга"));
        }
        if previous.and_then(|prior| prior.scores.get(*key))
            .is_some_and(|prior| (prior.score - score).abs() > 10.0)
        {
            return Err(format!("Оценка {key} изменилась больше чем на 10 баллов."));
        }
        scores.insert((*key).to_owned(), Score { score, effort: coding["effort"].as_str().map(str::to_owned) });
    }
    let date = date.filter(|_| !scores.is_empty()).ok_or_else(|| bad("нет оценок"))?;
    Ok(Snapshot { date, scores })
}

async fn get_model(slug: &'static str) -> Result<(String, Value), String> {
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "get_model", "arguments": {"model": slug}}
    }).to_string();
    // curl is already a supported installation dependency. Its gzip negotiation
    // keeps replies small enough to arrive intact here; disable curlrc, proxies
    // and redirects. The only payload is a public, compiled-in model slug.
    let output = tokio::process::Command::new("curl")
        .args([
            "-q", "--noproxy", "*", "--proto", "=https", "--http1.1", "--fail", "--silent",
            "--max-time", "15", "--max-filesize", "131072", "--compressed",
            "-H", "Connection: close", "-H", "Accept-Encoding: gzip",
            "-H", "Content-Type: application/json", "-H", "Accept: application/json, text/event-stream",
            "--data-binary", &request, ENDPOINT,
        ])
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|_| "Не удалось запустить загрузку рейтинга.".to_owned())?;
    if !output.status.success() {
        return Err("Источник LLMBenchmark.ai не ответил полностью.".into());
    }
    let response = serde_json::from_slice(&output.stdout)
        .map_err(|_| "Не удалось разобрать ответ LLMBenchmark.ai.".to_owned())?;
    Ok((slug.to_owned(), response))
}

pub(super) async fn refresh(root: &Path) -> io::Result<()> {
    fs::create_dir_all(root)?;
    let guard = OpenOptions::new().write(true).create(true).truncate(false)
        .open(root.join("worker-coding-rating.lock"))?;
    match guard.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
        Err(std::fs::TryLockError::Error(error)) => return Err(error),
    }
    let path = root.join(FILE);
    let mut cache = daily_rating::read(&path)?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    if !cache.due(now) {
        return Ok(());
    }
    cache.checked_at = now;
    cache.problem = Some(daily_rating::CHECKING.into());
    daily_rating::write(&path, &cache)?;

    let replies = stream::iter(MODELS.iter().map(|(slug, _)| get_model(slug)))
        .buffer_unordered(4).try_collect().await;
    let candidate = replies.and_then(|replies| snapshot(cache.good.as_ref(), replies));
    cache.finish(candidate);
    daily_rating::write(&path, &cache)
}
