use super::*;
use herder::domain::adapter::valid_harness_id;
use std::collections::HashSet;
fn string(v: &Value, max: usize) -> Option<&str> {
    let s = v.as_str()?;
    (!s.trim().is_empty()
        && s.encode_utf16().count() <= max
        && !s.chars().any(|c| c.is_ascii_control()))
    .then(|| s.trim())
}
fn harnesses(v: &Value) -> Option<Vec<String>> {
    let mut out = vec![];
    for x in v.as_array()? {
        let k = x.as_str()?.to_owned();
        if !valid_harness_id(&k) || out.contains(&k) {
            return None;
        }
        out.push(k)
    }
    Some(out)
}
fn models(v: &Value, allowed: Option<&[String]>) -> Option<Value> {
    let mut out = json!({});
    for (k, m) in v.as_object()? {
        if !valid_harness_id(k) || allowed.is_some_and(|a| !a.contains(k)) {
            return None;
        }
        out[k] = json!(string(m, 256)?)
    }
    Some(out)
}
fn fallback(v: &Value, allowed: Option<&[String]>) -> Option<Value> {
    let mut out = json!({});
    for (k, a) in v.as_object()? {
        if !valid_harness_id(k) || allowed.is_some_and(|hs| !hs.contains(k))
        {
            return None;
        }
        let a = a.as_array()?;
        if a.len() > if allowed.is_some() { 8 } else { 64 } {
            return None;
        }
        let mut seen = HashSet::new();
        let mut ids = vec![];
        for m in a {
            let m = string(m, 256)?;
            let (p, id) = m.strip_prefix("account:").unwrap_or(m).split_once('/')?;
            if !p.starts_with(|c: char| c.is_ascii_alphanumeric())
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c))
                || id.split('/').any(str::is_empty)
                || m.contains([' ', '\\'])
            {
                return None;
            }
            if seen.insert(m.to_lowercase()) {
                ids.push(m)
            }
        }
        if ids.len() > 8 {
            return None;
        }
        out[k] = json!(ids)
    }
    Some(out)
}
fn list(v: &Value, max: usize, length: usize) -> Option<Vec<String>> {
    let a = v.as_array()?;
    if a.len() > max {
        return None;
    }
    let mut seen = HashSet::new();
    a.iter()
        .map(|v| {
            let s = string(v, length)?;
            seen.insert(s.to_lowercase()).then(|| s.into())
        })
        .collect()
}
pub(super) fn policy(v: Value) -> Option<Value> {
    let fields = [
        "version",
        "allowedHarnesses",
        "preferredHarness",
        "models",
        "fallbackModels",
        "incidentExecution",
        "projectRoutes",
    ];
    if v.as_object()?.keys().any(|k| !fields.contains(&k.as_str())) || v["version"] != 1 {
        return None;
    }
    let allowed = harnesses(&v["allowedHarnesses"])?;
    let pref = v["preferredHarness"].as_str()?;
    if !valid_harness_id(pref) || (!allowed.is_empty() && !allowed.iter().any(|s| s == pref)) {
        return None;
    }
    let global = models(&v["models"], None)?;
    if allowed.iter().any(|k| global.get(k).is_none()) {
        return None;
    }
    let mut out =
        json!({"version":1,"allowedHarnesses":allowed,"preferredHarness":pref,"models":global});
    if let Some(f) = v.get("fallbackModels") {
        out["fallbackModels"] = fallback(f, None)?;
    }
    if let Some(i) = v.get("incidentExecution") {
        let runtime = string(&i["runtime"], 128)?;
        if !valid_harness_id(runtime) || i["topic"] != "health" {
            return None;
        }
        let profile = json!({
            "runtime": runtime,
            "provider": string(&i["provider"], 256)?,
            "model": string(&i["model"], 256)?,
            "reasoning": string(&i["reasoning"], 256)?,
            "topic": "health",
        });
        out["incidentExecution"] = profile;
    }
    if let Some(routes) = v.get("projectRoutes") {
        let routes = routes.as_object()?;
        if routes.len() > 64 {
            return None;
        }
        let mut result = json!({});
        for (k, r) in routes {
            let k = k.trim_end_matches('/');
            if !k.starts_with('/')
                || k.encode_utf16().count() > 4096
                || k.chars().any(|c| c.is_ascii_control())
            {
                return None;
            }
            let hs = harnesses(&r["harnesses"])?;
            if hs.is_empty()
                || hs.len() > 8
                || hs
                    .iter()
                    .any(|h| !allowed.is_empty() && !allowed.contains(h))
            {
                return None;
            }
            let mut route = json!({"harnesses":hs});
            if let Some(m) = r.get("models") {
                let m = models(m, Some(&hs))?;
                if !m.as_object()?.is_empty() {
                    route["models"] = m;
                }
            }
            if hs
                .iter()
                .any(|k| route["models"].get(k).or(global.get(k)).is_none())
            {
                return None;
            }
            if let Some(f) = r.get("fallbackModels") {
                route["fallbackModels"] = fallback(f, Some(&hs))?
            }
            if let Some(a) = r.get("aliases") {
                let a = list(a, 16, 4096)?;
                if a.is_empty() {
                    return None;
                }
                route["aliases"] = json!(a);
            }
            if let Some(w) = r.get("nativeWebSearch") {
                if w != "live"
                    || hs.len() != 1
                    || !herder::adapters::profiles::profile(&hs[0]).thread_binding
                    || route["models"].get(hs[0].as_str()).unwrap_or(&global[hs[0].as_str()]) != "gpt-6-luna"
                    || !route["aliases"]
                        .as_array()?
                        .iter()
                        .any(|v| v == "Олег и Никита")
                {
                    return None;
                }
                route["nativeWebSearch"] = w.clone();
            }
            if let Some(c) = r.get("operatorCohortRecovery") {
                if c != "deny" {
                    return None;
                }
                route["operatorCohortRecovery"] = c.clone();
            }
            if let Some(p) = r.get("profileId") {
                route["profileId"] = json!(string(p, 256)?);
            }
            let mut seen = HashSet::new();
            for field in ["allowedModels", "deniedModels"] {
                if let Some(a) = r.get(field) {
                    let a = list(a, 64, 256)?;
                    if a.iter().any(|s| !seen.insert(s.to_lowercase())) {
                        return None;
                    }
                    route[field] = json!(a);
                }
            }
            result[k] = route;
        }
        out["projectRoutes"] = result;
    }
    Some(out)
}

#[test]
fn configured_routes_accept_new_adapters_but_not_address_syntax() {
    for (id, valid) in [("fixture-adapter.v2", true), ("", false), ("-flag", false), ("foreign/runner", false)] {
        assert_eq!(valid_harness_id(id), valid);
        let settings = json!({"version":1,"allowedHarnesses":[id],"preferredHarness":id,
            "models":{(id):"fixture/model"}});
        assert_eq!(policy(settings).is_some(), valid);
    }
}
