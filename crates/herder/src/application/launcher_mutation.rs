//! Ordered supervisor commands for one immutable (provider, session, options) request.
//! Execute in order, short-circuit on refusal/error. Native calls are single-shot:
//! a lost reply goes to reconciliation, never back to plan. No runtime owner here.
use Step::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default)]
pub struct Call<'a> {
    pub provider: &'a str,
    pub id: &'a str,
    pub human: bool,
    pub message: &'a str,
    pub input_id: Option<&'a str>,
    pub expected_cwd: Option<&'a str>, // canonical
    pub requested_at: Option<i64>,
    pub autopilot: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op {
    Stop,
    Cancel,
    Terminate,
    Archive,
    Send,
    Resume,
    Recover,
}

#[derive(Debug, PartialEq)]
pub enum Step<'a> {
    BlockLocal,
    ClearResume,
    Hold,
    InspectTurn,
    BindHold,
    Forget,
    RequireAdapter,
    RequireCapability(Op),
    CheckIdle,
    CheckArchive,
    Native(Op),
    Changed,
    Deleted,
    Created(&'a str),
    Observe,
    Release,
    ClearLocal,
    CheckHeld,
    CheckHistory(i64),
    Lookup,
    BindWorkspace(&'a str, &'a str),
    Inject,
    // Admission includes process-wait checks before and after the fleet gate.
    Admit(&'static str),
    CheckDisarm,
    InspectResume,
    Adopt,
    CheckAbort,
    WatchAbort,
    UnwatchAbort,
    AbortNative(Op, &'a str),
    Aborted,
    Queue { human: bool, input_id: Option<&'a str> },
    Arm { pending: bool, failure: Option<&'a str> },
    Defer(&'a str),
    RecordRecovery(Value),
    Spawn(Value),
    Query(&'a str, String, Option<&'a str>),
    BindInput(String),
    Ambiguous,
    Accepted,
    Refuse(&'static str),
}

pub fn fenced(provider: &str) -> bool {
    matches!(provider, "codex" | "zcode" | "opencode")
}

pub fn plan(c: Call, op: Op) -> Vec<Step> {
    use Op::*;
    let mut p = vec![];
    if matches!(op, Stop | Cancel | Terminate) {
        if fenced(c.provider) {
            // Same evidence for both holds; a failed inspection still binds the bare key.
            p.extend([BlockLocal, ClearResume, Hold, InspectTurn, BindHold, Forget]);
        }
        p.push(RequireAdapter);
        if op != Stop {
            p.push(RequireCapability(op));
        }
        p.push(if op == Stop && matches!(c.provider, "codex" | "zcode") { CheckIdle } else { Native(op) });
        return p;
    }
    if op == Archive {
        return vec![RequireCapability(Archive), Lookup, CheckArchive];
    }
    if op == Recover {
        p.push(CheckAbort);
    }
    p.push(RequireAdapter);
    let gate = match op {
        Resume => "resume",
        Recover => "create",
        _ if c.autopilot => "autopilot-send",
        _ => "send",
    };
    if !c.human {
        p.push(Admit(gate));
        if op != Recover {
            p.push(CheckDisarm);
        }
    }
    if op == Send {
        p.push(match c.expected_cwd.filter(|s| !s.is_empty()) {
            Some(cwd) => BindWorkspace(c.id, cwd),
            None => Lookup,
        });
        if c.human {
            if let Some(at) = c.requested_at {
                p.extend([Observe, CheckHistory(at)]);
            }
        } else if matches!(c.provider, "codex" | "zcode") {
            p.extend([Observe, CheckHeld]);
        }
    }
    if c.human {
        p.extend(release(c.provider, false, false));
    } else if op != Send {
        p.push(CheckHeld);
    }
    match op {
        Send => {
            p.extend([Inject, CheckHeld]);
            if !c.human {
                p.push(Admit(gate));
            }
            p.push(Native(Send));
        }
        Resume => p.push(InspectResume),
        Recover => {
            // Watch is scoped: always detach on exit, including refusal or throw.
            p.extend([WatchAbort, CheckAbort]);
            if !c.human {
                p.push(Admit(gate));
            }
            p.extend([RequireCapability(Recover), Native(Recover), UnwatchAbort]);
        }
        _ => unreachable!(),
    }
    p
}

pub fn bind_turn<'a>(active: Option<&'a str>, native: Option<&'a str>) -> Option<&'a str> {
    active.or(native).filter(|s| !s.is_empty())
}

pub fn stop_idle(status: &str, permission: bool) -> Vec<Step<'static>> {
    if !permission && matches!(status, "idle" | "stopped") {
        finish_control(Op::Stop, true)
    } else {
        vec![Native(Op::Stop)]
    }
}

pub fn archive(status: Option<&str>, permission: bool) -> Step<'static> {
    match status {
        None => Refuse("Session not found"),
        Some("idle" | "stopped") if !permission => Native(Op::Archive),
        Some("idle" | "stopped") => Refuse("Sessions with pending permissions cannot be archived"),
        _ => Refuse("Only idle or stopped sessions can be archived"),
    }
}

pub fn finish_control(op: Op, ok: bool) -> Vec<Step<'static>> {
    if !ok {
        return vec![];
    }
    vec![Forget, if op == Op::Terminate { Deleted } else { Changed }]
}

pub fn release(provider: &str, prompt: bool, generated: bool) -> Vec<Step<'static>> {
    if !fenced(provider) || (prompt && generated) {
        return vec![];
    }
    if prompt { vec![Release] } else { vec![Lookup, Observe, Release] }
}

pub fn clear_local(released: bool, still_held: bool) -> Option<Step<'static>> {
    (released || !still_held).then_some(ClearLocal)
}

/// Include cleared records: a newer human prompt cannot revive older queued work.
pub fn stale(requested_at: i64, stops: &[i64]) -> bool {
    stops.iter().any(|&at| at >= requested_at)
}

pub fn resume(c: Call, running: bool, loaded: bool, can_resume: bool) -> Vec<Step> {
    if c.provider == "codex" && running && c.human && c.message.is_empty() {
        return vec![Adopt, Changed];
    }
    if c.provider == "zcode" && loaded {
        return continuation(c, Reload::Skipped);
    }
    if can_resume {
        let mut p = vec![];
        if !c.human {
            p.push(Admit("resume"));
        }
        p.push(Native(Op::Resume));
        return p;
    }
    if c.message.is_empty() {
        return vec![Refuse("No native resume operation")];
    }
    continuation(c, Reload::Skipped)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Reload {
    Skipped,
    Confirmed,
    Failed,
    Unknown,
}

pub fn continuation(c: Call, resumed: Reload) -> Vec<Step> {
    match resumed {
        Reload::Unknown => return vec![Ambiguous],
        Reload::Failed => return vec![],
        _ => {}
    }
    if c.message.is_empty() {
        return if resumed == Reload::Confirmed { vec![Changed] } else { vec![] };
    }
    let mut p = vec![];
    if !c.human {
        p.push(Admit("send"));
    }
    p.extend([Lookup, Inject, CheckHeld]);
    if !c.human {
        p.push(Admit("send"));
    }
    p.push(Queue { human: c.human, input_id: c.input_id.filter(|s| !s.is_empty()) });
    p
}

/// Preserve the original native result (including input/turn identity) except on deferral.
pub fn sent<'a>(c: Call<'a>, op: Op, session: bool, r: &'a Value) -> Vec<Step<'a>> {
    let error = r["error"].as_str().filter(|s| !s.is_empty());
    let mut p = vec![];
    if r["ok"] == true || r["admitted"] == true {
        if session {
            p.push(Arm {
                pending: r["pending"] == true,
                failure: (r["ok"] != true && r["nonRetryable"] == true)
                    .then_some(error.unwrap_or("Native admitted turn failed")),
            });
        }
        p.push(Changed);
    } else if r["admissionUnknown"] == true || r["ok"] != false {
        p.push(match c.input_id {
            Some(id) => Query(c.id, id.to_owned(), c.expected_cwd),
            None => Ambiguous,
        });
    } else if op == Op::Send
        && !c.human
        && c.provider == "codex"
        && r["nonRetryable"] != true
        && error.is_some_and(|s| s.to_ascii_lowercase().contains("already has an active writer"))
    {
        p.extend([Admit(if c.autopilot { "autopilot-send" } else { "send" }), Defer(c.message)]);
    }
    p
}

/// Old bound answers with no verifiable time can only be reconciled, never dispatched.
pub fn bound_answer<'a>(c: Call<'a>, key: &str, duplicate: bool, can_query: bool) -> Vec<Step<'a>> {
    if duplicate || c.requested_at.is_none() {
        return vec![receipt(c, key, can_query)];
    }
    let mut p = plan(Call { human: true, ..c }, Op::Send);
    p.insert(0, BindInput(resume_id(key)));
    p
}

/// Duplicate bound answer: query native admission, never an external ledger or send.
pub fn receipt<'a>(c: Call<'a>, key_or_result_ref: &str, can_query: bool) -> Step<'a> {
    if !can_query || c.provider == "hermes" || c.id.is_empty() {
        return Ambiguous;
    }
    Query(c.id, resume_id(key_or_result_ref), c.expected_cwd)
}

fn resume_id(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    let prefix = u128::from_be_bytes(digest[..16].try_into().unwrap());
    format!("herder-resume-{prefix:032x}")
}

pub fn reconcile(state: Option<&str>) -> Step<'static> {
    if state == Some("admitted") { Accepted } else { Ambiguous }
}

/// Listener cancels the parent once. A late result can only cancel a distinct child.
pub fn abort<'a>(c: Call<'a>, can_cancel: bool, late: Option<&'a Value>) -> Vec<Step<'a>> {
    let op = if can_cancel { Op::Cancel } else { Op::Stop };
    let Some(result) = late else {
        return vec![AbortNative(op, c.id)];
    };
    let mut p = vec![];
    if let Some(id) = result["sessionId"].as_str().filter(|s| !s.is_empty() && *s != c.id) {
        p.push(AbortNative(op, id));
    }
    p.push(Aborted);
    p
}

pub fn recovered<'a>(c: Call<'a>, transport: &str, existing: Option<&Value>, r: &'a Value, now: &str) -> Vec<Step<'a>> {
    let mut p = vec![];
    if let Some(old) = existing {
        let next = |k: &str| old[k].as_u64().unwrap_or_default() + 1;
        let mut row = json!({"nativeSessionId":c.id,"transport":transport,
            "transportGeneration":next("transportGeneration"),"recoveryAttempts":next("recoveryAttempts")});
        if let Some(id) = r.get("sessionId") {
            row["recoveredFrom"] = id.clone();
        }
        if r["ok"] != true
            && let Some(e) = r.get("error")
        {
            row["lastError"] = e.clone();
        }
        p.push(RecordRecovery(row));
    }
    if r["ok"] == true {
        if let Some(id) = r["sessionId"].as_str().filter(|s| !s.is_empty()) {
            let mut input = json!({"provider":c.provider,"sessionId":id,"parentProvider":c.provider,
                "parentSessionId":c.id,"role":"recovery-child"});
            if !c.message.is_empty() {
                input["task"] = json!(c.message);
            }
            p.extend([Spawn(super::launcher_facade::spawn(&input, now)), Created(id)]);
        } else {
            p.push(Changed);
        }
    }
    p
}
