use serde_json::{Value, json};
#[cfg(test)]
mod tests;

/// Payloads are the original, already decoded port arguments, including extension fields.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Op<'a> {
    Create(&'a Value),
    Named(&'a Value),
    Convert(&'a Value),
    Models,
    ChangeModel(&'a str),
    GetTier,
    SetTier(&'a str),
    Fork {
        message: Option<&'a str>,
        human: bool,
    },
    Queue,
    ResumeQueue(&'a Value),
    PermissionState,
    Mode(&'a Value),
    Reply {
        host: &'a str,
        request: &'a str,
        response: &'a str,
        remember: bool,
    },
}
use Op::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Call<'a> {
    pub harness: &'a str,
    pub id: &'a str,
    pub op: Op<'a>,
}

#[derive(Debug, PartialEq)]
pub enum Plan<'a> {
    Invoke(Call<'a>),
    ReleaseStopThenInvoke(Call<'a>),
    ReleaseStopThenReturn(Value),
    SetModeOnce(Value),
    Return(Value),
    Missing(String),
}

#[derive(Default)]
pub struct Checks<'a> {
    pub adapter: Option<&'a str>,
    /// Availability of the requested method, independent of other methods.
    pub supported: bool,
    pub can_read_permissions: bool,
    pub fork: Option<ForkChecks<'a>>,
    pub reply: Option<ReplyChecks<'a>>,
}
pub struct ForkChecks<'a> {
    pub first: Result<(), &'a str>,
    pub held: bool,
    pub final_check: Result<(), &'a str>,
}
pub struct ReplyChecks<'a> {
    /// Permission state, or the session itself for an untyped adapter.
    pub first_read: &'a Value,
    pub locked_state: Result<&'a Value, ()>,
    /// Ledger entry for (host, harness, session, request), under the same lock.
    pub prior: Option<(&'a str, bool)>,
}

pub fn plan<'a>(c: Call<'a>, checks: &Checks) -> Plan<'a> {
    use Plan::*;
    let fail = |error: &str| Return(json!({"ok":false,"error":error}));
    match c.op {
        Create(_) | Named(_) | Convert(_) | Models => return Invoke(c),
        Reply { host, .. } if host.trim().is_empty() => {
            return fail("An expected native host is required for the permission response.");
        }
        _ => {}
    }
    let Some(name) = checks.adapter else {
        return Missing(format!("Harness '{}' is not configured", c.harness));
    };
    if let Fork { human: false, .. } = c.op {
        let Some(f) = &checks.fork else {
            return fail("Missing automatic create admission");
        };
        let refused = |reason: &str| {
            Return(json!({"ok":false,"notSubmitted":true,"nonRetryable":true,"error":reason}))
        };
        if let Err(reason) = f.first {
            return refused(reason);
        }
        if f.held {
            return fail("Чат явно остановлен; автоматическое создание копии запрещено.");
        }
        if let Err(reason) = f.final_check {
            return refused(reason);
        }
    }
    if let Reply {
        host,
        request,
        response,
        ..
    } = c.op
    {
        let Some(r) = checks.reply.as_ref().filter(|r| {
            if checks.can_read_permissions {
                exact(c, r.first_read) && r.first_read["target"]["hostId"] == host
            } else {
                r.first_read["hostId"] == host
            }
        }) else {
            return fail("The native permission session no longer matches the selected host.");
        };
        if !checks.can_read_permissions {
            return fail("Typed native permission state is unavailable.");
        }
        if !checks.supported {
            return fail("Native permission response is unavailable.");
        }
        let Ok(state) = r.locked_state else {
            return fail("Could not verify the current native permission state.");
        };
        if !exact(c, state) || state["target"]["hostId"] != host {
            return fail("The permission request does not belong to this native session.");
        }
        if let Some((old, accepted)) = r.prior {
            return if old != response {
                fail("A different response was already admitted for this permission request.")
            } else if accepted {
                Return(json!({"ok":true}))
            } else {
                fail("This permission response was already attempted and will not be replayed.")
            };
        }
        let pending = state["pendingRequests"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["id"] == request));
        if !pending.is_some_and(|row| row["canRespond"] == true) {
            return fail("The permission request is no longer pending for this native session.");
        }
    }
    if checks.supported && (!matches!(c.op, Mode(_)) || checks.can_read_permissions) {
        return match c.op {
            Fork { human: true, .. } => ReleaseStopThenInvoke(c),
            Mode(input) => {
                let Some(mut payload) = input.as_object().cloned() else {
                    return fail("Invalid permission mode input");
                };
                payload.insert("harness".into(), json!(c.harness));
                payload.insert("sessionId".into(), json!(c.id));
                SetModeOnce(Value::Object(payload))
            }
            _ => Invoke(c),
        };
    }
    let tier = format!("{name} does not expose service tier control");
    match c.op {
        ChangeModel(_) => fail(&format!("{name} does not expose model switching")),
        Fork { human, .. } => {
            let result = json!({"ok":false,"error":format!("{name} does not expose native session forking")});
            if human {
                ReleaseStopThenReturn(result)
            } else {
                Return(result)
            }
        }
        GetTier => Return(
            json!({"sessionId":c.id,"scope":"session","canSet":false,"appliesTo":"subsequent-turns","reason":tier}),
        ),
        SetTier(_) => {
            Return(json!({"ok":false,"sessionId":c.id,"appliesTo":"subsequent-turns","error":tier}))
        }
        Queue | PermissionState => Return(Value::Null),
        ResumeQueue(options) => Return(
            json!({"ok":false,"status":"not-submitted","inputId":options["inputId"],"error":"Этот исполнитель не поддерживает возобновление native очереди."}),
        ),
        Mode(_) => Return(
            json!({"ok":false,"state":"not_attempted","error":"Native permission mode control is unavailable."}),
        ),
        _ => unreachable!(),
    }
}

fn exact(c: Call, state: &Value) -> bool {
    state["target"]["harness"] == c.harness && state["target"]["sessionId"] == c.id
}

pub fn spawn(input: &Value, now: &str) -> Value {
    let text = |key: &str| input[key].as_str().filter(|v| !v.is_empty());
    let provider = text("provider").unwrap_or_default();
    let id = text("nativeSessionId")
        .or_else(|| text("sessionId"))
        .unwrap_or_default();
    let mut row = json!({"provider":provider,"sessionKey":format!("{provider}:{id}"),"createdAt":now,"source":text("source").unwrap_or("supervisor")});
    for key in ["role", "task"] {
        if let Some(v) = input.get(key) {
            row[key] = v.clone()
        }
    }
    if let (Some(parent), Some(id)) = (text("parentProvider"), text("parentSessionId")) {
        row["parentKey"] = json!(format!(
            "{parent}:{}",
            text("parentNativeSessionId").unwrap_or(id)
        ));
    }
    row
}

#[derive(Debug, PartialEq)]
pub enum Effect<'a> {
    IntroBestEffort(&'a str, &'a str, bool),
    ArmIfFound(&'a str, &'a str),
    Record(Value),
    Publish(&'a str, &'a str, &'static str),
}

/// Completion can only emit follow-ups, never another native operation.
pub fn finish<'a>(c: Call<'a>, result: &'a Value, now: &str) -> Vec<Effect<'a>> {
    use Effect::*;
    let mut effects = vec![];
    let ok = result["ok"] == true;
    let child = result["sessionId"].as_str().filter(|id| !id.is_empty());
    let created = result["created"] == true;
    match c.op {
        Create(_) | Named(_) => {
            let (Some(h), Some(id)) = (result["harness"].as_str(), child) else {
                return effects;
            };
            if let Named(req) = c.op {
                if created || result["adopted"] == true {
                    effects.push(IntroBestEffort(h, id, req["humanRequested"] != false))
                }
                if ok {
                    effects.push(ArmIfFound(h, id));
                    effects.push(Publish(h, id, if created { "created" } else { "changed" }));
                }
            } else if ok {
                effects.push(Publish(h, id, "created"));
                effects.push(IntroBestEffort(h, id, true));
            }
        }
        Fork { message, .. } if ok => {
            if let Some(id) = child {
                let mut input = json!({"provider":c.harness,"sessionId":id,"parentProvider":c.harness,"parentSessionId":c.id,"role":"fork"});
                if let Some(task) = message {
                    input["task"] = json!(task)
                }
                effects.push(Record(spawn(&input, now)));
                effects.push(Publish(c.harness, id, "created"));
            } else {
                effects.push(Publish(c.harness, c.id, "changed"))
            }
        }
        ChangeModel(_) | SetTier(_) | ResumeQueue(_) | Mode(_) | Reply { .. } if ok => {
            effects.push(Publish(c.harness, c.id, "changed"))
        }
        _ => {}
    }
    effects
}

pub fn read_result(c: Call, mut result: Value) -> Value {
    match c.op {
        PermissionState if !exact(c, &result) => Value::Null,
        Models => {
            if let Some(at) = result["observedAtMs"]
                .as_i64()
                .and_then(chrono::DateTime::from_timestamp_millis)
            {
                result["refreshedAt"] =
                    json!(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
                result["stale"] = json!(false);
                result["refreshing"] = json!(false);
                if let Some(rows) = result["models"].as_array_mut() {
                    for row in rows {
                        if let Some(id) = row.get_mut("id").filter(|id| id.is_string()) {
                            *row = id.take();
                        }
                    }
                }
            }
            result
        }
        _ => result,
    }
}
