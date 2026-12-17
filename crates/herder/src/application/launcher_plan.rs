//! Pure batch decisions. Candidate keys and workspace identities come from launcher_identity.
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

type Checked<T> = Result<T, &'static str>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate<'a> {
    pub key: &'a str,
    pub native: &'a str,
    pub workspace: &'a str,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Completed,
    Unfinished,
    NeedsHuman,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub sources: Vec<String>,
    pub primary: String,
    pub verdict: Verdict,
    pub confidence: f64,
    pub topic: String,
    pub reason: String,
    pub handoff: String,
}

pub fn batch_plan_chunk_size(tokens: usize, cap: usize) -> usize {
    let limit = if cap == 0 { 32 } else { cap.min(32) };
    (tokens / 512).clamp(1, limit)
}

pub fn partition<'a>(
    sessions: &[Candidate<'a>],
    tokens: usize,
    cap: usize,
) -> Vec<Vec<Candidate<'a>>> {
    let width = batch_plan_chunk_size(tokens, cap);
    by_workspace(sessions)
        .iter()
        .flat_map(|w| w.chunks(width).map(<[_]>::to_vec))
        .collect()
}
fn by_workspace<'a>(sessions: &[Candidate<'a>]) -> Vec<Vec<Candidate<'a>>> {
    let mut workspaces = Vec::<Vec<Candidate>>::new();
    let mut positions = HashMap::new();
    for &session in sessions {
        let index = *positions.entry(session.workspace).or_insert_with(|| {
            workspaces.push(Vec::new());
            workspaces.len() - 1
        });
        workspaces[index].push(session);
    }
    workspaces
}

/// Wire aliases are local to the original request. Never reinterpret canonical keys after a split.
pub fn resolve<'a>(id: &Value, sessions: &[Candidate<'a>], wire: bool) -> Checked<&'a str> {
    let position = |n: usize| sessions.get(n.wrapping_sub(1)).map(|s| s.key);
    if wire && id.is_number() {
        let n = id
            .as_f64()
            .filter(|n| n.fract() == 0.)
            .ok_or("invalid number")?;
        return position(n as usize).ok_or("out of range");
    }
    let raw = id.as_str().ok_or("invalid id")?;
    if wire && raw.encode_utf16().count() > 128 {
        return Err("long id");
    }
    let raw = raw.trim();
    let known = sessions.iter().find(|s| s.key == raw);
    let mut native = sessions.iter().filter(|s| s.native == raw).map(|s| s.key);
    if wire {
        let digits = raw.strip_prefix('S').unwrap_or(raw);
        if matches!(digits.as_bytes().first(), Some(b'1'..=b'9'))
            && let Some(key) = digits.parse().ok().and_then(position)
        {
            if raw == digits && (known.is_some_and(|s| s.key != key) || native.any(|k| k != key)) {
                return Err("ambiguous numeric id");
            }
            return Ok(key);
        }
    }
    if let Some(s) = known {
        return Ok(s.key);
    }
    let key = native.next().ok_or("unknown session")?;
    if native.next().is_some() {
        return Err("ambiguous native id");
    }
    Ok(key)
}

pub fn missing<'a>(groups: &[Group], sessions: &[Candidate<'a>]) -> Checked<Vec<Candidate<'a>>> {
    let mut remaining: HashSet<_> = sessions.iter().map(|s| s.key).collect();
    if remaining.len() != sessions.len() {
        return Err("duplicate candidate");
    }
    for g in groups {
        if !g.sources.contains(&g.primary) {
            return Err("primary outside sources");
        }
        for id in &g.sources {
            if !remaining.remove(id.as_str()) {
                return Err("unknown or repeated source");
            }
        }
    }
    Ok(sessions
        .iter()
        .copied()
        .filter(|s| remaining.contains(s.key))
        .collect())
}

pub fn coverage(groups: &[Group], sessions: &[Candidate]) -> Checked<()> {
    if !missing(groups, sessions)?.is_empty() {
        return Err("omitted sessions");
    }
    Ok(())
}

pub fn enforce_plan_workspace_boundaries(
    groups: &[Group],
    sessions: &[Candidate],
) -> Checked<Vec<Group>> {
    missing(groups, sessions)?;
    let by_key: HashMap<_, _> = sessions.iter().map(|s| (s.key, *s)).collect();
    let mut out = vec![];
    for g in groups {
        let members: Vec<_> = g.sources.iter().map(|id| by_key[id.as_str()]).collect();
        let parts = by_workspace(&members);
        if parts.len() == 1 {
            out.push(g.clone());
            continue;
        }
        for part in parts {
            let sources: Vec<_> = part.iter().map(|s| s.key.to_owned()).collect();
            let primary = sources
                .iter()
                .find(|k| **k == g.primary)
                .unwrap_or(&sources[0]);
            let reason = "MiniMax попытался объединить разные рабочие каталоги; эта подгруппа сохранена для отдельной проверки";
            out.push(Group {
                primary: primary.clone(),
                sources,
                topic: g.topic.clone(),
                verdict: Verdict::NeedsHuman,
                confidence: 0.,
                handoff: String::new(),
                reason: reason.into(),
            });
        }
    }
    Ok(out)
}

fn clip(text: &str, max: usize) -> String {
    char::decode_utf16(text.encode_utf16().take(max))
        .map_while(Result::ok)
        .collect()
}

fn topic(text: &str) -> String {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:авто(?:матическое)?\s*продолжение\s*[—:.\-]*\s*)?(?:(?:устранение\s+)?(?:дубл\pL*|повтор\pL*)(?:\s+(?:задач\pL*|сесси\pL*))?\s*[—:.\-]*\s*)?").unwrap()
    });
    let stripped = PREFIX.replace(text, "");
    let s = stripped.trim();
    let first = s.split_whitespace().next().unwrap_or("");
    let start = match first.to_lowercase().as_str() {
        "аудита" => "Аудит",
        "проверки" => "Проверка",
        "задачи" => "Задача",
        "" => "Незавершённая задача",
        _ => {
            let mut chars = s.chars();
            let upper = chars.next().unwrap().to_uppercase();
            return clip(&format!("{upper}{}", chars.as_str()), 120);
        }
    };
    clip(&format!("{start}{}", &s[first.len()..]), 120)
}

pub fn continuation_title(text: &str) -> String {
    format!("Автопродолжение — {}", clip(&topic(text), 96))
}

fn rank(g: &Group) -> u8 {
    match g.verdict {
        Verdict::NeedsHuman if g.confidence > 0. => 3,
        Verdict::Unfinished => 2,
        Verdict::NeedsHuman => 1,
        Verdict::Completed => 0,
    }
}

fn combine(a: &str, b: &str, separator: &str, max: usize) -> String {
    if a.contains(b) {
        clip(a, max)
    } else if b.contains(a) {
        clip(b, max)
    } else {
        clip(&format!("{a}{separator}{b}"), max)
    }
}

fn merge(a: &mut Group, b: &Group) {
    a.sources.extend_from_slice(&b.sources);
    if rank(b) > rank(a) {
        a.primary = b.primary.clone();
        a.verdict = b.verdict;
        a.confidence = b.confidence;
    } else if rank(b) == rank(a) {
        a.confidence = a.confidence.max(b.confidence);
    }
    a.reason = combine(&a.reason, &b.reason, "; ", 1024);
    a.handoff = combine(
        &a.handoff,
        &b.handoff,
        "\n\n--- ДОПОЛНЕНИЕ ИЗ ДУБЛЯ ---\n\n",
        32000,
    );
}

pub fn normalize_plan(value: &Value, sessions: &[Candidate]) -> Checked<Vec<Group>> {
    let mut groups = Vec::<Group>::new();
    let mut topics = HashMap::<String, usize>::new();
    for raw in value["groups"].as_array().ok_or("invalid groups")? {
        let sources = &raw["source_session_ids"];
        let ids = sources.as_array().ok_or("invalid sources")?;
        if ids.is_empty() {
            continue;
        }
        let key = |id: &Value| resolve(id, sessions, true).map(str::to_owned);
        let text = |field: &str, max| {
            raw[field]
                .as_str()
                .filter(|s| s.encode_utf16().count() <= max && !s.trim().is_empty())
                .map(str::trim)
                .ok_or("invalid text")
        };
        let mut group = Group {
            sources: ids.iter().map(key).collect::<Checked<_>>()?,
            primary: key(&raw["primary_session_id"])?,
            verdict: Verdict::deserialize(&raw["verdict"]).map_err(|_| "invalid verdict")?,
            confidence: raw["confidence"]
                .as_f64()
                .filter(|n| (0.0..=1.0).contains(n))
                .ok_or("invalid confidence")?,
            reason: text("reason", 1024)?.into(),
            topic: topic(text("topic", 120)?),
            handoff: String::new(),
        };
        missing(std::slice::from_ref(&group), sessions)?;
        let handoff = raw["handoff"].as_str().unwrap_or("");
        if handoff.encode_utf16().count() > 32000 {
            return Err("long handoff");
        }
        group.handoff = handoff.trim().into();
        if group.verdict == Verdict::Unfinished && group.handoff.is_empty() {
            group.verdict = Verdict::NeedsHuman;
            group.confidence = 0.;
            group.reason = "MiniMax не вернул объединённый handoff; группа будет повторно проверена в следующем цикле".into();
        }
        let normalized = icu_normalizer::ComposingNormalizer::new_nfkc()
            .normalize(&group.topic)
            .to_lowercase();
        let label = normalized
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(&i) = topics.get(&label) {
            merge(&mut groups[i], &group);
            groups[i].topic = group.topic;
        } else {
            topics.insert(label, groups.len());
            groups.push(group);
        }
    }
    enforce_plan_workspace_boundaries(&groups, sessions)
}

pub fn reconcile(
    groups: &[Group],
    sessions: &[Candidate],
    clusters: &[Vec<String>],
) -> Checked<Vec<Group>> {
    coverage(groups, sessions)?;
    let workspace: HashMap<_, _> = sessions.iter().map(|s| (s.key, s.workspace)).collect();
    let numbered = (1..).zip(groups);
    let mut refs: HashMap<_, _> = numbered.map(|(i, g)| (format!("G{i}"), g)).collect();
    let mut out = vec![];
    for cluster in clusters {
        let mut merged: Option<Group> = None;
        for id in cluster {
            if id.encode_utf16().count() > 32 {
                return Err("long group ref");
            }
            let g = refs.remove(id.trim()).ok_or("unknown or repeated group")?;
            let primary = merged.as_ref().unwrap_or(g).primary.as_str();
            let w = workspace[primary];
            if g.sources.iter().any(|k| workspace[k.as_str()] != w) {
                return Err("cross-workspace cluster");
            }
            if let Some(a) = &mut merged {
                merge(a, g);
            } else {
                merged = Some(Group {
                    topic: topic(&g.topic),
                    ..g.clone()
                });
            }
        }
        out.push(merged.ok_or("empty cluster")?);
    }
    if !refs.is_empty() {
        return Err("omitted groups");
    }
    coverage(&out, sessions)?;
    Ok(out)
}

#[derive(Clone, Copy)]
pub enum Reply<'a> {
    Plan(&'a [Group]),
    Unavailable(&'a str),
    Invalid,
}

#[derive(Debug, Default, PartialEq)]
pub struct Batch<'a> {
    pub groups: Vec<Group>,
    pub omissions: Vec<Candidate<'a>>,
    pub reconcile: Vec<&'a str>,
}

pub fn collect<'a>(
    chunks: &[Vec<Candidate<'a>>],
    replies: &[(Reply, Option<Reply>)],
) -> Checked<Batch<'a>> {
    if chunks.len() != replies.len() {
        return Err("missing chunk");
    }
    let mut batch = Batch::default();
    let mut order = vec![];
    let mut needs = HashSet::new();
    for (chunk, &(first, retry)) in chunks.iter().zip(replies) {
        let w = chunk.first().ok_or("empty chunk")?.workspace;
        if chunk.iter().any(|s| s.workspace != w) {
            return Err("mixed chunk");
        }
        if order.contains(&w) {
            needs.insert(w);
        } else {
            order.push(w);
        }
        let plan = match first {
            Reply::Plan(p) if coverage(p, chunk).is_ok() => p,
            Reply::Unavailable(
                "truncated_output" | "quota_exhausted" | "invalid_json" | "provider_error"
                | "http_error",
            ) => match retry.ok_or("retry unavailable chunk")? {
                Reply::Plan(p) if missing(p, chunk).is_ok() => p,
                _ => &[],
            },
            Reply::Unavailable(_) => return Err("phase failure"),
            _ => {
                needs.insert(w);
                match retry.ok_or("retry invalid chunk")? {
                    Reply::Plan(p) => p,
                    _ => return Err("invalid repair"),
                }
            }
        };
        let omitted = missing(plan, chunk)?;
        if !omitted.is_empty() {
            needs.insert(w);
        }
        batch.omissions.extend(omitted);
        if batch.omissions.len() > 4 {
            return Err("omission limit");
        }
        batch.groups.extend_from_slice(plan);
    }
    batch.reconcile = order.into_iter().filter(|w| needs.contains(w)).collect();
    Ok(batch)
}

pub fn route_label(error: &str) -> String {
    let diagnostic = error
        .rfind('{')
        .and_then(|i| serde_json::from_str::<Value>(&error[i..]).ok())
        .unwrap_or_default();
    let model = diagnostic["model"].as_str().unwrap_or("").trim();
    if model.is_empty() {
        return "планировщик".into();
    }
    let model = clip(model, 96);
    let url = diagnostic["endpoint"]
        .as_str()
        .and_then(|s| reqwest::Url::parse(s).ok());
    match url.as_ref().and_then(|u| u.host_str()) {
        Some(host) => format!("{model} ({})", clip(host, 96)),
        None => model,
    }
}

/// Only a receipt from this search can establish an incomplete listing.
pub fn executor<'a>(
    matches: Checked<&[(&'a str, &str)]>,
    exhaustive: Option<bool>,
) -> Checked<Option<&'a str>> {
    if exhaustive == Some(false) {
        return Err("incomplete listing");
    }
    let mut live = matches?
        .iter()
        .filter(|(_, s)| !matches!(*s, "stopped" | "error"));
    let first = live.next().map(|m| m.0);
    if live.next().is_some() {
        return Err("ambiguous executor");
    }
    Ok(first)
}
#[cfg(test)]
mod tests;
