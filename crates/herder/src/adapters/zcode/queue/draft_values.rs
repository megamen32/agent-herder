use super::{Snapshot, Value, can_send, json, number};
use crate::adapters::zcode::directory::names;

pub(super) fn id(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.trim().is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
}

pub(crate) fn draft(v: &Value, sid: &str, cwd: &str) -> Option<Value> {
    let s = &v["session"];
    let w = &s["workspace"];
    let r = &v["runtime"];
    let model = &v["settings"]["model"]["current"];
    let permission = &v["settings"]["permission"];
    let trace = id(&s["traceId"])?;
    id(&model["providerId"])?;
    id(&model["modelId"])?;
    (s["sessionId"] == sid
        && names(&w["workspacePath"], cwd)
        && w.get("workspaceIdentity").is_none_or(|x| x == cwd)
        && s["status"] == "idle"
        && can_send(v)
        && r["eventSeq"] == 0
        && number(&r["stateRevision"]).is_ok()
        && v["messages"] == json!([])
        && ["goalVerifications", "goalVerificationTimeline"].iter().all(|k| r.get(k).is_none_or(|x| x == &json!([])))
        && matches!(permission["mode"].as_str(), Some("build" | "plan" | "edit" | "guarded" | "auto" | "yolo")))
    .then(|| json!([trace, model, permission]))
}

pub(super) fn empty(q: &Snapshot) -> bool {
    let c = &q.control.extra;
    q.control.phase == "draft"
        && q.queue.items.is_empty()
        && c["sessionEnded"] == false
        && c["activeWorks"] == json!([])
        && c.get("apiRetry") == Some(&Value::Null)
        && c["stopState"] == "idle"
        && c["canStop"] == false
}

pub(super) fn cancellable(first: &Value, last: &Value, q: &Snapshot, target: Option<&str>) -> bool {
    let turn = &last["runtime"]["activeTurnId"];
    target.is_none() && id(turn).is_some() && first["runtime"]["activeTurnId"] == *turn && q.control.extra["canStop"] == true
}

