//! Use the same Notice Place human_request producer and canonical result endpoint
//! as native questions. No model inference can turn an answer into consent.
use super::*;
use reqwest::{Client, Url};
use std::{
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

pub(crate) struct Producer {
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
    pub(crate) fn for_target(home: &Path, node: &str, harness: &str, key: &str) -> Option<Self> {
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
        use crate::application::human_request::{provider_endpoint, provider_reader};
        let file = private_file(&path, bound)?;
        let get = provider_reader(&file, !bound);
        let endpoint = Url::parse(&provider_endpoint(&get)?).ok()?;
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

    pub(crate) async fn send_wait(self, home: &Path, harness: &str, key: &str, id: &str, message: &str) -> bool {
        let mut body = json!({"schema":"ask_human.request.v1","request_id":id,"project":self.project,
            "recipient":self.recipient,"mode":"choice","kind":"user","message":message,
            "choices":[{"label":"Готово","value":"done"},{"label":"Позже","value":"later"}],
            "native_target":{"harness":harness,"session_id":key,"cwd":home},
            "expires_at":(chrono::Utc::now()+chrono::Duration::hours(24)).to_rfc3339()});
        if !self.actors.is_empty() { body["allowed_actors"] = json!(self.actors); }
        let builder = Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(8));
        let builder = if self.endpoint.scheme() == "http" { builder.no_proxy() } else { builder };
        let Ok(client) = builder.build() else { return false };
        client.post(self.endpoint).bearer_auth(self.token)
            .header("idempotency-key", id).json(&body).send().await.is_ok_and(|response| response.status().is_success())
    }
}

pub(crate) fn notify_deepseek_notice(node: &str, chat: &str, reason: &str, since: u64, message: String) {
    let Some(home) = std::env::home_dir() else { return };
    let key = format!("deepseek::{chat}");
    let Some(producer) = Producer::for_target(&home, node, "deepseek", &key) else {
        crate::adapters::chatgpt::diag_emit("deepseek human request producer unavailable");
        return;
    };
    let id = format!("deepseek-{reason}-{since}");
    // Reuse the upstream exact target-bound producer and receipt handling.
    tokio::spawn(async move {
        if !producer.send_wait(&home, "deepseek", &key, &id, &message).await {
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

#[test]
fn bound_producer_never_falls_through() {
    // Environment belongs to the isolated test process, never the parallel
    // parent tests. No provider is contacted; only synthetic files are read.
    const FIXTURE_DIR: &str = "HERDER_TEST_BOUND_PRODUCER_DIR";
    const WITNESS: &str = "bound producer fixture completed";
    if let Some(root) = std::env::var_os(FIXTURE_DIR) {
        use std::os::unix::fs::PermissionsExt;
        let root = std::path::PathBuf::from(root);
        let private = |path: &Path, text: &str| {
            let mut file = std::fs::OpenOptions::new()
                .write(true).create(true).truncate(true).mode(0o600)
                .open(path).unwrap();
            file.set_permissions(std::fs::Permissions::from_mode(0o600)).unwrap();
            std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
        };
        let profile = |name: &str, actors: &str| format!(
            "ASK_HUMAN_URL=https://{name}.example/v1/human-requests\n\
             NOTIFY_CENTER_TOKEN=fixture-{name}\nNOTIFY_CENTER_PROJECT={name}\n\
             NOTIFY_CENTER_RECIPIENT={name}-recipient\nASK_HUMAN_ALLOWED_ACTORS={actors}\n"
        );
        let bound = root.join("bound.env");
        let default = root.join("default.env");
        let foreign = root.join("foreign.env");
        private(&bound, &profile("bound", "bound-actor"));
        private(&default, &profile("default", "default-actor"));
        private(&foreign, &profile("foreign", "foreign-actor"));
        let binding = |node: &str, harness: &str, path: &Path| json!({
            "target":{"hostId":node,"harness":harness,"sessionId":"deepseek::synthetic"},
            "askHumanEnvFile":path
        });
        let foreign_host = binding("foreign-node", "deepseek", &foreign);
        let foreign_harness = binding("owner-node", "chatgpt", &foreign);
        let exact = binding("owner-node", "deepseek", &bound);
        let bindings = |rows: Vec<Value>| private(&root.join("bindings.json"),
            &json!({"version":1,"bindings":rows}).to_string());
        let load = || Producer::for_target(&root, "owner-node", "deepseek", "deepseek::synthetic");

        // Ensure the default is valid, not a false-negative fallback test.
        bindings(vec![foreign_host.clone(), foreign_harness.clone()]);
        assert_eq!(load().unwrap().project, "default");
        bindings(vec![foreign_host.clone(), exact.clone(), foreign_harness.clone()]);
        let selected = load().expect("valid exact owner binding");
        assert_eq!(selected.project, "bound");
        assert_eq!(selected.recipient, "bound-recipient");
        assert_eq!(selected.actors, vec!["bound-actor"]);
        assert_eq!(selected.token, "fixture-bound");
        assert_eq!(selected.endpoint.host_str(), Some("bound.example"));

        // A matching binding with a missing file must not load the default,
        // another target's valid file, or inherited provider configuration.
        bindings(vec![foreign_host.clone(), binding("owner-node", "deepseek", &root.join("missing.env"))]);
        assert!(load().is_none());
        bindings(vec![exact.clone(), exact.clone(), foreign_host.clone()]);
        assert!(load().is_none());
        bindings(vec![foreign_host, exact]);
        for actors in ["", "*"] {
            private(&bound, &profile("bound", actors));
            assert!(load().is_none());
        }
        private(&bound, &profile("bound", "bound-actor").replace("NOTIFY_CENTER_TOKEN=fixture-bound\n", ""));
        assert!(load().is_none(), "bound producer may not inherit missing token");
        println!("{WITNESS}");
        return;
    }

    let root = tempfile::tempdir().unwrap();
    let module = module_path!().split_once("::").unwrap().1;
    let test = format!("{module}::bound_producer_never_falls_through");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &test, "--nocapture"])
        .env_clear()
        .env(FIXTURE_DIR, root.path())
        .env("ASK_HUMAN_ENV_FILE", root.path().join("default.env"))
        .env("AGENT_HERDER_NOTICE_PRODUCER_BINDINGS_FILE", root.path().join("bindings.json"))
        .env("NOTIFY_CENTER_TOKEN", "fixture-inherited-token")
        .output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && stdout.contains(WITNESS),
        "isolated producer fixture did not complete: {stdout}\n{}", String::from_utf8_lossy(&output.stderr));
}
