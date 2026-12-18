use super::{Command, Server, Value, json};
use reqwest::{
    Client, Response,
    header::{HeaderMap, SET_COOKIE},
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const ORIGIN: &str = "https://auth.bezrabotnyi.com";

pub(super) struct Authority {
    process: Server,
    command: Command,
    pub base: String,
    pub owner: String,
    client: Client,
}

fn cookie(headers: &HeaderMap, name: &str) -> String {
    headers
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok()?.split(';').next())
        .find(|v| v.starts_with(&format!("{name}=")))
        .unwrap()
        .to_owned()
}

async fn csrf(response: Response) -> (String, String, String) {
    assert_eq!(response.status(), 200);
    let headers = response.headers().clone();
    let html = response.text().await.unwrap();
    let field = |key: &str| {
        html.split_once(&format!("name=\"{key}\" value=\""))
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .to_owned()
    };
    let name = field("csrf_cookie_name");
    (cookie(&headers, &name), name, field("csrf"))
}

impl Authority {
    pub async fn start(dir: &Path) -> Self {
        let src = PathBuf::from(std::env::var_os("SSO_SOURCE").unwrap())
            .canonicalize()
            .unwrap();
        let core = dir.join("service-grants");
        assert!(
            Command::new("go")
                .args(["build", "-o"])
                .arg(&core)
                .arg(src.join("service-grants/main.go"))
                .status()
                .unwrap()
                .success()
        );
        let hash = Command::new("openssl")
            .args(["passwd", "-apr1", "-salt", "fixtures", "synthetic-password"])
            .output()
            .unwrap();
        assert!(hash.status.success());
        fs::write(
            dir.join("users"),
            format!("owner:{}", String::from_utf8(hash.stdout).unwrap()),
        )
        .unwrap();
        fs::write(dir.join("secret"), "isolated-fixture-secret-only").unwrap();
        fs::write(dir.join("sites"), "[]").unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let base = format!("http://127.0.0.1:{port}");
        let mut command = Command::new("python3");
        command
            .arg("-B")
            .arg(src.join("cookie_auth.py"))
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", dir)
            .env("GPTADMIN_COOKIE_AUTH_HOST", "127.0.0.1")
            .env("GPTADMIN_COOKIE_AUTH_PORT", port.to_string())
            .env("GPTADMIN_COOKIE_AUTH_HTPASSWD", dir.join("users"))
            .env("GPTADMIN_COOKIE_AUTH_SECRET_FILE", dir.join("secret"))
            .env("GPTADMIN_COOKIE_AUTH_ACCESS_DB", dir.join("access.sqlite3"))
            .env("GPTADMIN_COOKIE_AUTH_SITE_CATALOG", dir.join("sites"))
            .env("SSO_SERVICE_GRANTS_CORE", core)
            .env("SSO_SERVICE_GRANTS_FILE", dir.join("grants.json"))
            .env("SSO_SERVICE_GRANTS_OWNER", "owner")
            .env("SSO_SERVICE_GRANTS_RECEIPT_KEY_FILE", dir.join("receipt.key"))
            .env("SSO_SERVICE_GRANTS_AUDIT_MAX_BYTES", "1048576")
            .env("SSO_SERVICE_GRANTS_STATE_MAX_BYTES", "1048576")
            .env("SSO_SERVICE_GRANTS_TRUSTED_PEERS", "127.0.0.1")
            .stdout(fs::File::create(dir.join("sso.out")).unwrap())
            .stderr(fs::File::create(dir.join("sso.err")).unwrap());
        let mut process = Server(command.spawn().unwrap());
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let login = Self::wait_for_login(&mut process, &client, &base).await;
        let (c, name, token) = csrf(login).await;
        let response = client
            .post(format!("{base}/login"))
            .header("origin", ORIGIN)
            .header("cookie", c)
            .form(&[
                ("username", "owner"),
                ("password", "synthetic-password"),
                ("rd", "/"),
                ("csrf", &token),
                ("csrf_cookie_name", &name),
            ])
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 302);
        Self {
            process,
            command,
            base,
            owner: cookie(response.headers(), "gptadmin_auth"),
            client,
        }
    }

    async fn wait_for_login(process: &mut Server, client: &Client, base: &str) -> Response {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                assert!(process.0.try_wait().unwrap().is_none(), "fixture SSO exited");
                if let Ok(response) = client.get(format!("{base}/login")).send().await {
                    break response;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap()
    }

    pub(super) async fn crash_and_restart(&mut self) {
        use std::os::unix::process::ExitStatusExt;
        self.process.0.kill().unwrap();
        assert_eq!(self.process.0.wait().unwrap().signal(), Some(9));
        self.process = Server(self.command.spawn().unwrap());
        let login = Self::wait_for_login(&mut self.process, &self.client, &self.base).await;
        assert_eq!(login.status(), 200);
    }

    pub(super) async fn action(&self, action: &str, body: Value) -> Response {
        let admin = self
            .client
            .get(format!("{}/admin", self.base))
            .header("cookie", &self.owner)
            .send()
            .await
            .unwrap();
        let (c, name, token) = csrf(admin).await;
        self.client
            .post(format!("{}/service-grants/{action}", self.base))
            .header("origin", ORIGIN)
            .header("cookie", format!("{}; {c}", self.owner))
            .header("X-CSRF-Cookie-Name", name)
            .header("X-CSRF-Token", token)
            .json(&body)
            .send()
            .await
            .unwrap()
    }
    pub async fn issue(&self, subject: &str, operation: &str) -> Value {
        let response = self
            .action(
                "issue",
                json!({"approve":true,"subject":subject,"operation_id":operation}),
            )
            .await;
        assert_eq!(response.status(), 201);
        response.json().await.unwrap()
    }
    pub async fn revoke(&self, grant: &Value) {
        assert_eq!(
            self.action("revoke", json!({"approve":true,"grant_id":grant["grant_id"]}))
                .await
                .status(),
            200
        );
    }
}
