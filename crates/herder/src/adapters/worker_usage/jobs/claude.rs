use super::*;
use sources::{append, files};
use std::path::PathBuf;

#[derive(Default, Serialize, Deserialize)]
pub(super) struct State {
    seq: u64,
    checked: i64,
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
        // Worker totals are billed at result time; only message usage gives a call median.
        let sum = c.days.get_mut(&day).unwrap().get_mut(&name).unwrap();
        sum.outputs.pop();
        if let Some(output) = u["output_tokens"].as_u64() {
            sum.outputs.push(output);
        }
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
        let sum = c
            .days
            .entry(day)
            .or_default()
            .entry(format!("claude/{model}"))
            .or_default();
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
    events: &mut impl FnMut(&str, u64) -> Option<(Vec<Value>, bool)>,
) {
    let mut paths = BTreeMap::new();
    let mut workers = BTreeMap::new();
    let dirs = files(home)
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n == ".claude" || n.to_string_lossy().starts_with(".claude-"))
        })
        .chain(std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from));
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
            cache.get(*id).map_or(0, |c| c.claude.checked),
            std::cmp::Reverse(row["lastActivity"].as_str()),
        )
    });
    let mut seen = BTreeSet::new();
    let mut attempts = 0;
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
        let mut more = true;
        if attempts < 4 {
            c.claude.checked = chrono::Utc::now().timestamp_millis();
            attempts += 1;
        }
        if let Some((page, partial)) = events(id, c.claude.seq) {
            more = partial;
            for v in page {
                let Some(seq) = v["sequence_num"]
                    .as_u64()
                    .or_else(|| v["sequence_num"].as_str()?.parse().ok())
                else {
                    more = true;
                    break;
                };
                if seq <= c.claude.seq {
                    continue;
                }
                consume(c, &v, (today - 7) * 86400);
                c.claude.seq = seq;
                *count += 1;
            }
        }
        if more {
            node.missing
                .insert("часть расхода Claude не видна: остались события".into());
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
