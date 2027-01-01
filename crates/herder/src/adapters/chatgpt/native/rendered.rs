#[cfg(test)]
use super::super::NormalizedMessage;
use super::super::throttle;
use super::*;
use ChatGptReadError::InvalidResponse;
use std::fs::File;
mod attachments;
mod candidate; mod display; pub(super) mod receipt_dom;
use candidate::{candidate, witness_intact};

pub(super) enum Admission {
    Native(Option<File>),
    Return(Value),
}

mod request;
pub(super) use request::{prepare, cache_miss};

pub(super) fn validate(result: &Value, scope: &str) -> Result<(), ChatGptReadError> {
    match result["origin"].as_str() {
        Some(ORIGIN) => (),
        Some(_) => return Err(ChatGptReadError::WrongOrigin),
        None => return Err(InvalidResponse),
    }
    if result["error"] == "account" {
        return Err(ChatGptReadError::AccountMismatch);
    }
    match result["scope"].as_str() {
        Some(actual) if actual == scope => Ok(()),
        Some(_) => Err(ChatGptReadError::AccountMismatch),
        None => Err(InvalidResponse),
    }
}

fn first(r: &Value) -> bool {
    r["op"] == "receipt" && r.get("id") == Some(&Value::Null)
}

fn probe(r: &Value, cooldown: bool) -> bool {
    first(r) || cooldown && r["op"] == "read"
}

fn pending(r: &Value) -> Value {
    json!({"id":r["observedId"],"messageId":null})
}

pub(super) fn blocked(
    gate: Option<File>,
    r: &Value,
    result: &Value,
) -> Result<Option<Value>, ChatGptReadError> {
    let gated = gate.is_some();
    let delay = gate.map(|file| throttle::block(file, result["retryAfter"].as_str(), r["op"].as_str().unwrap_or("?")));
    if matches!(r["op"].as_str(), Some("read" | "list" | "activity"))
        && let Some(Ok(ms)) = delay
    {
        return Err(ChatGptReadError::RateLimited(ms));
    }
    let stored = delay.is_none_or(|result| result.is_ok());
    if gated && stored && first(r) {
        return Ok(Some(pending(r)));
    }
    Ok(throttle::blocked_result(
        r["op"].as_str().ok_or(InvalidResponse)?,
        result["beforeClick"] == true,
        stored,
    )?
    .then_some(Value::Bool(false)))
}

fn local_route(s: &Value) -> Option<&str> {
    let routes = s["locals"].as_array()?;
    let local = routes.first()?.as_str()?;
    let id = local.strip_prefix("local-chatgpt:")?;
    (id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
        && routes.iter().all(|v| v == local))
    .then_some(local)
}

fn settling(r: &Value, s: &Value, now: u64) -> bool {
    first(r)
        && local_route(s).is_some()
        && s["ticket"] == r["ticket"]
        && s["scope"] == r["scope"]
        && s["interrupted"] != true
        && s["outsideSend"] != true
        && s["clicked"]
            .as_u64()
            .is_some_and(|t| t > 0 && now >= t && now - t < 4000)
}

fn turn(r: &Value, s: &Value) -> Option<Value> {
    // A display-only read needs the page, not the witness of a send: see `display::from_dom`.
    if r["op"] == "read" && r["displayOnly"] == true && r["gateDenied"] == true {
        return display::from_dom(r, s);
    }
    let route = s["route"].as_str()?;
    let user = s["user"].as_str()?;
    let answer = s["answer"].as_str()?;
    let body = s["body"].as_str()?;
    if ![route, user, answer].into_iter().all(native_id)
        || user == answer
        || body.is_empty()
        || s["clicked"].as_u64()? == 0
        || s["scope"] != r["scope"]
        || !s.get("target")?.is_null()
        || s["interrupted"] == true
        || s["outsideSend"] == true
        || s["expected"] != 0
        || s["known"] != false
        || s["href"] != format!("{ORIGIN}/c/{route}")
        || s["local"] != local_route(s)?
        || s["following"] != true
        || s["search"] != user
        || s["response"] != answer
    {
        return None;
    }
    let text = s["text"].as_str().filter(|v| !v.is_empty())?;
    if first(r)
        && r["ticket"].as_str()? == s["ticket"]
        && r["before"].as_array()?.is_empty()
        && r["text"] == text
        && (r["observedId"].is_null() || r["observedId"] == route)
    {
        return Some(json!({"id":route,"messageId":user}));
    }
    (r["op"] == "read" && r["id"] == route && s["renderedId"] == user && s["busy"] == false).then(
        || {
            json!({
        "id":route,"omitted":true,"messages":[{"id":user,"role":"user","text":text},
        {"id":answer,"role":"assistant","text":body}]})
        },
    )
}

// Re-sample inside the same synchronous DOM operation before committing the witness.
const DOM: &str = r#"(request,{surface}) => {
  const w = globalThis[Symbol.for('agent-herder.chatgpt.submission')] ?? {};
  const one = (parent, selector) => {
    const nodes = parent?.querySelectorAll(selector);
    return nodes?.length === 1 ? nodes[0] : null;
  };
  const p = one(document,'main [data-accepted-prompt-id]');
  const r = one(document,'main [data-response-body]');
  const a = one(r,'[data-dil-response][data-dil-message-id]');
  const passage = one(p,'[data-user-message-bubble] [data-thread-reading-passage]') ?? one(p,'[data-user-message-bubble]');
  const shown = [...(p?.querySelectorAll('[data-file-id],[data-attachment-id],[data-file-name],[data-filename]') ?? [])]
    .filter(el=>!el.parentElement?.closest('[data-file-id],[data-attachment-id],[data-file-name],[data-filename]'))
    .map(({dataset:d})=>({id:d.fileId??d.attachmentId,name:d.fileName??d.filename,mime_type:d.mimeType,size:Number(d.fileSize)}));
  const snapshot = JSON.stringify({scope:w.scope,ticket:w.ticket,target:w.target,clicked:w.clicked,wanted:w.expected,shown,
    route:w.route,locals:w.locals,known:w.known?.has(w.route),expected:w.expected?.length,
    interrupted:w.interrupted,outsideSend:w.outsideSend,degraded:w.degraded,renderedId:w.renderedId,href:location.href,
    user:p?.dataset.acceptedPromptId,search:p?.dataset.chatgptSearchMessageIds,text:passage?.innerText,
    response:r?.dataset.responseBody,answer:a?.dataset.dilMessageId,body:a?.innerText,
    local:a?.closest('[data-response-annotation-conversation]')?.dataset.responseAnnotationConversation,
    following:!!(p && r && (p.compareDocumentPosition(r) & Node.DOCUMENT_POSITION_FOLLOWING)),busy:surface().busy});
  if (request.snapshot === undefined) return {snapshot,now:Date.now()};
  if (request.snapshot !== snapshot) return false;
  w.renderedId = request.messageId;
  w.confirmed = true;
  w.navigation?.abort();
  return true;
}"#;

pub(super) async fn display_turn(
    reader: &mut ChatGptReader,
    r: &Value,
) -> Result<Value, ChatGptReadError> {
    let observation = dom(
        reader,
        json!({"scope":r["scope"],"cachePolicy":r["cachePolicy"],"gateDenied":true}),
    )
    .await?;
    let snapshot = serde_json::from_str(observation["snapshot"].as_str().ok_or(InvalidResponse)?)
        .map_err(|_| InvalidResponse)?;
    turn(r, &snapshot).ok_or(InvalidResponse)
}

impl ChatGptReader {
    pub(crate) async fn binding_candidate(
        &mut self,
        ticket: &str,
        text: &str,
    ) -> Result<(Option<(String, String, bool)>, bool), ChatGptReadError> {
        let observation = dom(
            self,
            json!({"scope":self.account_scope,"gateDenied":true,
            "cachePolicy":super::super::passive::watchdog_cache_policy()}),
        )
        .await?;
        let snapshot =
            serde_json::from_str(observation["snapshot"].as_str().ok_or(InvalidResponse)?)
                .map_err(|_| InvalidResponse)?;
        Ok((
            candidate(&snapshot, &self.account_scope, ticket, text),
            witness_intact(
                &snapshot,
                &self.account_scope,
                ticket,
                observation["now"].as_u64(),
            ),
        ))
    }
}

async fn dom(reader: &mut ChatGptReader, args: Value) -> Result<Value, ChatGptReadError> {
    let expression = format!("/* herder.chatgpt.rendered */\n({NATIVE})({DOM},{args})");
    let mut result = reader
        .cdp
        .evaluate(&expression)
        .await
        .map_err(ChatGptReadError::Cdp)?;
    validate(&result, &reader.account_scope)?;
    result
        .get_mut("value")
        .map(Value::take)
        .ok_or(InvalidResponse)
}

#[derive(Debug, PartialEq)]
enum Action {
    Native,
    LocalOnly,
    Observe,
    Pending,
    Reject,
}

fn action(r: &Value, available: bool, cooldown: bool) -> Action {
    if !available || cooldown {
        if first(r) {
            return Action::Observe;
        }
        if r["op"] == "baseline" && r.get("id") == Some(&Value::Null) && r["recovery"].is_null() {
            return Action::LocalOnly;
        }
    }
    if !available || cooldown && r["op"] == "click" {
        return if r["op"] == "click" {
            Action::LocalOnly
        } else {
            Action::Reject
        };
    }
    if probe(r, cooldown) {
        Action::Observe
    } else if !cooldown {
        Action::Native
    } else if r["op"] == "receipt" {
        Action::Pending
    } else {
        Action::Reject
    }
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Confirm(Value),
    Return(Value),
    Native,
    Reject,
}

fn decide(r: &Value, s: &Value, cooldown: bool, now: u64) -> Outcome {
    if let Some(value) = turn(r, s) {
        if !first(r) {
            return Outcome::Return(value);
        }
        match s["clicked"]
            .as_u64()
            .and_then(|click| now.checked_sub(click))
        {
            None => return Outcome::Reject,
            Some(0..=180_000) => return Outcome::Confirm(value),
            // Older DOM evidence needs the provider timestamps from the native receipt.
            Some(_) => (),
        }
    }
    if r["op"] == "read"
        || s["locals"]
            .as_array()
            .is_some_and(|v| !v.is_empty() && local_route(s).is_none())
    {
        return Outcome::Reject;
    }
    if cooldown || settling(r, s, now) {
        Outcome::Return(pending(r))
    } else {
        Outcome::Native
    }
}

pub(super) async fn admit(
    reader: &mut ChatGptReader,
    r: &mut Value,
) -> Result<Admission, ChatGptReadError> {
    let op = r["op"].as_str().ok_or(InvalidResponse)?;
    if reader.cdp.is_bezbrowser() && request::mounted_followup(r) {
        return Ok(Admission::Native(None));
    }
    let cache_only = throttle::read_cache_only(op, r["watchdogCacheOnly"] == true, reader.cdp.is_bezbrowser());
    let gated = !cache_only
        && reader.cdp.is_bezbrowser()
        && throttle::needs_gate(op, !r["recovery"].is_null());
    let admission = if gated {
        throttle::read_admission(&reader.cdp.identity().browser_context_id, op).await
    } else {
        Some(None)
    };
    let cooldown = gated && matches!(admission, Some(None));
    let next = action(r, admission.is_some(), cooldown);
    let gate = admission.flatten();
    let policy = if cache_only {
        super::super::passive::watchdog_cache_policy()
    } else {
        super::super::passive::cache_policy(op, r["displayOnly"] == true, cooldown)
    };
    if !policy.is_null() {
        let local_only = gated && policy["localOnly"] == true;
        r["cachePolicy"] = policy;
        let dom_only = r["op"] == "model";
        r["gateDenied"] = json!(cache_only || local_only || dom_only || (gated && gate.is_none()));
        return Ok(Admission::Native(gate));
    }
    match next {
        Action::Native => return Ok(Admission::Native(gate)),
        Action::LocalOnly => {
            r["gateDenied"] = json!(true);
            return Ok(Admission::Native(None));
        }
        Action::Reject => return Err(InvalidResponse),
        Action::Pending => return Ok(Admission::Return(pending(r))),
        Action::Observe => (),
    }
    let observation = dom(reader, json!({"scope":r["scope"]})).await?;
    let snapshot = &observation["snapshot"];
    let s: Value = serde_json::from_str(snapshot.as_str().ok_or(InvalidResponse)?)
        .map_err(|_| InvalidResponse)?;
    match decide(
        r,
        &s,
        cooldown || (gated && gate.is_none()),
        observation["now"].as_u64().ok_or(InvalidResponse)?,
    ) {
        Outcome::Confirm(value) => {
            let committed = dom(
                reader,
                json!({"scope":r["scope"],"snapshot":snapshot,"messageId":value["messageId"]}),
            )
            .await?;
            Ok(Admission::Return(if committed == true {
                value
            } else {
                pending(r)
            }))
        }
        Outcome::Return(value) => Ok(Admission::Return(value)),
        Outcome::Native => Ok(Admission::Native(gate)),
        Outcome::Reject => Err(InvalidResponse),
    }
}

#[cfg(test)]
mod tests;
