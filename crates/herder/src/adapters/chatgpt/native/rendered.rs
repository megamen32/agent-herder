#[cfg(test)]
use super::super::NormalizedMessage;
use super::super::throttle;
use super::*;
use ChatGptReadError::InvalidResponse;
use std::fs::File;
mod attachments;

pub(super) enum Admission {
    Native(Option<File>),
    Return(Value),
}

pub(super) fn prepare(args: &mut Value, op: &str, scope: &str, bez: bool) {
    args["op"] = json!(op);
    args["scope"] = json!(scope);
    match op {
        "baseline" if bez => args["observeBytes"] = json!(super::super::passive::OBSERVE_BYTES),
        "fill" => args["cdpInput"] = json!(true),
        "click" if bez => args["cdpClick"] = json!(true),
        _ => (),
    }
}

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
    let stored =
        gate.is_none_or(|file| throttle::block(file, result["retryAfter"].as_str()).is_ok());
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
    let route = s["route"].as_str()?;
    let user = s["user"].as_str()?;
    let answer = s["answer"].as_str()?;
    let text = s["text"].as_str()?;
    let body = s["body"].as_str()?;
    if ![route, user, answer].into_iter().all(native_id)
        || user == answer
        || text.is_empty()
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
  const passage = one(p,'[data-user-message-bubble] [data-thread-reading-passage]');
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

/// A candidate is `clean` when our own navigation witness produced the visible
/// route: no foreign navigation or outside send, and a route unknown before the send.
/// Only a clean candidate may be bound without asking the owner.
fn candidate(s: &Value, scope: &str, ticket: &str, text: &str) -> Option<(String, String, bool)> {
    let route = s["href"].as_str()?.strip_prefix("https://chatgpt.com/c/")?;
    let user = s["user"].as_str()?;
    (native_id(route)
        && native_id(user)
        && s["scope"] == scope
        && s["ticket"] == ticket
        && s["clicked"].as_u64()? > 0
        && s.get("target")?.is_null()
        && attachments::matches(s)
        && if text.is_empty() {
            s["expected"].as_u64()? > 0 && (s["text"].is_null() || s["text"] == "")
        } else {
            s["text"] == text
        })
    .then(|| {
        let clean = s["interrupted"] != true
            && s["outsideSend"] != true
            && s["degraded"] != true
            && s["known"] == false
            && s["route"] == route;
        (route.into(), user.into(), clean)
    })
}

#[test]
fn visible_candidate_is_not_the_navigation_witness() {
    let s = json!({"href":"https://chatgpt.com/c/new","route":"old","user":"input","scope":"a","ticket":"t","clicked":1,"target":null,"text":"prompt"});
    assert_eq!(
        candidate(&s, "a", "t", "prompt"),
        Some(("new".into(), "input".into(), false))
    );
    let mut own = s.clone();
    own["route"] = json!("new");
    own["known"] = json!(false);
    assert_eq!(candidate(&own, "a", "t", "prompt").unwrap().2, true);
    for (key, value) in [
        ("degraded", json!(true)),
        ("interrupted", json!(true)),
        ("outsideSend", json!(true)),
        ("known", json!(true)),
    ] {
        let mut foreign = own.clone();
        foreign[key] = value;
        assert_eq!(
            candidate(&foreign, "a", "t", "prompt").unwrap().2,
            false,
            "{key}"
        );
    }
    assert_eq!(candidate(&s, "a", "other", "prompt"), None);
    assert_eq!(candidate(&s, "a", "t", "other"), None);
    let mut attachment = s;
    attachment["text"] = Value::Null;
    assert!(candidate(&attachment, "a", "t", "").is_none());
    attachment["expected"] = json!(1);
    attachment["wanted"] = json!([{"id":"file-a"}]);
    attachment["shown"] = json!([{"id":"file-b"}]);
    assert!(candidate(&attachment, "a", "t", "").is_none());
    attachment["shown"] = attachment["wanted"].clone();
    assert!(candidate(&attachment, "a", "t", "").is_some());
    assert!(candidate(&attachment, "a", "other", "").is_none());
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
            witness_intact(&snapshot, &self.account_scope, ticket),
        ))
    }
}

/// Our own send witness is still on the page and saw no foreign navigation or
/// outside send: a missing candidate is just "not rendered yet", so receipt
/// recovery (which follows the same witness) can still bind the attempt.
fn witness_intact(s: &Value, scope: &str, ticket: &str) -> bool {
    s["scope"] == scope
        && s["ticket"] == ticket
        && s["clicked"].as_u64().is_some_and(|t| t > 0)
        && s["interrupted"] != true
        && s["outsideSend"] != true
}

#[test]
fn only_an_intact_own_witness_is_left_to_recovery() {
    let own = json!({"scope":"a","ticket":"t","clicked":1});
    assert!(witness_intact(&own, "a", "t"));
    assert!(
        !witness_intact(&own, "a", "other"),
        "lost or replaced witness"
    );
    assert!(!witness_intact(&own, "b", "t"));
    for (key, value) in [
        ("interrupted", json!(true)),
        ("outsideSend", json!(true)),
        ("clicked", json!(0)),
    ] {
        let mut s = own.clone();
        s[key] = value;
        assert!(!witness_intact(&s, "a", "t"), "{key}");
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
    let extension = reader.cdp.is_extension();
    let cache_only = op == "read" && r["watchdogCacheOnly"] == true;
    let gated = !cache_only
        && reader.cdp.is_bezbrowser()
        && throttle::needs_gate(op, !r["recovery"].is_null());
    let admission = if gated {
        throttle::admission(&reader.cdp.identity().browser_context_id).await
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
        r["gateDenied"] = json!(cache_only || local_only || (gated && gate.is_none()));
        return Ok(Admission::Native(gate));
    }
    if extension {
        return Ok(Admission::Native(None));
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
mod tests {
    use super::*;

    #[test]
    fn first_send_keeps_local_checks_and_receipt_when_reads_are_paused() {
        for (available, cooldown) in [(true, true), (false, false)] {
            for (op, expected) in [
                ("baseline", Action::LocalOnly),
                ("receipt", Action::Observe),
            ] {
                assert_eq!(
                    action(&json!({"op":op,"id":null}), available, cooldown),
                    expected
                );
            }
            for args in [
                json!({"op":"baseline","id":"old"}),
                json!({"op":"baseline","id":null,"recovery":{}}),
            ] {
                assert_eq!(action(&args, available, cooldown), Action::Reject);
            }
        }
    }

    #[test]
    fn admission_table() {
        for (op, bez, flag) in [
            ("click", true, "cdpClick"),
            ("fill", false, "cdpInput"),
            ("click", false, ""),
            ("receipt", true, ""),
        ] {
            let mut args = json!({});
            prepare(&mut args, op, "a", bez);
            assert_eq!(args["op"], op);
            assert_eq!(args["scope"], "a");
            assert_eq!(args["cdpClick"] == true, flag == "cdpClick");
            assert_eq!(args["cdpInput"] == true, flag == "cdpInput");
        }
        use Action::*;
        for (op, available, cooldown, expected) in [
            ("read", true, false, Native),
            ("read", true, true, Observe),
            ("read", false, false, Reject),
            ("click", false, false, LocalOnly),
            ("click", true, true, LocalOnly),
            ("receipt", true, true, Pending),
            ("activity", true, true, Reject),
        ] {
            assert_eq!(
                action(&json!({"op":op,"id":"chat"}), available, cooldown),
                expected
            );
        }
        let (r, _) = fixture();
        assert_eq!(action(&r, true, false), Observe);
        assert_eq!(pending(&r), json!({"id":null,"messageId":null}));
        let envelope = json!({"origin":ORIGIN,"scope":"a"});
        assert!(validate(&envelope, "a").is_ok());
        assert!(validate(&envelope, "b").is_err());
    }

    fn fixture() -> (Value, Value) {
        let local = "local-chatgpt:ee3dcb56-e8f5-425a-9c1a-4a048e2e2996";
        (
            json!({"op":"receipt","scope":"a","ticket":"t","text":"hello","before":[],"id":null}),
            json!({"scope":"a","ticket":"t","target":null,"clicked":1,"route":"chat","known":false,
           "locals":[local],"local":local,"expected":0,"href":"https://chatgpt.com/c/chat",
           "user":"prompt","search":"prompt","text":"hello","answer":"reply","response":"reply",
           "body":"world","following":true,"busy":false}),
        )
    }

    #[test]
    fn exact_first_receipt() {
        let (r, s) = fixture();
        assert_eq!(decide(&r, &s, false, 180_002), Outcome::Native);
        assert_eq!(decide(&r, &s, true, 180_002), Outcome::Return(pending(&r)));
        assert_eq!(decide(&r, &s, false, 0), Outcome::Reject);
        assert_eq!(
            turn(&r, &s),
            Some(json!({"id":"chat","messageId":"prompt"}))
        );
        for delta in [
            json!({"interrupted":true}),
            json!({"outsideSend":true}),
            json!({"expected":1}),
            json!({"known":true}),
            json!({"ticket":"other"}),
            json!({"scope":"other"}),
            json!({"locals":[]}),
            json!({"locals":[s["local"],"other"]}),
            json!({"local":"other"}),
            json!({"route":"old"}),
            json!({"href":"https://chatgpt.com/c/chat?x"}),
            json!({"text":"hello "}),
            json!({"user":null}),
            json!({"answer":"prompt","response":"prompt"}),
            json!({"search":"other"}),
            json!({"response":"other"}),
            json!({"following":false}),
            json!({"body":""}),
            json!({"target":"old"}),
        ] {
            let mut changed = s.clone();
            changed
                .as_object_mut()
                .unwrap()
                .extend(delta.as_object().unwrap().clone());
            assert_eq!(turn(&r, &changed), None, "{delta}");
        }
        for (k, v) in [
            ("before", json!(["old"])),
            ("observedId", json!("other")),
            ("id", json!("chat")),
        ] {
            let mut changed = r.clone();
            changed[k] = v;
            assert_eq!(turn(&changed, &s), None);
        }
    }

    #[test]
    fn settling_expires_without_replay() {
        let (r, s) = fixture();
        assert!(settling(&r, &s, 4000));
        assert!(!settling(&r, &s, 4001));
        assert!(!settling(&r, &Value::Null, 2));
        for (k, v) in [
            ("ticket", json!("other")),
            ("interrupted", json!(true)),
            ("locals", json!([])),
        ] {
            let mut changed = s.clone();
            changed[k] = v;
            assert!(!settling(&r, &changed, 2));
        }
        for (k, v) in [("op", json!("read")), ("id", json!("chat"))] {
            let mut changed = r.clone();
            changed[k] = v;
            assert!(!settling(&changed, &s, 2));
        }
    }

    #[test]
    fn no_replay_when_inventory_is_partial() {
        let (r, mut s) = fixture();
        assert_eq!(
            decide(&r, &s, true, 2),
            Outcome::Confirm(json!({"id":"chat","messageId":"prompt"}))
        );
        s["answer"] = Value::Null;
        assert_eq!(decide(&r, &s, false, 4000), Outcome::Return(pending(&r)));
        assert_eq!(decide(&r, &s, false, 4001), Outcome::Native);
        assert_eq!(decide(&r, &s, true, 4001), Outcome::Return(pending(&r)));
        s["locals"] = json!([s["local"], "other"]);
        assert_eq!(decide(&r, &s, false, 4001), Outcome::Reject);
    }

    #[test]
    fn cooldown_cursor_survives_native_history() {
        let (_, mut s) = fixture();
        let r = json!({"op":"read","scope":"a","id":"chat"});
        assert!(!probe(&r, false));
        assert!(probe(&r, true));
        assert_eq!(turn(&r, &s), None);
        s["renderedId"] = json!("prompt");
        let partial = turn(&r, &s).unwrap();
        assert_eq!(partial["omitted"], true);
        assert_eq!(
            partial["messages"],
            json!([{"id":"prompt","role":"user","text":"hello"},{"id":"reply","role":"assistant","text":"world"}])
        );
        use crate::adapters::chatgpt::passive::snapshot_complete;
        let messages: Vec<NormalizedMessage> =
            serde_json::from_value(partial["messages"].clone()).unwrap();
        let cursor = messages.last().unwrap().id.as_str();
        assert!(!snapshot_complete(
            Some(true),
            None,
            Some(cursor),
            &messages
        ));
        let full: Vec<NormalizedMessage> = serde_json::from_value(json!([
            {"id":"prompt","role":"user","text":"hello"},
            {"id":"reply","role":"assistant","text":"world"},
            {"id":"next","role":"user","text":"follow-up"}]))
        .unwrap();
        assert!(snapshot_complete(
            Some(false),
            Some("prompt"),
            Some(cursor),
            &full
        ));
        let index = full.iter().position(|m| m.id == cursor).unwrap();
        assert_eq!(full[index + 1].id, "next");
        s["busy"] = json!(true);
        assert_eq!(turn(&r, &s), None);
        s["busy"] = json!(false);
        s["renderedId"] = json!("other");
        assert_eq!(turn(&r, &s), None);
    }
}
