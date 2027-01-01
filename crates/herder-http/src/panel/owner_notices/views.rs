//! Pure projections of what the panel already reads (session rows of the
//! listing, question rows of the inbox) into the facts of the notice core.
//! No harness name is tested here: only fields every owner gives.
use herder::application::owner_notices::{
    finished::{SessionView, TurnEnd},
    model::{first_line, Kind, Notice, State, Whose, TITLE_CHARS, UNKNOWN_MARK},
    ring::{QuestionFacts, Ring},
};
use serde_json::Value;

/// A session's address as one notice-safe token: `s` and the hex of
/// `[host, harness, id]`. Only `[0-9a-z]`, so it fits a push id and a tag.
pub(crate) fn session_token(host: &str, harness: &str, id: &str) -> String {
    let raw = serde_json::json!([host, harness, id]).to_string();
    let mut out = String::with_capacity(1 + raw.len() * 2);
    out.push('s');
    for b in raw.bytes() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Back from [`session_token`] to `(host, harness, id)`.
pub(crate) fn session_target(token: &str) -> Option<(String, String, String)> {
    let hex = token.strip_prefix('s')?;
    if hex.len() % 2 != 0 || hex.len() > 4096 {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    let [host, harness, id]: [String; 3] = serde_json::from_slice(&bytes).ok()?;
    Some((host, harness, id))
}

fn text(row: &Value, key: &str) -> Option<String> {
    row[key].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Seconds since the epoch of a millisecond number or an RFC 3339 text.
pub(crate) fn seconds(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        // Rows give milliseconds; a small number is already seconds.
        return Some(if n > 100_000_000_000 { n / 1000 } else { n });
    }
    chrono::DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|d| d.timestamp())
}

pub(super) fn row_token(row: &Value) -> Option<String> {
    let (host, harness, id) = (text(row, "hostId")?, text(row, "harness")?, text(row, "id")?);
    Some(session_token(&host, &harness, &id))
}

fn whose(row: &Value) -> Whose {
    match row["startedBy"]["by"].as_str() {
        Some("owner") => Whose::Owner,
        Some("agent") => Whose::Agent,
        _ => Whose::Unknown,
    }
}

fn parent(row: &Value) -> Option<&str> {
    row.pointer("/meta/parentSessionKey").and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// The key a child names its parent by (`harness:id`, as `parent_key` gives it).
fn child_key(row: &Value) -> String {
    format!("{}:{}", row["harness"].as_str().unwrap_or(""), row["id"].as_str().unwrap_or(""))
}

fn busy(status: &str) -> bool {
    matches!(status, "running" | "needs_input")
}

/// The project of a row: its folder's last part, as the owner reads it.
fn project(row: &Value) -> Option<String> {
    let cwd = text(row, "cwd")?;
    cwd.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).map(str::to_owned)
}

/// One line of the last answer, whatever field the owner fills.
fn last_answer(row: &Value) -> String {
    ["lastAssistant", "assistant", "lastAnswer", "lastMessage", "preview", "summary"]
        .iter()
        .find_map(|k| text(row, k))
        .unwrap_or_default()
}

/// One line out of a `session_last_assistant` reply.
pub(crate) fn answer_line(reply: &Value) -> Option<String> {
    text(reply, "text").map(|t| first_line(&t, 200))
}

fn error_text(row: &Value) -> String {
    text(row, "error")
        .or_else(|| row["error"]["message"].as_str().map(str::to_owned))
        .or_else(|| text(row, "errorText"))
        .unwrap_or_default()
}

/// Every session row of the listing as the end-of-session core reads it.
/// `asking` holds the tokens of sessions with an open question in the inbox.
pub(crate) fn session_views(rows: &[Value], asking: &[String]) -> Vec<SessionView> {
    // Thousands of rows on every look: one pass for the parents, not one per row.
    let busy_parents: std::collections::HashSet<&str> = rows
        .iter()
        .filter(|c| busy(c["status"].as_str().unwrap_or("")))
        .filter_map(parent)
        .collect();
    rows.iter()
        .filter_map(|row| {
            let session = row_token(row)?;
            let status = row["status"].as_str().unwrap_or("unknown");
            let unfinished_children = busy_parents.contains(child_key(row).as_str());
            let native = row.pointer("/meta/nativeLastTurn").unwrap_or(&row["nativeLastTurn"]);
            let failed = matches!(status, "error" | "failed") || matches!(native["status"].as_str(), Some("error" | "failed"));
            let ended = matches!(status, "idle" | "error" | "failed")
                && !matches!(native["status"].as_str(), Some("running" | "interrupted" | "cancelled"));
            let last_end = seconds(&native["completedAt"]).or_else(|| seconds(&row["lastActivity"])).filter(|_| ended).map(|at| TurnEnd {
                turn: text(native, "turnId").unwrap_or_else(|| at.to_string()),
                ended_at: at,
                error: failed.then(|| text(native, "errorMessage").unwrap_or_else(|| error_text(row))),
                last_answer: last_answer(row),
            });
            Some(SessionView {
                open_question: status == "needs_input" || asking.contains(&session),
                session,
                instance: ["instanceId", "instance", "harness"].iter().find_map(|k| text(row, k)).unwrap_or_default(),
                title: text(row, "title").unwrap_or_default(),
                project: project(row),
                whose: whose(row),
                stopped_by_owner: status == "stopped" || native["cancelledByUser"] == true
                    || row.pointer("/meta/humanStopHeld") == Some(&Value::Bool(true)),
                last_end,
                turn_running: status == "running",
                unfinished_children,
                waiting: row["waiting"] == true,
            })
        })
        .collect()
}

/// The session row a question belongs to, when it has one.
fn question_session<'a>(question: &Value, rows: &'a [Value]) -> Option<&'a Value> {
    let s = &question["session"];
    rows.iter().find(|r| {
        r["hostId"] == s["hostId"] && r["harness"] == s["harness"] && r["id"] == s["nativeSessionId"]
    })
}

pub(crate) fn question_token(question: &Value) -> String {
    let s = &question["session"];
    match (s["hostId"].as_str(), s["harness"].as_str(), s["nativeSessionId"].as_str()) {
        (Some(h), Some(a), Some(n)) => session_token(h, a, n),
        _ => format!("inbox:{}", question["source"].as_str().unwrap_or("")),
    }
}

/// Who asked and how soon it may ring. A question without a session is put
/// to the owner directly (a form, herder's reminder of put-off work): it is the
/// owner's. The question of any other shared item goes to the project's
/// coordinator first, so it waits like an agent's.
pub(crate) fn question_facts(question: &Value, rows: &[Value], silenced: bool, asked_at: i64) -> QuestionFacts {
    let has_session = question["session"]["nativeSessionId"].is_string();
    let row = question_session(question, rows);
    let coordinator_first = question["source"] == "goal" && question["reminder"] != true;
    let whose = match (has_session, row) {
        (false, _) if coordinator_first => Whose::Agent,
        (false, _) => Whose::Owner,
        (true, Some(row)) => whose(row),
        (true, None) => Whose::Unknown,
    };
    let lead_known = row
        .and_then(parent)
        .is_some_and(|p| rows.iter().any(|r| child_key(r) == p))
        || coordinator_first;
    QuestionFacts {
        whose: Some(whose),
        lead_known,
        workflow_child: row.is_some_and(|r| r["startedBy"]["reason"] == "workflow"),
        silenced,
        asked_at,
    }
}

/// The question as a notice. Its title is short: an item's whole text
/// becomes its first line, at most 120 characters.
pub(crate) fn question_notice(question: &Value, rows: &[Value], facts: &QuestionFacts, ring: Ring) -> Option<Notice> {
    let id = text(question, "id")?;
    let row = question_session(question, rows);
    let title = text(question, "title")
        .or_else(|| row.and_then(|r| text(r, "title")))
        .or_else(|| text(question, "question"))
        .unwrap_or_else(|| "Вопрос агента".to_owned());
    let secret = question["kind"] == "secret";
    let body = if secret { "" } else {
        question["fields"][0]["question"].as_str().or_else(|| question["question"].as_str()).unwrap_or("")
    };
    let (ring_at, marked) = match ring {
        Ring::At { time, marked } => (Some(time), marked),
        Ring::Never => (None, false),
    };
    let line = first_line(body, 200);
    Some(Notice {
        address: format!("/questions?question={id}"),
        id,
        kind: Kind::Question,
        session: question_token(question),
        title: if secret { "Пастух".into() } else { first_line(&title, TITLE_CHARS) },
        text: if marked { format!("{UNKNOWN_MARK}. {line}") } else { line },
        at: facts.asked_at,
        state: State::Open,
        whose: facts.whose.unwrap_or(Whose::Unknown),
        project: (!secret).then(|| text(question, "project").or_else(|| row.and_then(project))).flatten(),
        ring_at,
        options: vec![],
        chosen: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::application::owner_notices::{model::Settings, ring::question_ring};
    use serde_json::json;

    fn row(id: &str, status: &str, by: &str, reason: &str) -> Value {
        json!({"id":id,"hostId":"h","harness":"codex","status":status,"title":format!("T {id}"),
            "cwd":"/home/o/agent-herder","lastActivity":"2026-12-29T07:00:00Z","lastMessage":"Merged.\nmore",
            "startedBy":{"by":by,"reason":reason}})
    }

    #[test]
    fn token_round_trips_and_is_push_safe() {
        let t = session_token("server-100", "opencode", "ses_1:x/y");
        assert!(t.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_eq!(session_target(&t), Some(("server-100".into(), "opencode".into(), "ses_1:x/y".into())));
        assert_eq!(session_target("inbox:goal"), None);
        assert_eq!(session_target("szz"), None);
    }

    #[test]
    fn session_views_table() {
        let mut child = row("c", "running", "agent", "parent_session");
        child["meta"] = json!({"parentSessionKey":"codex:p"});
        let mut held = row("held", "idle", "owner", "web_panel");
        held["meta"] = json!({"humanStopHeld":true});
        let mut failed = row("e", "error", "owner", "terminal");
        failed["error"] = json!("quota");
        let mut native = row("native", "idle", "owner", "web_panel");
        native["instanceId"] = json!("claude-web");
        native["meta"]["nativeLastTurn"] = json!({"turnId":"t","completedAt":"2026-12-29T06:58:00Z","status":"failed","errorMessage":"Overloaded"});
        let rows = vec![
            native,
            row("p", "idle", "owner", "terminal"),
            child,
            row("run", "running", "owner", "terminal"),
            held,
            failed,
            row("u", "idle", "unknown", "unknown"),
            row("ask", "idle", "owner", "terminal"),
        ];
        let asking = vec![session_token("h", "codex", "ask")];
        let views = session_views(&rows, &asking);
        let by = |id: &str| views.iter().find(|v| v.session == session_token("h", "codex", id)).unwrap().clone();
        let p = by("p");
        assert!(p.unfinished_children && p.last_end.is_some(), "parent with a running child");
        assert_eq!(p.project.as_deref(), Some("agent-herder"), "project is the folder name");
        let end = p.last_end.unwrap();
        assert!(end.last_answer.starts_with("Merged.") && end.turn == end.ended_at.to_string(), "last answer and turn");
        let run = by("run");
        assert!(run.turn_running && run.last_end.is_none(), "running turn has no end");
        assert!(by("held").stopped_by_owner, "held by the owner counts as stopped");
        assert_eq!(by("e").last_end.and_then(|e| e.error), Some("quota".into()), "an error carries its text");
        assert_eq!(by("u").whose, Whose::Unknown, "unknown stays unknown");
        assert!(by("ask").open_question, "an open inbox question");
        let native = by("native");
        assert_eq!(native.instance, "claude-web");
        let end = native.last_end.unwrap();
        assert_eq!(end.turn, "t");
        assert_eq!(Some(end.ended_at), seconds(&json!("2026-12-29T06:58:00Z")));
        assert_eq!(end.error.as_deref(), Some("Overloaded"));
    }

    #[test]
    fn answer_line_table() {
        for (reply, want) in [
            (json!({"message_no":4,"text":"\nMerged.\nmore","finished_at":null}), Some("Merged.")),
            (json!({"text":"  "}), None),
            (json!({"code":"no_completed_assistant"}), None),
        ] {
            assert_eq!(answer_line(&reply).as_deref(), want, "{reply}");
        }
    }

    #[test]
    fn question_ring_from_rows_table() {
        let mut child = row("c", "idle", "agent", "parent_session");
        child["meta"] = json!({"parentSessionKey":"codex:p"});
        let mut orphan = row("o", "idle", "agent", "create_api");
        orphan["meta"] = json!({"parentSessionKey":"codex:gone"});
        let rows = vec![row("p", "idle", "owner", "terminal"), child, orphan,
            row("w", "idle", "agent", "workflow"), row("u", "idle", "unknown", "unknown")];
        let q = |native: Option<&str>| match native {
            Some("reminder") => json!({"id":"goal:r","source":"goal","title":"Item","reminder":true}),
            Some(n) => json!({"id":"q1","source":"codex","title":"Release?","session":{"hostId":"h","harness":"codex","nativeSessionId":n}}),
            None => json!({"id":"goal:x","source":"goal","title":"Item\nwhole text"}),
        };
        let s = Settings::default();
        let hour = 1000 + 3600;
        for (case, native, silenced, want) in [
            ("owner's session at once", Some("p"), false, Ring::At { time: 1000, marked: false }),
            ("a reminder of put-off work at once", Some("reminder"), false, Ring::At { time: 1000, marked: false }),
            ("another item's question: its coordinator first", None, false, Ring::At { time: hour, marked: false }),
            ("unknown at once with the mark", Some("u"), false, Ring::At { time: 1000, marked: true }),
            ("unknown after «Не моя» never", Some("u"), true, Ring::Never),
            ("agent with a known lead after an hour", Some("c"), false, Ring::At { time: hour, marked: false }),
            ("agent whose lead is unknown never", Some("o"), false, Ring::Never),
            ("workflow child with no lead never at once", Some("w"), false, Ring::Never),
            ("session herder does not list is unknown", Some("zz"), false, Ring::At { time: 1000, marked: true }),
        ] {
            let facts = question_facts(&q(native), &rows, silenced, 1000);
            assert_eq!(question_ring(&facts, &s), want, "{case}");
        }
        let facts = question_facts(&q(Some("u")), &rows, false, 1000);
        let n = question_notice(&q(Some("u")), &rows, &facts, question_ring(&facts, &s)).unwrap();
        assert!(n.text.starts_with(UNKNOWN_MARK), "{}", n.text);
        assert_eq!(n.project.as_deref(), Some("agent-herder"));
        let facts = question_facts(&q(None), &rows, false, 1000);
        let n = question_notice(&q(None), &rows, &facts, Ring::Never).unwrap();
        assert_eq!(n.title, "Item");
        assert_eq!(n.ring_at, None);
    }
}
