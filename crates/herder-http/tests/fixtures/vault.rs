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
const HOP: &str = "x-sss-readiness-proxy-auth";
struct Vault {
    proxy: String,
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
        assert!(
            Command::new(src.join("node_modules/.bin/tsc"))
                .current_dir(&src)
                .arg("--outDir")
                .arg(home.join("dist"))
                .status()
                .unwrap()
                .success()
        );
        fs::copy(src.join("package.json"), home.join("package.json")).unwrap();
        std::os::unix::fs::symlink(src.join("node_modules"), home.join("node_modules")).unwrap();
        let proxy = uuid::Uuid::new_v4().simple().to_string();
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(home.join("proxy.key"))
            .unwrap()
            .write_all(proxy.as_bytes())
            .unwrap();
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
            proxy,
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
                .arg(self.home.join("dist/server.js"))
                .env("SSS_PORT", self.url.rsplit(':').next().unwrap())
                .env("SSS_SERVER_URL", &self.url)
                .env("SSS_READINESS_NAMESPACE_ENABLED", "1")
                .env("SSS_READINESS_GRANT_OWNER", "owner")
                .env("SSS_READINESS_PROXY_KEY_FILE", self.home.join("proxy.key"))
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

    fn management(&self, action: &str, body: &Value) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}/api/readiness-grant/{action}", self.url))
            .header("x-sss-trusted-proxy", "1")
            .header("x-gptadmin-user", "owner")
            .header("origin", "https://pswd.bezrabotnyi.com")
            .header("x-forwarded-host", "pswd.bezrabotnyi.com")
            .header("x-forwarded-proto", "https")
            .json(body)
    }

    async fn owner(&self, action: &str, body: Value, expected: u16) -> Value {
        let res = self
            .management(action, &body)
            .header(HOP, &self.proxy)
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
    Acknowledged,
    Pending,
}
const OP: &str = "synthetic-herder-receipt-01";

fn prepare(dir: &Path) -> Vault {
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
    Vault::new(dir)
}

pub(super) async fn approved_pair(dir: &Path, sso: &Authority) -> [Value; 2] {
    let vault = prepare(dir);
    let _server = vault.start().await;
    let mut pair = [Value::Null, Value::Null];
    for (value, suffix) in pair.iter_mut().zip(["first", "second"]) {
        let op = format!("synthetic-operation-{suffix}");
        let name = format!("herder-readiness.{suffix}");
        *value = sso.issue(&format!("service:{suffix}"), &op).await;
        let approval = vault
            .owner("approve", json!({"name":name,"approve":true}), 201)
            .await;
        let binding = json!({"name":name,"approve":true,"operation_id":op,"grant_id":value["grant_id"]});
        let mut item = binding.clone();
        item["value"] = value["token"].clone();
        let saved = vault
            .client
            .post(format!("{}/api/readiness-grant", vault.url))
            .bearer_auth(approval["token"].as_str().unwrap())
            .json(&item)
            .send()
            .await
            .unwrap();
        assert_eq!(saved.status(), 201);
        let receipt = vault.owner("receipt", binding, 200).await;
        assert_eq!(
            sso.action(
                "activate",
                json!({"operation_id":op,"vault_name":name,"receipt":receipt["receipt"],"approve":true})
            )
            .await
            .status(),
            200
        );
    }
    pair
}

pub(super) async fn exercise(dir: &Path, base: &str, sso: &mut Authority, flow: Flow) -> Vec<String> {
    let vault = prepare(dir);
    bridge(&vault.home, base);
    let lose_response = matches!(flow, Flow::Pending);
    let server = vault.start().await;
    assert_eq!(
        sso.action("issue", json!({"subject":"service:vault","approve":true}))
            .await
            .status(),
        400
    );
    let grant = sso.issue("service:vault", OP).await;
    let approval = json!({"name":ITEM,"approve":true});
    let request = || vault.management("approve", &approval);
    for invalid in [
        request(),
        request().header(HOP, "wrong"),
        request().header(HOP, &vault.proxy).header(HOP, &vault.proxy),
        request().header(HOP, &vault.proxy).bearer_auth(ADMIN),
    ] {
        assert_eq!(invalid.send().await.unwrap().status(), 401);
    }
    let write = vault.owner("approve", approval.clone(), 201).await;
    let key = write["token"].as_str().unwrap();
    let token = grant["token"].as_str().unwrap();
    {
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
    let item =
        json!({"name":ITEM,"approve":true,"value":token,"operation_id":OP,"grant_id":grant["grant_id"]});
    let server = if lose_response {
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
        server
    };
    let saved = vault
        .client
        .post(format!("{}/api/readiness-grant", vault.url))
        .bearer_auth(key)
        .json(&item)
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), if lose_response { 409 } else { 201 });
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
        &vault.proxy,
        &sso.owner,
        sso.owner.split_once('=').unwrap().1,
        "isolated-fixture-secret-only",
        "synthetic-password",
        "synthetic-backend",
    ]
    .map(str::to_owned)
    .to_vec();
    let activate = {
        secrets.push(fs::read_to_string(dir.join("receipt.key")).unwrap());
        for (operation, grant_id) in [
            ("synthetic-herder-receipt-02", grant["grant_id"].as_str().unwrap()),
            (OP, "0123456789abcdef0123456789abcdef"),
        ] {
            vault
                .owner(
                    "receipt",
                    json!({"name":ITEM,"operation_id":operation,"grant_id":grant_id,"approve":true}),
                    403,
                )
                .await;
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
    {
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
        if lose_response {
            sso.crash_and_restart().await;
        }
        assert_eq!(sso.action("activate", activate.clone()).await.status(), 409);
        let mixed = vault
            .client
            .get(format!("{base}{}", super::PATH))
            .header("host", "agent.bezrabotnyi.com")
            .bearer_auth(token)
            .header("cookie", &sso.owner)
            .send()
            .await
            .unwrap();
        assert_eq!(mixed.status(), 400);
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
    assert_eq!(sso.action("activate", activate).await.status(), 404);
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
    let audit = fs::read_to_string(dir.join("grants.json.audit")).unwrap();
    assert_eq!(audit.lines().count(), 2);
    for line in audit.lines() {
        let event: Value = serde_json::from_str(line).unwrap();
        assert!(event["decision"] == "allow" && event["subject"] == "service:vault");
        let id = event["grant_id"].as_str().unwrap();
        assert_eq!(
            stderr
                .matches(&format!(
                    "readiness subject=service:vault grant_id={id} status=200"
                ))
                .count(),
            2
        );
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
