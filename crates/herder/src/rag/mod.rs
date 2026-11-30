//! Vector search over transcript chunks. The caller supplies the permitted document IDs.
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf, time::Duration};

/// The TS backend allows three minutes for an embedding request.
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(180);
pub const COLLECTION: &str = "agent_herder_sessions_v1_kalm3840_v2";
const MODEL: &str = "kalm-embedding-gemma3-12b-q6";
const DIMENSIONS: usize = 3840;

fn path(variable: &str, default: &str) -> PathBuf {
    env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(default))
}
pub fn settings() -> Value {
    fs::read(path(
        "AGENT_HERDER_RAG_STATE",
        ".local/state/agent-herder/rag.json",
    ))
    .ok()
    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
    .unwrap_or(Value::Null)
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
    collection: String,
    embeddings: String,
    token: String,
}
impl VectorIndex {
    pub fn configured() -> Option<Self> {
        let base =
            env::var("AGENT_HERDER_QDRANT_URL").unwrap_or_else(|_| "http://127.0.0.1:6333".into());
        Some(Self {
            client: Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(180))
                .build()
                .ok()?,
            collection: format!("{}/collections/{COLLECTION}", base.trim_end_matches('/')),
            embeddings: env::var("AGENT_HERDER_EMBEDDING_URL")
                .unwrap_or_else(|_| "https://embeddings.bezrabotnyi.com/v1/embeddings".into()),
            token: token()?,
        })
    }
    async fn embed(&self, input: &[String]) -> Option<Vec<Vec<f32>>> {
        #[derive(Deserialize)]
        struct Row {
            embedding: Vec<f32>,
        }
        #[derive(Deserialize)]
        struct Reply {
            data: Vec<Row>,
        }
        let reply: Reply = self
            .client
            .post(&self.embeddings)
            .bearer_auth(&self.token)
            .json(&json!({"model":MODEL,"input":input,"dimensions":DIMENSIONS}))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .await
            .ok()?;
        if reply.data.len() != input.len()
            || reply.data.iter().any(|r| r.embedding.len() != DIMENSIONS)
        {
            return None;
        }
        Some(reply.data.into_iter().map(|row| row.embedding).collect())
    }
    pub async fn search(&self, query: &str, must: Vec<Value>, limit: usize) -> Option<Vec<Hit>> {
        #[derive(Deserialize)]
        struct Reply {
            result: Vec<Hit>,
        }
        self.client
            .get(&self.collection)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        let vector = self.embed(&[scrub(query)]).await?.pop()?;
        let reply: Reply = self.client.post(format!("{}/points/search",self.collection))
            .json(&json!({"vector":vector,"filter":{"must":must},"with_payload":true,"limit":(limit*10).min(100)}))
            .send().await.ok()?.error_for_status().ok()?.json().await.ok()?;
        Some(reply.result)
    }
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

pub mod indexing;
