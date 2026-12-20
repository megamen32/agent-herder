use super::owner_opencode::BoundOwner;
use rmcp::{
    RoleServer, ServerHandler,
    model::{CallToolRequestParams, CallToolResponse},
    service::RequestContext,
};
use serde_json::{Value, json};

pub(super) struct Policy {
    timeout: i64,
    patterns: Vec<String>,
}

impl Policy {
    pub(super) fn load() -> Self {
        Self::parse(
            std::env::var("HERDER_STALE_HOURS").ok().as_deref(),
            std::env::var("HERDER_CANARY_PATTERNS").ok().as_deref(),
        )
    }

    pub(super) fn parse(hours: Option<&str>, patterns: Option<&str>) -> Self {
        let timeout = hours
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|n| *n > 0)
            .and_then(|n| n.checked_mul(3_600_000))
            .unwrap_or(86_400_000);
        let patterns = patterns
            .unwrap_or("Reply with exactly <TOKEN>")
            .split(';')
            .filter_map(|s| s.trim().strip_suffix("<TOKEN>"))
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        Self { timeout, patterns }
    }

    fn stale(&self, status: &str, at: Option<i64>, now: i64) -> bool {
        status == "running" && at.is_some_and(|t| t > 0 && now.saturating_sub(t) > self.timeout)
    }

    /// An unconfirmed draft that never acted and outlived the cutoff. Fields
    /// only: unknown age or activity keeps the row visible.
    pub(super) fn stale_draft(&self, row: &Value, now: i64) -> bool {
        row["lastActivity"].is_null()
            && row["pendingRemoteCreation"] == true
            && row["human_stop"]["held"] != true
            && row["needsPermission"] != true
            && row["createdAt"]
                .as_i64()
                .is_some_and(|created| now.saturating_sub(created) > self.timeout)
    }

    fn matches(&self, text: &str) -> bool {
        self.patterns.iter().any(|prefix| {
            text.trim().strip_prefix(prefix).is_some_and(|token| {
                !token.is_empty()
                    && token
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
            })
        })
    }

    fn single_prompt(&self, page: &Value) -> bool {
        let Some(messages) = page["messages"].as_array() else {
            return false;
        };
        let mut users = messages.iter().filter(|m| m["role"] == "user");
        page["complete"] == true
            && page["next_cursor"].is_null()
            && page["backwards_cursor"].is_null()
            && users
                .next()
                .and_then(|m| m["text"].as_str())
                .is_some_and(|s| self.matches(s))
            && users.next().is_none()
    }

    pub(super) fn mark(&self, row: &mut Value, now: i64) {
        let status = herder::application::scoped_stop::watchlist::classify(
            row["status"].as_str().unwrap_or_default(),
            row["event"].as_str(),
        );
        if self.stale(
            status,
            row["lastActivity"]
                .as_i64()
                .or_else(|| row["lastActivityAt"].as_i64()),
            now,
        ) {
            row["status"] = json!("stale");
        }
    }

    fn candidate(&self, row: &Value, now: i64) -> Option<bool> {
        if row["archived"] == true
            || row["human_stop"]["held"] != false
            || row["needsPermission"] == true
        {
            return None;
        }
        let status = row["status"].as_str()?;
        let at = row["lastActivity"]
            .as_i64()
            .filter(|t| *t > 0 && *t <= now)?;
        if status == "stale" && self.stale("running", Some(at), now) {
            return Some(false);
        }
        let terminal = matches!(status, "completed" | "failed" | "stopped" | "error");
        (row["title"].as_str().is_some_and(|s| self.matches(s))
            && (terminal
                || (matches!(status, "idle" | "unknown") && self.stale("running", Some(at), now))))
        .then_some(true)
    }
}

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

async fn call(
    owner: &BoundOwner,
    ctx: &RequestContext<RoleServer>,
    tool: &'static str,
    args: Value,
) -> Option<Value> {
    let request = CallToolRequestParams::new(tool).with_arguments(args.as_object()?.clone());
    let CallToolResponse::Complete(result) =
        owner.server.call_tool(request, ctx.clone()).await.ok()?
    else {
        return None;
    };
    result
        .structured_content
        .filter(|_| result.is_error != Some(true))
}

pub(super) async fn maintain(
    owner: &BoundOwner,
    data: &mut Value,
    ctx: &RequestContext<RoleServer>,
    field: &str,
    args: &serde_json::Map<String, Value>,
) {
    if field != "sessions" {
        return;
    }
    let apply = args.get("cursor").is_none_or(Value::is_null)
        && args.get("archived") != Some(&Value::Bool(true));
    let policy = Policy::load();
    let now = now_ms();
    let Some(rows) = data["sessions"].as_array_mut() else {
        return;
    };
    let mut warned = false;
    for row in rows.iter_mut() {
        policy.mark(row, now);
        if !apply || !owner.adapter_available {
            continue;
        }
        let Some(verify) = policy.candidate(row, now) else {
            continue;
        };
        let Some(id) = row["session_ref"].as_str() else {
            continue;
        };
        if verify {
            let Some(history) =
                call(owner, ctx, "session_messages", json!({"session_ref":id})).await
            else {
                warned = true;
                continue;
            };
            if !policy.single_prompt(&history["page"]) {
                continue;
            }
        }
        let key = format!("registry-archive:{id}:{}", row["lastActivity"]);
        let receipt = call(
            owner,
            ctx,
            "session_archive",
            json!({"session_ref":id,"request_key":key}),
        )
        .await;
        // A replayed receipt can predate manual unarchive. Trust the next inventory only.
        if !receipt.is_some_and(|v| v["effect"] == "confirmed" && v["archived"] == true) {
            warned = true;
        }
    }
    if warned {
        data["archive_warning"] =
            json!("Some archive candidates could not be verified or archived");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_and_finished_candidates_respect_holds() {
        let policy = Policy::parse(None, None);
        let mut row = json!({"lastActivity":1,"status":"running","human_stop":{"held":false},"title":"Reply with exactly OK"});
        policy.mark(&mut row, 90_000_000);
        assert_eq!(row["status"], "stale");
        assert_eq!(policy.candidate(&row, 90_000_000), Some(false));
        row["status"] = json!("completed");
        assert_eq!(policy.candidate(&row, 2), Some(true));
        row["human_stop"]["held"] = json!(true);
        assert_eq!(policy.candidate(&row, 2), None);
    }

    #[test]
    fn inactivity_needs_a_known_timestamp_and_strict_cutoff() {
        let policy = Policy::parse(None, None);
        assert_eq!(policy.timeout, 86_400_000);
        for (status, at, expected) in [
            ("running", Some(1), true),
            ("running", Some(2), false),
            ("running", Some(0), false),
            ("running", None, false),
            ("running", Some(90_000_000), false),
            ("idle", Some(1), false),
        ] {
            assert_eq!(policy.stale(status, at, 86_400_002), expected);
        }
        assert_eq!(Policy::parse(Some("2"), None).timeout, 7_200_000);
        assert_eq!(Policy::parse(Some("0"), None).timeout, policy.timeout);
    }

    #[test]
    fn stale_draft_rule_reads_fields_only() {
        let policy = Policy::parse(None, None);
        let now = 100 * 86_400_000;
        let row = |created: Option<i64>, last: Option<i64>, pending: bool| {
            json!({"session_ref":"draft","title":"Herder","status":"idle","createdAt":created,
                "lastActivity":last,"pendingRemoteCreation":pending,"human_stop":{"held":false}})
        };
        let old = Some(now - 86_400_001);
        for (row, stale) in [
            (row(old, None, true), true),
            (row(Some(now - 86_400_000), None, true), false),
            (row(Some(now - 3_600_000), None, true), false),
            (row(None, None, true), false),
            (row(old, Some(now), true), false),
            (row(old, None, false), false),
        ] {
            assert_eq!(policy.stale_draft(&row, now), stale, "{row}");
        }
        let mut guarded = row(old, None, true);
        guarded["human_stop"]["held"] = json!(true);
        assert!(!policy.stale_draft(&guarded, now));
        guarded["human_stop"]["held"] = json!(false);
        guarded["needsPermission"] = json!(true);
        assert!(!policy.stale_draft(&guarded, now));
        let two_hours = Policy::parse(Some("2"), None);
        assert!(two_hours.stale_draft(&row(Some(now - 7_200_001), None, true), now));
        assert!(!two_hours.stale_draft(&row(Some(now - 7_200_000), None, true), now));
    }

    #[test]
    fn only_one_verified_prompt_is_a_canary() {
        let policy = Policy::parse(None, None);
        let prompt = "Reply with exactly OWNER_OK";
        let mut page = json!({"complete":true,"messages":[{"role":"user","text":prompt},{"role":"assistant","text":"OWNER_OK"}]});
        assert!(policy.single_prompt(&page));
        page["complete"] = json!(false);
        assert!(!policy.single_prompt(&page));
        page["complete"] = json!(true);
        page["messages"][1]["role"] = json!("user");
        assert!(!policy.single_prompt(&page));
        assert!(!policy.matches("Reply with exactly OK then deploy"));
        assert!(!policy.matches("Reply with exactly "));
        assert!(Policy::parse(None, Some("Echo <TOKEN>;Say <TOKEN>")).matches("Say PASS"));
        assert!(!Policy::parse(None, Some("")).matches(prompt));
    }
}
