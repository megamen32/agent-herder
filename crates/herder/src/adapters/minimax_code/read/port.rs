use super::*;

const METHODS: &[&str] =
    &["init", "getSession", "getSessionMessages", "listActiveSessions", "getNativeWorkspaceDirectory"];
enum ControllerError {
    Unavailable,
    Invalid,
}

struct Port {
    root: PathBuf,
    manifest: Option<PathBuf>,
    database: Option<PathBuf>,
    host: String,
    rt: tokio::runtime::Runtime,
    client: reqwest::Client,
}
fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64
}
fn live(owner: &str) -> bool {
    pid(owner).is_some_and(|p| {
        // SAFETY: positive pid, signal zero only checks process existence.
        (unsafe { libc::kill(p, 0) == 0 }) || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    })
}
fn endpoint(port: u16, id: &str, suffix: &str) -> Result<reqwest::Url, Fault> {
    if port == 0 || !valid(id) || matches!(id, "." | "..") {
        return Err(FAILED);
    }
    let mut url =
        reqwest::Url::parse(&format!("http://127.0.0.1:{port}/minimax-desktop/api/v1/session")).map_err(|_| FAILED)?;
    url.path_segments_mut().map_err(|_| FAILED)?.push(id);
    if !suffix.is_empty() {
        url.path_segments_mut().map_err(|_| FAILED)?.push(suffix);
    }
    Ok(url)
}
impl Port {
    fn db(&self) -> Option<Connection> {
        let expected = self.root.join("v2/sqlite/runtime-state.sqlite").canonicalize().ok()?;
        let path = self.database.clone().unwrap_or_else(|| expected.clone()).canonicalize().ok()?;
        if path != expected {
            return None;
        }
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        db.execute_batch("PRAGMA query_only=ON; PRAGMA busy_timeout=1000").ok()?;
        Some(db)
    }
    fn controller(&self) -> Option<u16> {
        let path = self.manifest.clone().unwrap_or_else(|| self.root.join("run/mcode-diagnostic.json"));
        let m: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        serde_json::from_value(m["port"].clone()).ok()
    }
    fn get(&self, port: u16, id: &str, suffix: &str, limit: Option<usize>) -> Read {
        self.fetch(port, id, suffix, limit).map_err(|_| FAILED)
    }
    fn fetch(
        &self,
        port: u16,
        id: &str,
        suffix: &str,
        limit: Option<usize>,
    ) -> Result<Value, ControllerError> {
        use ControllerError::{Invalid, Unavailable};

        let mut url = endpoint(port, id, suffix).map_err(|_| Invalid)?;
        if let Some(n) = limit {
            url.set_query(Some(&format!("limit={n}")));
        }
        self.rt.block_on(async {
            let mut r = self.client.get(url).send().await.map_err(|err| {
                if err.is_connect() || err.is_timeout() {
                    Unavailable
                } else {
                    Invalid
                }
            })?;
            if r.status() == 404 && suffix.is_empty() {
                return Ok(Value::Null);
            }
            if !r.status().is_success() {
                return Err(Invalid);
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = r.chunk().await.map_err(|_| Invalid)? {
                if bytes.len() + chunk.len() > 8 * 1024 * 1024 {
                    return Err(Invalid);
                }
                bytes.extend_from_slice(&chunk);
            }
            serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object).ok_or(Invalid)
        })
    }
    fn project(&self, db: Option<&Connection>, mut row: Value, state: Option<u64>, at: i64) -> Value {
        if let Some(db) = db {
            let id = row["session_id"].clone();
            let id = id.as_str().unwrap_or_default();
            let first=db.query_row("SELECT json_extract(data_json,'$.msg_content') FROM local_runtime_message_rows WHERE session_id=? AND role='user' ORDER BY created_at_ms LIMIT 1",[id],|r|r.get::<_,String>(0));
            if let Ok(s) = first {
                row["first"] = json!(s);
            }
            let thread=db.query_row("SELECT json_object('id',session_id,'objective',objective,'status',status,'verification',last_verification,'proposal',last_worker_proposal,'reason',status_reason,'updated',updated_at_ms) FROM local_runtime_thread_goals WHERE session_id=? COLLATE BINARY",[id],|r|r.get::<_,String>(0));
            if let Ok(s) = thread {
                row["thread"] = serde_json::from_str(&s).unwrap_or_default();
            }
        }
        session(&row, state, &self.host, at)
    }
    fn active(&self, db: &Connection, port: Option<u16>) -> Read {
        let mut result = vec![];
        let mut complete = false;
        if let Some(port) = port {
            let mut stmt = db
                .prepare("SELECT DISTINCT session_id FROM local_runtime_turn_ingress WHERE status='accepted'")
                .map_err(|_| FAILED)?;
            let ids = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|_| FAILED)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| FAILED)?;
            complete = !ids.is_empty();
            for id in ids {
                match self.get(port, &id, "turn-continuation", None).and_then(|b| continuation(&b)) {
                    Ok(2) => {
                        let at = now();
                        let row = self
                            .get(port, &id, "", None)
                            .ok()
                            .map(|b| b.get("session").cloned().unwrap_or(b))
                            .filter(|r| identity(&id, r).is_ok())
                            .unwrap_or_else(|| json!({"session_id":id}));
                        result.push(self.project(Some(db), row, Some(2), at));
                    }
                    Err(_) => complete = false,
                    _ => (),
                }
            }
        }
        if result.is_empty() {
            let mut stmt=db.prepare("SELECT l.owner_id,l.expires_at_ms,json_object('session_id',l.session_id,'title',s.title,
                'workspace_dir',s.workspace_dir,'parent_session_id',s.parent_session_id,'agent_name',s.agent_name,
                'updated_at',s.updated_at_ms,'created_at',s.created_at_ms,'expires',l.expires_at_ms)
                FROM local_runtime_session_locks l LEFT JOIN local_runtime_sessions s ON s.session_id=l.session_id
                WHERE l.owner_kind='turn' AND l.expires_at_ms>?
                AND EXISTS(SELECT 1 FROM local_runtime_turn_ingress i WHERE i.session_id=l.session_id AND i.status='accepted' AND i.completed_at_ms IS NULL)
                AND EXISTS(SELECT 1 FROM local_runtime_session_agent_state a WHERE a.session_id=l.session_id AND a.terminal_outcome IS NULL)").map_err(|_|FAILED)?;
            let leases = stmt
                .query_map([now()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))
                .map_err(|_| FAILED)?;
            for lease in leases {
                let (owner, expires, data) = lease.map_err(|_| FAILED)?;
                let row: Value = serde_json::from_str(&data).map_err(|_| FAILED)?;
                let at = now();
                if proven(&row, expires, at, live(&owner)) {
                    result.push(self.project(Some(db), row, None, at));
                } else {
                    complete = false;
                }
            }
        }
        snapshot(result, complete, now())
    }
    fn cwd(&self, db: &Connection, id: &str) -> Option<Value> {
        let data=db.query_row("SELECT json_object('session_id',session_id,'runtime',runtime,'archived',archived,'workspace_dir',workspace_dir) FROM local_runtime_sessions WHERE session_id=?",[id],|r|r.get::<_,String>(0)).optional().ok()??;
        let row = serde_json::from_str(&data).ok()?;
        let path = fs::canonicalize(workspace(id, &row)?).ok()?;
        path.is_dir().then(|| json!({"sessionId":id,"hostId":self.host,"harness":"minimax-code","cwd":path}))
    }
    fn invoke(&self, c: &Call) -> Read {
        let id = c.params.id.as_deref().unwrap_or_default();
        match c.method() {
            "init" => Ok(Value::Null),
            "getNativeWorkspaceDirectory" => Ok(self.db().and_then(|db| self.cwd(&db, id)).unwrap_or_default()),
            "listActiveSessions" => self.active(&self.db().ok_or(FAILED)?, self.controller()),
            "getSession" | "getSessionMessages" => {
                let archived_messages = || {
                    let limit = c.params.limit.unwrap_or(100).clamp(1, 200) as usize;
                    crate::adapters::minimax_code::archive::messages(
                        &self.root.join("v2/sessions"), id, limit,
                    ).map_err(|()| FAILED)
                };
                // Archive history is useful even without the desktop controller,
                // but cannot establish liveness or authority for a write.
                let Some(port) = self.controller() else {
                    return if c.method() == "getSessionMessages" { archived_messages() } else { Err(FAILED) };
                };
                let body = match self.fetch(port, id, "", None) {
                    Ok(Value::Null) | Err(ControllerError::Unavailable)
                        if c.method() == "getSessionMessages" =>
                    {
                        return archived_messages();
                    }
                    Ok(body) => body,
                    Err(_) => return Err(FAILED),
                };
                if body.is_null() {
                    return Ok(Value::Null);
                }
                let row = &body["session"];
                identity(id, row)?;
                if c.method() == "getSessionMessages" {
                    let n = c.params.limit.unwrap_or(100).clamp(1, 5000) as usize;
                    return match self.fetch(port, id, "message", Some(n)) {
                        Ok(body) => messages(id, &body["messages"], n),
                        Err(ControllerError::Unavailable) => archived_messages(),
                        Err(ControllerError::Invalid) => Err(FAILED),
                    };
                }
                let state = continuation(&self.get(port, id, "turn-continuation", None)?)?;
                Ok(self.project(self.db().as_ref(), row.clone(), Some(state), now()))
            }
            _ => Err(FAILED),
        }
    }
}
pub fn serve() -> io::Result<()> {
    let root = env::var_os("MINIMAX_DATA_DIR")
        .or_else(|| env::var_os("MAVIS_DATA_DIR"))
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".minimax")))
        .ok_or(io::ErrorKind::NotFound)?;
    let port = Port {
        root,
        manifest: env::var_os("MINIMAX_CODE_CONTROL_MANIFEST").map(PathBuf::from),
        database: env::var_os("MINIMAX_CODE_RUNTIME_DB").map(PathBuf::from),
        host: env::var("HERDER_HOST_ID").unwrap_or("local".into()),
        rt: tokio::runtime::Builder::new_current_thread().enable_all().build()?,
        client: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(io::Error::other)?,
    };
    let profile = Profile::new("minimax-code", METHODS).unwrap().with_launcher_caps(&["quickNoList", "quickDirectFirst", "quickDirectOnly", "noSessionConvert", "quotaFallback"]);
    stdio::serve(&profile, io::stdin().lock(), io::stdout().lock(), |c| port.invoke(c))
}
#[test]
fn one_encoded_segment() {
    assert!(endpoint(5, "..", "").is_err());
    assert!(endpoint(5, "x/y", "message").unwrap().path().ends_with("/x%2Fy/message"));
}

#[test]
fn ahap_reads_only_live_leases_and_canonical_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_owned();
    fs::create_dir_all(root.join("v2/sqlite")).unwrap();
    let db = Connection::open(root.join("v2/sqlite/runtime-state.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE local_runtime_session_locks(session_id,owner_id,owner_kind,expires_at_ms);
        CREATE TABLE local_runtime_turn_ingress(session_id,status,completed_at_ms);
        CREATE TABLE local_runtime_session_agent_state(session_id,terminal_outcome);
        CREATE TABLE local_runtime_sessions(session_id,title,workspace_dir,parent_session_id,agent_name,updated_at_ms,created_at_ms,runtime,archived);
        CREATE TABLE local_runtime_message_rows(session_id,role,created_at_ms,data_json);
        INSERT INTO local_runtime_message_rows VALUES('live','user',1,'{\"msg_content\":\"goal\"}');").unwrap();
    for (id, expires, completed, terminal) in [
        ("live", i64::MAX, None, None),
        ("expired", 1, None, None),
        ("done", i64::MAX, Some(1), None),
        ("terminal", i64::MAX, None, Some(1)),
    ] {
        db.execute(
            "INSERT INTO local_runtime_session_locks VALUES(?,?,'turn',?)",
            rusqlite::params![id, format!("turn-lease:{}:a", std::process::id()), expires],
        )
        .unwrap();
        db.execute("INSERT INTO local_runtime_turn_ingress VALUES(?,'accepted',?)", rusqlite::params![id, completed])
            .unwrap();
        db.execute("INSERT INTO local_runtime_session_agent_state VALUES(?,?)", rusqlite::params![id, terminal])
            .unwrap();
    }
    db.execute(
        "INSERT INTO local_runtime_sessions VALUES('live','[system]',?,null,null,1,1,'pi-agent',0)",
        [root.to_str().unwrap()],
    )
    .unwrap();
    let port = Port {
        root: root.clone(),
        manifest: None,
        database: None,
        host: "test".into(),
        rt: tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap(),
        client: reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap(),
    };
    let profile = Profile::new("minimax-code", METHODS).unwrap().with_launcher_caps(&["quickNoList", "quickDirectFirst", "quickDirectOnly", "noSessionConvert"]);
    let input =
        br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"harness":"minimax-code","ahapVersion":"0.1"}}
{"jsonrpc":"2.0","id":2,"method":"init","params":{}}
{"jsonrpc":"2.0","id":3,"method":"listActiveSessions","params":{}}
{"jsonrpc":"2.0","id":4,"method":"getNativeWorkspaceDirectory","params":{"id":"live"}}
{"jsonrpc":"2.0","id":5,"method":"stopSession","params":{"id":"live"}}
"#;
    let mut out = vec![];
    stdio::serve(&profile, &input[..], &mut out, |c| port.invoke(c)).unwrap();
    let replies: Vec<Value> = serde_json::Deserializer::from_slice(&out).into_iter().collect::<Result<_, _>>().unwrap();
    assert_eq!(replies[0]["result"]["capabilities"]["methods"], json!(METHODS));
    assert_eq!(replies[2]["result"].as_array().unwrap().len(), 1);
    assert_eq!(replies[2]["result"][0]["title"], "goal");
    assert_eq!(replies[3]["result"]["cwd"], json!(root.canonicalize().unwrap()));
    assert_eq!(replies[4]["error"]["code"], -32601);

    let archived = root.join("v2/sessions/1234-session_live");
    fs::create_dir_all(&archived).unwrap();
    fs::write(archived.join("manifest.json"), br#"{"sessionId":"live"}"#).unwrap();
    fs::write(
        archived.join("messages.jsonl"),
        br#"{"message":{"role":"user","content":"archive only"}}"#,
    )
    .unwrap();
    use std::io::{BufRead, Write};
    let listener = crate::test_ports::loopback_listener();
    fs::create_dir(root.join("run")).unwrap();
    fs::write(
        root.join("run/mcode-diagnostic.json"),
        json!({"port":listener.local_addr().unwrap().port()}).to_string(),
    )
    .unwrap();
    let controller = std::thread::spawn(move || {
        for (path, body) in [
            ("live", json!({"session":{"session_id":"live","title":"C2"}})),
            ("live/turn-continuation", json!({"state":2})),
            ("live", json!({"session":{"session_id":"live"}})),
            (
                "live/message?limit=3",
                json!({"messages":[{"msg_id":"m","turn_id":"t","role":"assistant","msg_content":"answer"}]}),
            ),
            ("live", json!({"session":{"session_id":"live"}})),
            ("live/message?limit=3", json!(["malformed reply"])),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            let mut lines = io::BufReader::new(&socket).lines();
            assert_eq!(lines.next().unwrap().unwrap(), format!("GET /minimax-desktop/api/v1/session/{path} HTTP/1.1"));
            while !lines.next().unwrap().unwrap().is_empty() {}
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.to_string().len()
            )
            .unwrap();
        }
    });
    let mut frames = input.split_inclusive(|b| *b == b'\n').take(2).flatten().copied().collect::<Vec<_>>();
    let handshake_len = frames.len();
    frames.extend_from_slice(
        br#"{"jsonrpc":"2.0","id":3,"method":"getSession","params":{"id":"live"}}
{"jsonrpc":"2.0","id":4,"method":"getSessionMessages","params":{"id":"live","limit":3}}
{"jsonrpc":"2.0","id":5,"method":"getSessionMessages","params":{"id":"live","limit":3}}
"#,
    );
    out.clear();
    stdio::serve(&profile, &frames[..], &mut out, |c| port.invoke(c)).unwrap();
    let replies: Vec<Value> = serde_json::Deserializer::from_slice(&out).into_iter().collect::<Result<_, _>>().unwrap();
    assert_eq!(replies[2]["result"]["status"], "running");
    assert_eq!(replies[3]["result"][0]["turnId"], "t");
    assert_eq!(replies[4]["error"]["code"], -32000);
    controller.join().unwrap();

    // The controller is gone but the manifest still points at its old port.
    frames.truncate(handshake_len);
    frames.extend_from_slice(
        br#"{"jsonrpc":"2.0","id":3,"method":"getSessionMessages","params":{"id":"live","limit":3}}
{"jsonrpc":"2.0","id":4,"method":"getSession","params":{"id":"live"}}
"#,
    );
    out.clear();
    stdio::serve(&profile, &frames[..], &mut out, |c| port.invoke(c)).unwrap();
    let replies: Vec<Value> = serde_json::Deserializer::from_slice(&out).into_iter().collect::<Result<_, _>>().unwrap();
    assert_eq!(replies[2]["result"][0]["text"], "archive only");
    assert_eq!(replies[3]["error"]["code"], -32000);
}
