//! Use the same Notice Place human_request producer and canonical result endpoint
//! as native questions. No model inference can turn an answer into consent.
use super::*;
use reqwest::{Client, Url};
use std::{
    collections::HashMap,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Question {
    Attachments,
    Unreadable,
}
impl Question {
    fn message(self) -> &'static str {
        match self {
            Self::Attachments => {
                "В поле ввода чужой черновик с вложениями: продолжить с потерей вложений или отменить?"
            }
            Self::Unreadable => "Продолжить без сохранения чужого черновика?",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Continue,
    Cancel,
    Pending,
    Unavailable,
}

fn answer(value: &Value, id: &str, key: &str, cwd: &str) -> Answer {
    if value["schema"] != "ask_human.result.v1"
        || value["request_id"] != id
        || value["state"] != "resolved"
        || value["kind"] != "user"
        || value["result_ref"].as_str().is_none_or(str::is_empty)
        || value["native"]["harness"] != "chatgpt"
        || value["native"]["session_id"] != key
        || value["native"]["cwd"] != cwd
    {
        return Answer::Pending;
    }
    match value["answer"].as_str() {
        Some("continue") => Answer::Continue,
        Some("cancel") => Answer::Cancel,
        _ => Answer::Pending,
    }
}

fn private_file(path: &Path, strict: bool) -> Option<String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o007 != 0
        || (strict && meta.mode() & 0o777 != 0o600)
        || meta.len() > 128 * 1024
    {
        return None;
    }
    let mut text = String::new();
    file.take(128 * 1024).read_to_string(&mut text).ok()?;
    Some(text)
}

fn parse_env(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (k, v) = line.trim().trim_start_matches("export ").split_once('=')?;
            Some((k.trim().into(), v.trim().trim_matches(['\'', '"']).into()))
        })
        .collect()
}

// A bearer token may cross the network only in HTTPS. Preserve the existing
// local Notice relay over HTTP, but do not route that request via a proxy.
fn transport_allowed(endpoint: &Url) -> bool {
    match endpoint.scheme() {
        "https" => endpoint.host_str().is_some(),
        "http" => endpoint.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }),
        _ => false,
    }
}

#[test]
fn confirmation_transport_table() {
    for (text, expected) in [
        ("https://notice.example/v1/human-requests", true),
        ("http://notice.example/v1/human-requests", false),
        ("http://192.168.1.2/v1/human-requests", false),
        ("http://127.0.0.1:8080/v1/human-requests", true),
        ("http://[::1]:8080/v1/human-requests", true),
        ("http://localhost:8080/v1/human-requests", true),
        ("http://localhost.example/v1/human-requests", false),
        ("ftp://localhost/v1/human-requests", false),
    ] {
        assert_eq!(transport_allowed(&Url::parse(text).unwrap()), expected);
    }
}

struct Producer {
    endpoint: Url,
    token: String,
    project: String,
    recipient: String,
    actors: Vec<String>,
}
impl Producer {
    fn load(config: &Config, key: &str) -> Option<Self> {
        Self::for_target(&config.home, &config.identity.node_id, "chatgpt", key)
    }
    fn for_target(home: &Path, node: &str, harness: &str, key: &str) -> Option<Self> {
        let mut path = home.join(
            std::env::var_os("ASK_HUMAN_ENV_FILE")
                .unwrap_or_else(|| ".config/ask-human/env".into()),
        );
        // Honor the existing per-target producer binding. Never fall back to
        // an unrelated owner if a bound configuration is malformed.
        let mut bound = false;
        if let Some(bindings) = std::env::var_os("AGENT_HERDER_NOTICE_PRODUCER_BINDINGS_FILE") {
            let bindings: Value =
                serde_json::from_str(&private_file(Path::new(&bindings), true)?).ok()?;
            if bindings["version"] != 1 {
                return None;
            }
            let mut matches = bindings["bindings"].as_array()?.iter().filter(|b| {
                b["target"]["hostId"] == node
                    && b["target"]["harness"] == harness
                    && b["target"]["sessionId"] == key
            });
            if let Some(binding) = matches.next() {
                bound = true;
                if matches.next().is_some() {
                    return None;
                }
                path = binding["askHumanEnvFile"].as_str()?.into();
                if !path.is_absolute() {
                    return None;
                }
            }
        }
        let env = parse_env(&private_file(&path, bound)?);
        let get = |k: &str| env.get(k).filter(|s| !s.is_empty()).cloned();
        let endpoint =
            Url::parse(&get("ASK_HUMAN_URL").or_else(|| get("NOTIFY_CENTER_HUMAN_REQUEST_URL"))?)
                .ok()?;
        if !endpoint
            .path()
            .trim_end_matches('/')
            .ends_with("/v1/human-requests")
            || !transport_allowed(&endpoint)
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
        {
            return None;
        }
        let actors: Vec<_> = get("ASK_HUMAN_ALLOWED_ACTORS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        // The existing producer permits omission of allowed_actors; Notice
        // then enforces its configured project/recipient policy.
        if actors.iter().any(|a| a == "*") || (bound && actors.is_empty()) {
            return None;
        }
        Some(Self {
            endpoint,
            token: get("NOTIFY_CENTER_TOKEN")?,
            project: get("NOTIFY_CENTER_PROJECT").or_else(|| get("ASK_HUMAN_PROJECT"))?,
            recipient: get("NOTIFY_CENTER_RECIPIENT").unwrap_or_else(|| "me".into()),
            actors,
        })
    }
}

pub(crate) fn notify_deepseek(node: &str, chat: &str, reason: &str, since: u64) {
    use crate::application::coordination::{channel_store::ChannelStore, mailbox};
    let action = if reason == "captcha" { "пройдите капчу" } else { "войдите в аккаунт" };
    let tab = if chat.is_empty() { "новый чат".to_owned() } else { format!("https://chat.deepseek.com/a/chat/s/{chat}") };
    let message = format!("DeepSeek приостановлен ({tab}). Откройте вкладку DeepSeek в первом профиле Chrome на server-100 и {action}. Работа продолжится автоматически.");
    if let (Some(store), Ok(ctx)) = (ChannelStore::from_env(), mailbox::Context::now("deepseek".into())) {
        let letter = json!({"topic":"agent-herder","me":"deepseek","to":["coordinator"],"tag":"important","text":message});
        if mailbox::call(&store, "mailbox_post", letter, &ctx).is_err() {
            crate::adapters::chatgpt::diag_emit("deepseek coordinator letter unavailable");
        }
    }
    let Some(home) = std::env::home_dir() else { return };
    let key = format!("deepseek::{chat}");
    let Some(producer) = Producer::for_target(&home, node, "deepseek", &key) else {
        crate::adapters::chatgpt::diag_emit("deepseek human request producer unavailable");
        return;
    };
    let id = format!("deepseek-{reason}-{since}");
    let mut body = json!({"schema":"ask_human.request.v1","request_id":id,"project":producer.project,
        "recipient":producer.recipient,"mode":"choice","kind":"user","message":message,
        "choices":[{"label":"Готово","value":"done"},{"label":"Позже","value":"later"}],
        "native_target":{"harness":"deepseek","session_id":key,"cwd":home},
        "expires_at":(chrono::Utc::now()+chrono::Duration::hours(24)).to_rfc3339()});
    if !producer.actors.is_empty() { body["allowed_actors"] = json!(producer.actors); }
    tokio::spawn(async move {
        let builder = Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(8));
        let builder = if producer.endpoint.scheme() == "http" { builder.no_proxy() } else { builder };
        if let Ok(client) = builder.build() && !client.post(producer.endpoint).bearer_auth(producer.token)
            .header("idempotency-key", id).json(&body).send().await.is_ok_and(|response| response.status().is_success()) {
            crate::adapters::chatgpt::diag_emit("deepseek human request delivery unconfirmed");
        }
    });
}

pub(super) async fn ask(
    config: &Config,
    key: &str,
    id: &str,
    question: Question,
    deadline: Instant,
) -> Answer {
    let Some(producer) = Producer::load(config, key) else {
        return Answer::Unavailable;
    };
    let cwd = config.cwd.to_string_lossy();
    let seconds = deadline.saturating_duration_since(Instant::now()).as_secs();
    if seconds == 0 {
        return Answer::Unavailable;
    }
    let expires_at = chrono::Utc::now() + chrono::Duration::seconds(seconds as i64);
    let mut body = json!({"schema":"ask_human.request.v1","request_id":id,
        "project":producer.project,"recipient":producer.recipient,"mode":"choice","kind":"user",
        "message":question.message(),"choices":[{"label":"Продолжить","value":"continue"},{"label":"Отменить","value":"cancel"}],
        "allowed_actors":producer.actors,"native_target":{"harness":"chatgpt","session_id":key,"cwd":cwd},
        "expires_at":expires_at.to_rfc3339()});
    if producer.actors.is_empty() {
        body.as_object_mut().unwrap().remove("allowed_actors");
    }
    let builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8));
    let builder = if producer.endpoint.scheme() == "http" {
        builder.no_proxy()
    } else {
        builder
    };
    let Ok(client) = builder.build() else {
        return Answer::Pending;
    };
    let mut result_url = producer.endpoint.clone();
    let Ok(mut path) = result_url.path_segments_mut() else {
        return Answer::Pending;
    };
    path.pop_if_empty().push(id).push("result");
    drop(path);
    timeout_at(deadline, async {
        let posted = client
            .post(producer.endpoint)
            .bearer_auth(&producer.token)
            .header("idempotency-key", id)
            .json(&body)
            .send()
            .await;
        // Even a lost POST reply may have created the card. Poll the exact ID.
        if posted.is_ok_and(|r| r.status().is_client_error()) {
            return Answer::Unavailable;
        }
        loop {
            if let Ok(response) = client
                .get(result_url.clone())
                .bearer_auth(&producer.token)
                .send()
                .await
            {
                if response.status().is_success()
                    && let Ok(value) = response.json::<Value>().await
                {
                    let decision = answer(&value, id, key, &cwd);
                    if decision != Answer::Pending {
                        return decision;
                    }
                }
            }
            sleep(Duration::from_secs(1)).await;
        }
    })
    .await
    .unwrap_or(Answer::Pending)
}

#[test]
fn canonical_choice_table() {
    let base = json!({"schema":"ask_human.result.v1","request_id":"q","state":"resolved","kind":"user",
        "result_ref":"ref","native":{"harness":"chatgpt","session_id":"draft:key","cwd":"/work"},"answer":"continue"});
    for (field, value, expected) in [
        ("answer", json!("continue"), Answer::Continue),
        ("answer", json!("cancel"), Answer::Cancel),
        ("answer", json!("yes please"), Answer::Pending),
        ("request_id", json!("other"), Answer::Pending),
        ("kind", json!("secret"), Answer::Pending),
        ("state", json!("pending"), Answer::Pending),
        ("result_ref", json!(""), Answer::Pending),
        (
            "native",
            json!({"harness":"chatgpt","session_id":"other","cwd":"/work"}),
            Answer::Pending,
        ),
    ] {
        let mut fact = base.clone();
        fact[field] = value;
        assert_eq!(answer(&fact, "q", "draft:key", "/work"), expected);
    }
}
