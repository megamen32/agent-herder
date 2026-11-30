use super::*;

pub(super) async fn report(c: &Context, result: &mut Value) {
    let path = env::var_os("AGENT_HERDER_UNFINISHED_SESSION_STORE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| c.dir.join("unfinished-sessions.json"));
    let scope = result["scope"].as_str().unwrap();
    let selected = fs::read(&path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|v| candidates(&v, scope));
    let verified = selected.is_some();
    let selected = selected.unwrap_or_default();
    let listing = if selected.iter().any(|v| eligible(v, c)) {
        call(c, "sessions", json!({"action":"list"})).await
    } else {
        None
    };
    let mut stopped = Vec::new();
    let mut remaining = Vec::new();
    for source in &selected {
        let mut row = source.clone();
        let duplicates = selected
            .iter()
            .filter(|v| v["sessionId"] == row["sessionId"] && v["harness"] == row["harness"])
            .count();
        if duplicates == 1
            && eligible(&row, c)
            && let Some(reference) = listing.as_ref().and_then(|v| binding(&row, c, v))
        {
            // The list call may have yielded while the launcher retired or
            // replaced this record. Recheck the automatic identity before dispatch.
            let current = fs::read(&path)
                .ok()
                .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
                .and_then(|v| candidates(&v, "*"));
            if !current.is_some_and(|rows| {
                let mut matches = rows.iter().filter(|v| {
                    v["sessionId"] == row["sessionId"] && v["harness"] == row["harness"]
                });
                matches.next() == Some(source) && matches.next().is_none()
            }) {
                row["reason"] = json!("Запись автоматической сессии изменилась после чтения.");
                remaining.push(row);
                continue;
            }
            // Retries of this same automatic run reach the same native interrupt fence.
            let key = digest(
                &serde_json::to_vec(&json!([
                    "owner-scope-stop",
                    c.host,
                    c.harness,
                    reference,
                    row["sessionId"],
                    row["cwd"],
                    row["generationId"],
                    row["startedAt"]
                ]))
                .unwrap(),
            );
            let receipt = call(
                c,
                "stop",
                json!({"action":"stop","session_ref":reference,"request_key":key}),
            )
            .await;
            row["stopAttempted"] = json!(true);
            if let Some(v) =
                receipt.filter(|v| v["session_ref"] == reference && v["hold"] == "active")
            {
                row["hold"] = json!("active");
                let disposition = v["native_interrupt"].as_str().unwrap_or("unverified");
                row["nativeStatus"] = json!(disposition);
                if disposition == "acknowledged" {
                    row.as_object_mut().unwrap().remove("reason");
                    stopped.push(row);
                    continue;
                }
            }
            row["reason"] = json!("Нет подтверждения нативного прерывания.");
        }
        remaining.push(row);
    }
    let complete = verified && remaining.is_empty();
    result["detail"] = json!(if !verified {
        "Реестр автоматических сессий недоступен или повреждён."
    } else if !complete {
        "Остановка части автоматических сессий не подтверждена."
    } else if stopped.is_empty() {
        "В области нет активных автоматических сессий."
    } else {
        "Прерывание подтверждено владельцем сессий."
    });
    result["stopped"] = json!(stopped);
    result["selectionVerified"] = json!(verified);
    result["stillRunning"] = json!(remaining);
    result["ok"] = json!(complete && result["ok"] == true);
    result["summary"] = result["detail"].clone();
}

fn candidates(v: &Value, scope: &str) -> Option<Vec<Value>> {
    if v["version"] != 1 {
        return None;
    }
    let mut rows = Vec::new();
    for row in v["sessions"].as_array()? {
        let state = row["state"].as_str()?;
        if !matches!(state, "active" | "recovering") {
            continue;
        }
        let cwd = Path::new(row["cwd"].as_str()?);
        if !cwd.is_absolute()
            || cwd
                .components()
                .any(|p| p == std::path::Component::ParentDir)
        {
            return None;
        }
        let resolved = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_owned());
        if scope != "*" && !resolved.starts_with(scope) {
            continue;
        }
        let id = row["sessionId"].as_str()?;
        let harness = row["harness"].as_str()?;
        if id.is_empty() || harness.is_empty() {
            return None;
        }
        rows.push(json!({"sessionId":id,"generationId":row["generationId"],"startedAt":row["startedAt"],"hostId":row["hostId"],"harness":harness,"cwd":cwd,"state":state,"nativeStatus":"unverified","stopAttempted":false,"reason":"Нет подтверждённой привязки SessionRef к автоматической сессии и прав владельца."}));
    }
    Some(rows)
}

async fn call(c: &Context, name: &str, args: Value) -> Option<Value> {
    let request = herder::mcp::catalog::dispatch(name, args).ok()?;
    let response = c.server.as_ref()?.panel_call(request).await?;
    if response.is_error == Some(true) {
        return None;
    }
    response.structured_content
}

fn eligible(row: &Value, c: &Context) -> bool {
    row["harness"] == c.harness.as_str()
        && (row["hostId"].is_null() || row["hostId"] == c.host.as_str())
        && row["generationId"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        && row["startedAt"].as_str().is_some_and(|s| !s.is_empty())
}

fn binding<'a>(record: &Value, c: &Context, listing: &'a Value) -> Option<&'a str> {
    if listing["complete"] != true
        || !listing["next_cursor"].is_null()
        || listing["scope"] != "authorized_registered_sessions"
    {
        return None;
    }
    let mut rows = listing["sessions"].as_array()?.iter().filter(|v| {
        v["id"] == record["sessionId"] || v["address"]["native_session_id"] == record["sessionId"]
    });
    let row = rows.next()?;
    if rows.next().is_some()
        || row["id"] != record["sessionId"]
        || row["address"]["native_session_id"] != record["sessionId"]
        || row["address"]["instance"]["node"] != c.host.as_str()
        || row["address"]["instance"]["instance_id"]
            .as_str()?
            .is_empty()
        || row["source"] != "registered_and_native"
    {
        return None;
    }
    let native = &row["native"];
    if native
        .get("harness")
        .is_some_and(|h| h != c.harness.as_str())
        || native.get("hostId").is_some_and(|h| h != c.host.as_str())
        || native
            .get("id")
            .is_some_and(|id| id != &record["sessionId"])
        || native["cwd"] != record["cwd"]
        || native["generationId"] != record["generationId"]
    {
        return None;
    }
    row["session_ref"].as_str().filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scope_stop_requires_one_current_native_generation() {
        let c = Context {
            dir: PathBuf::new(),
            host: "local".into(),
            harness: "codex".into(),
            server: None,
        };
        let record = json!({"sessionId":"native","hostId":"local","harness":"codex","cwd":"/project","generationId":"gen","startedAt":"start"});
        let row = json!({"id":"native","source":"registered_and_native","address":{"native_session_id":"native","instance":{"node":"local","instance_id":"profile"}},"native":{"id":"native","cwd":"/project","generationId":"gen"},"session_ref":"opaque"});
        let list = |rows: Vec<Value>| json!({"complete":true,"scope":"authorized_registered_sessions","next_cursor":null,"sessions":rows});
        assert!(eligible(&record, &c));
        assert_eq!(
            binding(&record, &c, &list(vec![row.clone()])),
            Some("opaque")
        );
        assert!(binding(&record, &c, &list(vec![row.clone(), row.clone()])).is_none());
        for (pointer, value) in [
            ("/native/generationId", Value::Null),
            ("/native/generationId", json!("old")),
            ("/native/cwd", json!("/other")),
            ("/address/instance/node", json!("remote")),
            ("/address/native_session_id", json!("other")),
        ] {
            let mut changed = row.clone();
            *changed.pointer_mut(pointer).unwrap() = value;
            assert!(binding(&record, &c, &list(vec![changed])).is_none());
        }
    }
}
