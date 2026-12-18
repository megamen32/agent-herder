use super::*;

fn policy() -> Option<Value> {
    let dir = std::env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state/agent-herder/autopilot-live")))?;
    let path = dir.join("codex-quota-guard.json");
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Some(json!({"enabled":true,"minRemainingPercent":20,"onUnknown":"block"}))
        }
        Ok(m) if m.is_file() && m.len() <= 16384 => {
            let v: Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
            parse_policy(&v)
        }
        _ => None,
    }
}

fn parse_policy(v: &Value) -> Option<Value> {
    let p = &v["policy"];
    (v["version"] == 1
        && p.as_object()?.len() == 3
        && p["enabled"].is_boolean()
        && (0.0..=100.0).contains(&p["minRemainingPercent"].as_f64()?)
        && matches!(p["onUnknown"].as_str()?, "block" | "allow"))
    .then(|| p.clone())
}

fn block(v: &Value, p: &Value, now: u64, human: bool) -> Option<Value> {
    if p["enabled"] == false {
        return None;
    }
    let mut denied = v["ordinaryUsageAllowed"] == false || v["allowed"] == false || v["limit_reached"] == true;
    let mut invalid = !v["error"].is_null() || v.get("ordinaryUsageAllowed").is_some_and(Value::is_null);
    let mut expired = false;
    let mut min = None::<(f64, Option<u64>)>;
    let buckets: Vec<_> = match v["rateLimitsByLimitId"].as_object() {
        Some(m) if !m.is_empty() => m.values().collect(),
        _ => vec![v.get("rateLimits").unwrap_or(&v["rate_limit"])],
    };
    for b in buckets {
        denied |= b["allowed"] == false
            || b["limit_reached"] == true
            || !b["rateLimitReachedType"].is_null()
            || b["spendControlReached"] == true;
        invalid |= b.as_object().is_none_or(|m| m.is_empty());
        for (key, alias) in
            [("primary", "primary_window"), ("secondary", "secondary_window"), ("spendControlLimit", "spendControl")]
        {
            let w = if b[key].is_null() { &b[alias] } else { &b[key] };
            if w.is_null() {
                continue;
            }
            let reset = w["resetsAt"].as_u64().or(w["reset_at"].as_u64());
            expired |= reset.is_some_and(|s| s > 0 && s <= now);
            let left = if key == "spendControlLimit" {
                w["remainingPercent"].as_f64()
            } else {
                w["usedPercent"].as_f64().or(w["used_percent"].as_f64()).map(|x| 100. - x)
            };
            match left {
                Some(n) if (0.0..=100.0).contains(&n) => {
                    if min.is_none_or(|(m, _)| n < m) {
                        min = Some((n, reset))
                    }
                }
                _ => invalid = true,
            }
        }
    }
    let reason = if p.is_null() {
        "quota_policy_unavailable"
    } else if denied {
        "provider_denied"
    } else if !human && min.is_some_and(|(n, _)| n < p["minRemainingPercent"].as_f64().unwrap_or(20.)) {
        "below_reserve"
    } else if p["onUnknown"] == "allow" {
        return None;
    } else if expired {
        "quota_snapshot_expired"
    } else if invalid || min.is_none() {
        "quota_unknown"
    } else {
        return None;
    };
    Some(json!({"reason":reason,"remainingPercent":min.map(|m|m.0),"resetsAt":min.and_then(|m|m.1)}))
}

pub(super) fn check(call: &Call, op: &str, read: impl FnOnce() -> Option<Value>) -> Result<(), Fault> {
    let p = policy().unwrap_or_default();
    let o = call.params.options.as_ref().unwrap_or(&Value::Null);
    let human = op != "thread/start" && o["origin"] == "human" && o["humanRequestedAt"].is_u64();
    let v = if p["enabled"] == true { read().unwrap_or_default() } else { Value::Null };
    if let Some(b) = block(&v, &p, chrono::Utc::now().timestamp() as u64, human) {
        let data = if op == "thread/start" {
            json!({"outcome":"not_submitted","admitted":false,"notSubmitted":true,"retryable":false,"code":"codex_quota_guard","method":call.method(),"operation":op,"reason":b["reason"]})
        } else {
            json!({"ok":false,"admitted":false,"notSubmitted":true,"admissionUnknown":false,"nonRetryable":true,"error":"Codex quota guard","quotaBlock":b})
        };
        return Err(Fault { code: -32000, message: "Codex quota guard", data: Some(data) });
    }
    Ok(())
}

#[test]
fn lowest_window_denial_and_expiry() {
    let file = json!({"version":1,"policy":{"minRemainingPercent":20,"enabled":true,"onUnknown":"allow"}});
    assert!(parse_policy(&Value::Null).is_none());
    let permissive = parse_policy(&file).unwrap();
    assert!(block(&Value::Null, &permissive, 1, false).is_none());
    let fresh = json!({"rateLimits":{"primary":{"usedPercent":80}}});
    assert!(block(&fresh, &permissive, 1, false).is_none());
    let p = json!({"minRemainingPercent":20});
    let mut v = json!({"rateLimitsByLimitId":{"a":{"primary":{"usedPercent":80}},"b":{"secondary":{"usedPercent":95,"resetsAt":50}}}});
    assert_eq!(block(&v, &p, 1, false).unwrap()["resetsAt"], 50);
    assert_eq!(block(&v, &permissive, 1, false).unwrap()["reason"], "below_reserve");
    assert!(block(&v, &p, 1, true).is_none());
    assert_eq!(block(&v, &p, 50, true).unwrap()["reason"], "quota_snapshot_expired");
    v["allowed"] = json!(false);
    assert_eq!(block(&v, &p, 1, true).unwrap()["reason"], "provider_denied");
    assert_eq!(block(&Value::Null, &p, 1, false).unwrap()["reason"], "quota_unknown");
}
