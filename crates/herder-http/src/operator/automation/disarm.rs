use super::*;
use serde::{Deserialize, Serialize};
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    scope: String,
    forbidden: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    owner: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    reason: String,
    #[serde(default)]
    created_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    policy_revision: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    work_keys: Vec<String>,
}
impl Record {
    fn new(scope: String, forbidden: bool, at: &str) -> Self {
        Self {
            scope,
            forbidden,
            owner: String::new(),
            reason: String::new(),
            created_at: at.into(),
            policy_revision: String::new(),
            work_keys: vec![],
        }
    }
}
fn area(key: &str) -> String {
    let parts: Vec<_> = key.split('\0').collect();
    match parts.as_slice() {
        ["project", p] if p.starts_with('/') => p.to_string(),
        [_, cwd, _] if !cwd.is_empty() => cwd.to_string(),
        _ => "*".into(),
    }
}
fn canonical(p: &str) -> String {
    if p == "*" {
        return p.into();
    }
    fs::canonicalize(p)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| {
            let s = p.trim_end_matches('/');
            if s.is_empty() { "/".into() } else { s.into() }
        })
}
fn keys(v: &Value) -> Option<Vec<String>> {
    let mut out = vec![];
    for s in v.as_array()? {
        let s = s.as_str()?.trim();
        let key = if s.contains('\0') {
            s.to_owned()
        } else {
            let (first, rest) = s.split_once('|')?;
            let first = first.trim();
            if first == "project" && !rest.contains('|') && !rest.trim().is_empty() {
                format!("project\0{}", rest.trim())
            } else {
                let (dir, name) = rest.rsplit_once('|')?;
                if [first, dir.trim(), name.trim()].contains(&"") {
                    return None;
                }
                format!("{first}\0{}\0{}", dir.trim(), name.trim())
            }
        };
        if !out.contains(&key) {
            out.push(key)
        }
    }
    Some(out)
}
fn exact(key: String, at: &str) -> Record {
    let mut r = Record::new(canonical(&area(&key)), true, at);
    r.work_keys.push(key);
    r
}
fn build(mut records: Vec<Record>, at: &str, blocked: Option<Vec<String>>) -> Value {
    records.sort_by(|a, b| a.scope.cmp(&b.scope));
    let broad = records
        .iter()
        .find(|r| r.scope == "*" && r.work_keys.is_empty());
    let mut keys = vec![];
    for k in blocked.unwrap_or_else(|| records.iter().flat_map(|r| r.work_keys.clone()).collect()) {
        if !keys.contains(&k) {
            keys.push(k)
        }
    }
    let mut v = json!({"version":2,"records":records,"changedBy":"owner","changedAt":at,"disarmed":broad.is_some_and(|r|r.forbidden),"blockedWorkKeys":keys});
    if let Some(r) = broad.filter(|r| !r.reason.is_empty()) {
        v["reason"] = json!(r.reason)
    }
    v
}
fn parse(raw: &[u8]) -> Option<Value> {
    let v: Value = serde_json::from_slice(raw).ok()?;
    let at = v["changedAt"].as_str().unwrap_or("");
    let blocked = v
        .get("blockedWorkKeys")
        .map(|x| serde_json::from_value::<Vec<String>>(x.clone()))
        .transpose()
        .ok()?;
    let records = match v["version"].as_u64()? {
        2 => serde_json::from_value::<Vec<Record>>(v["records"].clone()).ok()?,
        1 => {
            let mut r = Record::new("*".into(), v["disarmed"].as_bool()?, at);
            r.reason = v["reason"].as_str().unwrap_or("").into();
            let mut a = vec![r];
            a.extend(blocked.iter().flatten().map(|k| exact(k.clone(), at)));
            a
        }
        _ => return None,
    };
    if records.iter().any(|r| r.scope.is_empty()) {
        return None;
    }
    Some(build(records, at, blocked))
}
fn read(path: &Path) -> Value {
    match fs::read(path) {
        Ok(raw) => {
            if let Some(v) = parse(&raw) {
                return v;
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return build(vec![], "", None),
        _ => {}
    }
    let mut r = Record::new("*".into(), true, "");
    r.reason = "Файл состояния запрета автоматики повреждён".into();
    build(vec![r], "", None)
}
fn etag(v: &Value) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Row<'a> {
        scope: &'a Value,
        forbidden: &'a Value,
        owner: &'a str,
        reason: &'a str,
        created_at: &'a Value,
        policy_revision: &'a str,
        work_keys: &'a [Value],
    }
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Tag<'a> {
        records: Vec<Row<'a>>,
        changed_at: &'a Value,
        changed_by: &'a Value,
    }
    let records = v["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| Row {
            scope: &r["scope"],
            forbidden: &r["forbidden"],
            owner: r["owner"].as_str().unwrap_or(""),
            reason: r["reason"].as_str().unwrap_or(""),
            created_at: &r["createdAt"],
            policy_revision: r["policyRevision"].as_str().unwrap_or(""),
            work_keys: r["workKeys"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default(),
        })
        .collect();
    revision(
        &serde_json::to_vec(&Tag {
            records,
            changed_at: &v["changedAt"],
            changed_by: &v["changedBy"],
        })
        .unwrap(),
    )
}
fn view(state: &Value) -> Value {
    let mut v = state.clone();
    v["blockedWorkKeysHuman"] = json!(
        state["blockedWorkKeys"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.replace('\0', "|"))
            .collect::<Vec<_>>()
    );
    v
}
pub(super) async fn handle(
    State(c): State<Context>,
    OriginalUri(uri): OriginalUri,
    method: Method,
    h: HeaderMap,
    bytes: Bytes,
) -> Response {
    let Some(token) = env::var("AGENT_HERDER_DISARM_TOKEN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    else {
        return failure(
            503,
            "AGENT_HERDER_DISARM_TOKEN is not configured on this node",
        );
    };
    if uri.path() == "/api/automation/disarm" && !matches_token(&h, &token) {
        return failure(401, "unauthorized");
    }
    let stopping = uri.path() == "/api/settings/automation/stop-current";
    let path = c.dir.join("automation-disarm.json");
    let mut change = None;
    let state = if method == Method::GET {
        read(&path)
    } else {
        let Ok(mut body) = serde_json::from_slice::<Value>(&bytes) else {
            return failure(400, "Invalid request body");
        };
        if body["source"] != "owner" {
            return failure(
                403,
                "Only an explicit owner action can change automation disarm",
            );
        }
        if stopping {
            let scope = match body.get("scope") {
                None => "*",
                Some(v) => match v.as_str().map(str::trim) {
                    Some("") => "*",
                    Some(s) => s,
                    None => return failure(400, "scope must be * or an absolute project path"),
                },
            };
            body = json!({"source":"owner","scope":scope,"forbidden":true,"reason":body["reason"]});
        }
        let scoped = body.get("scope").is_some();
        let scope = if scoped {
            match body["scope"].as_str().map(str::trim) {
                Some(s) if s == "*" || s.starts_with('/') => canonical(s),
                _ => return failure(400, "scope must be * or an absolute project path"),
            }
        } else {
            "*".into()
        };
        let Some(forbidden) = body[if scoped { "forbidden" } else { "disarmed" }].as_bool() else {
            return failure(400, "Expected a boolean decision");
        };
        let work = match body.get("workKeys") {
            None => None,
            Some(v) => match keys(v) {
                Some(k) => Some(k),
                None => return failure(400, "Invalid workKeys"),
            },
        };
        let Ok(_lock) = lock(&path).await else {
            return failure(503, "Disarm state busy");
        };
        let prev = read(&path);
        let old_tag = etag(&prev);
        if scoped && expected(&h).is_some_and(|s| s != old_tag) {
            return reply(
                412,
                json!({"ok":false,"applied":false,"scope":scope,"forbidden":forbidden,"error":"state_conflict","reason":"state_conflict","summary":"State changed","nodes":[],"records":prev["records"],"state":view(&prev),"etag":old_tag}),
                Some(&old_tag),
            );
        }
        let at = now();
        let mut record = Record::new(scope.clone(), forbidden, &at);
        if scoped {
            record.owner = body["owner"]
                .as_str()
                .unwrap_or("")
                .trim()
                .chars()
                .take(200)
                .collect();
            record.work_keys = work.clone().unwrap_or_default();
        }
        record.reason = body["reason"]
            .as_str()
            .unwrap_or("")
            .trim()
            .chars()
            .take(500)
            .collect();
        record.policy_revision = match fs::read(c.dir.join("automation-launch-policy.json")) {
            Ok(raw) => revision(&raw),
            Err(e) if e.kind() == io::ErrorKind::NotFound => "\"absent\"".into(),
            _ => String::new(),
        };
        let mut records: Vec<Record> = serde_json::from_value(prev["records"].clone()).unwrap();
        records.retain(|r| {
            if scoped {
                r.scope != scope
            } else {
                !(r.scope == "*" && r.work_keys.is_empty())
                    && (work.is_none() || r.work_keys.is_empty())
            }
        });
        records.push(record);
        let mut blocked = None;
        if !scoped {
            blocked = Some(match work {
                Some(work) => {
                    records.extend(work.iter().map(|k| exact(k.clone(), &at)));
                    work
                }
                None => serde_json::from_value(prev["blockedWorkKeys"].clone()).unwrap(),
            })
        }
        let state = build(records, &at, blocked);
        if save(&path, &state).is_err() {
            return failure(503, "Could not save disarm state");
        }
        change = Some((scope, forbidden));
        state
    };
    let tag = etag(&state);
    let nodes = fleet::nodes(&c);
    let confirmed = nodes.iter().filter(|n| n["status"] == "confirmed").count();
    let mut result = json!({"ok":true,"state":view(&state),"records":state["records"],"etag":tag,"nodes":nodes,"summary":format!("Состояние подтвердили узлы: {confirmed} из {}",nodes.len())});
    if let Some((scope, forbidden)) = change {
        result["applied"] = json!(true);
        result["ok"] = json!(
            nodes
                .iter()
                .all(|n| matches!(n["status"].as_str(), Some("confirmed" | "no_runtime")))
        );
        result["scope"] = json!(scope);
        result["forbidden"] = json!(forbidden);
        result["disarmed"] = state["disarmed"].clone();
    }
    if stopping {
        stop_current::report(&c, &mut result).await;
    }
    reply(200, result, Some(&tag))
}
