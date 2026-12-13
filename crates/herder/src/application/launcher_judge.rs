use super::{launcher_identity::SessionKeys, scoped_stop::session_autopilot::judge};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};
use tokio::time::{Instant, sleep};
type Checked<T> = Result<T, &'static str>;

#[derive(Debug)]
pub struct Group {
    pub sources: Vec<String>,
    pub primary: String,
    pub workspace: String,
    pub topic: String,
    pub handoff: String,
    pub verdict: Verdict,
}

fn bounded(v: &Value, max: usize) -> Checked<&str> {
    v.as_str().filter(|s| s.encode_utf16().count() <= max).map(str::trim).filter(|s| !s.is_empty()).ok_or("invalid text")
}

fn resolve<'a>(v: &Value, keys: &'a [SessionKeys]) -> Checked<&'a SessionKeys> {
    let position = |n: usize| n.checked_sub(1).and_then(|i| keys.get(i));
    if let Some(n) = v.as_f64() {
        return position(n as usize).filter(|_| n.fract() == 0.).ok_or("invalid index");
    }
    let s = bounded(v, 128)?;
    let index = |s: &str| s.parse::<usize>().ok().filter(|n| n.to_string() == s).and_then(position);
    if let Some(k) = s.strip_prefix('S').and_then(index) {
        return Ok(k);
    }
    let mut matches = keys.iter().filter(|k| k.base.split_once(':').is_some_and(|(_, id)| id == s));
    if let Some(k) = index(s) {
        return (!matches.any(|m| m != k)).then_some(k).ok_or("ambiguous index");
    }
    if let Some(k) = keys.iter().find(|k| k.source == s) {
        return Ok(k);
    }
    matches.next().filter(|_| matches.next().is_none()).ok_or("unknown or ambiguous session")
}

fn topic(raw: &str) -> (String, String) {
    use std::sync::LazyLock;
    static PREFIX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)^(?:авто(?:матическое)?\s*продолжение\s*[—:.-]*\s*)?(?:(?:устранение\s+)?(?:дубл|повтор)\pL*(?:\s+(?:задач|сесси)\pL*)?\s*[—:.-]*\s*)?").unwrap()
    });
    let clean = PREFIX.replace(raw, "");
    let mut title = clean.trim().to_owned();
    for (from, to) in [("аудита", "Аудит"), ("проверки", "Проверка"), ("задачи", "Задача")] {
        if title.split_whitespace().next().is_some_and(|w| w.to_lowercase() == from) {
            title.replace_range(..from.len(), to);
        }
    }
    if let Some(c) = title.chars().next() {
        title.replace_range(..c.len_utf8(), &c.to_uppercase().to_string());
    } else {
        title = "Незавершённая задача".into();
    }
    let normalized = icu_normalizer::ComposingNormalizer::new_nfkc().normalize(&title).to_lowercase();
    let key = normalized.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
    (title, key)
}

fn combine(a: &mut String, b: String, sep: &str, max: usize) {
    if !a.contains(&b) {
        if b.contains(a.as_str()) {
            *a = b;
        } else {
            a.push_str(sep);
            a.push_str(&b);
        }
        *a = char::decode_utf16(a.encode_utf16().take(max)).flatten().collect();
    }
}

fn merge(a: &mut Group, b: Group) {
    let rank = |v: &Verdict| match v.verdict.as_str() {
        "needs_human" if v.confidence > 0. => 3,
        "unfinished" => 2,
        "needs_human" => 1,
        _ => 0,
    };
    match rank(&b.verdict).cmp(&rank(&a.verdict)) {
        std::cmp::Ordering::Greater => {
            a.primary = b.primary;
            a.verdict.verdict = b.verdict.verdict;
            a.verdict.confidence = b.verdict.confidence;
        }
        std::cmp::Ordering::Equal => a.verdict.confidence = a.verdict.confidence.max(b.verdict.confidence),
        _ => (),
    }
    a.sources.extend(b.sources);
    a.topic = b.topic;
    combine(&mut a.verdict.reason, b.verdict.reason, "; ", 1024);
    combine(&mut a.handoff, b.handoff, "\n\n--- ДОПОЛНЕНИЕ ИЗ ДУБЛЯ ---\n\n", 32000);
}

pub fn normalize_plan(v: &Value, keys: &[SessionKeys]) -> Checked<Vec<Group>> {
    let mut seen = HashSet::new();
    let mut out: Vec<Group> = vec![];
    let mut topics = std::collections::HashMap::new();
    for g in v["groups"].as_array().ok_or("missing groups")? {
        let ids = g["source_session_ids"].as_array().ok_or("missing sources")?;
        if ids.is_empty() {
            continue;
        }
        let p = resolve(&g["primary_session_id"], keys)?;
        let mut sources = vec![];
        for id in ids {
            let k = resolve(id, keys)?;
            if k.workspace != p.workspace || !seen.insert(&k.source) {
                return Err("cross-workspace or repeated source");
            }
            sources.push(k.source.clone());
        }
        if !sources.contains(&p.source) {
            return Err("invalid primary");
        }
        let mut verdict = normalize_verdict(g)?;
        let handoff = g["handoff"].as_str().unwrap_or("");
        if handoff.encode_utf16().count() > 32000 {
            return Err("long handoff");
        }
        if handoff.trim().is_empty() && verdict.verdict == "unfinished" {
            verdict = Verdict {
                verdict: "needs_human".into(),
                reason: "MiniMax не вернул объединённый handoff; группа будет повторно проверена в следующем цикле".into(),
                confidence: 0.,
            };
        }
        let (topic, key) = topic(bounded(&g["topic"], 120)?);
        let group = Group { sources, primary: p.source.clone(), workspace: p.workspace.clone(), topic, handoff: handoff.trim().into(), verdict };
        let i = *topics.entry((&p.workspace, key)).or_insert(out.len());
        if i == out.len() {
            out.push(group);
        } else {
            merge(&mut out[i], group);
        }
    }
    Ok(out)
}

pub fn reconcile(v: &Value, refs: &[(&str, &str)]) -> Checked<Vec<Vec<String>>> {
    let mut remaining: std::collections::HashMap<_, _> = refs.iter().copied().collect();
    if remaining.len() != refs.len() {
        return Err("duplicate candidate");
    }
    let mut out = vec![];
    for cluster in v["clusters"].as_array().ok_or("missing clusters")? {
        let mut workspace = None;
        let mut group = vec![];
        for r in cluster.as_array().filter(|c| !c.is_empty()).ok_or("empty cluster")? {
            let id = bounded(r, 32)?;
            let w = remaining.remove(id).ok_or("unknown or repeated group")?;
            if workspace.replace(w).is_some_and(|prev| prev != w) {
                return Err("mixed workspaces");
            }
            group.push(id.to_owned());
        }
        out.push(group);
    }
    if !remaining.is_empty() {
        return Err("missing group");
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq)]
pub enum Format {
    OpenAi,
    Anthropic,
}

#[derive(Clone, Copy)]
pub enum Task<'a> {
    Completion,
    Plan(&'a [SessionKeys]),
    Reconcile(&'a [(&'a str, &'a str)]),
}
#[derive(Debug)]
pub enum Answer {
    Completion(Verdict),
    Plan(Vec<Group>),
    Reconcile(Vec<Vec<String>>),
}
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Failure {
    Invalid,
    Quota,
    Rejected,
    Transient,
    Cancelled,
    Deadline,
}

fn failure(status: u16, v: &Value) -> Failure {
    let e = &v["error"];
    let code = e.get("code").unwrap_or(&v["base_resp"]["status_code"]);
    let n = code.as_u64().or_else(|| code.as_str()?.parse().ok());
    if judge::classify_429(v) == judge::JudgeFailure::QuotaExhausted || matches!(n, Some(2056 | 4292056)) {
        Failure::Quota
    } else if status == 429
        || status >= 500
        || matches!(n, Some(1002 | 1302 | 1305))
        || matches!(e["type"].as_str(), Some("overloaded_error" | "rate_limit_error"))
    {
        Failure::Transient
    } else {
        Failure::Rejected
    }
}

fn decode(format: Format, stream: bool, bytes: &[u8]) -> Result<Value, Failure> {
    let text = if format == Format::Anthropic && stream {
        let mut text = String::new();
        for line in std::str::from_utf8(bytes).map_err(|_| Failure::Invalid)?.lines() {
            let Some(data) = line.strip_prefix("data:") else { continue };
            let Ok(event) = serde_json::from_str::<Value>(data) else { continue };
            let block = &event["content_block"];
            let delta = &event["delta"];
            let chunk = match event["type"].as_str() {
                Some("error") => return Err(failure(200, &event)),
                Some("content_block_start") if block["type"] == "text" => block,
                Some("content_block_delta") if delta["type"] == "text_delta" => delta,
                _ => continue,
            };
            text.push_str(chunk["text"].as_str().unwrap_or(""));
        }
        text
    } else {
        let v: Value = serde_json::from_slice(bytes).map_err(|_| Failure::Invalid)?;
        if !v["error"].is_null() || v["base_resp"]["status_code"].as_i64().is_some_and(|c| c != 0) {
            return Err(failure(200, &v));
        }
        response_text(format, &v).map_err(|_| Failure::Invalid)?
    };
    parse_json_text(&text).map_err(|_| Failure::Invalid)
}

fn body(format: Format, task: Task, model: &str, system: &str, payload: &Value, tokens: u32, effort: Option<&str>) -> Value {
    let batch = !matches!(task, Task::Completion);
    let user = json!({"role":"user","content":serde_json::to_string(&scrub(payload)).unwrap()});
    let mut v = json!({"model":model,"temperature":0,"max_tokens":if batch{tokens}else{512}});
    match format {
        Format::OpenAi => {
            v["messages"] = json!([{"role":"system","content":system},user]);
            v["stream"] = json!(false);
            v["response_format"] = json!({"type":"json_object"});
            if let Some(e) = effort {
                v["reasoning_effort"] = json!(e);
            }
        }
        Format::Anthropic => {
            v["system"] = json!([{"type":"text","text":system,"cache_control":{"type":"ephemeral"}}]);
            v["messages"] = json!([user]);
            if batch {
                v["stream"] = json!(true);
            }
        }
    }
    v
}

fn scrub(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(judge::redact(s)),
        Value::Array(a) => Value::Array(a.iter().map(scrub).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), scrub(v))).collect()),
        _ => v.clone(),
    }
}

fn retry(task: Task, error: Failure, attempt: u8, delay: u128, remaining: u128) -> bool {
    matches!(task, Task::Plan(_)) && error == Failure::Transient && attempt == 0 && remaining > delay
}

pub struct Request<'a> {
    pub format: Format,
    pub base: &'a str,
    pub token: Option<&'a str>,
    pub model: &'a str,
    pub effort: Option<&'a str>,
    pub task: Task<'a>,
    pub system: &'a str,
    pub payload: &'a Value,
    pub tokens: u32,
    pub attempt_timeout: Duration,
    pub delay: Duration,
}

impl Request<'_> {
    fn build(&self, client: &reqwest::Client) -> Result<reqwest::RequestBuilder, Failure> {
        let anthropic = self.format == Format::Anthropic;
        let path = if anthropic { "v1/messages" } else { "chat/completions" };
        let url = judge::JudgeConfig::provider_endpoint(self.base, path).ok_or(Failure::Invalid)?;
        let mut req = client.post(url).json(&body(self.format, self.task, self.model, self.system, self.payload, self.tokens, self.effort));
        if anthropic {
            req = req.header("anthropic-version", "2023-06-01");
        }
        if let Some(token) = self.token {
            req = req.bearer_auth(token);
        }
        Ok(req)
    }

    async fn fetch(&self, req: reqwest::RequestBuilder) -> Result<Value, Failure> {
        let response = req.send().await.map_err(|e| if e.is_builder() { Failure::Invalid } else { Failure::Transient })?;
        let status = response.status();
        let stream = response.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|s| s.contains("text/event-stream"));
        let bytes = judge::bounded_body(response, if status.is_success() { 8 << 20 } else { 8192 }).await;
        if !status.is_success() {
            let v = bytes.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            return Err(failure(status.as_u16(), &v));
        }
        decode(self.format, stream, &bytes.map_err(|e| if e.is_some() { Failure::Transient } else { Failure::Invalid })?)
    }

    pub async fn run(&self, client: &reqwest::Client, deadline: Instant, cancel: impl Future<Output = ()>) -> Result<Answer, Failure> {
        let req = self.build(client)?;
        let work = async {
            for attempt in 0..=1 {
                if Instant::now() >= deadline {
                    return Err(Failure::Deadline);
                }
                let fetch = self.fetch(req.try_clone().ok_or(Failure::Invalid)?);
                let result = tokio::time::timeout(self.attempt_timeout, fetch).await.unwrap_or(Err(Failure::Transient));
                match result {
                    Ok(v) => {
                        return match self.task {
                            Task::Completion => normalize_verdict(&v).map(Answer::Completion),
                            Task::Plan(keys) => normalize_plan(&v, keys).map(Answer::Plan),
                            Task::Reconcile(refs) => reconcile(&v, refs).map(Answer::Reconcile),
                        }
                        .map_err(|_| Failure::Invalid);
                    }
                    Err(e) if retry(self.task, e, attempt, self.delay.as_nanos(), deadline.saturating_duration_since(Instant::now()).as_nanos()) => {
                        sleep(self.delay).await
                    }
                    Err(e) => return Err(e),
                }
            }
            unreachable!()
        };
        tokio::select! {biased; _=cancel=>Err(Failure::Cancelled),_=tokio::time::sleep_until(deadline)=>Err(Failure::Deadline),answer=work=>answer}
    }
}

pub fn response_text(format: Format, body: &Value) -> Result<String, &'static str> {
    match format {
        Format::OpenAi => {
            let choice = body["choices"].as_array().and_then(|c| c.first()).ok_or("missing choice")?;
            if choice["finish_reason"] == "length" {
                return Err("truncated response");
            }
            Ok(choice["message"]["content"].as_str().ok_or("missing content")?.to_owned())
        }
        Format::Anthropic => {
            let text = body["content"]
                .as_array()
                .ok_or("missing content")?
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            if text.is_empty() { Err("missing content") } else { Ok(text) }
        }
    }
}

pub fn parse_json_text(text: &str) -> Result<Value, &'static str> {
    let text = text.trim();
    let text = if let Some(rest) = text.strip_prefix("```") {
        let rest = rest.strip_prefix("json").or_else(|| rest.strip_prefix("JSON")).unwrap_or(rest);
        rest.trim_start().strip_suffix("```").unwrap_or(rest).trim()
    } else {
        text
    };
    serde_json::from_str(text).map_err(|_| "invalid JSON")
}

pub fn parse_verdict(format: Format, body: &Value) -> Result<Verdict, &'static str> {
    normalize_verdict(&parse_json_text(&response_text(format, body)?)?)
}

#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub verdict: String,
    pub reason: String,
    pub confidence: f64,
}

pub fn normalize_verdict(value: &Value) -> Result<Verdict, &'static str> {
    let verdict = value["verdict"].as_str().ok_or("invalid verdict")?;
    if !matches!(verdict, "completed" | "unfinished" | "needs_human") {
        return Err("invalid verdict");
    }
    let reason = bounded(&value["reason"], 1024).map_err(|_| "invalid reason")?;
    let confidence = value["confidence"].as_f64().filter(|v| (0.0..=1.0).contains(v)).ok_or("invalid confidence")?;
    Ok(Verdict { verdict: verdict.into(), reason: reason.into(), confidence })
}

#[cfg(test)]
mod tests {
    use super::super::launcher_identity::session_keys;
    use super::*;

    #[tokio::test]
    async fn local_transport() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let req = Request {
            format: Format::Anthropic,
            base: &base,
            token: Some("test"),
            model: "m",
            effort: None,
            task: Task::Plan(&[]),
            system: "plan",
            payload: &Value::Null,
            tokens: 100,
            attempt_timeout: Duration::from_secs(5),
            delay: Duration::ZERO,
        };
        let accept = async || {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            while !buf.ends_with(b"\r\n\r\n") {
                buf.push(socket.read_u8().await.unwrap());
            }
            let headers = String::from_utf8(buf).unwrap();
            assert!(headers.starts_with("POST /v1/messages ") && headers.contains("anthropic-version: 2023-06-01"));
            let size = headers.lines().find_map(|s| s.strip_prefix("content-length: ")).unwrap().parse().unwrap();
            let mut data = vec![0; size];
            socket.read_exact(&mut data).await.unwrap();
            (socket, data)
        };
        let end = Instant::now() + Duration::from_secs(10);
        for headers in [false, true] {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let server = async {
                let (mut socket, _) = accept().await;
                if headers {
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 42\r\n\r\n{").await.unwrap();
                }
                tokio::task::yield_now().await;
                tx.send(()).unwrap();
                assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
            };
            let (result, _) =
                tokio::time::timeout_at(end, async { tokio::join!(req.run(&client, end, async { rx.await.unwrap() }), server) }).await.unwrap();
            assert_eq!(result.unwrap_err(), Failure::Cancelled);
        }
        let server = async {
            let (mut socket, first) = accept().await;
            socket.write_all(b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
            let (mut socket, next) = accept().await;
            assert_eq!(first, next);
            socket.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"{\\\"groups\\\":[]}\"}}\n").await.unwrap();
        };
        let (result, _) = tokio::time::timeout_at(end, async { tokio::join!(req.run(&client, end, std::future::pending()), server) }).await.unwrap();
        assert!(matches!(result, Ok(Answer::Plan(_))));
        assert_eq!(req.run(&client, Instant::now(), std::future::pending()).await.unwrap_err(), Failure::Deadline);
    }

    #[test]
    fn wire_contract() {
        let payload = json!({"message":"Bearer abc"});
        let a = body(Format::OpenAi, Task::Completion, "m", "prompt", &payload, 100, Some("low"));
        assert_eq!(a["reasoning_effort"], "low");
        assert_eq!(a["max_tokens"], 512);
        assert_eq!(a["messages"][0]["role"], "system");
        let b = body(Format::Anthropic, Task::Plan(&[]), "m", "prompt", &payload, 100, None);
        assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(b["stream"], true);
        assert!(!b.to_string().contains("abc"));
        let s=b"data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"{\"}}\r\ndata: [DONE]\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"}\"}}";
        assert_eq!(decode(Format::Anthropic, true, s), Ok(json!({})));
        assert_eq!(decode(Format::Anthropic, true, br#"data: {"type":"error","error":{"type":"overloaded_error"}}"#), Err(Failure::Transient));
        assert_eq!(failure(429, &json!({"error":{"code":1113}})), Failure::Quota);
        assert_eq!(failure(401, &Value::Null), Failure::Rejected);
        for task in [Task::Completion, Task::Reconcile(&[])] {
            assert!(!retry(task, Failure::Transient, 0, 1, 2));
        }
        for (error, n, remaining, yes) in [
            (Failure::Transient, 0, 2, true),
            (Failure::Transient, 1, 2, false),
            (Failure::Transient, 0, 1, false),
            (Failure::Invalid, 0, 2, false),
            (Failure::Quota, 0, 2, false),
        ] {
            assert_eq!(retry(Task::Plan(&[]), error, n, 1, remaining), yes);
        }
    }

    #[test]
    fn plan_identity_and_gate() {
        let keys = [
            session_keys("codex", "x", "/a", None).unwrap(),
            session_keys("codex", "y", "/a", None).unwrap(),
            session_keys("codex", "x", "/b", None).unwrap(),
        ];
        let mut a = json!({"source_session_ids":["S1"],"primary_session_id":1,"topic":"Дубль задачи: Ａ","verdict":"unfinished","confidence":1,"reason":"a","handoff":"do"});
        let mut b = json!({"source_session_ids":["2"],"primary_session_id":"y","topic":"a","verdict":"needs_human","confidence":0.4,"reason":"b"});
        let plan = |a: &Value, b: &Value| normalize_plan(&json!({"groups":[a,b]}), &keys);
        let groups = plan(&a, &b).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].primary, keys[1].source);
        assert_eq!(groups[0].verdict.reason, "a; b");
        assert_eq!(groups[0].verdict.confidence, 0.4);
        b["confidence"] = json!(0);
        assert_eq!(plan(&a, &b).unwrap()[0].primary, keys[0].source);
        a["handoff"] = json!("");
        assert_eq!(plan(&a, &b).unwrap()[0].verdict.verdict, "needs_human");
        for ids in [json!(["x"]), json!([1, 3]), json!([1, 2]), json!([1, 1]), json!([3]), json!([0])] {
            a["source_session_ids"] = ids;
            assert!(plan(&a, &b).is_err());
        }
    }

    #[test]
    fn exact_partition() {
        let check = |v: Value| reconcile(&json!({"clusters":v}), &[("G1", "a"), ("G2", "b")]);
        assert!(check(json!([["G2"], ["G1"]])).is_ok());
        for v in [json!([["G1", "G2"]]), json!([["G1"]]), json!([["G1"], ["G1"]]), json!([[]]), json!([["G3"]])] {
            assert!(check(v).is_err());
        }
    }

    #[test]
    fn verdict_validation() {
        assert_eq!(
            normalize_verdict(&json!({"verdict":"unfinished","reason":" work ","confidence":0.5})),
            Ok(Verdict { verdict: "unfinished".into(), reason: "work".into(), confidence: 0.5 })
        );
        for value in [
            json!({"verdict":"other","reason":"x","confidence":1}),
            json!({"verdict":"completed","reason":"","confidence":1}),
            json!({"verdict":"completed","reason":"x","confidence":2}),
        ] {
            assert!(normalize_verdict(&value).is_err());
        }
    }

    #[test]
    fn both_provider_envelopes_normalize_identically() {
        let text = r#"```json
{"verdict":"completed","reason":" done ","confidence":1}
```"#;
        let openai = json!({"choices":[{"finish_reason":"stop","message":{"content":text}}]});
        let anthropic = json!({"content":[{"type":"text","text":text}]});
        assert_eq!(parse_verdict(Format::OpenAi, &openai), parse_verdict(Format::Anthropic, &anthropic));
        assert!(parse_verdict(Format::OpenAi, &json!({"choices":[{"finish_reason":"length","message":{"content":text}}]})).is_err());
        assert!(parse_verdict(Format::Anthropic, &json!({"content":[]})).is_err());
    }

    #[test]
    fn json_text_handles_fences_and_rejects_bad_json() {
        assert_eq!(parse_json_text("```json\n{\"x\":1}\n```"), Ok(json!({"x":1})));
        assert!(parse_json_text("not json").is_err());
    }
}
