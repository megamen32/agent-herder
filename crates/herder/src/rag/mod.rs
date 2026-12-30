//! Vector search over transcript chunks. The caller supplies the permitted document IDs.
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{env, fs, path::PathBuf, sync::atomic::{AtomicU8, Ordering}, time::Duration};

/// The TS backend allows three minutes for an embedding request.
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(180);
pub const COLLECTION: &str = "agent_herder_sessions_v1_qwen1024_v1";
pub const MODEL: &str = "qwen3-embedding-fast-1024-v1";
pub const DIMENSIONS: usize = 1024;

// Process-local observations, never a probe or a claim that configured means
// reachable. After restart the first actual reply must establish readiness.
const VERIFIED:u8=1;
const FAILED:u8=2;
static QDRANT_RESPONSE:AtomicU8=AtomicU8::new(0);
static EMBEDDING_RESPONSE:AtomicU8=AtomicU8::new(0);
fn qdrant_response_status()->Option<bool>{
    match QDRANT_RESPONSE.load(Ordering::Acquire){VERIFIED=>Some(true),FAILED=>Some(false),_=>None}
}
fn embedding_response_status()->&'static str{
    match EMBEDDING_RESPONSE.load(Ordering::Acquire){VERIFIED=>"verified",FAILED=>"failed",_=>"unknown"}
}

fn path(variable: &str, default: &str) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(default))
}
fn qwen_state_path(legacy: &std::path::Path) -> PathBuf {
    let mut name = legacy.as_os_str().to_os_string();
    name.push(".qwen1024-v1");
    PathBuf::from(name)
}
fn legacy_options_only(legacy: &Value) -> Value {
    match legacy.get("options").filter(|value| value.is_object()) {
        Some(options) => json!({"options":options}),
        None => Value::Null,
    }
}
fn read_json_state(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}
fn settings_for_path(legacy: &std::path::Path) -> Value {
    let versioned = qwen_state_path(legacy);
    match fs::symlink_metadata(&versioned) {
        Ok(_) => scope::read_private_activation(&versioned)
            .map(|bytes| read_json_state(&bytes))
            .unwrap_or(Value::Null),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::read(legacy)
            .ok()
            .map(|bytes| legacy_options_only(&read_json_state(&bytes)))
            .unwrap_or(Value::Null),
        Err(_) => Value::Null,
    }
}
/// Why an existing activation file is not used, instead of a silent
/// "migration not activated".
fn activation_problem() -> Option<&'static str> {
    let versioned = qwen_state_path(&path("AGENT_HERDER_RAG_STATE", ".local/state/agent-herder/rag.json"));
    match fs::symlink_metadata(&versioned) {
        Ok(_) => match scope::read_private_activation(&versioned) {
            Err(reason) => Some(reason),
            Ok(bytes) => activation_json_problem(&bytes),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some("RAG activation unavailable"),
    }
}
fn activation_json_problem(bytes: &[u8]) -> Option<&'static str> {
    serde_json::from_slice::<Value>(bytes).err().map(|_| "RAG activation invalid JSON")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_activation_is_named() {
        assert_eq!(activation_json_problem(b"{"), Some("RAG activation invalid JSON"));
        assert_eq!(activation_json_problem(br#"{"options":{}}"#), None);
    }
}
pub fn payload_matches_embedding(payload: &Value) -> bool {
    payload["embedding_model"] == MODEL
        && payload["embedding_dimensions"].as_u64() == Some(DIMENSIONS as u64)
}
pub fn migration_active(state: &Value) -> bool {
    collection_contract::activated(state)
}
pub fn settings() -> Value {
    settings_for_path(&path(
        "AGENT_HERDER_RAG_STATE",
        ".local/state/agent-herder/rag.json",
    ))
}
/// UI projection of the existing opt-in, without exposing checkpoint keys.
pub fn settings_view() -> Value {
    let state = settings();
    let active = migration_active(&state);
    #[cfg(unix)]
    let switch = indexing::background_enabled();
    #[cfg(unix)]
    let background = switch && background::Budget::from_state(&state).is_some();
    #[cfg(not(unix))]
    let background = false;
    let mut run = state
        .get("run")
        .cloned()
        .unwrap_or(json!({"processed":0,"indexed":0}));
    #[cfg(unix)]
    let status = if background { background::status() }
        else if switch && active && state["options"]["enabled"]==true { "invalid_rate" }
        else { "paused" };
    #[cfg(not(unix))]
    let status = "paused";
    run["status"] = json!(status);
    #[cfg(unix)]
    let coverage = background::coverage();
    #[cfg(not(unix))]
    let coverage: Option<coverage::Coverage> = None;
    json!({"enabled":active && state["options"]["enabled"]==true,"qwenActivation":active,"backgroundIndexing":background,
        "harnesses":state["options"].get("harnesses").cloned().unwrap_or(json!({"codex":true,"zcode":true,"opencode":true})),
        "collection":COLLECTION,"dimensions":DIMENSIONS,"model":MODEL,"run":run,"coverage":coverage,
        "activationProblem":activation_problem(),
        "qdrant_ready":qdrant_response_status(),"embedding_response":embedding_response_status()})
}
fn token() -> Option<String> {
    [
        "AGENT_HERDER_EMBEDDING_TOKEN",
        "QWEN_EMBEDDING_GATEWAY_TOKEN",
    ]
    .iter()
    .find_map(|name| {
        env::var(name)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    })
    .or_else(|| {
        let file = fs::read_to_string(path(
            "AGENT_HERDER_EMBEDDING_TOKEN_FILE",
            ".config/agent-herder/qwen-embedding.env",
        ))
        .ok()?;
        file.lines().find_map(|line| {
            let line = line.trim().strip_prefix("export ").unwrap_or(line.trim());
            let (key, value) = line.split_once('=')?;
            (key.trim() == "QWEN_EMBEDDING_GATEWAY_TOKEN").then(|| {
                value
                    .split('#')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches(['\'', '"'])
                    .to_string()
            })
        })
    })
}

#[derive(Deserialize)]
pub struct Hit {
    pub score: f64,
    pub payload: Value,
}

pub struct VectorIndex {
    client: Client,
    qdrant_client: Client,
    collection: String,
    qdrant_token: Option<String>,
    embeddings: String,
    token: String,
}
struct QdrantConnection {
    client: Client,
    collection: String,
    token: Option<String>,
}
impl QdrantConnection {
    fn configured() -> Option<Self> {
        let base =
            env::var("AGENT_HERDER_QDRANT_URL").unwrap_or_else(|_| "http://127.0.0.1:6333".into());
        let raw = match env::var_os("AGENT_HERDER_QDRANT_TOKEN_FILE") {
            Some(path) => Some(fs::read_to_string(path).ok()?),
            None => None,
        };
        let token = validated_qdrant_token(&base, raw)?;
        let mut builder = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(180))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never());
        if let Some(path) = env::var_os("AGENT_HERDER_QDRANT_CA_FILE") {
            builder = builder
                .add_root_certificate(reqwest::Certificate::from_pem(&fs::read(path).ok()?).ok()?);
        }
        Some(Self {
            client: builder.build().ok()?,
            collection: format!("{}/collections/{COLLECTION}", base.trim_end_matches('/')),
            token,
        })
    }
}
/// A bounded, model-free collection metadata read using the same Qdrant configuration as search.
pub async fn qdrant_ready() -> bool {
    check_qdrant(QdrantConnection::configured()).await
}
async fn check_qdrant(connection:Option<QdrantConnection>)->bool {
    let ready=async {
        let Some(connection)=connection else {return false;};
        let request=connection.client.get(&connection.collection).timeout(Duration::from_secs(10));
        let request=match connection.token {Some(token)=>request.bearer_auth(token),None=>request};
        let Ok(response)=request.send().await else {return false;};
        let status=response.status().as_u16();
        status==200&&response.json::<Value>().await.is_ok_and(|body|collection_contract::collection_compatible(status,&body))
    }.await;
    QDRANT_RESPONSE.store(if ready{VERIFIED}else{FAILED},Ordering::Release);
    ready
}
fn validated_qdrant_token(base: &str, token: Option<String>) -> Option<Option<String>> {
    let Some(token) = token else {
        return Some(None);
    };
    let token = token.trim().to_owned();
    let url = reqwest::Url::parse(base).ok()?;
    if token.is_empty()
        || (url.scheme() != "https"
            && !(url.scheme() == "http" && url.host_str() == Some("127.0.0.1")))
    {
        return None;
    }
    Some(Some(token))
}
#[cfg(test)]
mod qdrant_configuration_tests {
    use super::validated_qdrant_token;
    #[test]
    fn credential_requires_secure_transport_or_loopback() {
        for (url, token, accepted) in [
            ("http://elsewhere", None, true),
            ("https://elsewhere", Some("token"), true),
            ("http://127.0.0.1:6333", Some("token"), true),
            ("http://elsewhere", Some("token"), false),
            ("https://elsewhere", Some("  "), false),
        ] {
            assert_eq!(
                validated_qdrant_token(url, token.map(str::to_owned)).is_some(),
                accepted
            );
        }
    }
}
fn embedding_endpoint(raw: &str) -> Option<String> {
    let url = reqwest::Url::parse(raw).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some()
        || url.path() != "/v1/embeddings" { return None; }
    let expected = url.scheme() == "https" && url.host_str() == Some("embeddings.bezrabotnyi.com") && url.port().is_none();
    let local = url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
    (expected || local).then(|| url.to_string())
}
impl VectorIndex {
    pub fn configured() -> Option<Self> {
        if !migration_active(&settings()) {
            return None;
        }
        let connection = QdrantConnection::configured()?;
        Some(Self {
            client: Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(180))
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()
                .ok()?,
            qdrant_client: connection.client,
            collection: connection.collection,
            qdrant_token: connection.token,
            embeddings: embedding_endpoint(&env::var("AGENT_HERDER_EMBEDDING_URL")
                .unwrap_or_else(|_| "https://embeddings.bezrabotnyi.com/v1/embeddings".into()))?,
            token: token()?,
        })
    }
    fn qdrant(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.qdrant_token {
            Some(token) => request.bearer_auth(token),
            None => request,
        }
    }
    async fn embed(&self, input: &[String]) -> Result<Vec<Vec<f32>>, EmbeddingFailure> {
        let result=async {
            let reply:embedding_reply::Reply=self.client.post(&self.embeddings)
                .bearer_auth(&self.token)
                .json(&json!({"model":MODEL,"input":input,"dimensions":DIMENSIONS}))
                .send().await.and_then(|r|r.error_for_status())
                .map_err(|e|EmbeddingFailure::transport("embeddings",e))?
                .json().await.map_err(|e|EmbeddingFailure::transport("embedding response",e))?;
            reply.verified(input.len()).map_err(|message|EmbeddingFailure{message,cooldown:false})
        }.await;
        EMBEDDING_RESPONSE.store(if result.is_ok(){VERIFIED}else{FAILED},Ordering::Release);
        result
    }
    pub async fn search(
        &self,
        query: &str,
        must: Vec<Value>,
        limit: usize,
    ) -> Result<Vec<Hit>, String> {
        #[derive(Deserialize)]
        struct Reply {
            result: Vec<Hit>,
        }
        if !migration_active(&settings()) {
            return Err("Qwen migration not activated".into());
        }
        let collection = self
            .qdrant(self.qdrant_client.get(&self.collection))
            .send()
            .await
            .map_err(|e| failure("Qdrant collection", e))?;
        let status = collection.status().as_u16();
        if status != 200 {
            return Err(format!("Qdrant collection: HTTP {status}"));
        }
        let body = collection.json::<Value>().await.map_err(|e| failure("Qdrant collection", e))?;
        if !collection_contract::collection_compatible(status, &body) {
            return Err("incompatible collection".into());
        }
        if !migration_active(&settings()) {
            return Err("Qwen migration not activated".into());
        }
        let vector = self
            .embed(&[scrub(query)])
            .await.map_err(|error|error.message)?
            .pop()
            .ok_or("empty embedding")?;
        if !migration_active(&settings()) {
            return Err("Qwen migration not activated".into());
        }
        let response = self.qdrant(self.qdrant_client.post(format!("{}/points/search",self.collection)))
            .json(&json!({"vector":vector,"filter":{"must":must},"with_payload":true,"limit":(limit*10).min(100)}))
            .send().await.map_err(|e|failure("Qdrant search",e))?;
        if !response.status().is_success() {
            return Err(format!(
                "Qdrant search: HTTP {}",
                response.status().as_u16()
            ));
        }
        let reply: Reply = response
            .json()
            .await
            .map_err(|e| failure("Qdrant response", e))?;
        Ok(reply.result)
    }
}
#[derive(Debug)]
struct EmbeddingFailure{message:String,cooldown:bool}
impl EmbeddingFailure{
    fn transport(stage:&str,error:reqwest::Error)->Self{
        let cooldown=error.is_timeout()||error.status().is_some_and(|status|status.is_server_error());
        Self{message:failure(stage,error),cooldown}
    }
}
fn failure(stage: &str, error: reqwest::Error) -> String {
    let reason = if let Some(status) = error.status() {
        format!("HTTP {}", status.as_u16())
    } else if error.is_timeout() {
        "timeout".into()
    } else if error.is_decode() {
        "invalid response".into()
    } else {
        "unreachable".into()
    };
    format!("{stage}: {reason}")
}

pub fn scrub(text: &str) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static PATTERNS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [
        Regex::new(r"(?i)\b(Bearer\s+)[A-Za-z0-9._~+/-]+=*").unwrap(),
        Regex::new(r"\b(?:sk-[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9_]{16,}|github_pat_[A-Za-z0-9_]{16,}|xox[baprs]-[A-Za-z0-9-]{16,})\b").unwrap(),
        Regex::new(r#"(?i)\b((?:api[_-]?key|access[_-]?token|refresh[_-]?token|password|secret)\s*[:=]\s*)[^\s,;"']+"#).unwrap()
    ]
    });
    let t = PATTERNS[0].replace_all(text, "${1}[redacted]");
    let t = PATTERNS[1].replace_all(&t, "[redacted]");
    PATTERNS[2].replace_all(&t, "${1}[redacted]").into_owned()
}

#[cfg(unix)]
pub mod background;
#[cfg(unix)]
pub mod source;
// Private observation-only scheduler predicate; not yet wired to coverage.
#[allow(dead_code)]
mod quiet_window;
#[cfg(unix)]
mod worker_lock;
mod collection_contract;
pub mod coverage;
mod embedding_reply;
mod index_receipt;
pub mod indexing;
pub mod scope;

#[cfg(test)]
mod qwen_embedding_identity_tests {
    use super::*;
    #[test]
    fn collection_and_model_are_versioned_and_incompatible_with_kalm() {
        assert_eq!(COLLECTION, "agent_herder_sessions_v1_qwen1024_v1");
        assert_eq!(MODEL, "qwen3-embedding-fast-1024-v1");
        assert_eq!(DIMENSIONS, 1024);
    }
    #[tokio::test]
    async fn actual_qdrant_and_embedding_results_are_distinct_and_only_transient_errors_cool_down() {
        use tokio::{io::{AsyncReadExt,AsyncWriteExt},time::sleep};
        async fn fake_http(status:Option<u16>,body:String)->(String,tokio::task::JoinHandle<()>) {
            let server=crate::test_ports::loopback_listener_async();
            let url=format!("http://{}",server.local_addr().unwrap());
            let response=tokio::spawn(async move {
                let (mut stream,_)=server.accept().await.unwrap();
                let mut request=Vec::new();
                let header=loop {
                    if let Some(end)=request.windows(4).position(|w|w==b"\r\n\r\n"){break end+4;}
                    if stream.read_buf(&mut request).await.unwrap()==0 {return;}
                };
                let count=String::from_utf8_lossy(&request[..header]).lines().filter_map(|line|line.split_once(':'))
                    .find(|(key,_)|key.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_,value)|value.trim().parse::<usize>().ok()).unwrap_or(0);
                while request.len()<header+count {if stream.read_buf(&mut request).await.unwrap()==0{return;}}
                if let Some(status)=status {
                    stream.write_all(format!("HTTP/1.1 {status} Synthetic\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                } else {sleep(Duration::from_secs(2)).await;}
            });
            (url,response)
        }
        assert_eq!(settings_view()["qdrant_ready"],Value::Null);
        assert_eq!(settings_view()["embedding_response"],"unknown");
        let (url,task)=fake_http(Some(200),json!({"status":"ok","result":{"config":{"params":{"vectors":{"size":DIMENSIONS,"distance":"Cosine"}}}}}).to_string()).await;
        let client=Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
        assert!(check_qdrant(Some(QdrantConnection{client,collection:url,token:None})).await);
        task.await.unwrap();
        assert_eq!(qdrant_response_status(),Some(true));
        assert_eq!(embedding_response_status(),"unknown");
        for (status,body,cooldown) in [(Some(503),"{}".into(),Some(true)),(Some(400),"{}".into(),Some(false)),
            (Some(200),"{}".into(),Some(false)),
            (Some(200),json!({"model":"wrong-model","data":[{"index":0,"embedding":vec![0.2f32;DIMENSIONS]}]}).to_string(),Some(false)),
            (Some(200),json!({"model":MODEL,"data":[{"index":0,"embedding":vec![0.2f32;DIMENSIONS]}]}).to_string(),None),
            (None,"{}".into(),Some(true))] {
            let (url,response)=fake_http(status,body).await;
            let client=Client::builder().no_proxy().timeout(if status.is_none(){Duration::from_millis(100)}else{Duration::from_secs(5)}).build().unwrap();
            let index=VectorIndex{qdrant_client:client.clone(),client,collection:String::new(),qdrant_token:None,embeddings:format!("{url}/v1/embeddings"),token:"synthetic".into()};
            let result=index.embed(&["synthetic fixture".into()]).await;
            if let Some(expected)=cooldown {
                assert_eq!(result.unwrap_err().cooldown,expected,"HTTP case {status:?}");
                assert_eq!(settings_view()["embedding_response"],"failed");
            } else {
                assert_eq!(result.unwrap()[0].len(),DIMENSIONS);
                assert_eq!(settings_view()["embedding_response"],"verified");
            }
            assert_eq!(settings_view()["qdrant_ready"],true);
            response.abort();
        }
        let (url,task)=fake_http(Some(503),"{}".into()).await;
        let client=Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap();
        assert!(!check_qdrant(Some(QdrantConnection{client,collection:url,token:None})).await);
        task.await.unwrap();
        assert_eq!(settings_view()["qdrant_ready"],false);
        assert_eq!(settings_view()["embedding_response"],"failed");
    }
    #[test]
    fn migration_preserves_only_opt_in_not_old_checkpoints_or_run() {
        let old = json!({"options":{"enabled":true,"harnesses":{"codex":false,"zcode":true}},"checkpoints":{"old":10},"run":{"status":"done","indexed":200},"qwen_activation":{"verified":true}});
        assert_eq!(legacy_options_only(&old), json!({"options":old["options"]}));
        assert_eq!(
            legacy_options_only(&json!({"options":{"enabled":false}})),
            json!({"options":{"enabled":false}})
        );
        assert_eq!(legacy_options_only(&json!({"checkpoints":{}})), Value::Null);
        assert_eq!(
            qwen_state_path(std::path::Path::new("/synthetic/rag.json")),
            PathBuf::from("/synthetic/rag.json.qwen1024-v1")
        );
    }
}
