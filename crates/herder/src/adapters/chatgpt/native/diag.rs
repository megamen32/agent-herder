//! One stderr line per failed native step, so a refused or unknown send leaves a reason in the
//! journal. The page reports short codes only; a CDP failure carries its own message (for
//! example "Another debugger is already attached"). Never the draft, an answer or a handle.

use crate::adapters::browser::BrowserSubmitError;
#[cfg(test)]
use crate::adapters::browser::Refusal;

/// The runner's stderr is /dev/null under the launcher, so the line goes to a file in its working
/// directory (the instance home) as well. Best effort: a log must never fail a send.
const FILE: &str = "native-diag.log";
const MAX_BYTES: u64 = 1 << 20;

fn needs_trim(len: u64) -> bool {
    len >= MAX_BYTES
}

pub(super) fn emit(line: &str) {
    use std::io::Write;
    crate::qlog!("{line}");
    let trim = std::fs::metadata(FILE).is_ok_and(|m| needs_trim(m.len()));
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true);
    if trim { options.truncate(true); } else { options.append(true); }
    if let Ok(mut file) = options.open(FILE) {
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let _ = writeln!(file, "{at} {line}");
    }
}

fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(160).collect()
}

/// Only the send path: reads fail routinely (a cache miss, an unmounted tab) and would flood the log.
fn send_step(op: &str) -> bool {
    matches!(op, "baseline" | "fill" | "click" | "receipt" | "picker" | "releaseUpload" | "recover" | "opened" | "open" | "model" | "foreignDraft")
}

/// The line for a page-reported error, `None` when the step succeeded.
pub(super) fn page(op: &str, result: &serde_json::Value) -> Option<String> {
    let error = result["error"].as_str().filter(|_| send_step(op))?;
    let mut line = format!("chatgpt native op={} error={}", clean(op), clean(error));
    if let Some(blocker) = result["blocker"].as_str() {
        line.push_str(&format!(" blocker={}", clean(blocker)));
    }
    if let Some(status) = result["status"].as_u64() {
        line.push_str(&format!(" status={status}"));
    }
    Some(line)
}

/// The line for a request the page script made on its own (`get()` reached the network, or the site refused it):
/// one per request, so the own requests of the day can be counted by op. A read the page answered from what it
/// had already loaded (the cache or the intercepted load) is not one.
pub(super) fn own_request(op: &str, result: &serde_json::Value) -> Option<String> {
    let refused = result["error"] == "provider";
    (result["network"] == true || refused || result["warning"] == "chatgpt_baseline_unavailable" && result["status"].is_u64()).then(|| {
        let status = result["status"].as_u64().map_or_else(|| "ok".to_owned(), |status| status.to_string());
        format!("chatgpt own-request op={} status={status}", clean(op))
    })
}

fn kind(value: &serde_json::Value, key: &str) -> &'static str {
    match value.get(key) {
        None => "absent",
        Some(serde_json::Value::Null) => "null",
        Some(serde_json::Value::String(_)) => "id",
        Some(_) => "other",
    }
}

/// Where the time of a send into a Dot went: how long each step took, from the moments it ended at (ms since the start).
pub(super) fn dot_steps(ends: &[(&str, u128)], outcome: &Result<String, BrowserSubmitError>) -> String {
    let outcome = match outcome {
        Ok(_) => "confirmed",
        Err(BrowserSubmitError::Unknown) => "unknown",
        Err(_) => "not_sent",
    };
    let mut from = 0;
    let steps = ends.iter().map(|(step, end)| {
        let took = end.saturating_sub(from);
        from = *end;
        format!(" {step}={took}")
    });
    format!("chatgpt Dot send steps ms:{} outcome={outcome}", steps.collect::<String>())
}

/// Slow task reads report only fixed step names and bounded elapsed milliseconds.
pub(super) fn dot_task_steps(value: &serde_json::Value, elapsed: u128) -> Option<String> {
    const STEPS: &[&str] = &["summary", "panelCloseBefore", "list", "row", "oldTaskClose",
        "taskOpen", "rows", "drain", "panelClose", "taskClose"];
    let timings = value.as_object()?;
    let mut total = 0u64;
    let mut fields = String::new();
    for name in STEPS {
        if let Some(value) = timings.get(*name) {
            let ms = value.as_u64().filter(|ms| *ms <= 14_000)?;
            total += ms;
            fields.push_str(&format!(" {name}={ms}"));
        }
    }
    (!fields.is_empty() && total <= 20_000 && (total >= 2_000 || elapsed >= 2_000))
        .then(|| format!("chatgpt Dot task read steps ms:{fields} page_total={total} elapsed={elapsed}"))
}

#[test]
fn only_bounded_steps_of_a_slow_task_read_reach_the_log() {
    use serde_json::json;
    assert_eq!(dot_task_steps(&json!({"summary":10,"row":2000,"private":"not a diagnostic"}), 2010).as_deref(),
        Some("chatgpt Dot task read steps ms: summary=10 row=2000 page_total=2010 elapsed=2010"));
    assert_eq!(dot_task_steps(&json!({"summary":10,"row":20}),3500).as_deref(),
        Some("chatgpt Dot task read steps ms: summary=10 row=20 page_total=30 elapsed=3500"));
    for value in [json!({"row":10}), json!({"row":"2000"}), json!({"row":14001}),
        json!({"row":14000,"rows":14000}), json!({"unknown":3000}), json!(null)] {
        assert_eq!(dot_task_steps(&value, 10), None);
    }
}

/// A read of a Dot room that had to ask for older pages; the newest page alone says nothing.
pub(super) fn dot_pages(pages: usize, older_ms: u128) -> Option<String> {
    (pages > 1).then(|| format!("chatgpt Dot room read: pages={pages} older_ms={older_ms}"))
}

/// The shape (never the ids) of one first-send receipt read, for the steps that did not end the wait.
pub(super) fn receipt(attempt: u64, read: Option<&serde_json::Value>) -> String {
    match read {
        None => format!("chatgpt native op=receipt attempt={attempt} read=failed"),
        Some(value) => format!(
            "chatgpt native op=receipt attempt={attempt} id={} messageId={}",
            kind(value, "id"),
            kind(value, "messageId")
        ),
    }
}

/// The line for a fill the page refused: what `fill` answered, without page text.
pub(super) fn fill_refused(result: &dyn std::fmt::Debug) -> String {
    format!("chatgpt native op=fill refused result={}", clean(&format!("{result:?}")))
}

/// The line for a send step whose outcome is unknown (the page said "unknown", or a click answered something else).
pub(super) fn unknown_step(step: &str, result: &dyn std::fmt::Debug) -> String {
    format!("chatgpt native op={} unknown result={}", clean(step), clean(&format!("{result:?}")))
}

/// The line for a failed CDP call.
pub(super) fn cdp(op: &str, error: &dyn std::fmt::Debug) -> Option<String> {
    send_step(op).then(|| format!("chatgpt native op={} cdp_error={}", clean(op), clean(&format!("{error:?}"))))
}

#[test]
fn the_log_file_is_cut_at_a_megabyte() {
    assert!(!needs_trim(MAX_BYTES - 1));
    assert!(needs_trim(MAX_BYTES));
}

#[test]
fn only_codes_and_short_messages_reach_the_journal() {
    use serde_json::json;
    for (result, expected) in [
        (json!({"value": true}), None),
        (json!({"error": "preflight", "blocker": "editor_unavailable"}),
         Some("chatgpt native op=baseline error=preflight blocker=editor_unavailable")),
        (json!({"error": "provider", "status": 429}), Some("chatgpt native op=baseline error=provider status=429")),
        (json!({"error": "bad\nline"}), Some("chatgpt native op=baseline error=badline")),
    ] {
        assert_eq!(page("baseline", &result).as_deref(), expected, "{result}");
    }
    for (attempt, read, expected) in [
        (0, None, "chatgpt native op=receipt attempt=0 read=failed"),
        (3, Some(json!({"id": "6b256d3b-1174-83ed-b31b-c0432ea0e6ac", "messageId": null})), "chatgpt native op=receipt attempt=3 id=id messageId=null"),
        (5, Some(json!({"id": null})), "chatgpt native op=receipt attempt=5 id=null messageId=absent"),
    ] {
        assert_eq!(receipt(attempt, read.as_ref()), expected);
    }
    assert_eq!(dot_steps(&[("task", 90), ("composer", 2_090), ("typed", 2_500)], &Err(BrowserSubmitError::Unknown)), "chatgpt Dot send steps ms: task=90 composer=2000 typed=410 outcome=unknown");
    for (outcome, word) in [(Ok("room~id".to_owned()), "confirmed"), (Err(BrowserSubmitError::BeforeSend), "not_sent"), (Err(BrowserSubmitError::Refused(Refusal::Editor)), "not_sent")] {
        assert_eq!(dot_steps(&[], &outcome), format!("chatgpt Dot send steps ms: outcome={word}"));
    }
    let long = "x".repeat(500);
    assert!(cdp("click", &long).is_some_and(|line| line.len() < 220));
    assert_eq!(cdp("read", &long), None);
    assert_eq!(page("read", &json!({"error": "cache_miss"})), None);
}

#[test]
fn a_refused_fill_names_its_answer_and_stays_short() {
    let ok: Result<serde_json::Value, ()> = Ok(serde_json::json!(false));
    assert_eq!(fill_refused(&ok), "chatgpt native op=fill refused result=Ok(Bool(false))");
    let long = fill_refused(&"x\n".repeat(400));
    assert!(long.len() < 200 && !long.contains('\n'));
}

#[test]
fn an_unknown_step_names_itself_and_stays_short() {
    let click: Result<serde_json::Value, ()> = Ok(serde_json::json!("unknown"));
    assert_eq!(unknown_step("click", &click), "chatgpt native op=click unknown result=Ok(String(\"unknown\"))");
    let long = unknown_step("fill", &"x\n".repeat(400));
    assert!(long.len() < 200 && !long.contains('\n'));
}

#[test]
fn only_a_room_read_with_older_pages_leaves_a_line() {
    assert_eq!(dot_pages(1, 0), None);
    assert_eq!(dot_pages(3, 4100).as_deref(), Some("chatgpt Dot room read: pages=3 older_ms=4100"));
}

#[test]
fn table_only_a_request_the_page_script_made_itself_is_counted_by_op() {
    for (op, result, expected) in [
        ("baseline", serde_json::json!({"network": true, "value": {}}), Some("chatgpt own-request op=baseline status=ok")),
        ("baseline", serde_json::json!({"warning": "chatgpt_baseline_unavailable", "status": 429}), Some("chatgpt own-request op=baseline status=429")),
        ("list", serde_json::json!({"error": "provider", "status": 429}), Some("chatgpt own-request op=list status=429")),
        ("read", serde_json::json!({"value": {}}), None),
        ("read", serde_json::json!({"error": "cache_miss"}), None),
        ("activity", serde_json::json!({"error": "account"}), None),
    ] {
        assert_eq!(own_request(op, &result).as_deref(), expected, "{op} {result}");
    }
}
