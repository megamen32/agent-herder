use super::*;
pub(super) async fn handle(
    State(c): State<Context>,
    method: Method,
    h: HeaderMap,
    body: Bytes,
) -> Response {
    let path = c.dir.join("automation-launch-policy.json");
    let writing = method == Method::PUT;
    let mut new = Value::Null;
    let _guard = if writing {
        if env::var("NOTICEPLACE_HEALTH_LAUNCH_TOKEN")
            .ok()
            .is_some_and(|s| !s.trim().is_empty() && matches_token(&h, &s))
        {
            return failure(403, "Incident analysis cannot change launch policy");
        }
        new = match serde_json::from_slice(&body)
            .ok()
            .and_then(validation::policy)
        {
            Some(v) => v,
            None => return failure(400, "Invalid launch policy"),
        };
        if expected(&h).is_none() {
            return reply(
                428,
                json!({"state":"precondition_required","error":"If-Match required"}),
                None,
            );
        }
        match lock(&path).await {
            Ok(l) => Some(l),
            Err(_) => return failure(503, "Launch policy is busy"),
        }
    } else {
        None
    };
    let doc = projection(&path);
    let tag = doc["etag"].as_str().unwrap().to_owned();
    let previous = doc.get("policy").cloned();
    if !writing {
        return match previous {
            Some(v) => reply(200, v, Some(&tag)),
            None => reply(
                503,
                json!({"state":doc["state"],"error":"Launch policy unavailable","detail":doc["error"]}),
                Some(&tag),
            ),
        };
    }
    if expected(&h) != Some(tag.as_str()) {
        return reply(
            412,
            json!({"state":"conflict","error":"Launch policy changed"}),
            None,
        );
    }
    if let Some(old) = &previous {
        if new.get("fallbackModels").is_none() && old.get("fallbackModels").is_some() {
            new["fallbackModels"] = old["fallbackModels"].clone();
        }
        if let Some(routes) = new.get_mut("projectRoutes").and_then(Value::as_object_mut) {
            for (k, r) in routes {
                for field in [
                    "operatorCohortRecovery",
                    "allowedModels",
                    "deniedModels",
                    "fallbackModels",
                ] {
                    if r.get(field).is_none() {
                        if let Some(v) = old["projectRoutes"][k.as_str()].get(field) {
                            r[field] = v.clone()
                        }
                    }
                }
            }
        }
    }
    let Some(new) = validation::policy(new) else {
        return failure(400, "Conflicting preserved route settings");
    };
    match save(&path, &new) {
        Ok(raw) => {
            let old = previous.unwrap_or(Value::Null);
            let changed: Vec<_> = [
                "version",
                "allowedHarnesses",
                "preferredHarness",
                "models",
                "fallbackModels",
                "incidentExecution",
                "projectRoutes",
            ]
            .into_iter()
            .filter(|k| old[*k] != new[*k])
            .collect();
            if let Ok(mut f) = fs::OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .open(c.dir.join("automation-launch-policy.audit.jsonl"))
            {
                let _ = writeln!(
                    f,
                    "{}",
                    json!({"at":now(),"changed":changed,"models":audit_models(&changed,&old,&new)})
                );
            }
            reply(200, new, Some(&revision(&raw)))
        }
        Err(_) => failure(503, "Could not save launch policy"),
    }
}
fn audit_models(fields: &[&str], old: &Value, new: &Value) -> Vec<String> {
    fn collect(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::String(s) => {
                let s = if s.contains("sk-") || s.to_lowercase().contains("bearer ") {
                    "[redacted]"
                } else {
                    s
                };
                if !out.iter().any(|v| v == s) {
                    out.push(s.into())
                }
            }
            Value::Object(m) => m.values().for_each(|x| collect(x, out)),
            Value::Array(a) => a.iter().for_each(|x| collect(x, out)),
            _ => {}
        }
    }
    let mut result = Vec::new();
    for field in fields {
        for v in [old, new] {
            match *field {
                "models" | "fallbackModels" => collect(&v[*field], &mut result),
                "incidentExecution" => collect(&v[*field]["model"], &mut result),
                "projectRoutes" => {
                    if let Some(routes) = v[*field].as_object() {
                        for r in routes.values() {
                            for k in ["models", "fallbackModels"] {
                                collect(&r[k], &mut result)
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    result
}

pub(super) fn projection(path: &Path) -> Value {
    let mut doc = json!({"endpoint":"/api/automation/launch-policy","managedBy":"the existing launch policy API of the herder","write":"PUT with the If-Match header of the version read here","state":"absent","etag":"\"absent\""});
    match fs::read(path) {
        Ok(raw) => {
            doc["etag"] = json!(revision(&raw));
            match serde_json::from_slice(&raw)
                .ok()
                .and_then(validation::policy)
            {
                Some(p) => {
                    doc["policy"] = p;
                    doc["state"] = json!("valid")
                }
                None => {
                    doc["state"] = json!("invalid");
                    doc["error"] = json!("Invalid launch policy")
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => {
            doc["state"] = json!("invalid");
            doc["error"] = json!("Launch policy unreadable");
        }
    }
    doc
}
