use super::*;
use crate::adapters::ahap_contract::SendMessageOptions;
#[cfg(unix)]
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::{
    fs::{self, File},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};
#[cfg(all(test, unix))]
mod tests;

fn uncertain() -> Value {
    json!({"ok":false,"admissionUnknown":true,"nonRetryable":true,"error":"Unconfirmed Codex operation; do not replay"})
}

fn admission(r: &Value) -> Value {
    if r["ok"] == true || r["admitted"] == true {
        let mut out = json!({"state":"admitted"});
        if r["turnId"].is_string() {
            out["error"] = r["turnId"].clone();
        }
        out
    } else if r["notSubmitted"] == true && r["nonRetryable"] == true && r["admissionUnknown"] != true {
        json!({"state":"failed","receipt":r})
    } else {
        json!({"state":"unknown"})
    }
}

const LEGACY: &str = "herder-delivery-receipts.json";
const MB: u64 = 1024 * 1024;
#[cfg(unix)]
fn records(path: &Path) -> Reply {
    let f = match File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(json!({})),
        _ => return Err(BAD),
    };
    if !f.metadata().map_err(|_| BAD)?.is_file() {
        return Err(BAD);
    }
    let mut buf = Vec::new();
    f.take(MB + 1).read_to_end(&mut buf).map_err(|_| BAD)?;
    if buf.len() as u64 > MB {
        return Err(BAD);
    }
    let data: Value = serde_json::from_slice(&buf).map_err(|_| BAD)?;
    let rows = data.as_object().ok_or(BAD)?;
    if rows.len() > 2048 || rows.values().any(|r| !r["at"].is_number() || !r["result"]["ok"].is_boolean()) {
        return Err(BAD);
    }
    Ok(data)
}

// Match the TS buckets across owner switches. Hold the directory lock through completion.
#[cfg(unix)]
fn once(home: &Path, id: &str, input: &str, apply: Option<impl FnOnce() -> Value>) -> Reply {
    let key: String = Sha256::digest(format!("{id}\0{input}")).iter().map(|b| format!("{b:02x}")).collect();
    let dir = home.join(format!("{LEGACY}.buckets"));
    let path = dir.join(format!("{}.json", &key[..2]));
    let legacy = home.join(LEGACY);
    if let Some(r) = records(&legacy)?.get(&key) {
        return Ok(r["result"].clone());
    }
    if apply.is_some() {
        fs::DirBuilder::new().mode(0o700).recursive(true).create(&dir).map_err(|_| BAD)?;
    }
    let lock =
        File::options().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(&dir).map_err(|_| BAD)?;
    if apply.is_some() {
        crate::application::lock_blip::try_lock(&lock).map_err(|_| BAD)?;
    }
    let mut data = records(&path)?;
    if let Some(r) = data.get(&key) {
        return Ok(r["result"].clone());
    }
    let Some(apply) = apply else { return Ok(Value::Null) };
    if data.as_object().ok_or(BAD)?.len() >= 2048 {
        return Err(BAD);
    }
    let mut bytes = match legacy.metadata() {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
        _ => return Err(BAD),
    };
    for (i, entry) in fs::read_dir(&dir).map_err(|_| BAD)?.enumerate() {
        let entry = entry.map_err(|_| BAD)?;
        if i >= 1024 || !entry.file_type().map_err(|_| BAD)?.is_file() {
            return Err(BAD);
        }
        if entry.path() != path {
            bytes = bytes.saturating_add(entry.metadata().map_err(|_| BAD)?.len());
        }
    }
    let mut save = |result: &Value| -> io::Result<()> {
        data[&key] = json!({"at":chrono::Utc::now().timestamp_millis(),"result":result});
        let buf = serde_json::to_vec(&data)?;
        if buf.len() as u64 > MB || bytes.saturating_add(buf.len() as u64) > 16 * MB {
            return Err(io::Error::other("receipt budget"));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(home)?;
        std::io::Write::write_all(&mut tmp, &buf)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&path)?;
        lock.sync_all()?;
        File::open(home)?.sync_all()
    };
    save(&uncertain()).map_err(|_| BAD)?;
    let result = apply();
    Ok(if save(&result).is_ok() { result } else { uncertain() })
}

fn active(t: &Value) -> Result<&str, Fault> {
    let mut turns = t["turns"].as_array().ok_or(REFUSED)?.iter().filter(|v| v["status"] == "inProgress");
    let turn = turns.next().ok_or(REFUSED)?;
    turn["id"]
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control) && turns.next().is_none())
        .ok_or(REFUSED)
}

fn plan(t: &Value, o: &Value, only: bool) -> Result<(&'static str, Value), Fault> {
    let mut p =
        json!({"threadId":t["id"],"clientUserMessageId":o["inputId"],"input":[{"type":"text","text":o["message"]}]});
    let status = &t["status"];
    if status == "active" || status["type"] == "active" {
        let turn = active(t)?;
        if o["start"] == true
            || (!only && o["origin"] == "human" && o["steer"] != true)
            || o.get("expectedTurnId").is_some_and(|x| x != turn)
            || status.get("activeFlags").is_some_and(|v| v != &json!([]))
            || ["model", "reasoningEffort", "serviceTier"].iter().any(|k| o.get(k).is_some())
        {
            return Err(REFUSED);
        }
        p["expectedTurnId"] = json!(turn);
        return Ok(("turn/steer", p));
    }
    if only
        || o["activeTurnOnly"] == true
        || o.get("expectedTurnId").is_some()
        || !safe(t, true)
        || t["canAcceptDirectInput"] == false
        || t["turns"].as_array().is_some_and(|a| a.iter().any(|v| v["status"] == "inProgress"))
    {
        return Err(REFUSED);
    }
    for (k, name) in [("model", "model"), ("reasoningEffort", "effort")] {
        if let Some(v) = o.get(k) {
            p[name] = v.clone();
        }
    }
    if o.get("serviceTier").is_some() {
        p["serviceTier"] = json!(if o["serviceTier"] == "fast" { "fast" } else { "default" });
    }
    Ok(("turn/start", p))
}

fn receipt(r: &Value, expected: &Value, input: &str) -> Value {
    let id = if expected.is_null() {
        &r["turn"]["id"]
    } else if r["turnId"] == *expected {
        expected
    } else {
        return uncertain();
    };
    if id.as_str().is_none_or(|s| s.trim().is_empty() || s.chars().any(char::is_control)) {
        return uncertain();
    }
    json!({"ok":true,"admitted":true,"turnId":id,"inputId":input})
}

fn resume(e: &mut Edge, t: &Value) -> Reply {
    let provider = t["modelProvider"].as_str().filter(|s| !s.trim().is_empty()).ok_or(REFUSED)?;
    let r = e.rpc("thread/resume", json!({"threadId":t["id"],"modelProvider":provider,"excludeTurns":true}))?;
    if r["thread"]["id"] != t["id"]
        || r["thread"]["modelProvider"] != provider
        || r["thread"].get("status").is_some_and(|_| !safe(&r["thread"], false))
    {
        return Err(BAD);
    }
    Ok(json!({"ok":true}))
}

fn control(result: Reply) -> Value {
    match result {
        Ok(v) => v,
        Err(f) if f.code == -32602 => {
            json!({"ok":false,"notSubmitted":true,"nonRetryable":true,"error":"Unsafe Codex turn state"})
        }
        Err(f) => f.data.unwrap_or_else(uncertain),
    }
}

fn reconcile_page(page: &Value, input: &str) -> Option<Value> {
    if !page.get("nextCursor")?.is_null() {
        return None;
    }
    let mut found = None;
    for row in page["data"].as_array()? {
        let item = row.get("item")?;
        if item["type"] == "userMessage" && item["clientId"] == input {
            if found.is_some() {
                return None;
            }
            found = Some(receipt(&json!({"turn":{"id":row["turnId"]}}), &Value::Null, input));
        }
    }
    found
}

#[cfg(unix)]
pub(super) fn run(mut e: Edge, home: &Path, call: &Call) -> Reply {
    let id = call.params.id.as_deref().ok_or(REFUSED)?;
    let method = call.method();
    if method == "resumeSession" {
        let t = e.read(id)?;
        return Ok(control(resume(&mut e, &t)));
    }
    if method == "stopTurn" {
        let t = e.rpc("thread/read", json!({"threadId":id,"includeTurns":true}))?;
        if t["thread"]["id"] != id {
            return Err(BAD);
        }
        let turn = active(&t["thread"])?;
        return once(
            home,
            id,
            &format!("\0interrupt:{turn}"),
            Some(|| match e.rpc("turn/interrupt", json!({"threadId":id,"turnId":turn})) {
                Ok(v) if v == json!({}) => json!({"ok":true,"turnId":turn,"nativeInterrupt":"acknowledged"}),
                _ => uncertain(),
            }),
        );
    }
    if let Some(input) = call.params.input_id.as_deref() {
        let mut r = once(home, id, input, None::<fn() -> Value>).unwrap_or_default();
        if r["admissionUnknown"] == true && method == "getMessageAdmission" {
            let page = e.rpc("thread/items/list", json!({"threadId":id,"sortDirection":"desc","limit":100}));
            if let Some(verified) = page.ok().and_then(|v| reconcile_page(&v, input)) {
                r = verified;
            }
        }
        return Ok(admission(&r));
    }
    let o = call.params.options.as_ref().ok_or(REFUSED)?;
    SendMessageOptions::deserialize(o).map_err(|_| REFUSED)?;
    let input = o["inputId"].as_str().ok_or(REFUSED)?;
    if o.as_object().ok_or(REFUSED)?.iter().any(|(k, v)| {
        v.is_null()
            || !matches!(
                k.as_str(),
                "message"
                    | "inputId"
                    | "queue"
                    | "steer"
                    | "start"
                    | "activeTurnOnly"
                    | "expectedTurnId"
                    | "origin"
                    | "humanRequestedAt"
                    | "model"
                    | "reasoningEffort"
                    | "serviceTier"
            )
    }) {
        return Err(REFUSED);
    }
    once(
        home,
        id,
        input,
        Some(|| {
            control((|| {
                let r = e.rpc("thread/read", json!({"threadId":id,"includeTurns":true}))?;
                let t = &r["thread"];
                if t["id"] != id || e.owner.pending.get(id).is_some_and(|p| !p.is_empty()) {
                    return Err(REFUSED);
                }
                let (op, args) = plan(t, o, method == "sendActiveMessage")?;
                if op == "turn/start" {
                    resume(&mut e, t)?;
                }
                let expected = args["expectedTurnId"].clone();
                Ok(receipt(&e.rpc(op, args)?, &expected, input))
            })())
        }),
    )
}

// Positive native history evidence can still reconcile an exact input when
// the private local receipt store is unavailable on Windows. Do not read an
// untrusted local file, infer notSubmitted from a missing receipt, or replay.
#[cfg(any(windows, test))]
fn read_native_admission(
    method: &str, id: &str, input: &str, read: impl FnOnce(Value) -> Reply,
) -> Reply {
    if id.trim().is_empty() || input.trim().is_empty() {
        return Err(REFUSED);
    }
    match method {
        "getMessageAdmission" => {
            let page=read(json!({"threadId":id,"sortDirection":"desc","limit":100})).ok();
            let receipt=page.as_ref().and_then(|v|reconcile_page(v,input)).unwrap_or_default();
            Ok(admission(&receipt))
        }
        // Unix coordination admission relies on the durable authoritative
        // receipt store. There is no equivalent Windows store proved yet.
        "getCoordinationMessageAdmission" => Ok(admission(&Value::Null)),
        _ => Err(REFUSED),
    }
}

#[cfg(windows)]
pub(super) fn run(mut e: Edge, _home: &Path, call: &Call) -> Reply {
    let id=call.params.id.as_deref().ok_or(REFUSED)?;
    let input=call.params.input_id.as_deref().ok_or(REFUSED)?;
    read_native_admission(call.method(),id,input,|args|e.rpc("thread/items/list",args))
}

#[cfg(test)]
mod portable_admission_tests {
    use super::*;
    #[test]
    fn positive_exact_native_history_only_no_guess_and_no_effect() {
        let page=json!({"nextCursor":null,"data":[{"item":{"type":"userMessage","clientId":"i1"},"turnId":"t1"}]});
        let native=read_native_admission("getMessageAdmission","thread","i1",|args| {
            assert_eq!(args,json!({"threadId":"thread","sortDirection":"desc","limit":100}));
            Ok(page.clone())
        }).unwrap();
        assert_eq!(native["state"],"admitted");
        let wrong=read_native_admission("getMessageAdmission","thread","other",|_|Ok(page.clone())).unwrap();
        assert_eq!(wrong["state"],"unknown");
        let unknown=read_native_admission("getMessageAdmission","thread","i1",|_|Err(BAD)).unwrap();
        assert_eq!(unknown["state"],"unknown");
        let mut partial=page.clone();
        partial["nextCursor"]=json!("more");
        assert_eq!(read_native_admission("getMessageAdmission","thread","i1",|_|Ok(partial)).unwrap()["state"],"unknown");
        assert_eq!(read_native_admission("getCoordinationMessageAdmission","thread","i1",|_|panic!("missing durable store must not query or write")).unwrap()["state"],"unknown");
        for method in ["sendMessage","sendActiveMessage","stopTurn","resumeSession"] {
            assert!(read_native_admission(method,"thread","i1",|_|panic!("unsupported effect reached transport")).is_err());
        }
    }
}
