use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};
fn newest(dir: &Path, suffix: &str, depth: u8, found: &mut Vec<PathBuf>) {
    if depth > 4 {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|f| f.is_dir()) {
                let path = entry.path();
                let file = path.join(suffix);
                if path.to_string_lossy().contains("agent-herder") && file.is_file() {
                    found.push(file)
                }
                newest(&path, suffix, depth + 1, found);
            }
        }
    }
}
fn maximum(v: &Value) -> Option<f64> {
    match v {
        Value::Object(o) => o
            .iter()
            .filter_map(|(k, v)| {
                if k == "timeout" {
                    v.as_f64().or_else(|| maximum(v))
                } else {
                    maximum(v)
                }
            })
            .reduce(f64::max),
        Value::Array(a) => a.iter().filter_map(maximum).reduce(f64::max),
        _ => None,
    }
}
fn rows(path: &Path) -> Value {
    let Some(doc) = fs::read(path)
        .ok()
        .and_then(|s| serde_json::from_slice::<Value>(&s).ok())
    else {
        return json!([{"kind":"манифест","timeoutSeconds":null,"reason":"файл не прочитан"}]);
    };
    let Some(hooks) = doc["hooks"].as_object() else {
        return json!([{"kind":"манифест","timeoutSeconds":null,"reason":"в манифесте нет раздела hooks"}]);
    };
    json!(
        hooks
            .iter()
            .map(|(k, v)| match maximum(v) {
                Some(n) => json!({"kind":k,"timeoutSeconds":n}),
                None =>
                    json!({"kind":k,"timeoutSeconds":null,"reason":"в манифесте нет поля timeout"}),
            })
            .collect::<Vec<_>>()
    )
}
fn number(source: &str, pattern: &str) -> Option<u64> {
    let (_, tail) = source.split_once(pattern)?;
    tail.chars()
        .take_while(|c| c.is_ascii_digit() || *c == '_')
        .filter(|c| *c != '_')
        .collect::<String>()
        .parse()
        .ok()
}
fn limit(contract: &mut Value, path: &Path) {
    contract["limitSource"] = json!(path);
    let Ok(raw) = fs::read_to_string(path) else {
        contract["limitReason"] = json!("файл не прочитан");
        return;
    };
    let src: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let upper = number(&src, "value>");
    let lower = number(&src, "value<");
    if let Some(seconds) = upper.or_else(|| number(&src, "MAX_TIMEOUT_MS=").map(|ms| ms / 1000)) {
        contract["limitSeconds"] = json!(seconds);
        contract.as_object_mut().unwrap().remove("limitReason");
    } else {
        contract["limitReason"] = json!("в файле рантайма нет границы таймаута")
    }
    if let (Some(l), Some(u)) = (lower, upper) {
        contract["limitRange"] = json!(format!("{l}..{u}"))
    }
    if let Some(code) =
        raw.split('\'').skip(1).step_by(2).find(|s| {
            s.starts_with("HOOK_") && s.chars().all(|c| c.is_ascii_uppercase() || c == '_')
        })
    {
        contract["diagnosticCode"] = json!(code);
        contract["diagnosticSource"] = json!(path)
    }
    if let Some(condition) = raw
        .lines()
        .filter_map(|l| l.trim().strip_prefix("if"))
        .filter_map(|l| l.trim().strip_prefix('('))
        .filter_map(|l| l.rsplit_once(')'))
        .map(|(l, _)| l.trim())
        .find(|l| l.contains("Number.isInteger(value)"))
    {
        contract["diagnosticCondition"] = json!(condition)
    }
}
struct HookSource<'a> {
    id: &'a str,
    label: &'a str,
    manifest: Option<&'a str>,
    cache: Option<&'a str>,
    parser_paths: Vec<PathBuf>,
}

fn read_contract(home: &Path, source: HookSource<'_>) -> Value {
    let HookSource {id, label, manifest, cache, parser_paths} = source;
    let mut files = vec![];
    if let Some(path) = manifest {
        files.push(home.join(path));
    }
    if let Some(path) = cache {
        newest(&home.join(path), "hooks/hooks.json", 0, &mut files);
    }
    let file = files
        .into_iter()
        .filter(|path| path.is_file())
        .max_by_key(|p| fs::metadata(p).ok().and_then(|m| m.modified().ok()));
    let mut v = json!({"harness":id,"humanName":label,"found":file.is_some(),"source":id,"rows":[],"limitSeconds":null,"limitReason":"нет данных"});
    if let Some(path) = file {
        v["source"] = json!(path);
        v["rows"] = rows(&path);
        if let Some(parser) = parser_paths.iter().find(|p| p.is_file()) {
            limit(&mut v, parser);
        }
    } else {
        v["reason"] = json!(format!("манифест хуков не найден (искали: {id}) — нет данных"));
    }
    v
}

pub(super) fn contracts(home: &Path) -> Value {
    use herder::adapters::{claude, profiles::THREAD_OWNER, zcode};
    let packaged = std::env::var("AGENT_HERDER_PLUGIN_PARSER_HARNESS").ok();
    let mut sources = vec![
        HookSource {id:THREAD_OWNER, label:"Codex", manifest:None, cache:Some(".codex/plugins/cache"), parser_paths:vec![]},
        HookSource {id:claude::HARNESS, label:"Claude Code", manifest:None, cache:Some(".claude/plugins/cache"), parser_paths:vec![]},
        HookSource {id:zcode::events::HARNESS, label:"ZCode", manifest:None, cache:None, parser_paths:vec![]},
    ];
    if let Some(id) = packaged.as_deref().filter(|id| herder::domain::adapter::valid_harness_id(id)) {
        let suffix = "resources/app/node_modules/@mavis/plugin-hooks/src/parser.ts";
        sources.insert(0, HookSource {
            id, label:"MiniMax Code",
            manifest:Some(".minimax/plugins/agent-herder/hooks/hooks.json"), cache:None,
            parser_paths:vec![
                Path::new("/opt/minimax-code").join(suffix),
                home.join(".minimax/resources/node_modules/@mavis/plugin-hooks/src/parser.ts"),
            ],
        });
    }
    Value::Array(sources.into_iter().map(|source| read_contract(home, source)).collect())
}
