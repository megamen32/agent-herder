use super::{Command, Server, Value, joined::Authority, json};
use reqwest::Client;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};

const ITEM: &str = "herder-readiness.fixture";
const ADMIN: &str = "synthetic-vault-admin";
struct Vault {
    src: PathBuf,
    home: PathBuf,
    url: String,
    client: Client,
}

fn node(home: &Path) -> Command {
    let mut cmd = Command::new("node");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .current_dir(home);
    cmd
}

impl Vault {
    fn new(dir: &Path) -> Self {
        let src = PathBuf::from(std::env::var_os("SSS_SOURCE").unwrap())
            .canonicalize()
            .unwrap();
        let home = dir.join("vault");
        fs::create_dir(&home).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        assert!(
            Command::new("go")
                .args(["build", "-o"])
                .arg(home.join("core"))
                .arg(src.join("readiness-core/main.go"))
                .status()
                .unwrap()
                .success()
        );
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self {
            src,
            home,
            url: format!("http://127.0.0.1:{port}"),
            client,
        }
    }

    async fn start(&self) -> Server {
        let log = |name: &str| {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.home.join(name))
                .unwrap()
        };
        let mut server = Server(
            node(&self.home)
                .arg(self.src.join("dist/server.js"))
                .env("SSS_PORT", self.url.rsplit(':').next().unwrap())
                .env("SSS_SERVER_URL", &self.url)
                .env("SSS_READINESS_NAMESPACE_ENABLED", "1")
                .env("SSS_READINESS_GRANT_OWNER", "owner")
                .env("SSS_READINESS_CORE", self.home.join("core"))
                .env(
                    "SSS_READINESS_RECEIPT_KEY_FILE",
                    self.home.parent().unwrap().join("receipt.key"),
                )
                .env("SSS_API_KEY", ADMIN)
                .stdout(log("sss.out"))
                .stderr(log("sss.err"))
                .spawn()
                .unwrap(),
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                assert!(server.0.try_wait().unwrap().is_none(), "isolated SSS exited");
                if self.client.get(&self.url).send().await.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap();
        server
    }

    async fn owner(&self, action: &str, body: Value, expected: u16) -> Value {
        let res = self
            .client
            .post(format!("{}/api/readiness-grant/{action}", self.url))
            .header("x-sss-trusted-proxy", "1")
            .header("x-gptadmin-user", "owner")
            .header("origin", "https://pswd.bezrabotnyi.com")
            .header("x-forwarded-host", "pswd.bezrabotnyi.com")
            .header("x-forwarded-proto", "https")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status().as_u16(), expected, "{action}");
        res.json().await.unwrap()
    }

    fn run(&self, key: &str) -> Output {
        node(&self.home)
            .arg(self.src.join("bin/sss-run.mjs"))
            .args([ITEM, "--"])
            .arg(self.home.join("bridge"))
            .arg("readiness")
            .env("SSS_API_KEY", key)
            .env("SSS_URL", &self.url)
            .env("SSS_AGENT_ID", "herder-readiness")
            .env("SSS_REQUIRE_AGE", "1")
            .output()
            .unwrap()
    }
}

// Test-only build: replace the sole fixed URL before compilation; no runtime destination override.
fn bridge(home: &Path, base: &str) {
    let addr = base
        .strip_prefix("http://")
        .unwrap()
        .parse::<std::net::SocketAddr>()
        .unwrap();
    assert_eq!(addr.ip(), std::net::Ipv4Addr::LOCALHOST);
    let source =
        PathBuf::from(std::env::var_os("SSO_SOURCE").unwrap()).join("service-grants/vault_bridge.go");
    let text = fs::read_to_string(source).unwrap();
    let target = "https://agent.bezrabotnyi.com/api/rag/qdrant-ready";
    assert_eq!(text.matches(target).count(), 1);
    let test = text
        .replace(target, &format!("http://{addr}/api/rag/qdrant-ready"))
        .replace(
            "req.Header.Set(\"Authorization\"",
            "req.Host = \"agent.bezrabotnyi.com\"\n req.Header.Set(\"Authorization\"",
        );
    assert!(!test.contains("https://") && test.matches("http://").count() == 1);
    fs::write(home.join("bridge.go"), test).unwrap();
    assert!(
        Command::new("go")
            .args(["build", "-o"])
            .arg(home.join("bridge"))
            .arg(home.join("bridge.go"))
            .status()
            .unwrap()
            .success()
    );
}

pub(super) enum Flow {
    Direct,
    Pending,
}
const OP: &str = "synthetic-herder-receipt-01";

pub(super) async fn exercise(dir: &Path, base: &str, sso: &Authority, flow: Flow) -> Vec<String> {
    let vault = Vault::new(dir);
    bridge(&vault.home, base);
    let pending = matches!(flow, Flow::Pending);
    if pending {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(dir.join("receipt.key"))
            .unwrap();
        write!(
            file,
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        )
        .unwrap();
    }
    let server = vault.start().await;
    let grant = if pending {
        let response = sso
            .action(
                "issue",
                json!({"subject":"service:vault","approve":true,"operation_id":OP}),
            )
            .await;
        assert_eq!(response.status(), 201);
        response.json().await.unwrap()
    } else {
        sso.issue("service:vault").await
    };
    let approval = json!({"name":ITEM,"approve":true});
    let write = vault.owner("approve", approval.clone(), 201).await;
    let key = write["token"].as_str().unwrap();
    let token = grant["token"].as_str().unwrap();
    if pending {
        let denied = vault
            .client
            .get(format!("{base}{}", super::PATH))
            .header("host", "agent.bezrabotnyi.com")
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 401);
    }
    let mut item = json!({"name":ITEM,"approve":true,"value":token});
    if pending {
        item["operation_id"] = json!(OP);
        item["grant_id"] = grant["grant_id"].clone();
    }
    let server = if pending {
        // Wait for the response to start, then lose it without learning the result.
        use std::io::Write;
        let mut socket = std::net::TcpStream::connect(vault.url.strip_prefix("http://").unwrap()).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        let body = item.to_string();
        write!(socket,"POST /api/readiness-grant HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nAuthorization: Bearer {key}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",&vault.url[7..],body.len()).unwrap();
        assert_eq!(socket.peek(&mut [0; 1]).unwrap(), 1);
        drop(socket);
        drop(server);
        vault.start().await
    } else {
        let saved = vault
            .client
            .post(format!("{}/api/readiness-grant", vault.url))
            .bearer_auth(key)
            .json(&item)
            .send()
            .await
            .unwrap();
        assert_eq!(saved.status(), 201);
        server
    };
    let read = vault.owner("approve-read", approval.clone(), 201).await;
    let read = read["token"].as_str().unwrap();
    let identity = vault.home.join(".config/sss-mcp/agent-identity.json");
    fs::create_dir_all(identity.parent().unwrap()).unwrap();
    let generated=node(&vault.home).current_dir(&vault.src).args(["--input-type=module","-e",r#"import {generateX25519Identity,identityToRecipient} from 'age-encryption';import {writeFileSync} from 'node:fs';let secretKey=await generateX25519Identity();let publicKey=await identityToRecipient(secretKey);writeFileSync(process.argv[1],JSON.stringify({secretKey,publicKey}),{mode:0o600})"#]).arg(&identity).output().unwrap();
    assert!(generated.status.success());
    let age: Value = serde_json::from_slice(&fs::read(identity).unwrap()).unwrap();
    let mut secrets = [
        token,
        key,
        read,
        read.split_once(':').unwrap().1,
        age["secretKey"].as_str().unwrap(),
        ADMIN,
        &sso.owner,
        sso.owner.split_once('=').unwrap().1,
        "isolated-fixture-secret-only",
        "synthetic-password",
        "synthetic-backend",
    ]
    .map(str::to_owned)
    .to_vec();
    let activate = if pending {
        secrets.push(fs::read_to_string(dir.join("receipt.key")).unwrap());
        for (operation,grant_id) in [("synthetic-herder-receipt-02",grant["grant_id"].as_str().unwrap()),(OP,"0123456789abcdef0123456789abcdef")] {
            vault.owner("receipt",json!({"name":ITEM,"operation_id":operation,"grant_id":grant_id,"approve":true}),403).await;
        }
        let receipt = vault
            .owner(
                "receipt",
                json!({"name":ITEM,"operation_id":OP,"grant_id":grant["grant_id"],"approve":true}),
                200,
            )
            .await;
        secrets.push(receipt["receipt"].as_str().unwrap().to_owned());
        let body = json!({"operation_id":OP,"vault_name":ITEM,"approve":true,"receipt":receipt["receipt"]});
        body
    } else {
        Value::Null
    };
    let check = |out: &Output| {
        clean(&out.stdout, &secrets);
        clean(&out.stderr, &secrets);
    };
    check(&generated);
    let before = vault.run(read);
    check(&before);
    assert!(!before.status.success(), "unregistered age key accepted");
    vault
        .owner(
            "register-recipient",
            json!({"name":ITEM,"approve":true,"public_key":age["publicKey"]}),
            200,
        )
        .await;
    if pending {
        let mut wrong = activate.clone();
        wrong["vault_name"] = json!("herder-readiness.other");
        assert_eq!(sso.action("activate", wrong).await.status(), 403);
        let mut wrong_op = activate.clone();
        wrong_op["operation_id"] = json!("synthetic-herder-receipt-02");
        assert_eq!(sso.action("activate", wrong_op).await.status(), 403);
        let mut tampered = activate.clone();
        let mut text = activate["receipt"].as_str().unwrap().to_owned();
        let last = text.pop().unwrap();
        text.push(if last == '0' { '1' } else { '0' });
        tampered["receipt"] = json!(text);
        assert_eq!(sso.action("activate", tampered).await.status(), 403);
        let inactive = vault.run(read);
        check(&inactive);
        assert!(
            !inactive.status.success()
                && String::from_utf8_lossy(&inactive.stderr).contains("readiness status 401")
        );
        assert_eq!(sso.action("activate", activate.clone()).await.status(), 200);
        assert_eq!(sso.action("activate", activate.clone()).await.status(), 409);
    }
    let success = || {
        let out = vault.run(read);
        check(&out);
        assert!(out.status.success(), "sss-run failed");
        assert!(out.stdout == b"ready=true\n");
    };
    success();
    drop(server);
    let restarted = vault.start().await;
    success();
    sso.revoke(&grant).await;
    if pending {
        assert_eq!(sso.action("activate", activate).await.status(), 404);
    }
    let denied = vault.run(read);
    check(&denied);
    assert!(
        !denied.status.success() && String::from_utf8_lossy(&denied.stderr).contains("readiness status 401")
    );
    vault.owner("revoke-read", approval, 200).await;
    drop(restarted);
    let _after_revoke = vault.start().await;
    let response = vault.client.post(format!("{}/mcp",vault.url)).bearer_auth(read)
        .header("accept","application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}))
        .send().await.unwrap();
    assert_eq!(response.status(), 401);
    let blocked = vault.run(read);
    check(&blocked);
    assert!(
        !blocked.status.success() && !String::from_utf8_lossy(&blocked.stderr).contains("readiness status")
    );
    secrets
}

fn clean(bytes: &[u8], secrets: &[String]) {
    let log = String::from_utf8_lossy(bytes);
    assert!(
        secrets.iter().all(|secret| !log.contains(secret)),
        "synthetic credential appeared in captured output"
    );
}

pub(super) fn scan(dir: &Path, stderr: &str, secrets: &[String]) {
    clean(stderr.as_bytes(), secrets);
    let audit=fs::read_to_string(dir.join("grants.json.audit")).unwrap();
    assert_eq!(audit.lines().count(),2);
    for line in audit.lines() {
        let event:Value=serde_json::from_str(line).unwrap();
        assert!(event["decision"]=="allow" && event["subject"]=="service:vault");
        let id=event["grant_id"].as_str().unwrap();
        assert_eq!(stderr.matches(&format!("readiness subject=service:vault grant_id={id} status=200")).count(),2);
    }
    for file in [
        "herder.out",
        "sso.out",
        "sso.err",
        "vault/sss.out",
        "vault/sss.err",
        "grants.json.audit",
    ] {
        clean(&fs::read(dir.join(file)).unwrap(), secrets);
    }
}
