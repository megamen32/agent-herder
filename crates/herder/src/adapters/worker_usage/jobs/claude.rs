use super::*;
use sources::{append, files};
use std::path::PathBuf;
mod history;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history: Option<history::History>,
    side_offsets: BTreeMap<String, u64>,
    seen: BTreeSet<String>,
    last: BTreeMap<String, [f64; 5]>,
    pub(super) worker: bool,
    pending: bool,
    agents: bool,
}
fn at(v: &Value) -> Option<i64> {
    let s = v["payload"]["timestamp"]
        .as_str()
        .or(v["created_at"].as_str())
        .or(v["timestamp"].as_str())?;
    Some(chrono::DateTime::parse_from_rfc3339(s).ok()?.timestamp())
}
fn delta(old: [f64; 5], new: [f64; 5]) -> [f64; 5] {
    if (0..5).any(|i| new[i] < old[i]) {
        new
    } else {
        std::array::from_fn(|i| new[i] - old[i])
    }
}
fn consume(c: &mut Cursor, v: &Value, start: i64) {
    let Some(t) = at(v) else { return };
    let p = v.get("payload").unwrap_or(v);
    let day = t.div_euclid(86400);
    let n = |v: &Value, k: &str| v[k].as_f64().unwrap_or_default();
    if p["type"] == "assistant" && t >= start {
        let m = &p["message"];
        let (Some(id), Some(model)) = (m["id"].as_str(), m["model"].as_str()) else {
            return;
        };
        if !c.claude.seen.insert(id.into()) {
            return;
        }
        let side = p["isSidechain"] == true || !p["parent_tool_use_id"].is_null();
        let name = format!("claude/{model}");
        let u = &m["usage"];
        let tokens = if v.get("payload").is_some() || c.claude.worker {
            c.claude.pending = true;
            c.claude.agents |= side;
            [0.; 4]
        } else {
            [
                "input_tokens",
                "output_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ]
            .map(|k| n(u, k))
        };
        c.add(t, name.clone(), tokens);
        if side {
            c.days
                .get_mut(&day)
                .unwrap()
                .get_mut(&name)
                .unwrap()
                .subagent_calls += 1;
        }
    }
    if p["type"] != "result" {
        return;
    }
    let Some(models) = p["modelUsage"].as_object().filter(|m| !m.is_empty()) else {
        return;
    };
    c.claude.pending = false;
    c.claude.agents |= n(&p["subagent_stats"], "spawned") > 0.;
    for (model, u) in models {
        let total = [
            "inputTokens",
            "outputTokens",
            "cacheReadInputTokens",
            "cacheCreationInputTokens",
            "costUSD",
        ]
        .map(|k| n(u, k));
        let old = c
            .claude
            .last
            .insert(model.clone(), total)
            .unwrap_or_default();
        let d = if c.claude.worker {
            total
        } else {
            delta(old, total)
        };
        if t < start || d == [0.; 5] {
            continue;
        }
        // Only herder's own workers name a provider (FastAgent: codex or a coding plan).
        let provider = p["provider"].as_str().filter(|_| c.claude.worker).unwrap_or("claude");
        let sum = c
            .days
            .entry(day)
            .or_default()
            .entry(format!("{provider}/{model}"))
            .or_default();
        if c.claude.worker {
            sum.calls += p["calls"].as_u64().unwrap_or_default();
        }
        for (x, y) in sum.tokens.iter_mut().zip(d) {
            *x += y;
        }
        if u["costUSD"].is_number() {
            *sum.usd.get_or_insert(0.) += d[4];
        }
    }
}
fn projects(dir: &Path, files_by_id: &mut BTreeMap<String, PathBuf>, nodes: &Nodes) {
    for path in files(dir) {
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            projects(&path, files_by_id, nodes);
            continue;
        }
        if let Some(id) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_suffix(".jsonl"))
            && nodes.contains_key(id)
        {
            files_by_id.entry(id.into()).or_insert(path);
        }
    }
}
pub(super) fn update(
    home: &Path,
    rows: &[Value],
    nodes: &mut Nodes,
    cache: &mut BTreeMap<String, Cursor>,
    first: i64,
    today: i64,
    count: &mut usize,
    issues: &mut Vec<&'static str>,
    events: &mut impl FnMut(&str, Option<&str>) -> Option<Value>,
) {
    let mut paths = BTreeMap::new();
    let mut workers = BTreeMap::new();
    let dirs = files(home)
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n == ".claude" || n.to_string_lossy().starts_with(".claude-"))
        })
        .chain(std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from))
        .chain([home.join(".fast-agent")])
        .chain(std::env::var_os("FAST_AGENT_HOME").map(PathBuf::from));
    for dir in dirs {
        projects(&dir.join("projects"), &mut paths, nodes);
        for path in files(&dir.join("herder-workers")) {
            if let Some(id) = path.file_name().and_then(|s| s.to_str())
                && nodes.contains_key(id)
                && path.join("usage.jsonl").is_file()
            {
                workers.insert(id.to_owned(), path.join("usage.jsonl"));
            }
        }
    }
    let mut bytes = 0;
    for (id, path) in paths
        .iter()
        .filter(|(id, _)| !workers.contains_key(*id))
        .chain(workers.iter())
    {
        let c = cache.entry(id.clone()).or_default();
        if workers.contains_key(id) != c.claude.worker {
            *c = Cursor::default();
            c.claude.worker = workers.contains_key(id);
        }
        if append(path, c, (today - 7) * 86400, count, &mut bytes, consume).is_err()
            || path.metadata().is_ok_and(|m| m.len() > c.offset)
        {
            issues.push("Claude: часть записей ещё не прочитана");
        }
        if !c.claude.worker {
            for side in files(&path.with_extension("").join("subagents")) {
                if side.is_symlink() || side.extension().is_none_or(|ext| ext != "jsonl") {
                    continue;
                }
                let Some(name) = side
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| s.starts_with("agent-"))
                else {
                    continue;
                };
                let offset = c.claude.side_offsets.get(name).copied().unwrap_or(0);
                let main = std::mem::replace(&mut c.offset, offset);
                if side.metadata().is_ok_and(|m| m.len() < offset) {
                    c.offset = 0;
                }
                if append(&side, c, (today - 7) * 86400, count, &mut bytes, consume).is_err()
                    || side.metadata().is_ok_and(|m| m.len() > c.offset)
                {
                    issues.push("Claude: журнал подагента прочитан не полностью");
                }
                c.claude
                    .side_offsets
                    .insert(name.to_owned(), std::mem::replace(&mut c.offset, main));
            }
        }
    }
    let mut web = rows
        .iter()
        .filter_map(|r| Some((r["id"].as_str().or(r["nativeSessionId"].as_str())?, r)))
        .filter(|(id, _)| id.starts_with("session_"))
        .collect::<Vec<_>>();
    web.sort_by_key(|(id, row)| {
        (
            history::priority(cache.get(*id), first),
            std::cmp::Reverse(row["lastActivity"].as_str()),
        )
    });
    let mut seen = BTreeSet::new();
    let mut budget = 4;
    for (id, row) in web {
        if !seen.insert(id)
            || row["lastActivity"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .is_some_and(|d| d.timestamp() < first * 86400)
        {
            continue;
        }
        let c = cache.entry(id.into()).or_default();
        let node = nodes.get_mut(id).unwrap();
        if let Some(reason) = history::read(c, first, today, &mut budget, count, |cursor| {
            events(id, cursor)
        }) {
            node.missing.insert(reason.into());
        }
        if c.claude.agents {
            node.missing
                .insert("Claude: включение токенов подагентов в итог не подтверждено".into());
        }
    }
    for (id, c) in cache.iter() {
        if c.claude.pending
            && let Some(node) = nodes.get_mut(id)
        {
            node.missing.insert("Claude: нет итога хода".into());
        }
    }
}
#[test]
fn counters() {
    for (old, new, want) in [(0., 5., 5.), (5., 5., 0.), (5., 7., 2.), (7., 1., 1.)] {
        assert_eq!(delta([old; 5], [new; 5]), [want; 5]);
    }
}
#[test]
fn day_boundary_and_local_calls() {
    let mut c = Cursor::default();
    for (timestamp, n) in [("2026-12-27T23:59:00Z", 6), ("2026-12-28T00:00:00Z", 10)] {
        consume(
            &mut c,
            &json!({"created_at":timestamp,"payload":{"type":"result","modelUsage":{"m":{"inputTokens":n}}}}),
            1798416000,
        );
    }
    let day = 1798416000 / 86400;
    assert_eq!(c.days[&day]["claude/m"].tokens[0], 4.);
    for _ in 0..2 {
        consume(
            &mut c,
            &json!({"type":"assistant","timestamp":"2026-12-28T00:00:00Z","isSidechain":true,"message":{"id":"a","model":"m","usage":{"output_tokens":7}}}),
            0,
        );
    }
    assert_eq!(c.days[&day]["claude/m"].subagent_calls, 1);
    assert_eq!(c.days[&day]["claude/m"].tokens[1], 7.);
}

#[test]
fn fast_agent_turns_are_independent_usage_records() {
    let mut c = Cursor::default();
    c.claude.worker = true;
    for _ in 0..2 {
        consume(&mut c, &json!({"type":"result","timestamp":"2026-12-28T00:00:00Z",
            "provider":"codex","calls":2,"modelUsage":{"gpt-6.3-astra":{"inputTokens":7,"cacheReadInputTokens":3,"outputTokens":2}}}), 0);
    }
    let total = &c.days.values().next().unwrap()["codex/gpt-6.3-astra"];
    assert_eq!(total.calls, 4);
    assert_eq!(total.tokens, [14., 4., 6., 0.]);
}

#[test]
fn a_worker_record_of_a_coding_plan_is_counted_on_that_plan() {
    let mut c = Cursor::default();
    c.claude.worker = true;
    consume(&mut c, &json!({"type":"result","timestamp":"2026-12-28T00:00:00Z",
        "provider":"zai-coding-plan-herder-glm-pro","calls":1,"modelUsage":{"glm-5.4":{"inputTokens":5}}}), 0);
    let names: Vec<_> = c.days.values().next().unwrap().keys().cloned().collect();
    assert_eq!(names, ["zai-coding-plan-herder-glm-pro/glm-5.4"]);
}
