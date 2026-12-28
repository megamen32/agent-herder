//! Keep only byte cursors and token aggregates. Never persist prompts or tool results.
use super::{Tokens, Usage, load, save};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::Path,
};

#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    offset: u64,
    model: String,
    total: Option<u64>,
    sums: BTreeMap<i64, BTreeMap<String, Tokens>>,
}

pub(super) fn delta(info: &Value) -> Tokens {
    let usage = &info["last_token_usage"];
    let n = |key: &str| usage[key].as_f64().unwrap_or_default();
    let read = n("cached_input_tokens");
    let write = n("cache_write_input_tokens");
    // Codex includes cached input and reasoning in its headline totals.
    [
        (n("input_tokens") - read - write).max(0.),
        n("output_tokens"),
        read,
        write,
    ]
}

fn event(mut cursor: Cursor, row: &Value) -> Cursor {
    let p = &row["payload"];
    if row["type"] == "turn_context" {
        cursor.model = p["model"].as_str().unwrap_or_default().to_owned();
    }
    if p["type"] != "token_count" {
        return cursor;
    }
    let info = &p["info"];
    let Some(total) = info["total_token_usage"]["total_tokens"].as_u64() else {
        return cursor;
    };
    if cursor.total.replace(total) == Some(total) {
        return cursor;
    }
    let Some(reset) = p["rate_limits"]["primary"]["resets_at"].as_i64() else {
        return cursor;
    };
    let Some(at) = row["timestamp"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    else {
        return cursor;
    };
    if !(reset - 604800..reset).contains(&at.timestamp()) || cursor.model.is_empty() {
        return cursor;
    }
    let delta = delta(info);
    let sum = cursor
        .sums
        .entry(reset)
        .or_default()
        .entry(cursor.model.clone())
        .or_default();
    for (x, y) in sum.iter_mut().zip(delta) {
        *x += y;
    }
    cursor
}

fn append(path: &Path, mut cursor: Cursor) -> std::io::Result<Cursor> {
    let mut file = fs::File::open(path)?;
    if file.metadata()?.len() < cursor.offset {
        cursor = Cursor::default();
    }
    file.seek(SeekFrom::Start(cursor.offset))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        let len = reader.read_line(&mut line)?;
        if len == 0 || !line.ends_with('\n') {
            break;
        }
        if (line.contains("turn_context") || line.contains("token_count"))
            && let Ok(row) = serde_json::from_str(&line)
        {
            cursor = event(cursor, &row);
        }
        cursor.offset += len as u64;
    }
    Ok(cursor)
}

fn files(path: &Path) -> impl Iterator<Item = std::path::PathBuf> + use<> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
}

pub(super) fn read(home: &Path, root: &Path, resets: &[i64]) -> Vec<Usage> {
    let Some(first) = resets.iter().min() else {
        return vec![];
    };
    let cache = root.join("worker-codex.json");
    let mut old: BTreeMap<String, Cursor> =
        serde_json::from_value(load(&cache)).unwrap_or_default();
    let mut next = BTreeMap::new();
    let mut rows = vec![];
    let dirs = files(home).filter(|p| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(".codex"))
    });
    for path in dirs
        .flat_map(|d| files(&d.join("sessions")))
        .flat_map(|p| files(&p))
        .flat_map(|p| files(&p))
        .flat_map(|p| files(&p))
    {
        if path.extension().is_none_or(|x| x != "jsonl") {
            continue;
        }
        let Ok(meta) = path.metadata() else { continue };
        use std::os::unix::fs::MetadataExt;
        if meta.mtime() < first - 604800 {
            continue;
        }
        let key = format!("{}:{}", meta.dev(), meta.ino());
        if next.contains_key(&key) {
            continue;
        }
        let previous = old.remove(&key).unwrap_or_default();
        let cursor = if previous.offset == meta.len() {
            previous
        } else {
            let Ok(c) = append(&path, previous) else {
                continue;
            };
            c
        };
        for (reset, models) in &cursor.sums {
            if resets.contains(reset) {
                for (model, tokens) in models {
                    rows.push(Usage {
                        model: format!("codex/{model}"),
                        tokens: *tokens,
                        item: false,
                    });
                }
            }
        }
        next.insert(key, cursor);
    }
    save(&cache, &serde_json::json!(next));
    rows
}

#[test]
fn counts_changed_totals_once_by_reset_and_model() {
    use serde_json::json;
    let mut c = event(
        Cursor::default(),
        &json!({"type":"turn_context","payload":{"model":"sol"}}),
    );
    for (total, reset) in [(1, 100), (1, 100), (2, 200)] {
        c = event(
            c,
            &json!({"timestamp":"1970-01-01T00:00:01Z","payload":{"type":"token_count","rate_limits":{"primary":{"resets_at":reset}},"info":{"total_token_usage":{"total_tokens":total},"last_token_usage":{"input_tokens":10,"cached_input_tokens":8,"output_tokens":4}}}}),
        );
    }
    assert_eq!(c.sums[&100]["sol"], [2., 4., 8., 0.]);
    assert_eq!(c.sums[&200]["sol"], [2., 4., 8., 0.]);
}
