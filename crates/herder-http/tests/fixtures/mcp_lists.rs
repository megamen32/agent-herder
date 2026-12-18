use super::*;

async fn call(base: &str, name: &str, args: Value) -> Value {
    let start = std::time::Instant::now();
    let version = "2026-07-28";
    let response = reqwest::Client::new().post(format!("{base}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version",version).header("Mcp-Method","tools/call").header("Mcp-Name",name)
        .timeout(std::time::Duration::from_secs(15))
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args,"_meta":{"io.modelcontextprotocol/protocolVersion":version,"io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}}}}))
        .send().await.unwrap().text().await.unwrap();
    let value: Value = serde_json::from_str(
        response
            .lines()
            .find_map(|s| s.strip_prefix("data: "))
            .unwrap_or(&response),
    )
    .expect("MCP JSON");
    let result = &value["result"]["structuredContent"];
    eprintln!(
        "{name} {args} {:?} rows={:?} error={}",
        start.elapsed(),
        result["sessions"].as_array().map(Vec::len),
        result["code"]
    );
    assert!(
        value["result"].is_object() && value["result"]["isError"] != true,
        "{} {}",
        value["error"],
        result["code"]
    );
    result.clone()
}

#[tokio::test]
async fn registered_codex_over_mcp() {
    let dir = tempfile::Builder::new()
        .prefix("mcp-list-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let root = dir.path();
    seed(root, "codex");
    let fake = root.join("fake-codex");
    fs::write(
        &fake,
        r#"#!/usr/bin/python3
import os,sys,json
home=os.environ['CODEX_HOME']
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r:continue
 m=r['method'];p=r.get('params',{})
 v={'codexHome':home} if m=='initialize' else {'data':[],'nextCursor':None}
 if m=='thread/read':
  with open(home+'/trace','a') as f:f.write(p['threadId']+'\n')
  v={'thread':{'id':p['threadId'],'status':{'type':'idle'},'turns':[]}}
 print(json.dumps({'id':r['id'],'result':v}),flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder-http"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("CODEX_HOME", root)
        .env("HERDER_LEASE_DIR", root.join("leases"))
        .args(["--listen", "127.0.0.1:0"]);
    let sso = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    command
        .env(
            "AGENT_HERDER_SSO_CHECK_URL",
            format!("http://{}/check", sso.local_addr().unwrap()),
        )
        .env("AGENT_HERDER_SSO_OWNER", "owner");
    tokio::spawn(async move {
        axum::serve(
            sso,
            Router::new().fallback(|| async {
                (
                    axum::http::StatusCode::NO_CONTENT,
                    [("X-GPTAdmin-User", "owner")],
                )
            }),
        )
        .await
        .unwrap()
    });
    for (node, id) in [("secondary", "second"), ("other", "empty")] {
        let profile = root.join(format!("{id}.json"));
        let home = root.join(id);
        fs::create_dir(&home).unwrap();
        let cfg = json!({"database":root.join("state.db"),"gate":root.join("gate"),"generation":"generation","owner":{"kind":"codex","principal":"owner","node":node,"instance":id,"executable":fake,"ahap_script":fake,"ahap_env":{"AHAP_CODEX_BIN":fake,"CODEX_HOME":home,"AHAP_CODEX_CWD":home,"AGENT_HERDER_WORKLOAD_ISOLATION":"off"},"code_home":home,"cwd":home}});
        fs::write(&profile, cfg.to_string()).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
        command.arg("--trusted-owner-profile").arg(profile);
    }
    let mut server = Server(command.stderr(Stdio::piped()).spawn().unwrap());
    let mut lines = BufReader::new(server.0.stderr.take().unwrap())
        .lines()
        .map_while(Result::ok);
    let base = lines
        .find_map(|line| {
            line.strip_prefix("herder-http: listening on ")
                .map(|a| format!("http://{a}"))
        })
        .unwrap();
    std::thread::spawn(move || for _ in lines {});
    let trace = root.join("second/trace");
    let mut first_page = Vec::new();
    for args in [json!({"instance_ref":"second"}), json!({})] {
        fs::write(&trace, "").unwrap();
        let page = call(&base, "session_list", args).await;
        let reads = fs::read_to_string(&trace).unwrap().lines().count();
        eprintln!("native reads {reads}");
        assert_eq!(page["sessions"].as_array().unwrap().len(), 50);
        first_page = page["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                row["address"]["native_session_id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert!(page["next_cursor"].is_string());
        assert_eq!(reads, 51, "each owner must be enumerated once per list");
    }
    let start = std::time::Instant::now();
    let page: Value = reqwest::Client::new()
        .get(format!("{base}/api/sessions"))
        .header("cookie", "owner=test")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    eprintln!("HTTP {:?} total={}", start.elapsed(), page["total"]);
    assert_eq!(page["total"], 51);
    let last = page["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .find(|id| !first_page.iter().any(|first| first == id))
        .expect("session beyond MCP first page");
    let response = reqwest::Client::new()
        .get(format!(
            "{base}/api/sessions/codex/{last}/details?hostId=secondary"
        ))
        .header("cookie", "owner=test")
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "last listed Codex session must open: {}",
        response.text().await.unwrap()
    );
}
