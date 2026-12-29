#[cfg(all(test, unix))]
mod tests;
use super::{
    ahap_contract::{AgentSession, Params},
    ahap_dispatch::{
        Fault, Profile,
        connection::{Delivery, Observation},
        stdio::{self, serve_stream},
    },
};
use reqwest::{Client, Url};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{env, io, path::PathBuf, time::Duration};
mod events;
#[cfg(unix)]
mod job;
mod methods;
#[cfg(unix)]
mod observe;
mod profile;
#[cfg(any(windows, test))]
mod read_only;
mod raw_transcript;
mod readiness;
mod rows;
mod sink;
mod steer;
mod watchdog;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
#[cfg(unix)]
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
fn items<'a>(data: &'a Value, key: &str) -> &'a [Value] {
    data[key].as_array().map_or(&[], Vec::as_slice)
}
fn unknown(input: &str) -> Value {
    json!({"ok":false,"inputId":input,"admissionUnknown":true,"nonRetryable":true,"error":"Check admission by input ID only"})
}
fn send_options(o: &Value, cli: bool) -> Result<(&str, &str), Fault> {
    if o.as_object().ok_or(ERR)?.keys().any(|k| {
        !matches!(
            k.as_str(),
            "message" | "inputId" | "origin" | "queue" | "steer"
        ) && (cli || k != "expectedTaskBinding")
    }) || o["steer"] == true
        || o["queue"] == true
    {
        return Err(ERR);
    }
    let msg = o["message"].as_str().ok_or(ERR)?.trim();
    if msg.is_empty() {
        return Err(ERR);
    }
    Ok((
        o["inputId"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or(ERR)?,
        msg,
    ))
}

enum Request<'a> {
    Bind,
    Read,
    Receipt(&'a str),
    Send(&'a str, &'a str),
}
fn request<'a>(
    m: &str,
    id: &str,
    o: &'a Value,
    input: Option<&'a str>,
) -> Result<Request<'a>, Fault> {
    match m {
        "createSession" if o["healthRecovery"] != true && o["model"].is_null() => Ok(Request::Bind),
        _ if !id.starts_with("agent:") => Err(ERR),
        "getSession" => Ok(Request::Read),
        "getMessageAdmission" | "getCoordinationMessageAdmission" => {
            Ok(Request::Receipt(input.ok_or(ERR)?))
        }
        "sendMessage" => send_options(o, false).map(|(i, msg)| Request::Send(i, msg)),
        _ => Err(ERR),
    }
}
fn receipt(id: &str, input: &str, data: Value) -> Value {
    if admission(id, input, &data) == "admitted"
        || (data["ok"] == false && data["notSubmitted"] == true)
    {
        data
    } else {
        unknown(input)
    }
}
struct Gateway {
    url: Url,
    token: String,
    http: Client,
    #[cfg(unix)]
    observe_bin: std::ffi::OsString,
    #[cfg(unix)]
    cwd: String,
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
    #[cfg(unix)]
    async fn observed(&self, name: &str, args: Value) -> Option<Value> {
        observe::read_tool(&self.observe_bin, name, args).await
    }
    #[cfg(unix)]
    async fn find(&self, p: &Params, host: &str) -> Reply {
        let data = self
            .post(json!({"op":"find","name":p.name,"cwd":p.cwd}))
            .await?;
        if data["ok"] != true {
            return Err(ERR);
        }
        Ok(if data["session"].is_null() {
            json!([])
        } else {
            json!([session(data, "", host)?])
        })
    }
    /// TS `sendActiveMessage`: a previously claimed input is receipt-only; otherwise the exact live
    /// turn is checked on the row, then one `steer` post. The input is claimed before the post.
    #[cfg(unix)]
    async fn steer(&self, id: &str, o: &Value, host: &str, store: &Store) -> Reply {
        let (input, message, expected) = steer::options(o).ok_or(ERR)?;
        let claimed = store.is_claimed(input)?;
        let row = self
            .post(json!({"op":"session","session_key":id}))
            .await
            .and_then(|d| session(d, id, host))
            .unwrap_or(Value::Null);
        match steer::step(id, claimed, &row, expected, input, message) {
            steer::Step::Receipt => Ok(unknown(input)),
            steer::Step::Refuse(refusal) => Ok(refusal),
            steer::Step::Submit(body) => {
                if !store.claim(input)? {
                    return Ok(unknown(input));
                }
                Ok(self.post(body).await.unwrap_or_else(|_| unknown(input)))
            }
        }
    }
    #[cfg(unix)]
    async fn call(&self, m: &str, p: &Params, host: &str, store: &Store) -> Reply {
        let id = p.id.as_deref().unwrap_or_default();
        let o = p.options.as_ref().unwrap_or(&Value::Null);
        let read = || self.post(json!({"op":"session","session_key":id}));
        match m {
            "getSession" => {
                let row = read().await.and_then(|d| session(d, id, host)).ok();
                return Ok(match observe::session_source(row) {
                    observe::SessionSource::Gateway(row) => row,
                    observe::SessionSource::Conversation => {
                        let conv = self
                            .observed("conversation_get", json!({"session_key": id}))
                            .await
                            .unwrap_or(Value::Null);
                        observe::observed_session(&conv, id, &self.cwd, host)
                    }
                });
            }
            "sendActiveMessage" => return self.steer(id, o, host, store).await,
            "findNamedSessions" => return self.find(p, host).await,
            "changeModel" => {
                let row = session(read().await?, id, host)?;
                let selected = row["meta"]["selectedModel"]
                    .as_str()
                    .or(row["model"].as_str());
                return Ok(methods::gateway_model(
                    selected,
                    p.model.as_deref().unwrap_or_default(),
                ));
            }
            "listSessions" => {
                let data = self
                    .observed("conversations_list", json!({"limit": 200}))
                    .await
                    .unwrap_or_default();
                return Ok(Value::Array(rows::observed_sessions(
                    items(&data, "conversations"),
                    &self.cwd,
                    host,
                )));
            }
            "isReady" => return Ok(json!(readiness::ready(true, false))),
            "getRawTranscript" => {
                let Some(data) = self
                    .observed("messages_read", json!({"session_key": id, "limit": 200}))
                    .await
                else {
                    return Ok(Value::Null);
                };
                let views: Vec<Value> = items(&data, "messages")
                    .iter()
                    .enumerate()
                    .map(|(i, row)| rows::observed_message(id, i, row))
                    .collect();
                return Ok(raw_transcript::export(id, &views).unwrap_or(Value::Null));
            }
            "getSessionMessages" | "getTranscript" => {
                let limit = p.limit.unwrap_or(200);
                let Some(data) = self
                    .observed("messages_read", json!({"session_key": id, "limit": limit}))
                    .await
                else {
                    return Ok(Value::Null);
                };
                let views: Vec<Value> = items(&data, "messages")
                    .iter()
                    .enumerate()
                    .map(|(i, row)| rows::observed_message(id, i, row))
                    .collect();
                return Ok(if m == "getTranscript" {
                    json!(rows::transcript(&views))
                } else {
                    Value::Array(views)
                });
            }
            _ => {}
        }
        match request(m, id, o, p.input_id.as_deref())? {
            Request::Bind => session(
                self.post(json!({"op":"bind","name":o["name"],"cwd":o["cwd"]}))
                    .await?,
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
                serde_json::from_value::<super::ahap_contract::Binding>(binding.clone())
                    .map_err(|_| ERR)?;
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
#[cfg(unix)]
struct Store(PathBuf);
#[cfg(unix)]
impl Store {
    fn path(&self, input: &str) -> PathBuf {
        self.0.join(URL_SAFE_NO_PAD.encode(Sha256::digest(input)))
    }
    fn is_claimed(&self, input: &str) -> Result<bool, Fault> {
        self.path(input).try_exists().map_err(|_| ERR)
    }
    fn claim(&self, input: &str) -> Result<bool, Fault> {
        match std::fs::File::create_new(self.path(input)) {
            Ok(_) => std::fs::File::open(&self.0)
                .and_then(|d| d.sync_all())
                .map(|_| true)
                .map_err(|_| ERR),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            _ => Err(ERR),
        }
    }
}
#[cfg(unix)]
pub fn serve() -> io::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let host = env::var("HERDER_HOST_ID").unwrap_or_else(|_| "local".into());
    let store = Store(
        env::var_os("HERMES_AHAP_STATE")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir())
            .ok_or(io::ErrorKind::InvalidInput)?,
    );
    let observe_bin = env::var_os("HERMES_BIN").unwrap_or_else(|| "hermes".into());
    let cwd = env::current_dir()?.to_string_lossy().into_owned();
    let gateway = match env::var("HERMES_AHAP_MODE").as_deref() {
        Ok("gateway") => {
            let raw = env::var("AGENT_RESUME_HERMES_ENDPOINT")
                .unwrap_or_else(|_| "http://127.0.0.1:18791".into());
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
                observe_bin,
                cwd,
            })
        }
        Ok("job") => None,
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    let names = profile::advertised(gateway.is_some());
    let profile = Profile::new("hermes", &names)
        .unwrap()
        .with_launcher_caps(&[
            "externalReceipts",
            "noSessionConvert",
            "observedCliOutput",
            "quotaFallback",
        ]);
    let env_of = |key: &str| env::var(key).ok();
    let (tx, rx) = std::sync::mpsc::channel();
    pump_stdin(tx.clone());
    let mut job = Job::new(tx);
    let inputs = std::iter::from_fn(move || rx.recv().ok().flatten());
    let mode = Delivery::from_setting(env::var("AHAP_EVENT_DELIVERY").ok().as_deref());
    let handle = rt.handle().clone();
    rt.block_on(async move {
        tokio::task::spawn_blocking(move || {
            let result = serve_stream(&profile, mode, inputs, io::stdout().lock(), |c| {
                let method = c.method();
                if method == "init" {
                    return Observation::Reply(Ok(Value::Null));
                }
                if let Some(reply) = methods::stateless(method, gateway.is_some(), &env_of) {
                    return Observation::Reply(Ok(reply));
                }
                Observation::Reply(match &gateway {
                    Some(g) => handle.block_on(g.call(method, &c.params, &host, &store)),
                    None => handle.block_on(job.call(method, &c.params, &host, &store)),
                })
            });
            handle.block_on(job.shutdown());
            result
        })
        .await?
    })
}

/// One thread reads stdin frames into the shared queue; `None` marks EOF.
#[cfg(unix)]
fn pump_stdin(tx: sink::Tx) {
    std::thread::spawn(move || {
        for frame in stdio::frames(io::stdin().lock()) {
            if tx.send(Some(frame)).is_err() {
                return;
            }
        }
        let _ = tx.send(None);
    });
}

/// Windows intentionally offers only authenticated gateway reads. The local
/// CLI job has Unix process-group ownership and cleanup semantics; do not
/// pretend Child::kill is an equivalent Windows execution backend.
#[cfg(windows)]
pub fn serve() -> io::Result<()> {
    if !matches!(env::var("HERMES_AHAP_MODE").as_deref(), Ok("gateway")) {
        return Err(io::Error::new(io::ErrorKind::Unsupported,
            "Windows Hermes supports gateway reads only; local job ownership is not available"));
    }
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let host = env::var("HERDER_HOST_ID").unwrap_or_else(|_| "local".into());
    let raw = env::var("AGENT_RESUME_HERMES_ENDPOINT")
        .unwrap_or_else(|_| "http://127.0.0.1:18791".into());
    let gateway = Gateway {
        url: endpoint(&raw).map_err(|_| io::ErrorKind::InvalidInput)?,
        token: env::var("AGENT_RESUME_HERMES_TOKEN").ok()
            .filter(|s| !s.trim().is_empty()).ok_or(io::ErrorKind::PermissionDenied)?,
        http: Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never()).timeout(Duration::from_secs(3))
            .build().map_err(io::Error::other)?,
    };
    let names = read_only::advertised();
    let profile = Profile::new("hermes", &names).unwrap();
    // No claim store, launcher capability, event/job lifecycle, subprocess or
    // write method on this route. Unknown methods fail the profile/plan.
    let mode = Delivery::from_setting(env::var("AHAP_EVENT_DELIVERY").ok().as_deref());
    let handle = rt.handle().clone();
    rt.block_on(async move {
        tokio::task::spawn_blocking(move || {
            serve_stream(&profile, mode, stdio::frames(io::stdin().lock()), io::stdout().lock(), |c| {
                let method = c.method();
                Observation::Reply(match method {
                    "init" => Ok(Value::Null),
                    "listModels" => Ok(json!(methods::models(env::var("HERMES_HEALTH_MODEL").ok().as_deref()))),
                    _ => handle.block_on(read_only::call(method, &c.params, &host,
                        |body| gateway.post(body))),
                })
            })
        }).await?
    })
}
