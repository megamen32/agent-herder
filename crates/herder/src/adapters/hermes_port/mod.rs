#[cfg(test)]
mod tests;
use super::{
    ahap_contract::{AgentSession, Params},
    ahap_dispatch::{Fault, Profile, stdio},
};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{env, io, path::PathBuf, time::Duration};
mod job;
mod watchdog;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use job::Job;
const ERR: Fault = Fault {
    code: -32000,
    message: "Hermes operation unavailable",
    data: None,
};
type Reply = Result<Value, Fault>;

fn endpoint(raw: &str) -> Result<Url, Fault> {
    let mut url = Url::parse(raw).map_err(|_| ERR)?;
    if url.scheme() != "http"
        || !matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ERR);
    }
    url.set_path("/v1/agent-resume/task");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}
fn admission(id: &str, input: &str, data: &Value) -> &'static str {
    if data["ok"] != true
        || data.get("inputId").is_some_and(|x| x != input)
        || data.get("sessionKey").is_some_and(|x| x != id)
    {
        return "unknown";
    }
    if data["admitted"] == true && data["inputId"] == input && data["sessionKey"] == id {
        "admitted"
    } else if data["state"] == "not_found" && data["admitted"] != true {
        "not_found"
    } else {
        "unknown"
    }
}
fn session(mut data: Value, id: &str, host: &str) -> Reply {
    if data["ok"] != true {
        return Err(ERR);
    }
    let mut row = data.get_mut("session").ok_or(ERR)?.take();
    if row.is_null() && !id.is_empty() {
        return Ok(row);
    }
    if row["harness"] != "hermes"
        || !row["id"]
            .as_str()
            .is_some_and(|s| s.starts_with("agent:") && (id.is_empty() || s == id))
    {
        return Err(ERR);
    }
    row["hostId"] = json!(host);
    if row["model"].is_null() {
        row.as_object_mut().unwrap().remove("model");
    }
    serde_json::from_value::<AgentSession>(row.clone()).map_err(|_| ERR)?;
    Ok(row)
}
fn unknown(input: &str) -> Value {
    json!({"ok":false,"inputId":input,"admissionUnknown":true,"nonRetryable":true,"error":"Check admission by input ID only"})
}
fn send_options(o: &Value, cli: bool) -> Result<(&str, &str), Fault> {
    if o.as_object().ok_or(ERR)?.keys().any(|k| {
        !matches!(k.as_str(), "message" | "inputId" | "origin" | "queue" | "steer")
            && (cli || k != "expectedTaskBinding")
    }) || o["steer"] == true
        || o["queue"] == true
    {
        return Err(ERR);
    }
    let msg = o["message"].as_str().ok_or(ERR)?.trim();
    if msg.is_empty() {
        return Err(ERR);
    }
    Ok((o["inputId"].as_str().filter(|s| !s.trim().is_empty()).ok_or(ERR)?, msg))
}

enum Request<'a> {
    Bind,
    Read,
    Receipt(&'a str),
    Send(&'a str, &'a str),
}
fn request<'a>(m: &str, id: &str, o: &'a Value, input: Option<&'a str>) -> Result<Request<'a>, Fault> {
    match m {
        "createSession" if o["healthRecovery"] != true && o["model"].is_null() => Ok(Request::Bind),
        _ if !id.starts_with("agent:") => Err(ERR),
        "getSession" => Ok(Request::Read),
        "getMessageAdmission" => Ok(Request::Receipt(input.ok_or(ERR)?)),
        "sendMessage" => send_options(o, false).map(|(i, msg)| Request::Send(i, msg)),
        _ => Err(ERR),
    }
}
fn receipt(id: &str, input: &str, data: Value) -> Value {
    if admission(id, input, &data) == "admitted" || (data["ok"] == false && data["notSubmitted"] == true) {
        data
    } else {
        unknown(input)
    }
}
struct Gateway {
    url: Url,
    token: String,
    http: Client,
}
impl Gateway {
    async fn post(&self, body: Value) -> Reply {
        let mut r = self
            .http
            .post(self.url.clone())
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .map_err(|_| ERR)?;
        if !r.status().is_success() {
            return Err(ERR);
        }
        let mut bytes = vec![];
        while let Some(chunk) = r.chunk().await.map_err(|_| ERR)? {
            if bytes.len() + chunk.len() > 1024 * 1024 {
                return Err(ERR);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| ERR)
    }
    async fn call(&self, m: &str, p: &Params, host: &str, store: &Store) -> Reply {
        let id = p.id.as_deref().unwrap_or_default();
        let o = p.options.as_ref().unwrap_or(&Value::Null);
        let read = || self.post(json!({"op":"session","session_key":id}));
        match request(m, id, o, p.input_id.as_deref())? {
            Request::Bind => session(
                self.post(json!({"op":"bind","name":o["name"],"cwd":o["cwd"]})).await?,
                "",
                host,
            ),
            Request::Read => session(read().await?, id, host),
            Request::Receipt(input) => {
                let data = self
                    .post(json!({"op":"receipt","session_key":id,"input_id":input}))
                    .await
                    .unwrap_or_default();
                Ok(json!({"state":admission(id,input,&data)}))
            }
            Request::Send(input, msg) => {
                let binding = match o.get("expectedTaskBinding") {
                    Some(b) => b.clone(),
                    None => session(read().await?, id, host)?["meta"]["taskBinding"].clone(),
                };
                serde_json::from_value::<super::ahap_contract::Binding>(binding.clone()).map_err(|_| ERR)?;
                if !store.claim(input)? {
                    return Ok(unknown(input));
                }
                let data = self
                    .post(
                        json!({"op":"send","session_key":id,"input_id":input,"message":msg,"expected_binding":binding}),
                    )
                    .await
                    .unwrap_or_default();
                Ok(receipt(id, input, data))
            }
        }
    }
}

// One private, persistent directory per native profile. Never clear an uncertain claim on disconnect.
struct Store(PathBuf);
impl Store {
    fn claim(&self, input: &str) -> Result<bool, Fault> {
        let path = self.0.join(URL_SAFE_NO_PAD.encode(Sha256::digest(input)));
        match std::fs::File::create_new(path) {
            Ok(_) => std::fs::File::open(&self.0)
                .and_then(|d| d.sync_all())
                .map(|_| true)
                .map_err(|_| ERR),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            _ => Err(ERR),
        }
    }
}
pub fn serve() -> io::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let host = env::var("HERDER_HOST_ID").unwrap_or_else(|_| "local".into());
    let store = Store(
        env::var_os("HERMES_AHAP_STATE")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .ok_or(io::ErrorKind::InvalidInput)?,
    );
    let mut names = vec!["init", "createSession", "getSession", "sendMessage"];
    let gateway = match env::var("HERMES_AHAP_MODE").as_deref() {
        Ok("gateway") => {
            names.push("getMessageAdmission");
            let raw = env::var("AGENT_RESUME_HERMES_ENDPOINT").unwrap_or_else(|_| "http://127.0.0.1:18791".into());
            Some(Gateway {
                url: endpoint(&raw).map_err(|_| io::ErrorKind::InvalidInput)?,
                token: env::var("AGENT_RESUME_HERMES_TOKEN")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or(io::ErrorKind::PermissionDenied)?,
                http: Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .retry(reqwest::retry::never())
                    .timeout(Duration::from_secs(3))
                    .build()
                    .map_err(io::Error::other)?,
            })
        }
        Ok("job") => {
            names.extend(["getSessionMessages", "stopSession", "cancelTurn"]);
            None
        }
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let profile = Profile::new("hermes", &names).unwrap().with_launcher_caps(&["externalReceipts", "noSessionConvert", "observedCliOutput", "quotaFallback"]);
    let mut job = Job::default();
    let handle = rt.handle().clone();
    rt.block_on(async move {
        tokio::task::spawn_blocking(move || {
            let result = stdio::serve(&profile, io::stdin().lock(), io::stdout().lock(), |c| {
                match (c.method(), &gateway) {
                    ("init", _) => Ok(Value::Null),
                    (m, Some(g)) => handle.block_on(g.call(m, &c.params, &host, &store)),
                    (m, None) => handle.block_on(job.call(m, &c.params, &host, &store)),
                }
            });
            handle.block_on(job.shutdown());
            result
        })
        .await?
    })
}
