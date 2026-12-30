use axum::{
    Json, Router,
    extract::Request,
    http::{StatusCode, header},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
};

const PATH: &str = "/api/rag/qdrant-ready";
const SITE: &str = "https://agent.bezrabotnyi.com";
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn readiness_grants() {
    scenario(false,false,None).await;
}
#[tokio::test]
async fn readiness_oauth_disabled() {
    scenario(false,true,None).await;
}

#[tokio::test]
#[ignore = "requires isolated SSO_SOURCE and SSS_SOURCE"]
async fn readiness_joined_sso() {
    scenario(true,false,None).await;
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]
#[ignore = "requires isolated SSO_SOURCE and SSS_SOURCE"]
async fn readiness_vault_restart() {
    scenario(true,false,Some(vault::Flow::Acknowledged)).await;
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]
#[ignore = "requires isolated receipt-capable SSO_SOURCE and SSS_SOURCE"]
async fn readiness_pending_receipt() {
    scenario(true,false,Some(vault::Flow::Pending)).await;
}

#[path = "vault.rs"]
mod vault;

#[path = "joined_sso.rs"]
mod joined;

async fn scenario(real: bool, disabled:bool, vault:Option<vault::Flow>) {
    let root = super::isolated_root();
    let dir = root.path();
    let profile = dir.join("owner.json");
    let peer = dir.join("peer");
    std::fs::write(&profile,json!({"database":dir.join("state.db"),"gate":dir.join("gate"),"generation":"generation",
        "owner":{"kind":"chatgpt","principal":"test-owner","node":"http-node","instance":"fixture","code_home":dir,"cwd":dir,
        "executable":peer,"ahap_script":peer,"ahap_env":{"AHAP_BROWSER_PAGE_ID":"fixture"}}}).to_string()).unwrap();
    let token = dir.join("backend");
    std::fs::write(&token, "synthetic-backend").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local = format!("http://{}", listener.local_addr().unwrap());
    let revoked = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let (off, count, checks) = (revoked.clone(), reads.clone(), calls.clone());
    let app=Router::new().route("/service-grants/verify",post(move |h:header::HeaderMap,Json(scope):Json<Value>|async move {
        checks.fetch_add(1,SeqCst);
        assert_eq!(scope,json!({"method":"GET","path":PATH,"audience":SITE}));
        assert!(!h.contains_key(header::COOKIE));
        assert_eq!(h.get_all(header::AUTHORIZATION).iter().count(),1);
        let mut reply=json!({"allowed":true,"subject":"service:monitor","grant_id":"a","method":"GET","path":PATH,"audience":SITE});
        let status=match h[header::AUTHORIZATION].to_str().unwrap(){
            "Bearer a" if !off.load(SeqCst)=>200,
            "Bearer b"=>{reply["grant_id"]=json!("b");200},
            "Bearer wrong"=>403,
            "Bearer broken"=>{reply["subject"]=json!("test-owner");200},
            "Bearer redirect"=>307,
            _=>401,
        };
        (StatusCode::from_u16(status).unwrap(),[(header::CACHE_CONTROL,"no-store"),(header::LOCATION,"/service-grants/verify")],Json(reply))
    })).route("/check",get(|r:Request|async move {
        assert_eq!(r.headers()[header::COOKIE],"owner=fixture");
        (StatusCode::NO_CONTENT,[("X-GPTAdmin-User","test-owner")])
    })).route("/collections/agent_herder_sessions_v1_qwen1024_v1",get(move |r:Request|async move {
        count.fetch_add(1,SeqCst);
        assert_eq!(r.headers()[header::AUTHORIZATION],"Bearer synthetic-backend");
        (StatusCode::OK,Json(json!({"status":"ok","result":{"config":{"params":{"vectors":{"size":1024,"distance":"Cosine"}}}}})))
    }));
    let mock = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let sso = if real { Some(joined::Authority::start(dir).await) } else { None };
    let authority = sso.as_ref().map_or(local.as_str(), |s| s.base.as_str());
    std::fs::write(dir.join("none"),r#"{"mode":"none"}"#).unwrap();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_herder-http"))
            .env_clear()
            .env("HOME", dir)
            .env("AGENT_HERDER_SSO_CHECK_URL", format!("{authority}/check"))
            .env("AGENT_HERDER_SSO_OWNER", if real { "owner" } else { "test-owner" })
            .env("AGENT_HERDER_QDRANT_URL", &local)
            .env("AGENT_HERDER_QDRANT_TOKEN_FILE", token)
            .args([
                "--listen",
                "127.0.0.1:0",
                "--public-origin",
                SITE,
                "--trusted-owner-profile",
            ])
            .arg(profile)
            .stdout(std::fs::File::create(dir.join("herder.out")).unwrap())
            .args(disabled.then(||["--auth-config".into(),dir.join("none")]).into_iter().flatten())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut stderr = BufReader::new(server.0.stderr.take().unwrap());
    let mut line = String::new();
    // Admission logs can precede the listener: skip them, keep them for the failure message.
    let mut preamble = String::new();
    loop {
        line.clear();
        if stderr.read_line(&mut line).unwrap() == 0 {
            panic!("herder-http did not report listening on, stderr so far: {preamble}");
        }
        if line.trim().starts_with("herder-http: listening on ") {
            break;
        }
        preamble.push_str(&line);
    }
    let base = format!(
        "http://{}",
        line.trim().strip_prefix("herder-http: listening on ").expect(&line)
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(6))
        .build()
        .unwrap();
    let request = |method: &str, path: &str| {
        client
            .request(method.parse().unwrap(), format!("{base}{path}"))
            .header("host", "agent.bezrabotnyi.com")
    };
    let ready = || request("GET", PATH);
    let status = async |req: reqwest::RequestBuilder, expected: u16| {
        let res = req.send().await.unwrap();
        assert_eq!(res.status().as_u16(), expected);
        if res.url().path() == PATH {
            assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        }
        if expected == 200 {
            assert_eq!(res.json::<Value>().await.unwrap(), json!({"ready":true}));
        }
    };
    status(ready(), 401).await;
    if disabled {
        status(ready().bearer_auth("a"),403).await;
        assert_eq!((calls.load(SeqCst),reads.load(SeqCst)),(0,0));
        status(ready().header("cookie","owner=fixture"),200).await;
        return;
    }
    status(ready().bearer_auth("invalid"), 401).await;
    if let Some(mut sso) = sso {
        if let Some(flow)=vault {
            let secrets=vault::exercise(dir,&base,&mut sso,flow).await;
            assert_eq!(reads.load(SeqCst),2);
            server.0.kill().unwrap();
            let log=line + &std::io::read_to_string(stderr).unwrap();
            assert_eq!(log.matches("readiness subject=service:vault ").count(),2);
            drop(sso);
            vault::scan(dir,&log,&secrets);
            return;
        }
        let [a,b] = vault::approved_pair(dir,&sso).await;
        let first = || ready().bearer_auth(a["token"].as_str().unwrap());
        status(first(), 200).await;
        status(first().header("cookie", &sso.owner), 400).await;
        status(request("HEAD", PATH).bearer_auth(a["token"].as_str().unwrap()), 403).await;
        sso.revoke(&a).await;
        status(first(), 401).await;
        status(ready().bearer_auth(b["token"].as_str().unwrap()), 200).await;
        status(ready().header("cookie", &sso.owner), 200).await;
        server.0.kill().unwrap();
        let log=std::io::read_to_string(stderr).unwrap();
        let audit=std::fs::read_to_string(dir.join("grants.json.audit")).unwrap();
        assert_eq!(audit.lines().count(),2);
        for (grant,line) in [&a,&b].into_iter().zip(audit.lines()) {
            let event:Value=serde_json::from_str(line).unwrap();
            assert!(event["decision"]=="allow" && event["subject"]==grant["subject"] && event["grant_id"]==grant["grant_id"]);
            assert!(!log.contains(grant["token"].as_str().unwrap()));
            assert!(log.contains(&format!("readiness subject={} grant_id={} status=200",grant["subject"].as_str().unwrap(),grant["grant_id"].as_str().unwrap())));
        }
        assert_eq!(log.matches("readiness subject=").count(),2);
        assert_eq!(reads.load(SeqCst), 3);
        return;
    }
    status(ready().bearer_auth("a"), 200).await;
    revoked.store(true, SeqCst);
    status(ready().bearer_auth("a"), 401).await;
    status(ready().bearer_auth("b"), 200).await;
    status(ready().bearer_auth("wrong"), 403).await;
    status(ready().bearer_auth("broken"), 503).await;
    status(ready().bearer_auth("redirect"), 503).await;
    status(ready().bearer_auth("b").header("authorization", "Bearer b"), 400).await;
    status(ready().bearer_auth("invalid").header("cookie", "owner=fixture"), 400).await;
    status(request("HEAD", PATH).bearer_auth("b"), 403).await;
    status(request("POST", PATH).bearer_auth("b"), 403).await;
    status(request("GET", "/api/workflows").bearer_auth("b"), 401).await;
    status(ready().header("cookie", "owner=fixture"), 200).await;
    assert_eq!(calls.load(SeqCst), 7);
    assert_eq!(reads.load(SeqCst), 3);
    mock.abort();
    let _ = mock.await;
    status(ready().bearer_auth("b"), 503).await;
}
