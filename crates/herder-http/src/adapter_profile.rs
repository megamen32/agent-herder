//! Explicit loopback-only single-profile daemon. No ambient fleet configuration.
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use herder::{
    adapters::external_registry::{Backend, Connected, Registry},
    application::adapter_lease::{Journal, Phase, Step, Store, session_owner},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, Error},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::{Mutex, oneshot};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    host: String,
    instance: String,
    state: PathBuf,
    session: String,
    harness: String,
    ts: Value,
    rust: Value,
    adapter_backend: Option<Backend>,
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Request {
    Read,
    Switch { adapter_backend: Backend },
    Send { input: String, message: String },
    Events,
    Waiting,
    Stop,
}
struct Owner {
    p: Profile,
    store: Store,
    j: Journal,
    client: Option<Connected>,
    generation: u64,
    stop: Option<oneshot::Sender<()>>,
}
fn invalid() -> Error {
    Error::other("inactive or inconsistent profile")
}

fn supported(harness: &str, production: bool) -> bool {
    harness == "opencode"
        || production
            && matches!(
                harness,
                "codex" | "zcode" | "claude" | "acp" | "hermes" | "qoder" | "minimax-code"
            )
}
fn methods(harness: &str, b: Backend) -> &'static [&'static str] {
    // Only the OpenCode pair has a verified native input receipt contract.
    if harness != "opencode" && (harness != "minimax-code" || b == Backend::Rust) {
        &["getSession"]
    } else {
        &["getSession", "getSessionMessages", "sendMessage"]
    }
}
#[test]
fn explicit_mode_only_and_no_minimax_control() {
    assert!(supported("opencode", false));
    assert!(!supported("codex", false));
    assert!(supported("codex", true));
    assert!(!supported("chatgpt", true));
    assert!(!methods("minimax-code", Backend::Rust).contains(&"sendMessage"));
    assert!(methods("minimax-code", Backend::Ts).contains(&"sendMessage"));
}
fn rpc(c: &Connected, method: &str, params: Value) -> io::Result<Value> {
    c.call(method, params)
        .map_err(|e| Error::other(format!("{method}: {e:?}")))
}
fn idle(v: &Value, p: &Profile) -> bool {
    v["id"] == p.session
        && v["hostId"] == p.host
        && v["harness"] == p.harness
        && (v["status"] == "idle"
            || (p.harness == "claude" && p.host == "claude-web" && v["status"] == "stopped"))
        && v["needsPermission"] == false
}
fn accepted(v: &Value, id: &str, input: &str) -> bool {
    v["ok"] == true
        && v["admission"] == "accepted"
        && v["admitted"] == true
        && v.get("sessionId").is_none_or(|s| s == id)
        && v.get("inputId").is_none_or(|s| s == input)
        && v["nativeInputMessageId"]
            .as_str()
            .is_some_and(|s| s.starts_with("msg_") && s.len() > 4)
}
#[test]
fn receipt_needs_native_identity_and_no_conflicts() {
    let mut v = json!({"ok":true,"admission":"accepted","admitted":true});
    assert!(!accepted(&v, "s", "i"));
    v["nativeInputMessageId"] = json!("msg_a");
    assert!(accepted(&v, "s", "i"));
    v["inputId"] = json!("other");
    assert!(!accepted(&v, "s", "i"));
}
impl Owner {
    fn current(&self) -> io::Result<&Connected> {
        if session_owner(&self.j, &self.p.session, self.generation) != Some(self.j.owner) {
            return Err(invalid());
        }
        self.client.as_ref().ok_or_else(invalid)
    }
    fn read(&self) -> io::Result<Value> {
        let mut row = Value::Null;
        self.store.event(&self.j, || {
            row = rpc(self.current()?, "getSession", json!({"id":self.p.session}))?;
            if !idle(&row, &self.p) {
                return Err(invalid());
            }
            Ok(())
        })?;
        Ok(json!({"session":row,"backend":self.j.owner,"generation":self.generation}))
    }
    fn close(&mut self) -> io::Result<()> {
        self.read()?;
        self.j = self.store.lifecycle(&self.j, || Ok(Step::Drain))?;
        // The serialized mailbox holds all unstarted requests outside the adapter.
        self.j = self.store.lifecycle(&self.j, || {
            Ok(Step::Drained {
                turn_idle: true,
                permissions_clear: true,
                queue_empty: true,
                cursor: self.j.cursor,
            })
        })?;
        let c = self.client.take().ok_or_else(invalid)?;
        self.j = self.store.lifecycle(&self.j, || {
            c.stop_verified()?;
            Ok(Step::Stopped {
                exited: true,
                children_gone: true,
                unsubscribed: true,
                tab_released: true,
            })
        })?;
        Ok(())
    }
    fn switch(&mut self, b: Backend) -> io::Result<Value> {
        let p = &self.p;
        let entry = match b {
            Backend::Ts => &p.ts,
            Backend::Rust => &p.rust,
        };
        let candidate = Registry::parse(Some(&json!([entry]).to_string()))
            .map_err(Error::other)?
            .candidate(&p.harness, &p.instance, b, &p.state)
            .map_err(|_| invalid())?;
        let required = methods(&p.harness, b);
        if self.client.is_some() {
            if self.j.owner == b {
                return self.read();
            }
            self.close()?;
        }
        let mut client = None;
        self.j = self.store.start(&self.j, b, |_| {
            client = Some(
                candidate
                    .connect(required)
                    .map_err(|e| Error::other(format!("startup: {e:?}")))?,
            );
            Ok(())
        })?;
        let c = client.ok_or_else(invalid)?;
        let id = &self.p.session;
        let checked = self.store.lifecycle(&self.j, || {
            let row = rpc(&c, "getSession", json!({"id":id}))?;
            if !idle(&row, &self.p) {
                return Err(invalid());
            }
            // A single pull reader follows the profile, including TS without push support.
            Ok(Step::Checked {
                capabilities: true,
                exact_read: true,
                subscriptions: 1,
            })
        });
        self.j = match checked {
            Ok(j) => j,
            Err(e) => {
                self.j = self.store.lifecycle(&self.j, || {
                    c.stop_verified()?;
                    Ok(Step::RejectedReaderExited)
                })?;
                return Err(e);
            }
        };
        self.j = self.store.lifecycle(&self.j, || {
            Ok(Step::Bind {
                native: id.clone(),
                aliases: vec![],
            })
        })?;
        self.generation = self.j.generation;
        self.client = Some(c);
        self.read()
    }
    fn send(&mut self, input: String, message: String) -> io::Result<Value> {
        let c = self.current()?;
        if message.trim().is_empty()
            || !methods(&self.p.harness, self.j.owner).contains(&"sendMessage")
        {
            return Err(invalid());
        }
        let id = &self.p.session;
        if let Some(r) = self.j.receipts.get(&input) {
            if self.j.sessions.get(&input) != Some(id) {
                return Err(invalid());
            }
            return Ok(serde_json::from_str(r)?);
        }
        self.j = self.store.send(&self.j, id, &input, || {
            let result = rpc(
                c,
                "sendMessage",
                json!({"id":id,"options":{"message":message,"inputId":input,"queue":true}}),
            )?;
            if !accepted(&result, id, &input) {
                return Err(Error::other("unconfirmed admission"));
            }
            Ok(
                json!({"generation":self.generation,"backend":self.j.owner,"result":result})
                    .to_string(),
            )
        })?;
        Ok(serde_json::from_str(&self.j.receipts[&input])?)
    }
    fn events(&mut self) -> io::Result<Value> {
        let id = &self.p.session;
        let mut history = Value::Null;
        self.store.event(&self.j, || {
            history = rpc(
                self.current()?,
                "getSessionMessages",
                json!({"id":id,"limit":200}),
            )?;
            Ok(())
        })?;
        let mut out = vec![];
        for row in history.as_array().ok_or_else(invalid)? {
            let key = row["id"].as_str().ok_or_else(invalid)?;
            if row.get("sessionId").is_some_and(|s| s != id) {
                return Err(invalid());
            }
            if self.j.delivered.get(id).is_some_and(|s| s.contains(key)) {
                continue;
            }
            self.j = self.store.lifecycle(&self.j, || {
                Ok(Step::Delivered {
                    native: id.clone(),
                    message: key.into(),
                })
            })?;
            out.push(row);
        }
        Ok(json!(out))
    }
    fn handle(&mut self, r: Request) -> io::Result<Value> {
        match r {
            Request::Read => self.read(),
            Request::Switch { adapter_backend } => self.switch(adapter_backend),
            Request::Send { input, message } => self.send(input, message),
            Request::Events => self.events(),
            Request::Stop => {
                self.close()?;
                let _ = self.stop.take().ok_or_else(invalid)?.send(());
                Ok(Value::Null)
            }
            Request::Waiting => Err(invalid()),
        }
    }
}
struct Service {
    token: String,
    owner: Arc<Mutex<Owner>>,
    waiting: std::sync::atomic::AtomicUsize,
}
async fn request(
    State(s): State<Arc<Service>>,
    headers: HeaderMap,
    Json(r): Json<Request>,
) -> Result<Json<Value>, StatusCode> {
    use std::sync::atomic::Ordering::SeqCst;
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(&s.token) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if matches!(r, Request::Waiting) {
        return Ok(Json(json!({"waiting":s.waiting.load(SeqCst)})));
    }
    s.waiting.fetch_add(1, SeqCst);
    let mut owner = s.owner.clone().lock_owned().await;
    s.waiting.fetch_sub(1, SeqCst);
    tokio::task::spawn_blocking(move || owner.handle(r))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(Json)
        .map_err(|e| {
            herder::qlog!("{e}");
            StatusCode::CONFLICT
        })
}
pub async fn serve(path: &Path, production: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if production && std::env::var("AGENT_HERDER_PRODUCTION_OWNER").is_ok_and(|v| v != "rust") {
        return Err(Error::other(
            "production profile requires AGENT_HERDER_PRODUCTION_OWNER=rust or unset",
        ));
    }
    let profile = std::fs::File::open(path)?;
    if production && profile.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(invalid());
    }
    let p: Profile = serde_json::from_reader(profile)?;
    if !supported(&p.harness, production) || !p.state.is_absolute() || p.session.trim().is_empty() {
        return Err(invalid());
    }
    if production
        && (std::fs::metadata(&p.state)?.permissions().mode() & 0o077 != 0
            || p.adapter_backend.is_none())
    {
        return Err(invalid());
    }
    if production {
        for (backend, entry) in [(Backend::Ts, &p.ts), (Backend::Rust, &p.rust)] {
            Registry::parse(Some(&json!([entry]).to_string()))
                .map_err(Error::other)?
                .candidate(&p.harness, &p.instance, backend, &p.state)
                .map_err(|_| invalid())?;
        }
    }
    let store = Store::new(&p.state, &p.host, &p.instance)?;
    let mut j = store.load()?;
    if j.generation == 0 && j.phase == Phase::Draining {
        j = store.lifecycle(&j, || Ok(Step::FreshReader))?;
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let token = uuid::Uuid::new_v4();
    let mut credentials = if production {
        use std::os::unix::fs::OpenOptionsExt;
        Some(
            std::fs::File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(p.state.join("profile-access.json"))?,
        )
    } else {
        None
    };
    let (tx, rx) = oneshot::channel();
    let mut owner = Owner {
        p,
        store,
        j,
        client: None,
        generation: 0,
        stop: Some(tx),
    };
    let access = owner.p.state.join("profile-access.json");
    if let Err(e) = owner.switch(owner.p.adapter_backend.unwrap_or_else(|| Backend::default_for(&owner.p.harness))) {
        if production {
            std::fs::remove_file(&access)?;
        }
        return Err(e);
    }
    let state = Arc::new(Service {
        token: format!("Bearer {token}"),
        owner: Arc::new(Mutex::new(owner)),
        waiting: 0.into(),
    });
    let address = listener.local_addr()?.to_string();
    let boot = json!({"address":address,"token":token.to_string()});
    if let Some(file) = credentials.take() {
        serde_json::to_writer(&file, &boot)?;
        file.sync_all()?;
        println!("{}", json!({"address":address}));
    } else {
        println!("{boot}");
    }
    axum::serve(
        listener,
        Router::new()
            .route("/profile", post(request))
            .route(
                "/health",
                axum::routing::get(|| async { Json(json!({"ok":true})) }),
            )
            .with_state(state),
    )
    .with_graceful_shutdown(async {
        let _ = rx.await;
    })
    .await?;
    if production {
        std::fs::remove_file(access)?;
    }
    Ok(())
}
