//! The observational fallback for an original ask whose native delivery receipt is absent.
//! It does not grant native admission or authorize a replay. Only a uniquely identified user
//! message after the exact pre-send baseline opens the ordinary answer-reading path.
use super::super::*;
use std::collections::HashSet;

pub(in crate::workflows) const LATEST_LIMITATION: &str =
    "Показаны последние сообщения. Прежний API не предоставляет курсор для проверки полноты истории.";
const SOURCE: &str = "message_page_after_baseline";
const READ_MS: u64 = 15_000;
const MAX_ROWS: usize = 200;

fn short_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| !id.is_empty() && id.len() <= 512)
}

fn message_id(row: &Value) -> Option<&str> {
    let mut ids = ["id", "message_id", "messageId", "nativeMessageId"].into_iter()
        .filter_map(|key| row.get(key));
    let id = short_id(ids.next()?)?;
    ids.all(|other| short_id(other) == Some(id)).then_some(id)
}

fn timestamp(row: &Value) -> Option<u64> {
    if let Some(at) = row["timestamp"].as_str() {
        let at = chrono::DateTime::parse_from_rfc3339(at).ok()?;
        return u64::try_from(at.timestamp_millis()).ok();
    }
    // Older OpenCode transcript rows expose creation time in epoch milliseconds.
    row["timestamp"].is_null().then(|| row["created"].as_u64()).flatten()
}

fn row_digest(row: &Value) -> String {
    digest(row.to_string().as_bytes())
}

struct Page<'a> {
    scope: &'a str,
    rows: &'a [Value],
    complete: bool,
    tail_start: Option<usize>,
}

// The ordinary owner read exports a latest window, not proof of full chat history.
// An explicit complete page is also accepted. Never treat an arbitrary partial page,
// an error, or a cursor/gap as the latest-window contract.
fn page<'a>(value: &'a Value, requested: &str) -> Option<Page<'a>> {
    if value.get("code").is_some() || value.get("observation").is_some()
        || value["isError"] == true || value["wait"]["readsPaused"] == true
        || value["page"]["draft_history_unknown"] == true {
        return None;
    }
    let scope = short_id(&value["session_ref"])?;
    if value.get("requested_reference").is_some_and(|reference| reference.as_str() != Some(requested))
        || scope != requested && value["requested_reference"] != requested {
        return None;
    }
    let page = &value["page"];
    let complete = page["complete"].as_bool()?;
    if !page["next_cursor"].is_null() || !page["backwards_cursor"].is_null()
        || page["gap"] == true || page["omitted"] == true || page["truncated"] == true
        || !complete && (page.get("next_cursor") != Some(&Value::Null)
            || page["limitations"] != json!([LATEST_LIMITATION])) {
        return None;
    }
    let rows = page["messages"].as_array()?.as_slice();
    if rows.len() > MAX_ROWS { return None; }
    let mut unique = HashSet::new();
    if !rows.iter().all(|row| message_id(row).is_some_and(|id| unique.insert(id))) {
        return None;
    }
    let tail_start = match page.get("contiguous_tail_start") {
        None | Some(Value::Null) => None,
        Some(id) => Some(rows.iter().position(|row| message_id(row) == short_id(id))?),
    };
    Some(Page {scope, rows, complete, tail_start})
}

fn capture_anchor(value: &Value, requested: &str, before_send_ms: u64) -> Option<Value> {
    let page = page(value, requested)?;
    let mut previous = 0;
    for row in page.rows {
        let at = timestamp(row)?;
        if at < previous || at > before_send_ms { return None; }
        previous = at;
    }
    if let Some(row) = page.rows.last() {
        let at = timestamp(row)?;
        if at > before_send_ms { return None; }
        return Some(json!({"scope":page.scope,"kind":"message","id":message_id(row)?,
            "digest":row_digest(row),"at_ms":at}));
    }
    // A successful empty latest window is useful for positive evidence only:
    // it does not certify complete history or prove that a later send failed.
    Some(json!({"scope":page.scope,"kind":"empty"}))
}

/// Pure: one baseline, including an unavailable marker. It is bound to the actual transformed
/// wire prompt and delivery identity; it is persisted before the first possible send.
pub(in crate::workflows) fn baseline(
    value: &Value, requested: &str, key: &str, generation: u64, prompt_digest: &str, before_send_ms: u64,
) -> Value {
    json!({"delivery_key":key,"session_ref":requested,"generation":generation,
        "prompt_digest":prompt_digest,"before_send_ms":before_send_ms,
        "anchor":capture_anchor(value, requested, before_send_ms)})
}

fn baseline_matches(baseline: &Value, requested: &str, key: &str, generation: u64, prompt_digest: &str) -> bool {
    baseline["delivery_key"] == key && baseline["session_ref"] == requested
        && baseline["generation"].as_u64() == Some(generation)
        && baseline["prompt_digest"] == prompt_digest
        && baseline["before_send_ms"].is_u64()
}

/// Pure: the uniquely observed user message after the retained, unchanged anchor.
/// Absence, ambiguity, truncated anchor, changed scope/digest, untimed or out-of-order
/// messages are not evidence of absence or admission.
pub(in crate::workflows) fn reconcile(baseline: &Value, value: &Value, read_at_ms: u64) -> Option<Value> {
    let requested = short_id(&baseline["session_ref"])?;
    let anchor = &baseline["anchor"];
    let page = page(value, requested)?;
    if anchor["scope"] != page.scope { return None; }
    let before_send = baseline["before_send_ms"].as_u64()?;
    let (suffix, mut previous_at) = match anchor["kind"].as_str()? {
        "message" => {
            let id = short_id(&anchor["id"])?;
            let index = page.rows.iter().position(|row| message_id(row) == Some(id))?;
            if page.tail_start.is_some_and(|start| start > index) { return None; }
            let row = &page.rows[index];
            let at = timestamp(row)?;
            if anchor["digest"] != row_digest(row) || anchor["at_ms"].as_u64() != Some(at) {
                return None;
            }
            (&page.rows[index + 1..], at)
        }
        "empty" if page.tail_start.is_none()
            && (page.complete || page.rows.first().is_some_and(|row| row["role"] == "user")) => (page.rows, 0),
        _ => return None,
    };
    // An empty window has no retained anchor ID: any older row makes
    // this look ambiguous, even if an equal prompt appears later.
    let was_empty = anchor["kind"] == "empty";
    let expected = baseline["prompt_digest"].as_str()?;
    let mut matching = None;
    for row in suffix {
        let at = timestamp(row)?;
        if at < previous_at || at > read_at_ms || was_empty && at <= before_send { return None; }
        previous_at = at;
        let role = row["role"].as_str()?;
        if role != "user" { continue; }
        let text = row["text"].as_str()?;
        if digest(text.as_bytes()) != expected { continue; }
        // A second equal user prompt after the anchor is ambiguous even when one
        // predates the send. A message with independent sender or file evidence
        // cannot be attributed to this text-only ask.
        if matching.is_some() || at <= before_send || row["partial"] == true
            || ["sender","sender_ref","sender_session_ref","senderId","authorId","author_id","userId","user_id"]
                .iter().any(|key| !row[*key].is_null())
            || !row["author"].is_null() && row["author"].as_object().is_none_or(|author|
                author.keys().any(|key| key != "role"))
            || ["attachments","files"].iter().any(|key| !row[*key].is_null()
                && row[*key].as_array().is_none_or(|files| !files.is_empty()))
            || !row["parts"].is_null() && row["parts"].as_array().is_none_or(|parts|
                parts.iter().any(|part| part["type"] != "text")) {
            return None;
        }
        matching = Some((message_id(row)?, at));
    }
    let (id, at) = matching?;
    Some(json!({"source":SOURCE,"delivery_key":baseline["delivery_key"],
        "session_ref":requested,"generation":baseline["generation"],
        "baseline_digest":digest(baseline.to_string().as_bytes()),"prompt_id":id,"matched_at_ms":at}))
}

/// Pure: a separate observational identity, never a native delivery receipt.
/// A malformed or stale observation does not open an answer window.
pub(in crate::workflows) fn observed_prompt(dispatch: &Value) -> Option<&str> {
    let observation = &dispatch["observed_delivery"];
    let baseline = &dispatch["ask_delivery_baseline"];
    if observation["source"] != SOURCE || dispatch["awaiting_receipt"] == true
        || !dispatch["turn_id"].is_null()
        || observation["delivery_key"] != dispatch["delivery_key"]
        || observation["session_ref"] != dispatch["session_ref"]
        || observation["generation"] != baseline["generation"]
        || observation["baseline_digest"] != digest(baseline.to_string().as_bytes())
        || !baseline_matches(baseline, dispatch["session_ref"].as_str()?,
            dispatch["delivery_key"].as_str()?, observation["generation"].as_u64()?,
            baseline["prompt_digest"].as_str()?)
        || observation["matched_at_ms"].as_u64()? <= baseline["before_send_ms"].as_u64()? {
        return None;
    }
    short_id(&observation["prompt_id"])
}

/// Pure: only explicit, noncontradictory non-submission evidence can release
/// an original receipt wait for a retry. A generic failure or missing receipt cannot.
pub(in crate::workflows) fn proves_no_send(content: &Value) -> bool {
    if content["found"] != true || !no_effect_fields(content) { return false; }
    let state = content["state"].as_str();
    let absence = if state == Some("definitely_not_sent") {
        content["effect"].is_null() || content["effect"] == "none"
    } else {
        matches!(state, Some("refused" | "failed" | "rejected")) && content["effect"] == "none"
    };
    let task = &content["task_result"];
    let nested = matches!(state, Some("refused" | "failed" | "rejected"))
        && content["effect"].is_null() && content["task_status"] == "completed"
        && task["isError"] == true && task["structuredContent"]["effect"] == "none"
        && no_effect_fields(&task["structuredContent"]);
    (absence || nested) && (task.is_null() || task["isError"] == true
        && task["structuredContent"]["effect"] == "none" && no_effect_fields(&task["structuredContent"]))
}

fn no_effect_fields(content: &Value) -> bool {
    content.is_object() && content.get("admitted").is_none_or(|v| v == false)
        && content["native_receipt"].is_null() && content["native_receipt_id"].is_null()
        && content["turn_failure"].is_null()
        && content.get("outcome").is_none_or(|v| v == "none" || v == "not_sent")
}

pub(in crate::workflows) fn direct_refusal(result: &CallToolResult) -> bool {
    result.is_error == Some(true) && result.structured_content.as_ref().is_some_and(|content|
        content["effect"] == "none" && no_effect_fields(content))
}

pub(in crate::workflows) fn armed(dispatch: &Value) -> bool {
    !dispatch["ask_delivery_armed"].is_null()
}

pub(in crate::workflows) fn coherent_receipt(content: &Value, session: &str, key: &str) -> bool {
    content["found"] == true
        && content.get("session_ref").is_none_or(|v| v == session)
        && content.get("request_key").is_none_or(|v| v == key)
        && content.get("delivery_key").is_none_or(|v| v == key)
}

pub(in crate::workflows) fn admitted_receipt(content: &Value) -> bool {
    content.get("admitted").is_none_or(|v| v == true)
        && content["effect"] != "none"
        && !matches!(content["state"].as_str(), Some("refused" | "rejected" | "definitely_not_sent"))
}

/// A persisted observation (even malformed) is not authorization to resend.
pub(in crate::workflows) fn observation_present(dispatch: &Value) -> bool {
    dispatch.get("observed_delivery").is_some_and(|value| !value.is_null())
}

pub(in crate::workflows) fn arm_matches(dispatch: &Value, key: &str, generation: u64) -> bool {
    let arm = &dispatch["ask_delivery_armed"];
    arm["delivery_key"] == key && dispatch["delivery_key"] == key
        && arm["generation"].as_u64() == Some(generation)
        && arm["session_ref"] == dispatch["session_ref"]
        && arm["baseline_digest"] == digest(dispatch["ask_delivery_baseline"].to_string().as_bytes())
        && dispatch["awaiting_receipt"] == true && dispatch["turn_id"].is_null()
}

pub(in crate::workflows) fn exact_pending(job: &JobRecord, call: &PendingCall, session: &str, generation: u64) -> bool {
    job.state == JobState::Waiting && job.result.as_ref().is_some_and(|result| {
        result["pending"].as_array().is_some_and(|pending| pending.iter().any(|row| row["key"] == call.key
            && row["issued_rev"].as_u64().unwrap_or_default() == call.issued_rev))
            && result["journal"].get(call.key.as_str()).is_none()
            && result["generations"][&call.key].as_u64().unwrap_or_default() == generation
            && result["dispatch"][&call.key]["session_ref"] == session
    })
}

async fn read_page(port: &Arc<dyn ApplicationPort>, identity: &ConnectionIdentity, session: &str,
    wall_deadline: Option<u64>) -> Value {
    let budget = wall_deadline.map_or(READ_MS, |at| at.saturating_sub(unix_ms()).min(READ_MS));
    if budget == 0 { return Value::Null; }
    tokio::time::timeout(Duration::from_millis(budget), port.call(identity,
        catalog::Request::Session(catalog::Session::Messages {session_ref:session.to_owned(), cursor:None, last: None })))
        .await.ok().flatten().filter(|result| result.is_error != Some(true))
        .and_then(|result| result.structured_content).unwrap_or(Value::Null)
}

fn next_observation_pause(previous: u64) -> u64 {
    previous.saturating_mul(2).clamp(REMOTE_POLL_MS, 60_000)
}

fn wall_deadline(call: &PendingCall, started_at: u64) -> Option<u64> {
    call.args["max_ms"].as_u64().map(|max| started_at.saturating_add(max))
}

impl WorkflowApplication {
    /// Persist before the send. An existing same-key marker, even an unavailable
    /// capture, cannot be replaced with a post-send baseline on re-entry.
    pub(in crate::workflows) async fn prepare_ask_baseline(
        &self, id: &str, call: &PendingCall, session: &str, generation: u64,
        key: &str, prompt: &str, started_at: u64, port: &Arc<dyn ApplicationPort>,
        identity: &ConnectionIdentity,
    ) -> bool {
        let prompt_digest = digest(prompt.as_bytes());
        let existing = self.jobs.get(id).ok().flatten().filter(|job| exact_pending(job, call, session, generation));
        let Some(job) = existing else { return false; };
        let result = job.result.as_ref().expect("active ask has result");
        let dispatch = &result["dispatch"][&call.key];
        if armed(dispatch) || observation_present(dispatch) || dispatch["dispatched"] == true || dispatch["awaiting_receipt"] == true {
            return false;
        }
        let saved = &dispatch["ask_delivery_baseline"];
        if saved["delivery_key"] == key {
            return baseline_matches(saved, session, key, generation, &prompt_digest);
        }
        let value = read_page(port, identity, session, wall_deadline(call, started_at)).await;
        let evidence = baseline(&value, session, key, generation, &prompt_digest, unix_ms());
        let mut admitted = false;
        let saved = self.jobs.update(id, |job| {
            if !exact_pending(job, call, session, generation) { return; }
            let dispatch = &mut job.result.as_mut().expect("active ask has result")["dispatch"][&call.key];
            if armed(dispatch) || observation_present(dispatch) || dispatch["dispatched"] == true || dispatch["awaiting_receipt"] == true { return; }
            if dispatch["ask_delivery_baseline"]["delivery_key"] == key {
                admitted = baseline_matches(&dispatch["ask_delivery_baseline"], session, key, generation, &prompt_digest);
                return;
            }
            dispatch["ask_delivery_baseline"] = evidence.clone();
            dispatch["ask_observation_retry_at"] = Value::Null;
            dispatch["ask_observation_pause_ms"] = Value::Null;
            admitted = true;
        });
        saved.is_ok() && admitted
    }

    /// Persist potential admission before crossing the provider boundary. The
    /// exact baseline binds this arm to the immutable wire prompt and generation.
    pub(in crate::workflows) fn arm_ask_delivery(
        &self, id: &str, call: &PendingCall, session: &str, generation: u64,
        key: &str, prompt_digest: &str, fields: &Value,
    ) -> bool {
        let mut armed_now = false;
        let saved = self.jobs.update(id, |job| {
            if !exact_pending(job, call, session, generation) { return; }
            let dispatch = &mut job.result.as_mut().expect("pending ask result")["dispatch"][&call.key];
            let saved = &dispatch["ask_delivery_baseline"];
            if armed(dispatch) || observation_present(dispatch) || dispatch["dispatched"] == true
                || dispatch["awaiting_receipt"] == true
                || !baseline_matches(saved, session, key, generation, prompt_digest) { return; }
            let arm = json!({"delivery_key":key,"session_ref":session,"generation":generation,
                "baseline_digest":digest(saved.to_string().as_bytes())});
            let object = dispatch.as_object_mut().expect("pending dispatch");
            object.extend(fields.as_object().expect("dispatch fields").clone());
            object.insert("ask_delivery_armed".into(), arm);
            armed_now = true;
        });
        saved.is_ok() && armed_now
    }

    /// Only a direct proven no-effect result can release this exact arm.
    pub(in crate::workflows) fn release_ask_arm(
        &self, id: &str, call: &PendingCall, session: &str, generation: u64, key: &str,
    ) -> bool {
        let mut released = false;
        let saved = self.jobs.update(id, |job| {
            if !exact_pending(job, call, session, generation) { return; }
            let dispatch = &mut job.result.as_mut().expect("pending ask result")["dispatch"][&call.key];
            if !arm_matches(dispatch, key, generation) || observation_present(dispatch) { return; }
            dispatch["ask_delivery_armed"] = Value::Null;
            dispatch["dispatched"] = json!(false);
            dispatch["awaiting_receipt"] = json!(false);
            dispatch["ask_delivery_baseline"] = Value::Null;
            dispatch["ask_observation_retry_at"] = Value::Null;
            dispatch["ask_observation_pause_ms"] = Value::Null;
            dispatch["refusal"] = json!({"effect":"none"});
            released = true;
        });
        saved.is_ok() && released
    }

    /// Read-only fallback during original receipt polling. Exact pending identity,
    /// same baseline and absent native receipt must still hold when the observation
    /// is committed; late reads cannot replace a newer delivery.
    pub(in crate::workflows) async fn observe_uncertain_ask(
        &self, id: &str, call: &PendingCall, expected: &Value, generation: u64, key: &str,
        port: Option<&Arc<dyn ApplicationPort>>, identity: &ConnectionIdentity,
        readback_deadline: Option<u64>,
    ) {
        let Some(session) = expected["session_ref"].as_str() else { return; };
        let evidence = &expected["ask_delivery_baseline"];
        if evidence["delivery_key"] != key
            || evidence["session_ref"] != session || evidence["generation"].as_u64() != Some(generation) {
            return;
        }
        let current = |job: &JobRecord| {
            exact_pending(job, call, session, generation) && job.result.as_ref().is_some_and(|result| {
                let dispatch = &result["dispatch"][&call.key];
                dispatch["delivery_key"] == key && dispatch["ask_delivery_baseline"] == *evidence
                    && super::delivery_uncertain(dispatch) && !observation_present(dispatch)
            })
        };
        let now = unix_ms();
        let mut claimed = false;
        let saved = self.jobs.update(id, |job| {
            if !current(job) { return; }
            let dispatch = &mut job.result.as_mut().expect("active ask has result")["dispatch"][&call.key];
            if dispatch["ask_observation_retry_at"].as_u64().is_some_and(|at| at > now) { return; }
            let pause = dispatch["ask_observation_pause_ms"].as_u64().unwrap_or(0);
            let pause = next_observation_pause(pause);
            dispatch["ask_observation_pause_ms"] = json!(pause);
            dispatch["ask_observation_retry_at"] = json!(readback_deadline
                .map_or(now.saturating_add(pause), |end| end.min(now.saturating_add(pause))));
            claimed = true;
        });
        if saved.is_err() || !claimed { return; }
        let Some(port) = port.filter(|_| !evidence["anchor"].is_null()) else { return; };
        let value = read_page(port, identity, session, readback_deadline.or_else(||
            wall_deadline(call, expected["started_at"].as_u64().unwrap_or(now)))).await;
        let read_at = unix_ms();
        let observation = reconcile(evidence, &value, read_at);
        let _ = self.jobs.update(id, |job| {
            if !current(job) { return; }
            let dispatch = &mut job.result.as_mut().expect("active ask has result")["dispatch"][&call.key];
            let Some(observation) = &observation else {
                // Place the pause after the read, so a failed slow read does
                // not consume its own backoff and immediately hit disk again.
                let pause = dispatch["ask_observation_pause_ms"].as_u64().unwrap_or(REMOTE_POLL_MS);
                let next = read_at.saturating_add(pause);
                dispatch["ask_observation_retry_at"] = json!(readback_deadline.map_or(next, |end| end.min(next)));
                return;
            };
            dispatch["observed_delivery"] = observation.clone();
            // Open only the read path. The native receipt remains null.
            dispatch["awaiting_receipt"] = json!(false);
            dispatch["last_activity_at"] = json!(unix_ms());
            dispatch["last_assistant"] = Value::Null;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "session:fixture";
    const KEY: &str = "run:agent.ask:g3";
    const PROMPT: &str = "same exact prompt\nwith the actual suffix";

    fn row(id: &str, role: &str, text: &str, at: u64) -> Value {
        json!({"id":id,"role":role,"text":text,
            "timestamp":chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at as i64).unwrap().to_rfc3339()})
    }

    fn latest(rows: Vec<Value>) -> Value {
        json!({"session_ref":SESSION,"requested_reference":SESSION,"page":{
            "messages":rows,"next_cursor":null,"complete":false,"limitations":[LATEST_LIMITATION]
        }})
    }

    fn before() -> Value {
        latest(vec![row("old-prompt","user",PROMPT,100),row("anchor","assistant","old answer",200)])
    }

    fn after() -> Value {
        let mut value = before();
        value["page"]["messages"].as_array_mut().unwrap().extend([
            row("new-prompt","user",PROMPT,1100),row("new-answer","assistant","new answer",1200),
        ]);
        value
    }

    fn saved() -> Value { baseline(&before(), SESSION, KEY, 3, &digest(PROMPT.as_bytes()), 1000) }

    fn observed_dispatch() -> Value {
        let baseline = saved();
        let observation = reconcile(&baseline,&after(),1300).unwrap();
        json!({"dispatched":true,"awaiting_receipt":false,"turn_id":null,
            "delivery_key":KEY,"session_ref":SESSION,"ask_delivery_baseline":baseline,"observed_delivery":observation})
    }

    #[test]
    fn anchored_latest_page_recovers_only_the_new_exact_wire_prompt() {
        let baseline = saved();
        assert_eq!(baseline["anchor"]["id"], "anchor");
        assert!(!baseline.to_string().contains("same exact prompt"));
        let observation = reconcile(&baseline,&after(),1300).unwrap();
        assert_eq!(observation["prompt_id"], "new-prompt");
        assert_eq!(observation["source"], SOURCE);
        assert_eq!(observation["generation"], 3);
        assert_eq!(observed_prompt(&observed_dispatch()), Some("new-prompt"));
        assert!(!super::super::may_resend(Some(&observed_dispatch())));
    }

    #[test]
    fn uncertain_page_reconciliation_never_guesses() {
        let baseline = saved();
        let changed = |edit: fn(&mut Value)| { let mut value=after(); edit(&mut value); value };
        let cases = [
            ("only old matching prompt", before()),
            ("duplicate new prompt", changed(|v| v["page"]["messages"].as_array_mut().unwrap().push(row("duplicate","user",PROMPT,1250)))),
            ("candidate before send", changed(|v| v["page"]["messages"][2]=row("new-prompt","user",PROMPT,900))),
            ("no timestamp", changed(|v| v["page"]["messages"][2]["timestamp"]=Value::Null)),
            ("nonmonotonic suffix", changed(|v| v["page"]["messages"][3]=row("new-answer","assistant","answer",900))),
            ("future timestamp", changed(|v| v["page"]["messages"][3]=row("new-answer","assistant","answer",1400))),
            ("truncated anchor", changed(|v| { v["page"]["messages"].as_array_mut().unwrap().drain(..2); })),
            ("changed anchor", changed(|v| v["page"]["messages"][1]["text"]=json!("changed"))),
            ("duplicate id", changed(|v| v["page"]["messages"][3]["id"]=json!("new-prompt"))),
            ("wrong canonical scope", changed(|v| v["session_ref"]=json!("other"))),
            ("wrong requested scope", changed(|v| v["requested_reference"]=json!("other"))),
            ("cursor", changed(|v| v["page"]["next_cursor"]=json!("next"))),
            ("gap", changed(|v| v["page"]["gap"]=json!(true))),
            ("unproven partial page", changed(|v| v["page"]["limitations"]=json!(["unknown truncation"]))),
            ("tail excludes anchor", changed(|v| v["page"]["contiguous_tail_start"]=json!("new-prompt"))),
            ("independent sender", changed(|v| v["page"]["messages"][2]["sender"]=json!("other"))),
            ("file", changed(|v| v["page"]["messages"][2]["parts"]=json!([{"type":"file"}]))),
            ("not actual transformed prompt", changed(|v| v["page"]["messages"][2]["text"]=json!("same exact prompt"))),
            ("read error", json!({"code":"provider_unreachable"})),
        ];
        for (label, value) in cases {
            assert!(reconcile(&baseline,&value,1300).is_none(), "{label}");
        }
    }

    #[test]
    fn empty_latest_window_only_proves_positive_readback() {
        let empty = latest(vec![]);
        let known = baseline(&empty, SESSION, KEY, 3, &digest(PROMPT.as_bytes()), 1000);
        assert!(reconcile(&known, &empty, 1300).is_none());
        let mut page = latest(vec![row("prompt", "user", PROMPT, 1100)]);
        // The serialized OpenCode reader also has a numeric creation time.
        page["page"]["messages"][0]["timestamp"] = Value::Null;
        page["page"]["messages"][0]["created"] = json!(1100);
        assert_eq!(reconcile(&known, &page, 1300).unwrap()["prompt_id"], "prompt");
        page["page"]["messages"].as_array_mut().unwrap().insert(0, row("old", "user", "old", 900));
        assert!(reconcile(&known, &page, 1300).is_none());

        let mut paused = empty;
        paused["wait"]["readsPaused"] = json!(true);
        let unknown = baseline(&paused, SESSION, KEY, 3, &digest(PROMPT.as_bytes()), 1000);
        assert!(unknown["anchor"].is_null());
        let bad = latest(vec![row("later","user","old",200),row("earlier","assistant","old",100)]);
        assert!(baseline(&bad,SESSION,KEY,3,&digest(PROMPT.as_bytes()),1000)["anchor"].is_null());
        assert!(baseline_matches(&unknown, SESSION, KEY, 3, &digest(PROMPT.as_bytes())));
        assert!(!baseline_matches(&unknown, SESSION, "new-key", 3, &digest(PROMPT.as_bytes())));
        assert!(!baseline_matches(&unknown, SESSION, KEY, 4, &digest(PROMPT.as_bytes())));
        assert!(!baseline_matches(&unknown, SESSION, KEY, 3, "different-prompt"));
    }

    #[test]
    fn unreadable_transcript_uses_bounded_exponential_backoff() {
        let mut pause = 0;
        for expected in [5000, 10000, 20000, 40000, 60000, 60000] {
            pause = next_observation_pause(pause);
            assert_eq!(pause, expected);
        }
    }

    #[test]
    fn stale_or_malformed_observation_cannot_open_read_or_retry() {
        let edits: [fn(&mut Value); 6] = [
            |v: &mut Value| { v["delivery_key"]=json!("other"); },
            |v: &mut Value| { v["observed_delivery"]["generation"]=json!(4); },
            |v: &mut Value| { v["ask_delivery_baseline"]["prompt_digest"]=json!("changed"); },
            |v: &mut Value| { v["session_ref"]=json!("other"); },
            |v: &mut Value| { v["turn_id"]=json!("native"); },
            |v: &mut Value| { v["observed_delivery"]=json!("malformed"); },
        ];
        for edit in edits {
            let mut dispatch=observed_dispatch();
            edit(&mut dispatch);
            assert!(observed_prompt(&dispatch).is_none());
            assert!(observation_present(&dispatch));
            assert!(!super::super::may_resend(Some(&dispatch)));
        }
    }
    #[test]
    fn only_noncontradictory_pre_submission_proof_allows_retry() {
        assert!(direct_refusal(&CallToolResult::structured_error(json!({"effect":"none","code":"scope_busy"}))));
        assert!(!direct_refusal(&CallToolResult::structured_error(json!({"effect":"none","admitted":true}))));
        assert!(!direct_refusal(&CallToolResult::structured_error(json!({"effect":"unknown"}))));
        for (receipt, expected) in [
            (json!({"found":false}), false),
            (json!({"state":"failed"}), false),
            (json!({"state":"rejected","effect":"unknown"}), false),
            (json!({"found":true,"state":"definitely_not_sent"}), true),
            (json!({"found":true,"state":"refused","effect":"none","admitted":false}), true),
            (json!({"found":true,"state":"rejected","task_status":"completed","task_result":{"isError":true,"structuredContent":{"effect":"none"}}}), true),
            (json!({"found":true,"state":"rejected","task_status":"completed","task_result":{"isError":true,"structuredContent":{"effect":"none","admitted":true}}}), false),
            (json!({"found":true,"state":"rejected","effect":"none","native_receipt_id":"native"}), false),
            (json!({"state":"definitely_not_sent"}), false),
            (json!({"found":false,"state":"definitely_not_sent"}), false),
            (json!({"found":false,"state":"rejected","effect":"none"}), false),
            (json!({"found":true,"state":"rejected","effect":"none","admitted":true}), false),
            (json!({"found":true,"state":"rejected","effect":"none","admitted":"unknown"}), false),
            (json!({"state":"definitely_not_sent","effect":"unknown"}), false),
            (json!({"state":"refused","effect":"none","native_receipt":{"native_id":"old"}}), false),
            (json!({"state":"failed","effect":"none","turn_failure":{"admitted":true}}), false),
        ] {
            assert_eq!(proves_no_send(&receipt),expected,"{receipt}");
        }
    }

}
