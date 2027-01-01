use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone)]
pub(super) struct Item {
    key: String,
    field: &'static str,
    payload: Value,
}

pub(super) fn pending(store: &Value, now: u64) -> Vec<Item> {
    let mut work = Vec::new();
    for (key, row) in store.as_object().into_iter().flatten() {
        if !matches!(
            row["kind"].as_str(),
            Some("continue" | "done" | "human" | "choice")
        ) {
            continue;
        }
        for field in ["pendingIncidentUpdate", "pendingQuestion", "pendingNotice"] {
            if row[field].is_object()
                && row["retryAfterMs"][field].as_u64().unwrap_or(0) <= now
            {
                work.push(Item {
                    key: key.clone(),
                    field,
                    payload: row[field].clone(),
                });
            }
        }
    }
    work
}

pub(super) fn clear(store: &mut Value, sent: &[Item]) -> bool {
    let mut changed = false;
    for item in sent {
        if let Some(row) = store.get_mut(&item.key).and_then(Value::as_object_mut)
            && row.get(item.field) == Some(&item.payload)
        {
            row.remove(item.field);
            if let Some(markers) = row.get_mut("retryAfterMs").and_then(Value::as_object_mut) {
                markers.remove(item.field);
                if markers.is_empty() {
                    row.remove("retryAfterMs");
                }
            }
            changed = true;
        }
    }
    changed
}

// A failed send retries no sooner than one backstop after its own failure,
// whatever woke the drain.
fn defer(store: &mut Value, failed: &[(Item, u64)]) -> bool {
    let mut changed = false;
    for (item, until) in failed {
        if let Some(map) = store
            .get_mut(&item.key)
            .and_then(Value::as_object_mut)
        {
            let markers = map
                .entry("retryAfterMs".to_string())
                .or_insert_with(|| json!({}));
            if !markers.is_object() {
                *markers = json!({});
            }
            markers[item.field] = json!(until);
            changed = true;
        }
    }
    changed
}

// Match the hook's exclusive-create lock. No network I/O in this scope.
fn locked(path: &Path, sent: &[Item], deferred: &[(Item, u64)]) -> io::Result<Value> {
    let dir = path.parent().unwrap();
    let lock = dir.join("state.lock");
    // Recover a crashed hook/owner only after the hook's own stale threshold.
    if let Ok(meta) = fs::symlink_metadata(&lock)
        && meta.is_file()
        && meta
            .modified()?
            .elapsed()
            .is_ok_and(|age| age > Duration::from_secs(120))
        && let Ok(pid) = fs::read_to_string(&lock)?.trim().parse::<i32>()
        && pid > 0
        && unsafe { libc::kill(pid, 0) } == -1
        && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        && fs::symlink_metadata(&lock)?.ino() == meta.ino()
    {
        fs::remove_file(&lock)?;
    }
    let mut guard = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&lock)?;
    let result = (|| {
        writeln!(guard, "{}", std::process::id())?;
        let mut store: Value = serde_json::from_slice(&fs::read(path)?)?;
        // Not `||`: one write carries both the cleared and the deferred items.
        let cleared = clear(&mut store, sent);
        let marked = defer(&mut store, deferred);
        if cleared || marked {
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            herder::json_file::to_writer(&mut tmp, &store)?;
            tmp.as_file().sync_all()?;
            tmp.persist(path)?;
            fs::File::open(dir)?.sync_all()?;
        }
        Ok(store)
    })();
    fs::remove_file(lock)?;
    result
}

type Env = HashMap<String, String>;
struct Destination {
    url: Url,
    token: String,
    key: String,
    body: Value,
}
fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn callback(doc: &Value, binding: &Value) -> Option<(Url, String)> {
    let project = text(binding, "project")?;
    let id = text(binding, "incidentId")?;
    if [project, id]
        .iter()
        .any(|s| s.len() > 128 || s.chars().any(char::is_control))
    {
        return None;
    }
    let url = Url::parse(text(doc, "url")?).ok()?;
    if url.scheme() != "http"
        || !matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let token = match doc.get("tokens") {
        Some(map) => text(map, project)?,
        None => text(doc, "token")?,
    };
    Some((url, token.into()))
}

fn producer(env: &Env) -> Option<(Url, String, String, String, Vec<String>)> {
    let get = |k: &str| env.get(k).map(|s| s.trim()).filter(|s| !s.is_empty());
    let endpoint = get("ASK_HUMAN_URL").or_else(|| get("NOTIFY_CENTER_HUMAN_REQUEST_URL"));
    let url = match endpoint {
        Some(v) => Url::parse(v).ok()?,
        None => {
            let base = get("NOTIFY_CENTER_EVENT_URL")?
                .trim_end_matches('/')
                .strip_suffix("/v1/events")?;
            Url::parse(&format!("{base}/v1/human-requests")).ok()?
        }
    };
    let actors = get("ASK_HUMAN_ALLOWED_ACTORS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    Some((
        url,
        get("NOTIFY_CENTER_TOKEN")?.into(),
        get("NOTIFY_CENTER_PROJECT")
            .or_else(|| get("ASK_HUMAN_PROJECT"))?
            .into(),
        get("NOTIFY_CENTER_RECIPIENT").unwrap_or("me").into(),
        actors,
    ))
}

fn route(item: &Item, env: &Env, ask: &Env, doc: &Value) -> Option<Destination> {
    let p = &item.payload;
    match item.field {
        "pendingNotice" => {
            if p["schema"] != "notify.event.v1"
                || [
                    "project",
                    "recipient",
                    "kind",
                    "severity",
                    "title",
                    "body",
                    "dedup_key",
                    "correlation_id",
                ]
                .iter()
                .any(|k| !p[*k].is_string())
            {
                return None;
            }
            Some(Destination {
                url: Url::parse(env.get("NOTIFY_CENTER_EVENT_URL")?).ok()?,
                token: env.get("NOTIFY_CENTER_TOKEN")?.clone(),
                key: text(p, "idempotency_key")
                    .or_else(|| text(p, "dedup_key"))?
                    .into(),
                body: p.clone(),
            })
        }
        "pendingIncidentUpdate" => {
            let binding = &p["binding"];
            let plan = p.get("planId").unwrap_or(&binding["planId"]).as_str()?;
            if !matches!(plan, "observe" | "repair" | "verify") {
                return None;
            }
            let (mut url, token) = callback(doc, binding)?;
            url.path_segments_mut().ok()?.pop_if_empty().extend([
                "v1",
                "incidents",
                text(binding, "incidentId")?,
                "health",
                "progress",
            ]);
            Some(Destination {
                url,
                token,
                key: text(p, "idempotencyKey")?.into(),
                body: json!({"plan_id":plan,"step":p["step"],"evidence_refs":p["evidenceRefs"],"progress_fingerprint":p["fingerprint"],"actor":"agent-herder"}),
            })
        }
        "pendingQuestion" => {
            if p["kind"] != "user" {
                return None;
            }
            text(&p["native_target"], "session_id")?;
            let (url, token, project, recipient, actors) =
                if let Some(binding) = p.get("noticeIncident") {
                    let (mut url, token) = callback(doc, binding)?;
                    url.path_segments_mut()
                        .ok()?
                        .pop_if_empty()
                        .extend(["v1", "human-requests"]);
                    (
                        url,
                        token,
                        text(binding, "project")?.to_owned(),
                        "me".to_owned(),
                        vec![],
                    )
                } else {
                    producer(ask).or_else(|| producer(env))?
                };
            let q = &p["question"];
            let mut body = json!({"schema":"ask_human.request.v1","request_id":text(p,"request_id")?,"project":project,"recipient":recipient,"mode":"question","message":text(q,"message")?,"kind":"user","native_target":p["native_target"]});
            if let Some(choices) = q["choices"].as_array()
                && !choices.is_empty()
            {
                body["mode"] = json!("choice");
                body["choices"] = Value::Array(
                    choices
                        .iter()
                        .map(|c| {
                            Some(json!({"label":text(c,"label")?,"value":text(c,"choice_id")?}))
                        })
                        .collect::<Option<_>>()?,
                );
            }
            if !actors.is_empty() {
                body["allowed_actors"] = json!(actors);
            }
            if let Some(binding) = p.get("noticeIncident") {
                body["incident_id"] = binding["incidentId"].clone();
            }
            Some(Destination {
                url,
                token,
                key: text(p, "dedup_key")?.into(),
                body,
            })
        }
        _ => None,
    }
}

fn read_callback(path: PathBuf) -> Option<Value> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o777 != 0o600 {
        return None;
    }
    serde_json::from_reader(file).ok()
}

pub(super) async fn drain(path: &Path, home: &Path) -> io::Result<()> {
    let work = pending(&locked(path, &[], &[])?, super::now());
    if work.is_empty() {
        return Ok(());
    }
    let env: Env = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| {
            k.starts_with("NOTIFY_CENTER_")
                || k.starts_with("ASK_HUMAN_")
                || k == "GPTADMIN_HEALTH_CALLBACK_FILE"
        })
        .collect();
    let callback = read_callback(
        home.join(
            env.get("GPTADMIN_HEALTH_CALLBACK_FILE")
                .map(String::as_str)
                .unwrap_or(".config/gptadmin/health-callback.json"),
        ),
    )
    .unwrap_or_default();
    let file = fs::read_to_string(
        home.join(
            env.get("ASK_HUMAN_ENV_FILE")
                .map(String::as_str)
                .unwrap_or(".config/ask-human/env"),
        ),
    )
    .unwrap_or_default();
    let ask = file
        .lines()
        .filter_map(|line| {
            let (k, v) = line.trim().trim_start_matches("export ").split_once('=')?;
            Some((k.trim().into(), v.trim().trim_matches(['\'', '"']).into()))
        })
        .collect();
    send(path, work, &env, &ask, &callback).await
}

async fn send(
    path: &Path,
    work: Vec<Item>,
    env: &Env,
    ask: &Env,
    callback: &Value,
) -> io::Result<()> {
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(io::Error::other)?;
    let mut sent = vec![];
    let mut deferred: Vec<(Item, u64)> = vec![];
    for item in work {
        if let Some(d) = route(&item, env, ask, callback)
            && !d.token.trim().is_empty()
        {
            let outcome = client
                .post(d.url)
                .bearer_auth(d.token)
                .header("idempotency-key", d.key)
                .json(&d.body)
                .send()
                .await;
            if outcome.is_ok_and(|r| r.status().is_success()) {
                sent.push(item);
            } else {
                deferred.push((item, super::now().saturating_add(super::BACKSTOP)));
            }
        }
    }
    if !sent.is_empty() || !deferred.is_empty() {
        locked(path, &sent, &deferred)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrent_checkpoint_survives_http_ack_and_refusal() {
        use tokio::{
            io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
            net::TcpListener,
        };
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("receipts.json");
        let notice = json!({"schema":"notify.event.v1","project":"p","recipient":"r","kind":"notification","severity":"info","title":"done","body":"ok","correlation_id":"c","dedup_key":"n"});
        let initial = json!({"a":{"kind":"done","pendingNotice":notice},"b":{"kind":"done","pendingNotice":notice},"c":{"kind":"done","pendingNotice":notice}});
        fs::write(&path, initial.to_string()).unwrap();
        let work = pending(&locked(&path, &[], &[]).unwrap(), 0);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/v1/events", listener.local_addr().unwrap());
        let file = path.clone();
        let peer = async move {
            for status in [200, 200, 503] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).await.unwrap();
                    let line = line.trim();
                    if line.is_empty() {
                        break;
                    }
                    if let Some(value) = line.to_lowercase().strip_prefix("content-length: ") {
                        len = value.parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; len]).await.unwrap();
                assert!(!file.with_file_name("state.lock").exists());
                let mut updated = initial.clone();
                updated["a"]["pendingNotice"]["body"] = json!("new");
                fs::write(&file, updated.to_string()).unwrap();
                stream.write_all(format!("HTTP/1.1 {status} test\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").as_bytes()).await.unwrap();
            }
        };
        let env = Env::from([
            ("NOTIFY_CENTER_EVENT_URL".into(), endpoint),
            ("NOTIFY_CENTER_TOKEN".into(), "test".into()),
        ]);
        let ask = Env::new();
        let server = tokio::spawn(peer);
        send(&path, work, &env, &ask, &Value::Null).await.unwrap();
        assert!(server.is_finished());
        server.await.unwrap();
        let latest = locked(&path, &[], &[]).unwrap();
        assert_eq!(latest["a"]["pendingNotice"]["body"], "new");
        assert!(latest["b"].get("pendingNotice").is_none());
        assert_eq!(latest["c"]["pendingNotice"], notice);
        // The 503 on c defers exactly that item, not the row's other fields.
        let until = latest["c"]["retryAfterMs"]["pendingNotice"].as_u64().unwrap();
        assert!(until > 0);
        assert_eq!(pending(&latest, until - 1).len(), 1);
        assert_eq!(pending(&latest, until).len(), 2);
    }

    #[test]
    fn a_failed_send_waits_for_its_own_retry_time() {
        let store = json!({"k":{"kind":"done","pendingQuestion":{"request_id":"r"}}});
        let now = 1_000;
        let work = pending(&store, now);
        assert_eq!(work.len(), 1);
        let mut after = store.clone();
        assert!(defer(&mut after, &[(work[0].clone(), now + 30_000)]));
        assert!(pending(&after, now + 29_999).is_empty());
        assert_eq!(pending(&after, now + 30_000).len(), 1);
        // The marker never outlives the field it guards.
        assert!(clear(&mut after, &work));
        assert!(after["k"].get("retryAfterMs").is_none());
        assert_eq!(pending(&after, now).len(), 0);
    }

    #[test]
    fn route_preserves_original_scope_and_keys() {
        let env = Env::from([
            (
                "NOTIFY_CENTER_EVENT_URL".into(),
                "http://localhost/v1/events".into(),
            ),
            ("NOTIFY_CENTER_TOKEN".into(), "generic".into()),
            ("NOTIFY_CENTER_PROJECT".into(), "default".into()),
        ]);
        let ask = Env::from([
            ("ASK_HUMAN_URL".into(), "http://localhost/ask".into()),
            ("ASK_HUMAN_PROJECT".into(), "questions".into()),
            ("NOTIFY_CENTER_TOKEN".into(), "ask".into()),
        ]);
        let doc = json!({"url":"http://127.0.0.1:8000","tokens":{"original":"incident"}});
        let binding = json!({"incidentId":"i","project":"original","planId":"repair"});
        let mut store = json!({"key":{"kind":"done",
            "pendingNotice":{"schema":"notify.event.v1","project":"p","recipient":"r","kind":"notification","severity":"info","title":"done","body":"ok","correlation_id":"c","dedup_key":"n"},
            "pendingQuestion":{"kind":"user","native_target":{"session_id":"s"},"question":{"message":"choose","choices":[{"label":"yes","choice_id":"y"}]},"request_id":"q1","dedup_key":"q"},
            "pendingIncidentUpdate":{"binding":binding,"idempotencyKey":"u","step":"fixed","evidenceRefs":[],"fingerprint":"f"}}});
        let work = pending(&store, 0);
        for (i, key, token, path) in [
            (0, "u", "incident", "/v1/incidents/i/health/progress"),
            (1, "q", "ask", "/ask"),
            (2, "n", "generic", "/v1/events"),
        ] {
            let d = route(&work[i], &env, &ask, &doc).unwrap();
            assert_eq!(
                (d.key.as_str(), d.token.as_str(), d.url.path()),
                (key, token, path)
            );
        }
        store["key"]["pendingQuestion"]["noticeIncident"] = binding;
        let work = pending(&store, 0);
        let q = route(&work[1], &env, &ask, &doc).unwrap();
        assert_eq!(q.body["choices"][0]["value"], "y");
        assert_eq!(q.body["project"], "original");
        assert_eq!(q.url.path(), "/v1/human-requests");
        for bad in [
            json!({"url":"https://example.org","token":"x"}),
            json!({"url":"http://localhost","tokens":{},"token":"wrong"}),
        ] {
            assert!(route(&work[1], &env, &ask, &bad).is_none());
        }
        store["key"]["pendingQuestion"]["kind"] = json!("secret");
        assert!(route(&pending(&store, 0)[1], &env, &ask, &doc).is_none());
    }
}
